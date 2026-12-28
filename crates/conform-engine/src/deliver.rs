//! The calls to the users' own services.
use crate::store::{self, Writes};
use crate::{Batch, Engine, EngineError, Model};
use conform_proto::ir::{ActionIr, ModuleKind};
use postgres::GenericClient;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct ServiceCall {
    pub event: Uuid,
    pub time: String,
    pub step: String,
    pub objects: String,
    pub rpc: String,
    pub request: Vec<u8>,
    pub made: BTreeMap<String, Vec<String>>,
    pub attempts: i32,
}

impl ServiceCall {
    /// How long the call waits if this attempt fails: 1 s, then twice as long each time, up to 60 s.
    pub fn pause(&self) -> Duration {
        Duration::from_secs(60.min(1 << self.attempts.clamp(0, 6)))
    }
}

#[derive(Debug, PartialEq)]
pub struct NamedService {
    pub package: String,
    pub waiting: i64,
    pub unsent: i64,
}

impl Model {
    /// The nets that can have a service.
    pub fn packages(&self) -> BTreeSet<&str> {
        let modules = self.ir.modules.iter();
        let nets = modules.filter(|m| m.kind == ModuleKind::Leaf || !m.actions.is_empty());
        nets.map(|m| m.package.as_str()).collect()
    }

    fn net_of(&self, action: usize) -> &str {
        let mut nets = self.ir.modules.iter();
        let net = nets.find(|m| m.actions.contains(&action));
        &net.expect("every action is in a net").package
    }

    /// The nets whose services hear of a step: the one that has it, and those whose objects it moves.
    fn told(&self, action: usize) -> BTreeSet<&str> {
        let moved = |t: &usize| {
            let mut arcs = self.ir.actions[action].arc_variables.iter();
            arcs.any(|a| a.ty == *t)
        };
        let owners = self.ir.modules.iter();
        let owners = owners.filter(|m| m.types.iter().any(moved));
        let owners = owners.map(|m| m.package.as_str());
        owners.chain([self.net_of(action)]).collect()
    }
}

/// Writes the calls for the step `w`, one to each service that hears of it. The firing holds the head lock, so
/// `Engine::name_service` cannot run beside it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enqueue(
    c: &mut impl GenericClient,
    model: &Model,
    action_idx: usize,
    event_id: i64,
    w: &Writes,
    request: &Value,
    created: &BTreeMap<String, Vec<i64>>,
    ext: &BTreeMap<i64, String>,
) -> Result<(), EngineError> {
    let action: &ActionIr = &model.ir.actions[action_idx];
    let packages: Vec<&str> = model.told(action_idx).into_iter().collect();
    let name = action.name.replacen('.', "/", 1);
    let rpc = format!("{}.{name}", model.net_of(action_idx));
    let bytes = match &action.request {
        Some(message) => model.descriptors.encode(message, request)?,
        None => vec![],
    };
    let made = action.arc_variables.iter();
    let made: Map<String, Value> = made
        .filter(|a| a.created && a.supplied_by.is_none())
        .map(|a| {
            let ids: Vec<&String> = created[&a.name].iter().map(|id| &ext[id]).collect();
            (a.field.clone(), json!(ids))
        })
        .collect();
    let objects: Vec<i64> = w.arc_variables.iter().map(|(id, _)| *id).collect();
    c.execute(
        "WITH new AS (
           INSERT INTO call (event_id, package, rpc, request, made)
           SELECT $1, package, $3, $4, $5 FROM service WHERE package = ANY($2)
           RETURNING event_id, package)
         INSERT INTO call_object (event_id, package, object_id)
         SELECT DISTINCT event_id, package, object_id FROM new, unnest($6::bigint[]) AS o(object_id)",
        &[
            &event_id,
            &packages,
            &rpc,
            &bytes,
            &Value::Object(made),
            &objects,
        ],
    )?;
    Ok(())
}

