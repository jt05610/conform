//! `Engine::receive`: a message leaves the inbox by firing the first receiver that accepts it.
use crate::fire::{fire_in, By, FireOutcome, FireRequest};
use crate::store::{self, Receipt};
use crate::{Batch, Engine, EngineError, Model};
use conform_core::checker::Checker;
use conform_core::contracts::Operand;
use conform_proto::wiring::{in_turn, WiredReceiver};
use conform_proto::ProtoError;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::SystemTime;

enum Taken {
    Fired(FireOutcome),
    Waits,
    Faulty(FaultyMessage),
}

#[derive(Debug)]
pub struct ReceiveOutcome {
    pub fired: Option<FireOutcome>,
    /// The messages tried before it that no receiver took because of a fault in the message itself.
    /// They still wait, so later calls report them again.
    pub faulty: Vec<FaultyMessage>,
}

#[derive(Debug)]
pub struct FaultyMessage {
    pub source: uuid::Uuid,
    pub message: String,
    pub channel: String,
    pub reason: String,
}

fn is_fault_of_message(e: &EngineError) -> bool {
    match e {
        EngineError::BadValue { .. }
        | EngineError::BadBinding(_)
        | EngineError::Proto(ProtoError::InvalidJson { .. }) => true,
        // Other refusals end when the state changes; a number that is too large hardly ever does.
        EngineError::Rejected(v) => v.kind == "arithmetic_overflow",
        _ => false,
    }
}

