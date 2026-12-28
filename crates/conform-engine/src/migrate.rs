//! `Engine::apply_migration`: moves the log from the old model to the new one, in one transaction.
use crate::model::PERMITTED_AXIOMS;
use crate::scaled::{attr_to_checker, event_ms};
use crate::store::{self, ChangeRow, Writes};
use crate::{Batch, Engine, EngineError, Model, MIGRATION_EVENT, MIGRATION_OFFENDER_CAP};
use conform_core::checker::Checker;
use conform_core::contracts::{ExecutionState, ObjectRecord};
use conform_core::migration::MigrationIr;
use conform_proto::ir::place_id;
use conform_proto::migration::ModelSide;
use postgres::GenericClient;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationSummary {
    pub applied: bool,
    pub already_applied: bool,
    pub event_id: Option<i64>,
    pub from_hash: String,
    pub to_hash: String,
    pub mapping_hash: String,
    pub objects_examined: usize,
    pub objects_changed: usize,
    pub reason: Option<String>,
}

fn check_report(report_json: &str, mig: &MigrationIr) -> Result<Value, EngineError> {
    let bad = |check: &str, reason: String| EngineError::MigrationReport {
        check: check.into(),
        reason,
    };
    let report: Value = serde_json::from_str(report_json)
        .map_err(|e| bad("json", format!("the report is not valid JSON: {e}")))?;
    match report.get("kind").and_then(Value::as_str) {
        Some("migration") => {}
        other => return Err(bad("kind", format!("expected `migration`, got {other:?}"))),
    }
    for (check, ours) in [
        ("from_hash", &mig.from_hash),
        ("to_hash", &mig.to_hash),
        ("mapping_hash", &mig.mapping_hash),
    ] {
        match report.get(check).and_then(Value::as_str) {
            Some(h) if h == ours => {}
            other => {
                return Err(bad(
                    check,
                    format!("the report says {other:?}, the files hash to `{ours}`"),
                ))
            }
        }
    }
    match report.get("status").and_then(Value::as_str) {
        Some("proved") => check_proved(&report).map_err(|reason| bad("theorems", reason))?,
        other => return Err(bad("status", format!("expected `proved`, got {other:?}"))),
    }
    match report.get("weakened").and_then(Value::as_array) {
        Some(w) if w.is_empty() => {}
        Some(w) => {
            return Err(bad(
                "weakened",
                format!(
                    "verification ran with weakened checks: {}",
                    Value::Array(w.clone())
                ),
            ))
        }
        None => return Err(bad("weakened", "the report has no `weakened` array".into())),
    }
    Ok(report)
}

/// A `proved` migration report: a non-empty `theorems` array, every theorem `proved` and depending
/// on [`PERMITTED_AXIOMS`] only (so never on `sorryAx`), with the three obligation theorems
/// (`migration_o1`, `migration_o2`, `migration_o3`) among them.
fn check_proved(report: &Value) -> Result<(), String> {
    let theorems = match report.get("theorems") {
        Some(Value::Array(t)) if !t.is_empty() => t,
        Some(Value::Array(_)) => return Err("the report proves no theorems".into()),
        _ => return Err("the report has no `theorems` array".into()),
    };
    for (i, t) in theorems.iter().enumerate() {
        let name = t
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format!("theorems[{i}]"), |n| format!("`{n}`"));
        let status = t.get("status");
        let kind = status
            .and_then(Value::as_str)
            .or_else(|| status.and_then(|s| s.get("kind")).and_then(Value::as_str));
        if kind != Some("proved") {
            return Err(format!(
                "theorem {name} is not proved (status {})",
                status.map_or("missing".to_string(), Value::to_string)
            ));
        }
        let Some(Value::Array(axioms)) = t.get("axioms") else {
            return Err(format!("theorem {name} has no `axioms` array"));
        };
        for a in axioms {
            match a.as_str() {
                Some(a) if PERMITTED_AXIOMS.contains(&a) => {}
                _ => {
                    return Err(format!(
                        "theorem {name} depends on axiom {a}, which is not one of {}",
                        PERMITTED_AXIOMS.join(", ")
                    ))
                }
            }
        }
    }
    for kind in ["migration_o1", "migration_o2", "migration_o3"] {
        if !theorems
            .iter()
            .any(|t| t.get("kind").and_then(Value::as_str) == Some(kind))
        {
            return Err(format!("the report has no `{kind}` theorem"));
        }
    }
    Ok(())
}

