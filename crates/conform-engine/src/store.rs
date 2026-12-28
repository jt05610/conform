//! SQL for firing: dedupe lookup, row locks, partial state load, and the row writes.
use crate::EngineError;
use conform_proto::wiring::Wiring;
use postgres::error::SqlState;
use postgres::GenericClient;
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredObject {
    pub id: String,
    pub object_type: String,
    pub state: String,
    pub attributes: Value,
}

pub(crate) struct Loaded {
    pub objects: Vec<(i64, StoredObject)>,
    pub links: Vec<RelationRow>,
}

/// (first object, other object, place, variable of the other one)
pub(crate) type RelationRow = (i64, i64, String, String);

pub(crate) struct ChangeRow {
    pub object_id: i64,
    pub state: String,
    pub attributes: Value,
    pub changed_fields: Vec<String>,
    pub leave_by: Option<i64>,
    pub timer: bool,
}

pub(crate) struct LinkRow {
    pub source: i64,
    pub target: i64,
    pub relation: String,
    pub edge_qualifier: String,
    pub link: bool,
}

pub(crate) struct Writes {
    pub uuid: Uuid,
    pub model_id: i64,
    pub time: String,
    pub inserted_at: String,
    pub transition: String,
    pub attributes: Value,
    /// (internal id, type, external id)
    pub created: Vec<(i64, String, String)>,
    pub arc_variables: Vec<(i64, String)>,
    pub changes: Vec<ChangeRow>,
    pub links: Vec<LinkRow>,
    pub emitted: Vec<(String, Value)>,
    pub received: Option<Receipt>,
    pub expired: Option<Expired>,
}

#[derive(Clone)]
pub(crate) struct Expired {
    pub object_id: i64,
    pub change_event_id: i64,
    pub leave_by: i64,
}

#[derive(Clone)]
pub(crate) struct Receipt {
    pub source: Uuid,
    pub message: String,
    pub channel: String,
}

/// The advisory-lock key of this schema's log head. Firings take it shared (they need the head to
/// stay put); whatever changes the head takes it exclusive.
pub(crate) const HEAD_LOCK: &str = "hashtextextended('conform.log_head:' || current_schema(), 0)";

pub(crate) fn lock_head_and_uuid(
    c: &mut impl GenericClient,
    uuid: Uuid,
) -> Result<(), postgres::Error> {
    c.execute(
        &format!("SELECT pg_advisory_xact_lock_shared({HEAD_LOCK}), pg_advisory_xact_lock(hashtextextended($1::text, 0))"),
        &[&uuid.to_string()],
    )?;
    Ok(())
}

pub(crate) fn lock_head_shared(c: &mut impl GenericClient) -> Result<(), postgres::Error> {
    c.execute(
        &format!("SELECT pg_advisory_xact_lock_shared({HEAD_LOCK})"),
        &[],
    )?;
    Ok(())
}

/// Blocks until no firing or batch is in flight; held to the end of the transaction. Applying a
/// migration takes it, then `set_head`.
pub(crate) fn lock_head_exclusive(c: &mut impl GenericClient) -> Result<(), postgres::Error> {
    c.execute(&format!("SELECT pg_advisory_xact_lock({HEAD_LOCK})"), &[])?;
    Ok(())
}