impl Engine {
    /// Takes the first unlocked message of the inbox that a receiver accepts, in the order in which the
    /// steps that sent them were recorded. The first receiver to
    /// accept it fires under a fresh uuid4. Its firing, receipt and deletion of the message commit in one
    /// transaction. A message that no receiver accepts yet waits in its place, unchanged, and holds up
    /// none behind it; so does a message with a fault in it, which the outcome lists. From a channel's
    /// deadline on, at `now` (`clock_timestamp()` when `None`), its `on_leave_by` receivers take the
    /// message first.
    // shortcut: every call tries the waiting tokens again; keep the ones whose objects have not changed since
    // out of it when an inbox holds thousands that wait.
    pub fn receive(&mut self, now: Option<&str>) -> Result<ReceiveOutcome, EngineError> {
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch("receive cannot run in a batch".into()));
        }
        crate::fire::check_now(now)?;
        let mut after = (0, 0);
        let mut faulty = vec![];
        while let Some(taken) = self.receive_after(now, &mut after)? {
            match taken {
                Taken::Fired(out) => {
                    return Ok(ReceiveOutcome {
                        fired: Some(out),
                        faulty,
                    })
                }
                Taken::Waits => {}
                Taken::Faulty(m) => faulty.push(m),
            }
        }
        Ok(ReceiveOutcome {
            fired: None,
            faulty,
        })
    }

    fn receive_after(
        &mut self,
        now: Option<&str>,
        after: &mut (i64, i64),
    ) -> Result<Option<Taken>, EngineError> {
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::ReadCommitted)
            .start()?;
        // Before anything is judged or changed: an engine on an old model does not know the new channels.
        store::lock_head_shared(&mut tx)?;
        store::check_head(&mut tx, &self.model)?;
        let Some(row) = tx.query_opt(
            "SELECT source, message, channel, payload, due_at,
                    due_at <= COALESCE($3::text::timestamptz, clock_timestamp()), event_id, id
             FROM incoming
             WHERE (event_id, id) > ($1, $2)
             ORDER BY event_id, id
             LIMIT 1 FOR UPDATE SKIP LOCKED",
            &[&after.0, &after.1, &now],
        )?
        else {
            return Ok(None);
        };
        let receipt = Receipt {
            source: row.get(0),
            message: row.get(1),
            channel: row.get(2),
        };
        *after = (row.get(6), row.get(7));
        let payload: Value = row.get(3);
        // Without a time the deadline has been tried before, if there is one.
        let due: Option<SystemTime> = row.get(4);
        let is_due = row.get::<_, Option<bool>>(5).unwrap_or(true);
        let ch = self
            .model
            .wiring
            .channels
            .iter()
            .find(|c| c.name == receipt.channel && c.message == receipt.message);
        let mut faults = vec![];
        if ch.is_none() {
            faults.push("the model has no such channel for this message".to_string());
        }
        let is_due = is_due && ch.is_none_or(|c| c.leave_after_ms.is_some());
        let receivers = ch.map_or(&[][..], |c| &c.receivers);
        for r in in_turn(receivers, |r| r.late, is_due) {
            let (request, bindings) = match receiver_request(&self.model, r, &payload) {
                Err(e) if is_fault_of_message(&e) => {
                    faults.push(format!("{}: {e}", r.action));
                    continue;
                }
                result => result?,
            };
            let mut req = FireRequest {
                uuid: uuid::Uuid::new_v4(),
                transition: r.action.clone(),
                bindings,
                create: BTreeMap::new(),
                request,
                occurred_at: now.map(str::to_string),
            };
            loop {
                // A refused attempt can take locks and make tentative writes. Its savepoint also
                // releases those locks while the inbox row stays locked by the outer transaction.
                let mut attempt = tx.transaction()?;
                match fire_in(
                    &self.model,
                    self.model_id,
                    &mut attempt,
                    &req,
                    Some(&receipt),
                    By::Caller,
                    false,
                ) {
                    Ok((
                        FireOutcome {
                            deduplicated: true, ..
                        },
                        _,
                    ))
                    | Err(EngineError::EventIdReused { .. }) => {
                        attempt.rollback()?;
                        req.uuid = uuid::Uuid::new_v4();
                    }
                    Ok((out, model_id)) => {
                        attempt.commit()?;
                        tx.execute(
                            "DELETE FROM incoming WHERE source = $1 AND message = $2 AND channel = $3",
                            &[&receipt.source, &receipt.message, &receipt.channel],
                        )?;
                        tx.commit()?;
                        if model_id.is_some() {
                            self.model_id = model_id;
                        }
                        return Ok(Some(Taken::Fired(out)));
                    }
                    Err(e) if is_fault_of_message(&e) => {
                        attempt.rollback()?;
                        faults.push(match &e {
                            EngineError::Rejected(v) => v.to_string(),
                            e => format!("{}: {e}", r.action),
                        });
                        break;
                    }
                    Err(EngineError::Rejected(_)) => {
                        attempt.rollback()?;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if is_due && due.is_some() {
            // Its deadline no longer wakes anybody (`next_deadline`); from now on it waits like any other.
            tx.execute(
                "UPDATE incoming SET due_at = NULL WHERE source = $1 AND message = $2 AND channel = $3",
                &[&receipt.source, &receipt.message, &receipt.channel],
            )?;
            tx.commit()?;
        }
        Ok(Some(if faults.is_empty() {
            Taken::Waits
        } else {
            Taken::Faulty(FaultyMessage {
                source: receipt.source,
                message: receipt.message,
                channel: receipt.channel,
                reason: faults.join("; "),
            })
        }))
    }
}

#[allow(clippy::type_complexity)]
fn receiver_request(
    model: &Model,
    r: &WiredReceiver,
    payload: &Value,
) -> Result<(Value, BTreeMap<String, Vec<String>>), EngineError> {
    let action = model
        .ir
        .actions
        .iter()
        .find(|a| a.activity == r.action)
        .ok_or_else(|| EngineError::UnknownTransition(r.action.clone()))?;
    let fields: BTreeMap<String, Value> = payload
        .as_object()
        .ok_or_else(|| EngineError::BadValue {
            field: "payload".into(),
            reason: "not a JSON object".into(),
        })?
        .clone()
        .into_iter()
        .collect();
    let checker =
        Checker::new(&model.normalized).map_err(|e| EngineError::Model(vec![e.to_string()]))?;
    let mut request = Map::new();
    let id_of = |field: &str| -> Result<String, EngineError> {
        payload
            .get(field)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| EngineError::BadValue {
                field: field.to_string(),
                reason: "the message has no id here".into(),
            })
    };
    let mut bindings = BTreeMap::new();
    for (arc, field) in &r.arcs {
        let a = action
            .arc_variables
            .iter()
            .find(|a| &a.name == arc)
            .ok_or_else(|| EngineError::BadBinding(format!("no arc variable `{arc}`")))?;
        match &a.supplied_by {
            Some(request_field) => {
                request.insert(request_field.clone(), json!(id_of(field)?));
            }
            None => {
                let id = id_of(field)?;
                bindings.insert(arc.clone(), vec![id.clone()]);
                // The arc binds an existing object, but its ID is also part
                // of the receiver's request: an emitted expression must see the
                // same request field as in an action that a client fires.
                if let Some(request_field) = action
                    .request
                    .as_deref()
                    .and_then(|name| model.descriptors.pool().get_message_by_name(name))
                    .and_then(|message| message.get_field_by_name(&a.field))
                {
                    let value = if request_field.is_list() {
                        json!([id])
                    } else {
                        json!(id)
                    };
                    request.insert(a.field.clone(), value);
                }
            }
        }
    }
    for (field, expr) in &r.map {
        if action
            .params
            .iter()
            .any(|p| &p.name == field && p.reference.is_some())
        {
            let Some(Operand::Param { name }) = expr.terms.first().map(|t| &t.operand) else {
                return Err(EngineError::BadBinding(format!(
                    "`{field}` is mapped from an id field"
                )));
            };
            request.insert(field.clone(), json!(id_of(name)?));
            continue;
        }
        let n = checker
            .eval_message(&fields, expr)
            .map_err(|v| EngineError::BadValue {
                field: field.clone(),
                reason: v.message,
            })?;
        let is_bool = action
            .request
            .as_ref()
            .is_some_and(|m| model.descriptors.is_bool(m, field));
        let v = if is_bool {
            json!(n != 0)
        } else {
            json!(i64::try_from(n).map_err(|_| EngineError::BadValue {
                field: field.clone(),
                reason: format!("{n} is too large"),
            })?)
        };
        request.insert(field.clone(), v);
    }
    Ok((Value::Object(request), bindings))
}