impl Engine {
    /// Notes in the database that the net `package` has a service: from the next step on, every engine
    /// on this database writes the calls for it. Does nothing if the service is noted already.
    pub fn name_service(&mut self, package: &str) -> Result<(), EngineError> {
        // After the wait for the lock it has to see the steps that it waited for.
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::ReadCommitted)
            .start()?;
        let known = "SELECT 1 FROM service WHERE package = $1";
        if tx.query_opt(known, &[&package])?.is_none() {
            // No step is half done while this is held: each one is before `after_event` or has a call.
            store::lock_head_exclusive(&mut tx)?;
            tx.execute(
                "INSERT INTO service (package, after_event) SELECT $1, coalesce(max(id), 0) FROM event
                 ON CONFLICT DO NOTHING",
                &[&package],
            )?;
        }
        tx.commit()?;
        // Counted now, since it can take long and holds up no step. If this is cut off, the next start does it.
        let steps = self.model.ir.actions.iter().enumerate();
        let steps = steps.filter(|(a, _)| self.model.told(*a).contains(package));
        let steps: Vec<&str> = steps.map(|(_, a)| a.activity.as_str()).collect();
        self.client.execute(
            "UPDATE service SET unsent =
               (SELECT count(*) FROM event WHERE id <= after_event AND type = ANY($2))
             WHERE package = $1 AND unsent IS NULL",
            &[&package, &steps],
        )?;
        Ok(())
    }

    pub fn services(&mut self) -> Result<Vec<NamedService>, EngineError> {
        let rows = self.client.query(
            "SELECT package, (SELECT count(*) FROM call WHERE call.package = service.package),
                    coalesce(unsent, 0)
             FROM service ORDER BY package",
            &[],
        )?;
        let service = |r: &postgres::Row| NamedService {
            package: r.get(0),
            waiting: r.get(1),
            unsent: r.get(2),
        };
        Ok(rows.iter().map(service).collect())
    }

    /// Hands the call to the service of `package` that has been due longest to `send`, and removes it if `send`
    /// says that the service has it. Else the call is due again after [`ServiceCall::pause`]. A call waits
    /// while an earlier one about one of its objects is there, also when another engine is making that one.
    ///
    /// The call is locked while `send` runs, but not longer than `limit`: then Postgres ends the transaction, in case
    /// this machine is gone. The answer is whether there was a call to try.
    pub fn deliver(
        &mut self,
        package: &str,
        limit: Duration,
        send: impl FnOnce(&ServiceCall) -> Result<(), String>,
    ) -> Result<bool, EngineError> {
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch("deliver cannot run in a batch".into()));
        }
        let mut tx = self
            .client
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::ReadCommitted)
            .start()?;
        // Two steps with a common object are recorded one after the other, so the one with the lower event id is
        // there as soon as the other one is. If it is gone, the service has answered it.
        // The subqueries keep Postgres to one index lookup for each object, whatever it knows about the tables.
        // shortcut: passes over the calls that wait for another one and are due, 0.16 s for 100,000 of them; keep a
        // queue for each object when that is too slow.
        let Some(row) = tx.query_opt(
            "WITH next AS (
               SELECT event_id, rpc, request, made, attempts FROM call c
               WHERE package = $1 AND due_at <= statement_timestamp()
                 AND coalesce((
                   SELECT bool_and(c.event_id = (SELECT min(event_id) FROM call_object f
                                                 WHERE f.package = $1 AND f.object_id = mine.object_id))
                   FROM call_object mine WHERE mine.event_id = c.event_id AND mine.package = $1), true)
               ORDER BY due_at, event_id
               LIMIT 1 FOR UPDATE SKIP LOCKED)
             SELECT n.event_id, e.uuid, to_char(e.time AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                    e.type, n.rpc, n.request, n.made,
                    (SELECT string_agg(o.type || ' ' || o.external_id, ', ' ORDER BY o.id)
                     FROM call_object co JOIN object o ON o.id = co.object_id
                     WHERE co.event_id = n.event_id AND co.package = $1),
                    n.attempts
             FROM next n JOIN event e ON e.id = n.event_id",
            &[&package],
        )?
        else {
            return Ok(false);
        };
        tx.batch_execute(&format!(
            "SET LOCAL idle_in_transaction_session_timeout = {}",
            limit.as_millis()
        ))?;
        let event_id: i64 = row.get(0);
        let made: Value = row.get(6);
        let objects: Option<String> = row.get(7);
        let call = ServiceCall {
            event: row.get(1),
            time: row.get(2),
            step: row.get(3),
            objects: objects.unwrap_or_default(),
            rpc: row.get(4),
            request: row.get(5),
            made: serde_json::from_value(made).expect("written by `enqueue`"),
            attempts: row.get(8),
        };
        match send(&call) {
            Ok(()) => tx.execute(
                "DELETE FROM call WHERE event_id = $1 AND package = $2",
                &[&event_id, &package],
            )?,
            Err(error) => tx.execute(
                "UPDATE call SET attempts = attempts + 1, error = $2,
                   due_at = clock_timestamp() + make_interval(secs => $3)
                 WHERE event_id = $1 AND package = $4",
                &[&event_id, &error, &call.pause().as_secs_f64(), &package],
            )?,
        };
        tx.commit()?;
        Ok(true)
    }
}