/// Runs `sql` through a server-side cursor in chunks, so the driver never holds the whole result.
fn each_row(
    tx: &mut impl GenericClient,
    sql: &str,
    mut f: impl FnMut(&postgres::Row) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    tx.batch_execute(&format!("DECLARE mig_cur NO SCROLL CURSOR FOR {sql}"))?;
    loop {
        let rows = tx.query("FETCH 5000 FROM mig_cur", &[])?;
        if rows.is_empty() {
            break;
        }
        for r in &rows {
            f(r)?;
        }
    }
    tx.batch_execute("CLOSE mig_cur")?;
    Ok(())
}

fn as_int(v: &Value) -> Option<i128> {
    v.as_i64()
        .map(i128::from)
        .or_else(|| v.as_u64().map(i128::from))
        .or_else(|| v.as_bool().map(i128::from))
}

struct Ctx<'a> {
    mig: &'a MigrationIr,
    old: &'a Model,
    new: &'a Model,
}

impl Ctx<'_> {
    fn object(
        &self,
        id: &str,
        ty: &str,
        state: &str,
        stored: &Value,
        now: &Value,
    ) -> Result<(String, Value), EngineError> {
        let bad = |field: Option<&str>, reason: String| EngineError::MigrationInconsistent {
            ty: ty.to_string(),
            field: field.map(str::to_string),
            reason,
        };
        let old_ty = self
            .old
            .ir
            .types
            .iter()
            .find(|t| t.name == ty)
            .ok_or_else(|| bad(None, format!("object {id} has a type the old model lacks")))?;
        let new_ty = self
            .new
            .ir
            .types
            .iter()
            .find(|t| t.name == ty)
            .ok_or_else(|| bad(None, format!("object {id}: the new model lacks the type")))?;
        let mut old_attrs = BTreeMap::new();
        for name in (old_ty.attrs.iter().filter(|a| a.reference.is_none())).map(|a| &a.name) {
            if let Some(v) = stored.get(name) {
                let n = as_int(v).ok_or_else(|| {
                    bad(
                        Some(name),
                        format!("object {id}: stored value {v} is not an integer"),
                    )
                })?;
                old_attrs.insert(name.clone(), n);
            }
        }
        let (new_state, new_vals) = self
            .mig
            .apply_object(ty, state, &old_attrs)
            .map_err(|e| bad(None, format!("object {id}: {e}")))?;
        let times = self
            .mig
            .apply_times(ty, |name| stored.get(name).cloned(), now);
        let times = times.map_err(|e| bad(None, format!("object {id}: {e}")))?;
        let mut map: serde_json::Map<String, Value> = times.into_iter().collect();
        for name in self.mig.references_of(ty) {
            let held = (stored.get(name).cloned())
                .ok_or_else(|| bad(Some(name), format!("object {id}: it holds no id")))?;
            map.insert(name.clone(), held);
        }
        for (name, n) in new_vals {
            let boolean = new_ty.attrs.iter().any(|a| a.name == name && a.boolean);
            let v = i64::try_from(n)
                .map(|n| if boolean { json!(n != 0) } else { json!(n) })
                .or_else(|_| u64::try_from(n).map(|n| json!(n)))
                .map_err(|_| {
                    bad(
                        Some(&name),
                        format!("object {id}: {n} does not fit 64 bits"),
                    )
                })?;
            map.insert(name, v);
        }
        let msg = new_ty.message.as_deref().expect("checked at load");
        let canonical = self
            .new
            .descriptors
            .canonical_json(msg, &Value::Object(map))
            .map_err(|e| bad(None, format!("object {id}: {e}")))?;
        let attributes = self.new.attributes_of(new_ty, &canonical);
        Ok((new_state, Value::Object(attributes)))
    }
}

struct Plan {
    state: ExecutionState,
    changes: Vec<ChangeRow>,
    examined: usize,
    names: BTreeMap<String, String>,
}

