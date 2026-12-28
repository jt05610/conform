//! `Engine::replay`: read the stored log back, replay it through the checker from the empty state, and compare the
//! derived state with `object_current` and `relation_current`.
use crate::scaled::{attr_to_stored, event_ms, param_to_checker, to_checker, to_stored};
use crate::store::RelationRow;
use crate::{Batch, Engine, EngineError, Model, MIGRATION_EVENT};
use conform_core::checker::{Checker, ReplayOptions};
use conform_core::contracts::{Event, ExecutionState, ObjectSet, Violation};
use conform_core::migration::MigrationIr;
use conform_proto::ir::place_id;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct ReplayOutcome {
    pub events: usize,
    pub violations: Vec<Violation>,
    pub mismatches: Vec<String>,
}

impl ReplayOutcome {
    pub fn ok(&self) -> bool {
        self.violations.is_empty() && self.mismatches.is_empty()
    }
}

fn same(a: &Value, b: &Value) -> bool {
    if a == b {
        return true; // exact, before the f64 comparison below
    }
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

struct Row {
    id: i64,
    uuid: uuid::Uuid,
    activity: String,
    request: Option<Value>,
    time: String,
    hash: String,
    body: Option<Value>,
}

type Cache = BTreeMap<String, Model>;

fn ensure(
    c: &mut impl postgres::GenericClient,
    own: &Model,
    cache: &mut Cache,
    hash: &str,
) -> Result<(), EngineError> {
    if own.hash() != hash && !cache.contains_key(hash) {
        cache.insert(hash.to_string(), Model::from_stored(c, hash)?);
    }
    Ok(())
}

fn model_of<'a>(own: &'a Model, cache: &'a Cache, hash: &str) -> &'a Model {
    if own.hash() == hash {
        own
    } else {
        &cache[hash]
    }
}

type Token = (uuid::Uuid, String, String);

/// Compares the inbox and the receipts with the messages that the replayed events sent, `sent`, each
/// in the channels of the model that wrote its event. A migration keeps the channel of a waiting
/// message, so its receipt can be of a later model: the receiver is checked in the model that wrote
/// the receiving event.
fn check_messages(
    c: &mut impl postgres::GenericClient,
    own: &Model,
    cache: &mut Cache,
    rows: &[Row],
    sent: &BTreeMap<Token, Value>,
) -> Result<Vec<String>, EngineError> {
    let mut found = vec![];
    let show = |(source, message, channel): &Token| {
        format!("message `{message}` of event {source} in channel `{channel}`")
    };
    let steps: BTreeMap<uuid::Uuid, &Row> = rows.iter().map(|r| (r.uuid, r)).collect();
    let waiting: BTreeMap<Token, (Value, i64)> = c
        .query(
            "SELECT source, message, channel, payload, event_id FROM incoming",
            &[],
        )?
        .iter()
        .map(|r| ((r.get(0), r.get(1), r.get(2)), (r.get(3), r.get(4))))
        .collect();
    let received: BTreeMap<Token, uuid::Uuid> = c
        .query("SELECT source, message, channel, event FROM received", &[])?
        .iter()
        .map(|r| ((r.get(0), r.get(1), r.get(2)), r.get(3)))
        .collect();
    for (token, payload) in sent {
        match (waiting.get(token), received.contains_key(token)) {
            (None, false) => found.push(format!("{} is neither waiting nor received", show(token))),
            (Some(_), true) => found.push(format!("{} is both waiting and received", show(token))),
            (Some((stored, _)), false) if stored != payload => found.push(format!(
                "{}: the waiting payload differs from replay",
                show(token)
            )),
            (Some((_, id)), false) if steps[&token.0].id != *id => found.push(format!(
                "{} waits under the id of another event, {id}",
                show(token)
            )),
            _ => {}
        }
    }
    for (token, kind) in (waiting.keys().map(|t| (t, "waiting")))
        .chain(received.keys().map(|t| (t, "received")))
        .filter(|(t, _)| !sent.contains_key(*t))
    {
        found.push(format!(
            "{} is {kind}, but that event never sent it there",
            show(token)
        ));
    }
    for (token, event) in &received {
        // Whoever can disable a trigger can remove a foreign key too.
        let Some(step) = steps.get(event) else {
            found.push(format!(
                "{} was received by event {event}, which is not in the log",
                show(token)
            ));
            continue;
        };
        ensure(c, own, cache, &step.hash)?;
        let takes = model_of(own, cache, &step.hash)
            .wiring
            .channels
            .iter()
            .filter(|c| c.message == token.1 && c.name == token.2)
            .any(|c| c.receivers.iter().any(|r| r.action == step.activity));
        if !takes {
            found.push(format!(
                "{} was received by event {}, but `{}` is not a receiver of the channel",
                show(token),
                step.id,
                step.activity
            ));
        } else if let Some(source) = steps.get(&token.0).filter(|s| step.id <= s.id) {
            found.push(format!(
                "{} was received by event {}, which is not after event {}",
                show(token),
                step.id,
                source.id
            ));
        }
    }
    Ok(found)
}

/// Applies the migration event `rows[at]` to the state carried so far. `Err(text)` is a mismatch
/// that stops the replay.
///
/// The mapping is the one stored in the event, trusted only after its hash is recomputed and its
/// `from`/`to` hashes match the models of the events on either side of it. The values it reads come
/// from the carried state. The migration's own attributes are not consulted: the final comparison
/// checks the derived state against them.
fn apply_migration_event(
    show: &conform_core::checker::Names,
    c: &mut impl postgres::GenericClient,
    own: &Model,
    cache: &mut Cache,
    rows: &[Row],
    at: usize,
    carried: ExecutionState,
) -> Result<Result<ExecutionState, String>, EngineError> {
    let row = &rows[at];
    let why = |m: String| Ok(Err(format!("event {}: {m}", row.id)));
    let Some(body) = &row.body else {
        return why("migration event has no attributes".into());
    };
    let mig: MigrationIr =
        match serde_json::from_value(body.get("ir").cloned().unwrap_or(Value::Null)) {
            Ok(m) => m,
            Err(e) => return why(format!("the stored migration is unreadable: {e}")),
        };
    if !mig.is_sealed() {
        return why("the stored migration does not hash to its mapping_hash (tampered)".into());
    }
    for (k, ours) in [
        ("from_hash", &mig.from_hash),
        ("to_hash", &mig.to_hash),
        ("mapping_hash", &mig.mapping_hash),
    ] {
        if body.get(k).and_then(Value::as_str) != Some(ours) {
            return why(format!(
                "event attribute {k} differs from the stored migration"
            ));
        }
    }
    if mig.to_hash != row.hash {
        return why(format!(
            "migrates to {} but is written under model {}",
            mig.to_hash, row.hash
        ));
    }
    if at == 0 || rows[at - 1].hash != mig.from_hash {
        let before = at
            .checked_sub(1)
            .map_or("nothing", |i| rows[i].hash.as_str());
        return why(format!(
            "migrates from {} but the event before it was written under {before}",
            mig.from_hash
        ));
    }
    for h in [&mig.from_hash, &mig.to_hash] {
        ensure(c, own, cache, h)?;
    }
    let (old, new) = (
        model_of(own, cache, &mig.from_hash),
        model_of(own, cache, &mig.to_hash),
    );
    let int = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
            .or_else(|| v.as_bool().map(i128::from))
    };
    let now = json!(event_ms(&row.time)?.to_string());
    let mut marking = ExecutionState::initial(&new.normalized).marking;
    let mut attributes: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    for (id, rec) in &carried.objects {
        let ty = &rec.object_type;
        let (Some(old_ty), Some(new_ty)) = (
            old.ir.types.iter().find(|t| &t.name == ty),
            new.ir.types.iter().find(|t| &t.name == ty),
        ) else {
            return why(format!(
                "object {:?}: type {ty} is not in both models",
                show(id)
            ));
        };
        let Some(old_state) = old.ir.state_in(&carried, id, ty) else {
            return why(format!("object {:?} holds no token", show(id)));
        };
        let mut old_attrs = BTreeMap::new();
        let references = mig.references_of(ty);
        for a in (old_ty.attrs.iter()).filter(|a| !references.contains(&a.name)) {
            if let Some(v) = rec.attributes.get(&a.name) {
                match to_stored(&a.name, v, a.scale).ok().as_ref().and_then(int) {
                    Some(n) => old_attrs.insert(a.name.clone(), n),
                    None => {
                        return why(format!(
                            "object {:?}: attribute {} is {v}",
                            show(id),
                            a.name
                        ))
                    }
                };
            }
        }
        let (new_state, vals) = match mig.apply_object(ty, &old_state, &old_attrs) {
            Ok(r) => r,
            Err(e) => return why(format!("object {:?}: {e}", show(id))),
        };
        let mut out = BTreeMap::new();
        for a in &new_ty.attrs {
            if let Some(n) = vals.get(&a.name) {
                let v = match i64::try_from(*n) {
                    Ok(n) if a.boolean => json!(n != 0),
                    Ok(n) => json!(n),
                    Err(_) => match u64::try_from(*n) {
                        Ok(n) => json!(n),
                        Err(_) => {
                            return why(format!("object {:?}: {} overflows", show(id), a.name))
                        }
                    },
                };
                out.insert(a.name.clone(), to_checker(&v, a.scale));
            }
        }
        match mig.apply_times(ty, |name| rec.attributes.get(name).cloned(), &now) {
            Ok(times) => out.extend(times),
            Err(e) => return why(format!("object {:?}: {e}", show(id))),
        }
        for name in references {
            let Some(held) = rec.attributes.get(name) else {
                return why(format!("object {:?}: {name} holds no id", show(id)));
            };
            out.insert(name.clone(), held.clone());
        }
        attributes.insert(id.clone(), out);
        marking
            .entry(place_id(ty, &new_state))
            .or_default()
            .insert(vec![id.clone()]);
    }
    let mut next = carried;
    next.marking = marking;
    for (id, attrs) in attributes {
        next.objects
            .get_mut(&id)
            .expect("carried object")
            .attributes = attrs;
    }
    Ok(Ok(next))
}