/// Waits until every firing or batch that is in flight now is over. Unlike [`lock_head_exclusive`] it
/// stops no other from starting.
pub(crate) fn wait_for_firings(c: &mut impl GenericClient) -> Result<(), postgres::Error> {
    // Each of them holds the head lock from before it takes an event id until it is visible.
    let holders = format!(
        "SELECT virtualtransaction FROM pg_locks, (SELECT {HEAD_LOCK} AS key) k
         WHERE locktype = 'advisory' AND granted AND pid <> pg_backend_pid()
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND classid = ((key >> 32) & 4294967295)::oid AND objid = (key & 4294967295)::oid
           AND ($1::text[] IS NULL OR virtualtransaction = ANY ($1))"
    );
    let mut left: Option<Vec<String>> = None;
    loop {
        let rows = c.query(&holders, &[&left])?;
        if rows.is_empty() {
            return Ok(());
        }
        left = Some(rows.iter().map(|r| r.get(0)).collect());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

// INVARIANT (docs/ASSURANCE.md, "The engine and the server"): the head moves only in the same transaction as the event
// that justifies it: the first event ever written (`claim_head`, which `fire` calls right before it
// writes) or a migration event (`set_head`, under the exclusive head lock). No read, no `migrate()`
// and no empty or rolled-back batch sets or changes it, and a firing never infers anything about the
// head from whether events exist. The primary key of `log_head` is what serializes two first writers.

pub(crate) fn set_head(c: &mut impl GenericClient, model_id: i64) -> Result<(), postgres::Error> {
    c.execute(
        "INSERT INTO log_head (model_id) VALUES ($1) ON CONFLICT (only_row) DO UPDATE SET model_id = $1",
        &[&model_id],
    )?;
    Ok(())
}

pub(crate) fn head_hash(c: &mut impl GenericClient) -> Result<Option<String>, postgres::Error> {
    Ok(c.query_opt(
        "SELECT m.hash FROM log_head h JOIN model m ON m.id = h.model_id",
        &[],
    )?
    .map(|r| r.get(0)))
}

fn mismatch(head: String, model: &crate::Model) -> EngineError {
    EngineError::ModelMismatch {
        head,
        engine: model.hash().to_string(),
    }
}

/// Read-only, with the shared head lock held: refuses (`ModelMismatch`) a model that is not the head.
/// Returns whether the head is unset, in which case the firing must `claim_head` before it writes.
pub(crate) fn check_head(
    c: &mut impl GenericClient,
    model: &crate::Model,
) -> Result<bool, EngineError> {
    match head_hash(c)? {
        None => Ok(true),
        Some(h) if h == model.hash() => Ok(false),
        Some(h) => Err(mismatch(h, model)),
    }
}

/// For a firing that found the head unset, right before it writes its event, in the event's
/// transaction: inserts the head row. Two first writers serialize on the primary key: the loser blocks
/// until the winner commits (then reads the winner's head and is refused unless it runs the same model)
/// or rolls back (then its own insert proceeds).
pub(crate) fn claim_head(
    c: &mut impl GenericClient,
    model: &crate::Model,
    model_id: i64,
) -> Result<(), EngineError> {
    c.execute(
        "INSERT INTO log_head (model_id) VALUES ($1) ON CONFLICT DO NOTHING",
        &[&model_id],
    )?;
    // A new statement: after a wait on the key it sees the winner's row.
    match head_hash(c)? {
        Some(h) if h == model.hash() => Ok(()),
        Some(h) => Err(mismatch(h, model)),
        None => unreachable!("log_head was just inserted into"),
    }
}

/// Serializes firings that carry the same uuid, so a duplicate waits and then dedupes.
pub(crate) fn lock_uuid(c: &mut impl GenericClient, uuid: Uuid) -> Result<(), postgres::Error> {
    c.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
        &[&uuid.to_string()],
    )?;
    Ok(())
}

pub(crate) struct StoredEvent {
    pub id: i64,
    pub transition: String,
    pub model_hash: String,
    pub bound: BTreeMap<String, Vec<String>>,
    pub created: BTreeMap<String, Vec<String>>,
}

pub(crate) fn stored_event(
    c: &mut impl GenericClient,
    uuid: Uuid,
) -> Result<Option<StoredEvent>, postgres::Error> {
    let Some(row) = c.query_opt(
        "SELECT e.id, e.type, m.hash FROM event e JOIN model m ON m.id = e.model_id WHERE e.uuid = $1",
        &[&uuid],
    )?
    else {
        return Ok(None);
    };
    let mut event = StoredEvent {
        id: row.get(0),
        transition: row.get(1),
        model_hash: row.get(2),
        bound: BTreeMap::new(),
        created: BTreeMap::new(),
    };
    for r in c.query(
        "SELECT eo.qualifier, o.external_id,
                NOT EXISTS (SELECT 1 FROM object_change oc
                            WHERE oc.object_id = eo.object_id AND oc.event_id < $1)
         FROM event_object eo JOIN object o ON o.id = eo.object_id WHERE eo.event_id = $1
         ORDER BY eo.object_id",
        &[&event.id],
    )? {
        let of = if r.get(2) {
            &mut event.created
        } else {
            &mut event.bound
        };
        of.entry(r.get(0)).or_default().push(r.get(1));
    }
    Ok(Some(event))
}

/// Whether the event's request is `request`. Postgres compares: it wrote the numbers in its own way.
pub(crate) fn has_request(
    c: &mut impl GenericClient,
    uuid: Uuid,
    request: &Value,
) -> Result<bool, postgres::Error> {
    let row = c.query_opt(
        "SELECT 1 FROM event WHERE uuid = $1 AND attributes->'request' = $2",
        &[&uuid, &request],
    )?;
    Ok(row.is_some())
}

pub(crate) fn external_id(c: &mut impl GenericClient, id: i64) -> Result<String, postgres::Error> {
    Ok(
        c.query_one("SELECT external_id FROM object WHERE id = $1", &[&id])?
            .get(0),
    )
}

/// Resolves (type, external id) pairs to internal ids and locks those objects in id order. An id
/// no object of that type has is a `Rejected` of kind `unknown_object`.
pub(crate) fn lock_objects(
    c: &mut impl GenericClient,
    wanted: &[(String, String)],
) -> Result<BTreeMap<(String, String), i64>, EngineError> {
    let (types, ids): (Vec<&str>, Vec<&str>) =
        wanted.iter().map(|(t, e)| (t.as_str(), e.as_str())).unzip();
    let found: BTreeMap<(String, String), i64> = c
        .query(
            "SELECT o.id, o.type, o.external_id FROM object o
             JOIN unnest($1::text[], $2::text[]) AS w(type, external_id)
               ON o.type = w.type AND o.external_id = w.external_id
             ORDER BY o.id FOR UPDATE OF o",
            &[&types, &ids],
        )?
        .iter()
        .map(|r| ((r.get(1), r.get(2)), r.get(0)))
        .collect();
    match wanted.iter().find(|w| !found.contains_key(*w)) {
        Some((ty, ext)) => Err(EngineError::Rejected(violation(
            "unknown_object",
            format!("there is no {ty} {ext}"),
        ))),
        None => Ok(found),
    }
}

pub(crate) fn violation(kind: &str, message: String) -> conform_core::contracts::Violation {
    conform_core::contracts::Violation {
        kind: kind.into(),
        message,
        event_id: None,
        activity: None,
        expected: None,
        observed: None,
    }
}

/// Only the bound objects and the links of their tokens (a partial state, on purpose).
pub(crate) fn load(c: &mut impl GenericClient, ids: &[i64]) -> Result<Loaded, postgres::Error> {
    let objects = c
        .query(
            "SELECT l.id, o.external_id, l.type, l.state, l.attributes
             FROM object_latest l JOIN object o ON o.id = l.id WHERE l.id = ANY($1)",
            &[&ids],
        )?
        .iter()
        .map(|r| {
            (
                r.get(0),
                StoredObject {
                    id: r.get(1),
                    object_type: r.get(2),
                    state: r.get(3),
                    attributes: r.get(4),
                },
            )
        })
        .collect();
    let links = relations(c, ids)?;
    Ok(Loaded { objects, links })
}

pub(crate) fn relations(
    c: &mut impl GenericClient,
    ids: &[i64],
) -> Result<Vec<RelationRow>, postgres::Error> {
    Ok(c.query(
        "SELECT source_id, target_id, qualifier, edge_qualifier FROM relation_latest
             WHERE source_id = ANY($1) OR target_id = ANY($1)",
        &[&ids],
    )?
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect())
}

pub(crate) fn next_object_id(c: &mut impl GenericClient) -> Result<i64, postgres::Error> {
    Ok(c.query_one("SELECT nextval('object_id_seq')", &[])?.get(0))
}

pub(crate) fn from_ms(ms: i64) -> std::time::SystemTime {
    let d = std::time::Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        std::time::UNIX_EPOCH + d
    } else {
        std::time::UNIX_EPOCH - d
    }
}