fn plan(tx: &mut impl GenericClient, ctx: &Ctx, now: &Value) -> Result<Plan, EngineError> {
    let checker =
        Checker::new(&ctx.new.normalized).map_err(|e| EngineError::Model(vec![e.to_string()]))?;
    let shared = "SELECT EXISTS (SELECT 1 FROM relation_latest)";
    if tx.query_one(shared, &[])?.get(0) {
        return Err(EngineError::MigrationInconsistent {
            ty: String::new(),
            field: None,
            reason: "objects are together in a place, and Conform cannot move those yet".into(),
        });
    }
    let mut p = Plan {
        state: checker.initial_state(),
        changes: vec![],
        examined: 0,
        names: Default::default(),
    };
    each_row(
        tx,
        "SELECT l.id, l.type, l.state, l.attributes, o.external_id, (round(extract(epoch FROM l.leave_by) * 1000))::bigint
         FROM object_latest l JOIN object o ON o.id = l.id ORDER BY l.id",
        |r| {
            let (id, ty, state, stored, old_leave_by): (i64, String, String, Value, Option<i64>) =
                (r.get(0), r.get(1), r.get(2), r.get(3), r.get(5));
            p.names.insert(id.to_string(), r.get(4));
            let (new_state, canonical) = ctx.object(&r.get::<_, String>(4), &ty, &state, &stored, now)?;
            p.examined += 1;
            let new_ty = ctx
                .new
                .ir
                .types
                .iter()
                .find(|t| t.name == ty)
                .expect("checked");
            let attributes = new_ty
                .attr_names()
                .filter_map(|n| canonical.get(n).map(|v| (n, v)))
                .map(|(n, v)| Ok((n.to_string(), attr_to_checker(new_ty, n, v)?)))
                .collect::<Result<_, EngineError>>()?;
            let key = id.to_string();
            p.state
                .marking
                .entry(place_id(&ty, &new_state))
                .or_default()
                .insert(vec![key.clone()]);
            p.state.objects.insert(
                key.clone(),
                ObjectRecord {
                    id: key,
                    object_type: ty,
                    attributes,
                },
            );
            let (old, new) = (
                stored.as_object().cloned().unwrap_or_default(),
                canonical.as_object().cloned().unwrap_or_default(),
            );
            let mut changed: Vec<String> = new
                .iter()
                .filter(|(k, v)| old.get(*k) != Some(*v))
                .map(|(k, _)| k.clone())
                .chain(old.keys().filter(|k| !new.contains_key(*k)).cloned())
                .collect();
            changed.sort();
            if new_state != state {
                changed.push("state".into());
            }
            // The new model may give the state another deadline.
            let leave_by = crate::fire::leave_by_of(&checker, &p.state, &id.to_string())?;
            if leave_by != old_leave_by {
                changed.push("leave_by".into());
            }
            let timer = leave_by.is_some()
                && new_ty
                    .states
                    .iter()
                    .find(|s| s.name == new_state)
                    .is_some_and(|s| !s.on_leave_by.is_empty());
            if !changed.is_empty() {
                p.changes.push(ChangeRow {
                    object_id: id,
                    state: new_state,
                    attributes: canonical,
                    changed_fields: changed,
                    leave_by,
                    timer,
                });
            }
            Ok(())
        },
    )?;
    Ok(p)
}

/// What `fire` enforces under the new model, on every object.
fn recheck(ctx: &Ctx, p: &Plan) -> Result<(), EngineError> {
    let show = |id: &str| p.names.get(id).cloned().unwrap_or_else(|| id.to_string());
    let checker = Checker::new(&ctx.new.normalized)
        .map_err(|e| EngineError::Model(vec![e.to_string()]))?
        .with_names(&show);
    let found: Vec<String> = checker
        .check_invariants(&p.state)
        .into_iter()
        .map(|v| format!("[{}] {}", v.kind, v.message))
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    Err(EngineError::MigrationData {
        total: found.len(),
        offending: found.into_iter().take(MIGRATION_OFFENDER_CAP).collect(),
    })
}

fn write_rows(
    tx: &mut impl GenericClient,
    event_id: i64,
    changes: &[ChangeRow],
) -> Result<(), postgres::Error> {
    for chunk in changes.chunks(2000) {
        let ids: Vec<i64> = chunk.iter().map(|c| c.object_id).collect();
        let states: Vec<&str> = chunk.iter().map(|c| c.state.as_str()).collect();
        let leave_by: Vec<Option<std::time::SystemTime>> = chunk
            .iter()
            .map(|c| c.leave_by.map(crate::store::from_ms))
            .collect();
        tx.execute(
            "INSERT INTO event_object (event_id, object_id, qualifier)
             SELECT $1, o, 'migrated' FROM unnest($2::bigint[]) AS t(o)",
            &[&event_id, &ids],
        )?;
        tx.execute(
            "INSERT INTO object_change (event_id, object_id, state, leave_by)
             SELECT $1, o, s, l FROM unnest($2::bigint[], $3::text[], $4::timestamptz[]) AS t(o, s, l)",
            &[&event_id, &ids, &states, &leave_by],
        )?;
        let (v_objects, v_names, v_values): (Vec<i64>, Vec<String>, Vec<Option<Value>>) = chunk
            .iter()
            .flat_map(|c| {
                c.changed_fields
                    .iter()
                    .filter(|n| n.as_str() != "state" && n.as_str() != "leave_by")
                    .map(move |n| (c.object_id, n.clone(), c.attributes.get(n).cloned()))
            })
            .collect();
        if !v_objects.is_empty() {
            tx.execute(
                "INSERT INTO object_value (object_id, attribute, event_id, value)
                 SELECT o, a, $1, v FROM unnest($2::bigint[], $3::text[], $4::jsonb[]) AS t(o, a, v)",
                &[&event_id, &v_objects, &v_names, &v_values],
            )?;
        }
    }
    Ok(())
}