impl Engine {
    /// Replays the log from the empty state, each maximal run of consecutive events written under the
    /// same model hash checked by that model version (the engine's own, or the stored sources), with the
    /// state carried across runs, then compares the result with the views. A change of model between
    /// two events with no migration event is a mismatch ("model changed without a migration"); replay
    /// carries the state over unchanged and goes on with the newer model. A model without stored sources
    /// stops the replay there. Everything is read in one snapshot, so other connections can go on writing;
    /// it cannot run in a batch.
    pub fn replay(&mut self) -> Result<ReplayOutcome, EngineError> {
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch("replay cannot run in a batch".into()));
        }
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()?;
        replay(&mut tx, &self.model)
    }
}

fn replay(c: &mut impl postgres::GenericClient, own: &Model) -> Result<ReplayOutcome, EngineError> {
    let names: BTreeMap<String, String> = c
        .query("SELECT id::text, external_id FROM object", &[])?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let show = |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_string());
    let mut mismatches = vec![];
    let rows: Vec<Row> = c
        .query(
            "SELECT e.id, e.uuid, e.type, e.attributes->'request',
                        to_char(e.time AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        m.hash,
                        CASE WHEN e.type = 'conform.migration' THEN e.attributes END
                 FROM event e JOIN model m ON m.id = e.model_id ORDER BY e.id",
            &[],
        )?
        .iter()
        .map(|r| Row {
            id: r.get(0),
            uuid: r.get(1),
            activity: r.get(2),
            request: r.get(3),
            time: r.get(4),
            hash: r.get(5),
            body: r.get(6),
        })
        .collect();
    let mut objects: BTreeMap<i64, BTreeMap<String, ObjectSet>> = BTreeMap::new();
    for r in c.query(
        "SELECT event_id, qualifier, object_id FROM event_object ORDER BY event_id",
        &[],
    )? {
        objects
            .entry(r.get(0))
            .or_default()
            .entry(r.get(1))
            .or_default()
            .insert(r.get::<_, i64>(2).to_string());
    }
    let mut violations = vec![];
    let mut replayed = 0;
    let mut state: Option<conform_core::contracts::ExecutionState> = None;
    let mut start = 0;
    let stop = |mismatches, replayed, violations| ReplayOutcome {
        events: replayed,
        violations,
        mismatches,
    };
    let mut cache = Cache::new();
    let mut sent: BTreeMap<Token, Value> = BTreeMap::new();
    while start < rows.len() {
        let hash = &rows[start].hash;
        if rows[start].activity == MIGRATION_EVENT {
            let Some(carried) = state.take() else {
                mismatches.push(format!(
                    "event {}: a migration event with no event before it",
                    rows[start].id
                ));
                return Ok(stop(mismatches, replayed, violations));
            };
            match apply_migration_event(&show, c, own, &mut cache, &rows, start, carried)? {
                Ok(next) => state = Some(next),
                Err(why) => {
                    mismatches.push(why);
                    return Ok(stop(mismatches, replayed, violations));
                }
            }
            replayed += 1;
            start += 1;
            continue;
        }
        let end = rows[start..]
            .iter()
            .position(|r| &r.hash != hash || r.activity == MIGRATION_EVENT)
            .map_or(rows.len(), |n| (start + n).max(start + 1));
        ensure(c, own, &mut cache, hash)?;
        let model = model_of(own, &cache, hash);
        let checker = Checker::new(&model.normalized)
            .map_err(|e| EngineError::Model(vec![e.to_string()]))?
            .with_names(&show);
        if start > 0 && &rows[start - 1].hash != hash {
            mismatches.push(format!(
                    "event {}: model changed without a migration: events up to {} were written by model {}, this one by {hash}",
                    rows[start].id,
                    rows[start - 1].id,
                    rows[start - 1].hash
                ));
        }
        // Migration events are not fed to the checker, so the sequence is the checker's own count.
        let base = state.as_ref().map_or(0, |s| s.events.len() as u64);
        let mut events: Vec<Event> = vec![];
        for (i, r) in rows[start..end].iter().enumerate() {
            let action = model.ir.actions.iter().find(|a| a.activity == r.activity);
            let mut attributes = BTreeMap::new();
            if let Some(a) = action {
                for n in a.param_names() {
                    if let Some(v) = r.request.as_ref().and_then(|q| q.get(n)) {
                        attributes.insert(n.to_string(), param_to_checker(a, n, v)?);
                    }
                }
            }
            events.push(Event {
                id: r.uuid.to_string(),
                sequence: base + i as u64 + 1,
                activity: r.activity.clone(),
                objects: objects.remove(&r.id).unwrap_or_default(),
                attributes,
                time: r.time.clone(),
            });
        }
        let opts = ReplayOptions::default();
        let mut carried = state.take().unwrap_or_else(|| checker.initial_state());
        for p in checker.initial_state().marking.into_keys() {
            carried.marking.entry(p).or_default();
        }
        let mut failed = false;
        for (event, row) in events.iter().zip(&rows[start..end]) {
            if let Some(action) = model.ir.actions.iter().find(|a| a.activity == row.activity) {
                let request = row.request.clone().unwrap_or_else(|| json!({}));
                match crate::fire::emitted(
                    model,
                    action,
                    &checker,
                    &carried,
                    &event.objects,
                    &request,
                    &event.attributes,
                ) {
                    Ok(expected) => {
                        let actual: BTreeMap<String, Value> = c
                            .query(
                                "SELECT message, payload FROM event_emitted WHERE event_id = $1",
                                &[&row.id],
                            )?
                            .iter()
                            .map(|r| (r.get(0), r.get(1)))
                            .collect();
                        let expected: BTreeMap<String, Value> = expected.into_iter().collect();
                        if actual != expected {
                            mismatches.push(format!(
                                "event {}: emitted messages differ from replay",
                                row.id
                            ));
                        }
                        for ch in &model.wiring.channels {
                            if let Some(payload) = expected.get(&ch.message) {
                                sent.insert(
                                    (row.uuid, ch.message.clone(), ch.name.clone()),
                                    payload.clone(),
                                );
                            }
                        }
                    }
                    Err(e) => mismatches.push(format!(
                        "event {}: cannot reconstruct emissions: {e}",
                        row.id
                    )),
                }
            }
            let report = checker.replay_from(carried, std::slice::from_ref(event), &opts);
            replayed += report.replayed;
            failed = !report.violations.is_empty();
            violations.extend(report.violations);
            carried = report.state;
            if failed {
                break;
            }
        }
        state = Some(carried);
        start = end;
        if failed {
            break;
        }
    }
    // After a violation the messages of the later events are not known.
    if violations.is_empty() {
        mismatches.extend(check_messages(c, own, &mut cache, &rows, &sent)?);
    }
    let last_hash = rows.last().map_or(own.hash(), |r| r.hash.as_str());
    ensure(c, own, &mut cache, last_hash)?;
    let last = model_of(own, &cache, last_hash);
    let ir = &last.ir;
    let last_checker =
        Checker::new(&last.normalized).map_err(|e| EngineError::Model(vec![e.to_string()]))?;
    let state = match state {
        Some(s) => s,
        None => Checker::new(&own.normalized)
            .map_err(|e| EngineError::Model(vec![e.to_string()]))?
            .initial_state(),
    };
    let report = conform_core::checker::ReplayReport {
        ok: violations.is_empty(),
        violations,
        replayed,
        state,
    };
    let st = &report.state;
    let mut seen = BTreeSet::new();
    for r in c.query(
            "SELECT id, type, state, attributes, (round(extract(epoch FROM leave_by) * 1000))::bigint FROM object_latest",
            &[],
        )? {
            let (id, ty, state, attrs, leave_by): (i64, String, String, Value, Option<i64>) =
                (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
            let key = id.to_string();
            seen.insert(key.clone());
            let Some(rec) = st.objects.get(&key) else {
                mismatches.push(format!(
                    "object {:?} is in object_current but not in the replay",
                    show(&key)
                ));
                continue;
            };
            if rec.object_type != ty {
                mismatches.push(format!(
                    "object {:?}: replay type {}, view {ty}",
                    show(&key),
                    rec.object_type
                ));
            }
            let replayed = ir.state_in(st, &key, &ty);
            if replayed.as_deref() != Some(state.as_str()) {
                mismatches.push(format!(
                    "object {:?}: replay state {replayed:?}, view {state}",
                    show(&key)
                ));
            }
            let type_ir = ir.types.iter().find(|t| t.name == ty).expect("known type");
            let derived = crate::fire::leave_by_of(&last_checker, st, &key)?;
            if derived != leave_by {
                mismatches.push(format!(
                    "object {:?}: replay deadline {derived:?}, view {leave_by:?} (milliseconds since the Unix epoch)",
                    show(&key)
                ));
            }
            for (k, v) in &rec.attributes {
                let v = &attr_to_stored(type_ir, k, v)?;
                if !attrs.get(k).is_some_and(|w| same(v, w)) {
                    mismatches.push(format!(
                        "object {:?}: attribute {k} replay {v}, view {:?}",
                        show(&key),
                        attrs.get(k)
                    ));
                }
            }
        }
    mismatches.extend(st.objects.keys().filter(|k| !seen.contains(*k)).map(|k| {
        format!(
            "object {:?} is in the replay but not in object_current",
            show(k)
        )
    }));
    let viewed = "SELECT source_id, target_id, qualifier, edge_qualifier FROM relation_latest";
    let viewed = c.query(viewed, &[])?;
    let viewed: BTreeSet<RelationRow> = (viewed.iter())
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let replayed = crate::tokens::links(ir, st);
    let one_side = [
        (replayed.difference(&viewed), "the replay", "the tables"),
        (viewed.difference(&replayed), "the tables", "the replay"),
    ];
    for (links, here, there) in one_side {
        mismatches.extend(links.map(|(first, other, place, _)| {
            let [first, other] = [first, other].map(|id| show(&id.to_string()));
            format!("{first:?} and {other:?} are together in {place} in {here} but not in {there}")
        }));
    }
    let actual_timers: BTreeMap<i64, (i64, i64)> = c
            .query(
                "SELECT object_id, change_event_id, (round(extract(epoch FROM leave_by) * 1000))::bigint
                 FROM timers ORDER BY object_id",
                &[],
            )?
            .iter()
            .map(|r| (r.get(0), (r.get(1), r.get(2))))
            .collect();
    let mut expected_timers: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    for r in c.query(
            "SELECT l.id, l.type, l.state, l.event_id, (round(extract(epoch FROM l.leave_by) * 1000))::bigint
             FROM object_latest l
             WHERE l.leave_by IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM expired x WHERE x.object_id = l.id AND x.change_event_id = l.event_id)
             ORDER BY l.id",
            &[],
        )? {
            let (id, ty, state, event_id, leave_by): (i64, String, String, i64, i64) =
                (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
            let has_timeout = ir
                .types
                .iter()
                .find(|t| t.name == ty)
                .and_then(|t| t.states.iter().find(|s| s.name == state))
                .is_some_and(|s| !s.on_leave_by.is_empty());
            if has_timeout {
                expected_timers.insert(id, (event_id, leave_by));
            }
        }
    for (id, &(exp_ev, exp_lb)) in &expected_timers {
        let key = id.to_string();
        match actual_timers.get(id) {
                None => mismatches.push(format!(
                    "timer for object {:?} (event {exp_ev}, leave_by {exp_lb}) is missing from timers",
                    show(&key)
                )),
                Some(&(act_ev, act_lb)) if (act_ev, act_lb) != (exp_ev, exp_lb) => {
                    mismatches.push(format!(
                        "timer for object {:?}: expected (event {exp_ev}, leave_by {exp_lb}), timers has (event {act_ev}, leave_by {act_lb})",
                        show(&key)
                    ))
                }
                Some(_) => {}
            }
    }
    for (id, &(act_ev, act_lb)) in &actual_timers {
        if !expected_timers.contains_key(id) {
            let key = id.to_string();
            mismatches.push(format!(
                    "timer for object {:?} (event {act_ev}, leave_by {act_lb}) is in timers but should not be",
                    show(&key)
                ));
        }
    }
    Ok(ReplayOutcome {
        events: report.replayed,
        violations: report.violations,
        mismatches,
    })
}