pub(crate) fn clock(c: &mut impl GenericClient) -> Result<String, postgres::Error> {
    Ok(c.query_one(
        "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
        &[],
    )?
    .get(0))
}

/// Id of the `model` row for this model's hash and verification state, inserting it if absent. Concurrent
/// inserters: `ON CONFLICT DO NOTHING` waits for the other's commit and the following SELECT (a new
/// READ COMMITTED snapshot) then sees its row.
pub(crate) fn model_id(
    c: &mut impl GenericClient,
    model: &crate::Model,
) -> Result<i64, postgres::Error> {
    assert_eq!(
        conform_proto::model_hash(&model.descriptor_set, &model.cel_json),
        model.hash(),
        "model sources do not hash to the model's hash"
    );
    c.execute(
        "INSERT INTO model (hash, verification, descriptor_set, cel_json) VALUES ($1, $2, $3, $4)
         ON CONFLICT (hash, (verification IS NOT NULL)) DO NOTHING",
        &[
            &model.hash(),
            &model.verification,
            &model.descriptor_set,
            &model.cel_json,
        ],
    )?;
    let id: i64 = c
        .query_one(
            "SELECT id FROM model WHERE hash = $1 AND (verification IS NOT NULL) = $2",
            &[&model.hash(), &model.verification.is_some()],
        )?
        .get(0);
    Ok(id)
}

