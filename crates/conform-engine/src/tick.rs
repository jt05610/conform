//! `Engine::tick`: the firings nobody calls for, at a deadline (`on_leave_by`, a Postgres-backed timer
//! queue; `Engine::next_deadline`) or as soon as they are enabled (`spontaneous.rs`).
use crate::fire::{fire_in, By, FireOutcome, FireRequest};
use crate::store::{self, Expired};
use crate::{tokens, Batch, Engine, EngineError};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct TickOutcome {
    pub outcome: FireOutcome,
    pub object_type: String,
    pub object: String,
    pub action: String,
    pub leave_by: Option<String>,
}

impl Engine {
    pub fn next_deadline(&mut self) -> Result<Option<String>, EngineError> {
        let row = self.client.query_one(
            "SELECT to_char(least((SELECT min(due_at) FROM timers), (SELECT min(due_at) FROM incoming))
                            AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
            &[],
        )?;
        Ok(row.get(0))
    }

    /// Claims one due timer (at `now`, or `clock_timestamp()` when `None`) and fires the first
    /// accepting `on_leave_by` action in declared order. When no timer is due, fires one
    /// enabled spontaneous action instead. Call it until it returns `Ok(None)`: no timer is due and
    /// no spontaneous action is enabled, which stays so until the next firing or deadline.
    /// A proved model always has a timeout action that accepts: if every one refuses, the proof and the
    /// engine disagree. That is `Err(EngineError::NotAsProved)`, and the object keeps its state.
    pub fn tick(&mut self, now: Option<&str>) -> Result<Option<TickOutcome>, EngineError> {
        self.skipped.clear();
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch("tick cannot run in a batch".into()));
        }
        crate::fire::check_now(now)?;
        'claim: loop {
            // Short lease claim transaction: keeps `timers` lock disjoint from `object` locks so
            // normal firings (`object` -> `timers`) and `tick` (`object` -> `timers`) cannot deadlock.
            let mut claim = self
                .client
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::ReadCommitted)
                .start()?;
            // Before the claim: an engine on an old model would put the deadline off and then not fire.
            store::lock_head_shared(&mut claim)?;
            store::check_head(&mut claim, &self.model)?;
            let claimed = claim.query_opt(
                "WITH clk AS (SELECT COALESCE($1::text::timestamptz, clock_timestamp()) AS now_ts)
                 UPDATE timers t
                 SET due_at = clk.now_ts + interval '60 seconds'
                 FROM clk
                 WHERE t.object_id = (
                   SELECT object_id FROM timers WHERE due_at <= clk.now_ts
                   ORDER BY due_at, object_id LIMIT 1 FOR UPDATE SKIP LOCKED
                 )
                 RETURNING t.object_id, t.change_event_id,
                           (round(extract(epoch FROM t.leave_by) * 1000))::bigint,
                           to_char(t.leave_by AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                           to_char(clk.now_ts AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                &[&now],
            )?;
            claim.commit()?;
            let Some(row) = claimed else {
                return self.fire_spontaneous(now);
            };
            let object_id: i64 = row.get(0);
            let change_event_id: i64 = row.get(1);
            let leave_by_ms: i64 = row.get(2);
            let leave_by_iso: String = row.get(3);
            let now_iso: String = row.get(4);

            let mut tx = self
                .client
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::ReadCommitted)
                .start()?;
            // Take shared head lock before locking the object row, matching `fire_in` and `apply_in`.
            store::lock_head_shared(&mut tx)?;
            store::check_head(&mut tx, &self.model)?;

            // Lock the object row first (same lock order as `fire_in`), then inspect its latest state.
            let Some(obj_row) = tx.query_opt(
                "SELECT external_id FROM object WHERE id = $1 FOR UPDATE",
                &[&object_id],
            )?
            else {
                tx.execute(
                    "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                    &[&object_id, &change_event_id],
                )?;
                tx.commit()?;
                continue 'claim;
            };
            let external_id: String = obj_row.get(0);
            let latest = tx.query_opt(
                "SELECT type, state, event_id FROM object_latest WHERE id = $1",
                &[&object_id],
            )?;
            let already_expired = tx
                .query_opt(
                    "SELECT 1 FROM expired WHERE object_id = $1 AND change_event_id = $2",
                    &[&object_id, &change_event_id],
                )?
                .is_some();
            let Some(latest_row) = latest else {
                tx.execute(
                    "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                    &[&object_id, &change_event_id],
                )?;
                tx.commit()?;
                continue 'claim;
            };
            let object_type: String = latest_row.get(0);
            let state: String = latest_row.get(1);
            let latest_event_id: Option<i64> = Some(latest_row.get(2));
            if latest_event_id != Some(change_event_id) || already_expired {
                tx.execute(
                    "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                    &[&object_id, &change_event_id],
                )?;
                tx.commit()?;
                continue 'claim;
            }
            let type_ir = self
                .model
                .ir
                .types
                .iter()
                .find(|t| t.name == object_type)
                .ok_or_else(|| EngineError::Unsupported(format!("unknown type {object_type}")))?;
            let state_ir = type_ir
                .states
                .iter()
                .find(|s| s.name == state)
                .ok_or_else(|| {
                    EngineError::Unsupported(format!("unknown state {state} of type {object_type}"))
                })?;
            if state_ir.on_leave_by.is_empty() {
                tx.execute(
                    "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                    &[&object_id, &change_event_id],
                )?;
                tx.commit()?;
                continue 'claim;
            }
            for &ai in &state_ir.on_leave_by {
                let act = &self.model.ir.actions[ai];
                let due = self.model.ir.due_variable(ai);
                let arc = &act.arc_variables[due.expect("a transition of the clock")];
                // The object is locked, so nothing takes it out of its token before the step.
                let mut ids = tokens::together(&mut tx, &self.model.ir, act, &arc.name, object_id)?;
                ids.insert(arc.name.clone(), external_id.clone());
                let field = |name: &String| {
                    let arc = act.arc_variables.iter().find(|r| &r.name == name);
                    arc.expect("a variable of the step").field.clone()
                };
                let request: serde_json::Map<String, serde_json::Value> =
                    ids.iter().map(|(v, id)| (field(v), json!(id))).collect();
                let req = FireRequest {
                    uuid: uuid::Uuid::new_v4(),
                    transition: act.activity.clone(),
                    bindings: ids.into_iter().map(|(v, id)| (v, vec![id])).collect(),
                    create: BTreeMap::new(),
                    request: request.into(),
                    occurred_at: Some(now_iso.clone()),
                };
                let mut attempt = tx.transaction()?;
                match fire_in(
                    &self.model,
                    self.model_id,
                    &mut attempt,
                    &req,
                    None,
                    By::Clock(&Expired {
                        object_id,
                        change_event_id,
                        leave_by: leave_by_ms,
                    }),
                    true,
                ) {
                    Ok((out, model_id)) => {
                        attempt.commit()?;
                        tx.execute(
                            "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                            &[&object_id, &change_event_id],
                        )?;
                        tx.commit()?;
                        if model_id.is_some() {
                            self.model_id = model_id;
                        }
                        return Ok(Some(TickOutcome {
                            outcome: out,
                            object_type,
                            object: external_id,
                            action: act.activity.clone(),
                            leave_by: Some(leave_by_iso),
                        }));
                    }
                    Err(EngineError::Db(e)) if store::is_duplicate_expired(&e) => {
                        attempt.rollback()?;
                        tx.execute(
                            "DELETE FROM timers WHERE object_id = $1 AND change_event_id = $2",
                            &[&object_id, &change_event_id],
                        )?;
                        tx.commit()?;
                        continue 'claim;
                    }
                    Err(EngineError::Rejected(_)) => {
                        attempt.rollback()?;
                    }
                    Err(e) => return Err(e),
                }
            }
            return Err(EngineError::NotAsProved(format!(
                "no timeout action accepts `{object_type}` `{external_id}` in `{state}`, whose deadline was {leave_by_iso}"
            )));
        }
    }
}