impl Engine {
    pub fn apply_migration_file(
        &mut self,
        uuid: Uuid,
        migration_json: &str,
    ) -> Result<MigrationSummary, EngineError> {
        let file: Value = serde_json::from_str(migration_json).unwrap_or_default();
        let (Some(from), Some(change)) = (file["from_hash"].as_str(), file["change"].as_str())
        else {
            return Err(EngineError::MigrationInvalid(vec![
                "it is not a file that `conform migrate` wrote".into(),
            ]));
        };
        let old = self.load_stored_model(from)?;
        self.apply_migration(
            uuid,
            &old.descriptor_set,
            &old.cel_json,
            change,
            file["change_cel"].to_string().as_bytes(),
            migration_json,
        )
    }

    /// Moves the log from the old model (given by its descriptor set and `model.cel.json`) to this
    /// engine's model, as described by the `conform.Migration` textproto `migration_txtpb` (with its
    /// `migration_cel`, celcheck `--migration` against the old model) and proved by `report_json`
    /// (`conform migrate`, status `proved`). One transaction; nothing is written on any failure. Idempotent. See docs/ASSURANCE.md "Migrations".
    /// `uuid` is the migration event's id, chosen by the caller as for `fire`; it is stored verbatim.
    pub fn apply_migration(
        &mut self,
        uuid: Uuid,
        from_descriptor_set: &[u8],
        from_cel: &[u8],
        migration_txtpb: &str,
        migration_cel: &[u8],
        report_json: &str,
    ) -> Result<MigrationSummary, EngineError> {
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch(
                "a migration cannot be applied inside a batch".into(),
            ));
        }
        if !self.model.is_verified() {
            return Err(EngineError::Unverified(
                "the engine's (new) model must be loaded with Model::load_verified".into(),
            ));
        }
        let old = Model::load_unverified(from_descriptor_set, from_cel)?;
        let new = &self.model;
        for ir in [&old.ir, &new.ir] {
            ir.no_vectors("a migration")
                .map_err(EngineError::Unsupported)?;
        }
        if old.hash() == new.hash() {
            return Err(EngineError::MigrationInvalid(vec![
                "the old and the new model are the same".into(),
            ]));
        }
        let (old_fields, new_fields) = (
            old.descriptors.message_fields(),
            new.descriptors.message_fields(),
        );
        let mig = conform_proto::front::check_migration(
            migration_txtpb,
            from_descriptor_set,
            migration_cel,
            &ModelSide {
                ir: &old.ir,
                hash: old.hash().to_string(),
                messages: &old_fields,
            },
            &ModelSide {
                ir: &new.ir,
                hash: new.hash().to_string(),
                messages: &new_fields,
            },
        )
        .map_err(|ds| {
            EngineError::MigrationInvalid(ds.iter().map(|d| d.render("migration")).collect())
        })?
        .ir;
        let report = check_report(report_json, &mig)?;
        let ctx = Ctx {
            mig: &mig,
            old: &old,
            new,
        };

        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::ReadCommitted)
            .start()?;
        let (summary, new_id) = apply_in(&mut tx, &ctx, &report, uuid)?;
        tx.commit()?;
        // Cached only now: a rolled-back migration also rolls back the model row it inserted.
        if new_id.is_some() {
            self.model_id = new_id;
        }
        Ok(summary)
    }
}