pub(crate) fn write(c: &mut impl GenericClient, w: &Writes) -> Result<i64, EngineError> {
    // Before the event: a refusal here then leaves no gap in the event ids.
    for (id, ty, external_id) in &w.created {
        let new = c.execute(
            "INSERT INTO object (id, type, external_id) VALUES ($1, $2, $3)
             ON CONFLICT (type, external_id) DO NOTHING",
            &[id, ty, external_id],
        )?;
        if new == 0 {
            return Err(EngineError::Rejected(violation(
                "duplicate_object",
                format!("there is a {ty} {external_id} already"),
            )));
        }
    }
    let event_id: i64 = c
        .query_one(
            "INSERT INTO event (uuid, model_id, type, time, inserted_at, attributes) VALUES ($1, $2, $3, $4::text::timestamptz, $5::text::timestamptz, $6) RETURNING id",
            &[&w.uuid, &w.model_id, &w.transition, &w.time, &w.inserted_at, &w.attributes],
        )?
        .get(0);
    for (id, arc_variable) in &w.arc_variables {
        c.execute(
            "INSERT INTO event_object (event_id, object_id, qualifier) VALUES ($1, $2, $3)",
            &[&event_id, id, arc_variable],
        )?;
    }
    for ch in &w.changes {
        c.execute(
            "INSERT INTO object_change (event_id, object_id, state, leave_by) VALUES ($1, $2, $3, $4)",
            &[
                &event_id,
                &ch.object_id,
                &ch.state,
                &ch.leave_by.map(from_ms),
            ],
        )?;
        let names: Vec<String> = ch
            .changed_fields
            .iter()
            .filter(|n| n.as_str() != "state" && n.as_str() != "leave_by")
            .cloned()
            .collect();
        if !names.is_empty() {
            let values: Vec<Option<Value>> = names
                .iter()
                .map(|n| ch.attributes.get(n).cloned())
                .collect();
            c.execute(
                "INSERT INTO object_value (object_id, attribute, event_id, value)
                 SELECT $1, a, $3, v FROM unnest($2::text[], $4::jsonb[]) AS t(a, v)",
                &[&ch.object_id, &names, &event_id, &values],
            )?;
        }
        if ch.timer {
            c.execute(
                "INSERT INTO timers (object_id, change_event_id, leave_by, due_at)
                 VALUES ($1, $2, $3, $3)
                 ON CONFLICT (object_id) DO UPDATE
                 SET change_event_id = EXCLUDED.change_event_id,
                     leave_by = EXCLUDED.leave_by,
                     due_at = EXCLUDED.due_at",
                &[
                    &ch.object_id,
                    &event_id,
                    &from_ms(ch.leave_by.expect("timer has leave_by")),
                ],
            )?;
        } else {
            c.execute("DELETE FROM timers WHERE object_id = $1", &[&ch.object_id])?;
        }
    }
    for l in &w.links {
        c.execute(
            "INSERT INTO object_object (event_id, source_id, target_id, qualifier, edge_qualifier, op)
             VALUES ($1, $2, $3, $4, $5, $6)",
            &[
                &event_id,
                &l.source,
                &l.target,
                &l.relation,
                &l.edge_qualifier,
                &if l.link { "link" } else { "unlink" },
            ],
        )?;
    }
    for (message, payload) in &w.emitted {
        c.execute(
            "INSERT INTO event_emitted (event_id, message, payload) VALUES ($1, $2, $3)",
            &[&event_id, message, payload],
        )?;
    }
    if let Some(r) = &w.received {
        c.execute(
            "INSERT INTO received (event, source, message, channel) VALUES ($1, $2, $3, $4)",
            &[&w.uuid, &r.source, &r.message, &r.channel],
        )?;
    }
    if let Some(ex) = &w.expired {
        c.execute(
            "INSERT INTO expired (event, object_id, change_event_id, leave_by) VALUES ($1, $2, $3, $4)",
            &[&w.uuid, &ex.object_id, &ex.change_event_id, &from_ms(ex.leave_by)],
        )?;
    }
    Ok(event_id)
}

pub(crate) fn enqueue(
    c: &mut impl GenericClient,
    event_id: i64,
    w: &Writes,
    wiring: &Wiring,
) -> Result<(), postgres::Error> {
    for (message, payload) in &w.emitted {
        for channel in wiring.channels.iter().filter(|c| &c.message == message) {
            c.execute(
                "INSERT INTO incoming (event_id, source, message, channel, payload, due_at)
                 VALUES ($1, $2, $3, $4, $5, $6::text::timestamptz + $7::bigint * interval '1 millisecond')",
                &[
                    &event_id,
                    &w.uuid,
                    message,
                    &channel.name,
                    payload,
                    &w.time,
                    &channel.leave_after_ms.map(|ms| ms.max(0)),
                ],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn is_duplicate_uuid(e: &postgres::Error) -> bool {
    e.code() == Some(&SqlState::UNIQUE_VIOLATION)
        && e.as_db_error()
            .and_then(|d| d.constraint())
            .is_some_and(|c| c == "event_uuid_key")
}

pub(crate) fn is_duplicate_expired(e: &postgres::Error) -> bool {
    e.code() == Some(&SqlState::UNIQUE_VIOLATION)
        && e.as_db_error()
            .and_then(|d| d.constraint())
            .is_some_and(|c| c == "expired_object_id_change_event_id_key")
}