fn apply_in(
    tx: &mut impl GenericClient,
    ctx: &Ctx,
    report: &Value,
    uuid: Uuid,
) -> Result<(MigrationSummary, Option<i64>), EngineError> {
    let mig = ctx.mig;
    let summary = |applied, already_applied, event_id, counts: [usize; 2]| MigrationSummary {
        applied,
        already_applied,
        event_id,
        from_hash: mig.from_hash.clone(),
        to_hash: mig.to_hash.clone(),
        mapping_hash: mig.mapping_hash.clone(),
        objects_examined: counts[0],
        objects_changed: counts[1],
        reason: None,
    };
    // b: no firing runs while we hold this, and firings queued behind it see the new head.
    store::lock_head_exclusive(tx)?;
    let head = tx.query_opt(
        "SELECT m.hash FROM log_head h JOIN model m ON m.id = h.model_id",
        &[],
    )?;
    let empty: bool = tx
        .query_one("SELECT NOT EXISTS (SELECT 1 FROM event)", &[])?
        .get(0);
    if empty {
        let mut s = summary(false, false, None, [0; 2]);
        s.reason = Some("the log has no events: there is nothing to migrate and no migration event was written; the first firing of any model sets the head".into());
        return Ok((s, None));
    }
    let Some(head) = head else {
        return Err(EngineError::MigrationHead {
            head: "(none)".into(),
            from: mig.from_hash.clone(),
            to: mig.to_hash.clone(),
            reason: "the log has events but no head".into(),
        });
    };
    let head_hash: String = head.get(0);
    let refuse = |reason: &str| EngineError::MigrationHead {
        head: head_hash.clone(),
        from: mig.from_hash.clone(),
        to: mig.to_hash.clone(),
        reason: reason.into(),
    };
    if head_hash == mig.to_hash {
        // The migration that moved the head here: the latest event of this mapping. The id the caller
        // passes now is irrelevant; a retry may carry the same or a different one.
        let key = json!({
            "from_hash": mig.from_hash, "to_hash": mig.to_hash, "mapping_hash": mig.mapping_hash,
        });
        let done = tx.query_opt(
            "SELECT id, attributes->'counts' FROM event WHERE type = $1 AND attributes @> $2
             ORDER BY id DESC LIMIT 1",
            &[&MIGRATION_EVENT, &key],
        )?;
        let Some(done) = done else {
            return Err(refuse(
                "the head is already the new model but no migration event for this mapping is in the log",
            ));
        };
        let counts: Value = done.get(1);
        let n = |k: &str| counts.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
        return Ok((
            summary(
                true,
                true,
                Some(done.get(0)),
                [n("objects_examined"), n("objects_changed")],
            ),
            None,
        ));
    }
    if head_hash != mig.from_hash {
        return Err(refuse("the head is neither the old nor the new model"));
    }
    if tx
        .query_opt("SELECT 1 FROM event WHERE uuid = $1", &[&uuid])?
        .is_some()
    {
        return Err(EngineError::EventIdCollision(uuid));
    }
    crate::waiting::check(tx, ctx.old, ctx.new)?;
    let new_id = store::model_id(tx, ctx.new)?;
    let time = store::clock(tx)?;
    let now = conform_core::time::format_timestamp(event_ms(&time)?);
    let p = plan(tx, ctx, &json!(now))?;
    recheck(ctx, &p)?;
    let counts = [p.examined, p.changes.len()];
    let event_id = store::write(
        tx,
        &Writes {
            uuid,
            model_id: new_id,
            time: time.clone(),
            inserted_at: time,
            transition: MIGRATION_EVENT.into(),
            attributes: json!({
                "from_hash": mig.from_hash,
                "to_hash": mig.to_hash,
                "mapping_hash": mig.mapping_hash,
                "ir": mig,
                "report": report,
                "counts": {
                    "objects_examined": counts[0],
                    "objects_changed": counts[1],
                },
            }),
            created: vec![],
            arc_variables: vec![],
            changes: vec![],
            emitted: vec![],
            received: None,
            expired: None,
            links: vec![],
        },
    )?;
    write_rows(tx, event_id, &p.changes)?;
    tx.execute("DELETE FROM timers", &[])?;
    for ty in &ctx.new.ir.types {
        for st in &ty.states {
            if !st.on_leave_by.is_empty() {
                tx.execute(
                    "INSERT INTO timers (object_id, change_event_id, leave_by, due_at)
                     SELECT l.id, l.event_id, l.leave_by, l.leave_by
                     FROM object_latest l
                     WHERE l.type = $1 AND l.state = $2 AND l.leave_by IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM expired x WHERE x.object_id = l.id AND x.change_event_id = l.event_id)",
                    &[&ty.name, &st.name],
                )?;
            }
        }
    }
    store::set_head(tx, new_id)?; // the event above justifies it
    Ok((summary(true, false, Some(event_id), counts), Some(new_id)))
}
