//! `Engine::fire`: load the bound objects into the checker's state, ask the checker, write the diff.
use crate::commands::{size, MAX_CALL};
use crate::scaled::{attr_to_checker, attr_to_stored, param_to_checker};
use crate::store::{self, ChangeRow, Expired, LinkRow, Loaded, Receipt, RelationRow, Writes};
use crate::tokens;
use crate::{Batch, Engine, EngineError};
use conform_core::checker::{Checker, EventMeta};
use conform_core::contracts::{Bindings, ExecutionState, ObjectRecord, Operand};
use conform_proto::ir::{place_id, ActionIr, Plain, StateIr};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub struct FireRequest {
    pub uuid: uuid::Uuid,
    pub transition: String,
    pub bindings: BTreeMap<String, Vec<String>>,
    pub create: BTreeMap<String, u32>,
    pub request: Value,
    pub occurred_at: Option<String>,
}

#[derive(Debug)]
pub struct FireOutcome {
    pub event_id: i64,
    pub created: BTreeMap<String, Vec<String>>,
    pub deduplicated: bool,
}

/// The longest id of an object, in bytes. Postgres cannot index a much longer one.
pub const MAX_ID: usize = 512;

fn ids_wanted(min: u32, max: u32) -> String {
    match (min, max) {
        (1, 1) => "one id".into(),
        _ => format!("{min} to {max} ids"),
    }
}

pub(crate) fn ids_in(request: &Value, field: &str) -> Vec<String> {
    match request.get(field) {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Array(a)) => {
            let ids = a.iter().filter_map(Value::as_str);
            ids.map(str::to_string).collect()
        }
        _ => vec![],
    }
}

pub(crate) fn request_ids(
    request: &Value,
    field: &str,
    min: u32,
    max: u32,
) -> Result<Vec<String>, EngineError> {
    let bad = |reason: String| EngineError::BadValue {
        field: field.into(),
        reason,
    };
    let ids = ids_in(request, field);
    if !(min as usize..=max as usize).contains(&ids.len()) {
        return Err(bad(format!("it needs {}", ids_wanted(min, max))));
    }
    if ids.iter().any(String::is_empty) {
        return Err(bad("an id is empty".into()));
    }
    check_length(field, &ids)?;
    let mut seen = BTreeSet::new();
    match ids.iter().find(|id| !seen.insert(*id)) {
        Some(id) => Err(bad(format!("{id} is there twice"))),
        None => Ok(ids),
    }
}

fn check_length(field: &str, ids: &[String]) -> Result<(), EngineError> {
    match ids.iter().find(|id| id.len() > MAX_ID) {
        Some(id) => Err(EngineError::BadValue {
            field: field.into(),
            reason: format!("an id has {} bytes, and {MAX_ID} is the most", id.len()),
        }),
        None => Ok(()),
    }
}

fn overflow(message: String) -> EngineError {
    EngineError::Rejected(store::violation("arithmetic_overflow", message))
}

fn oid(s: &str) -> i64 {
    s.parse().expect("engine object ids are decimal i64")
}

impl Engine {
    pub fn fire(&mut self, req: &FireRequest) -> Result<FireOutcome, EngineError> {
        match self.batch {
            Batch::Closed => match fire_tx(self, req) {
                Err(EngineError::Db(e)) if store::is_duplicate_uuid(&e) => {
                    dedupe(&mut self.client, &self.model, req)?.ok_or(EngineError::Db(e))
                }
                r => r,
            },
            Batch::Failed => Err(EngineError::Batch(
                "an earlier firing failed and the batch was rolled back".into(),
            )),
            Batch::Open => {
                // The head was checked, and its lock taken, at `begin_batch`.
                let r = fire_in(
                    &self.model,
                    self.model_id,
                    &mut self.client,
                    req,
                    None,
                    By::Caller,
                    false,
                )
                .map(|(out, _)| out);
                if r.is_err() {
                    // Any failure may leave the transaction aborted or half-applied; nothing of the batch survives.
                    self.client.batch_execute("ROLLBACK")?;
                    self.batch = Batch::Failed;
                }
                r
            }
        }
    }

    /// Starts collecting firings: until `commit_batch`, every `fire` runs in one transaction, each seeing
    /// the effects of the earlier ones. The first failed firing rolls everything back and fails the batch.
    pub fn begin_batch(&mut self) -> Result<(), EngineError> {
        if self.batch != Batch::Closed {
            return Err(EngineError::Batch("a batch is already open".into()));
        }
        self.client
            .batch_execute("BEGIN ISOLATION LEVEL READ COMMITTED")?;
        // Held until commit or rollback: the head cannot move under the batch.
        let head = store::lock_head_shared(&mut self.client)
            .map_err(EngineError::from)
            .and_then(|()| store::check_head(&mut self.client, &self.model));
        if let Err(e) = head {
            let _ = self.client.batch_execute("ROLLBACK");
            return Err(e);
        }
        self.batch = Batch::Open;
        Ok(())
    }

    pub fn commit_batch(&mut self) -> Result<(), EngineError> {
        match std::mem::replace(&mut self.batch, Batch::Closed) {
            Batch::Open => {
                if let Err(e) = self.client.batch_execute("COMMIT") {
                    let _ = self.client.batch_execute("ROLLBACK");
                    return Err(e.into());
                }
                Ok(())
            }
            Batch::Failed => Err(EngineError::Batch(
                "a firing failed; the batch was rolled back".into(),
            )),
            Batch::Closed => Err(EngineError::Batch("no batch is open".into())),
        }
    }

    pub fn rollback_batch(&mut self) -> Result<(), EngineError> {
        if std::mem::replace(&mut self.batch, Batch::Closed) == Batch::Open {
            self.client.batch_execute("ROLLBACK")?;
        }
        Ok(())
    }

    pub fn atomically<T>(
        &mut self,
        f: impl FnOnce(&mut Engine) -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        self.begin_batch()?;
        match f(self) {
            Ok(v) => self.commit_batch().map(|()| v),
            Err(e) => {
                let _ = self.rollback_batch();
                Err(e)
            }
        }
    }
}

/// The outcome of the event that has `req`'s id already, if there is one. An event of another step or
/// with another request is `EventIdReused`.
fn dedupe(
    c: &mut impl postgres::GenericClient,
    model: &crate::Model,
    req: &FireRequest,
) -> Result<Option<FireOutcome>, EngineError> {
    let Some(stored) = store::stored_event(c, req.uuid)? else {
        return Ok(None);
    };
    let ids = |ids: &[String]| ids.iter().cloned().collect::<BTreeSet<_>>();
    let same_objects = req.bindings.iter().all(|(arc, given)| {
        let bound = stored.bound.get(arc).map(Vec::as_slice);
        ids(given) == ids(bound.unwrap_or_default())
    });
    let same_count = req.create.iter().all(|(arc, count)| {
        let made = stored.created.get(arc).map_or(0, Vec::len);
        made as u64 == u64::from(*count)
    });
    let mut same = stored.transition == req.transition && same_objects && same_count;
    if same && !same_request(c, model, req)? {
        // An older model may have read the same request in another way.
        same = stored.model_hash != model.hash() && {
            let then = crate::Model::from_stored(c, &stored.model_hash)?;
            same_request(c, &then, req)?
        };
    }
    if !same {
        return Err(EngineError::EventIdReused {
            uuid: req.uuid,
            step: stored.transition,
        });
    }
    Ok(Some(FireOutcome {
        event_id: stored.id,
        created: stored.created,
        deduplicated: true,
    }))
}

fn same_request(
    c: &mut impl postgres::GenericClient,
    model: &crate::Model,
    req: &FireRequest,
) -> Result<bool, EngineError> {
    let mut actions = model.ir.actions.iter();
    let Some(action) = actions.find(|a| a.activity == req.transition) else {
        return Ok(false);
    };
    match canonical_request(model, action, &req.request) {
        Ok(request) => Ok(store::has_request(c, req.uuid, &request)?),
        Err(_) => Ok(false),
    }
}

pub(crate) fn canonical_request(
    model: &crate::Model,
    action: &ActionIr,
    request: &Value,
) -> Result<Value, EngineError> {
    let request = match &action.request {
        Some(m) => model.descriptors.canonical_json(m, request)?,
        None => json!({}),
    };
    let fields = request.as_object().into_iter().flatten();
    match fields.into_iter().find(|(_, v)| has_nul(v)) {
        Some((field, _)) => Err(EngineError::BadValue {
            field: field.clone(),
            reason: "a text cannot hold the character U+0000".into(),
        }),
        None => Ok(request),
    }
}

fn check_references(
    model: &crate::Model,
    action: &ActionIr,
    request: &Value,
) -> Result<(), EngineError> {
    let pool = model.descriptors.pool();
    let message = (action.request.as_deref()).and_then(|m| pool.get_message_by_name(m));
    let setting = pool.get_extension_by_name("conform.field");
    let (Some(message), Some(setting)) = (message, setting) else {
        return Ok(());
    };
    for field in message.fields() {
        let options = field.options();
        let setting = options.get_extension(&setting);
        let named = setting
            .as_message()
            .is_some_and(|m| m.has_field_by_name("reference"));
        if named {
            check_length(field.name(), &ids_in(request, field.name()))?;
        }
    }
    Ok(())
}

pub(crate) fn check_size(what: &str, size: usize) -> Result<(), EngineError> {
    match size > MAX_CALL {
        true => Err(EngineError::BadValue {
            field: "request".into(),
            reason: format!(
                "{what} takes {size} bytes in the history, and {MAX_CALL} bytes are the most"
            ),
        }),
        false => Ok(()),
    }
}

/// Postgres stores no U+0000, neither as text nor in JSON.
fn has_nul(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\0'),
        Value::Array(a) => a.iter().any(has_nul),
        Value::Object(o) => o.iter().any(|(k, v)| k.contains('\0') || has_nul(v)),
        _ => false,
    }
}

fn fire_tx(engine: &mut Engine, req: &FireRequest) -> Result<FireOutcome, EngineError> {
    // The bound-row locks only order firings if every statement after them sees their effects.
    let mut tx = engine
        .client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .start()?;
    let (out, model_id) = fire_in(
        &engine.model,
        engine.model_id,
        &mut tx,
        req,
        None,
        By::Caller,
        true,
    )?;
    tx.commit()?;
    // Cached only now: a rolled-back firing also rolls back a model row it inserted.
    if model_id.is_some() {
        engine.model_id = model_id;
    }
    Ok(out)
}

pub(crate) fn check_now(now: Option<&str>) -> Result<(), EngineError> {
    match now {
        Some(t) if !is_rfc3339_with_offset(t) => Err(EngineError::BadValue {
            field: "now".into(),
            reason: format!("`{t}` is not RFC 3339 with an offset (e.g. 2020-01-02T03:04:05Z)"),
        }),
        _ => Ok(()),
    }
}

fn is_rfc3339_with_offset(s: &str) -> bool {
    let b = s.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let sep = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(digits(0..4) && sep(4, b'-') && digits(5..7) && sep(7, b'-') && digits(8..10))
        || !(sep(10, b'T') && digits(11..13) && sep(13, b':') && digits(14..16) && sep(16, b':'))
        || !digits(17..19)
    {
        return false;
    }
    let mut i = 19;
    if sep(i, b'.') {
        let start = i + 1;
        i = start + b[start..].iter().take_while(|c| c.is_ascii_digit()).count();
        if i == start {
            return false;
        }
    }
    match b.get(i) {
        Some(b'Z') => i + 1 == b.len(),
        Some(b'+' | b'-') => {
            digits(i + 1..i + 3) && sep(i + 3, b':') && digits(i + 4..i + 6) && i + 6 == b.len()
        }
        _ => false,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum By<'a> {
    Caller,
    Clock(&'a Expired),
    Engine,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fire_in(
    model: &crate::Model,
    cached_model_id: Option<i64>,
    tx: &mut impl postgres::GenericClient,
    req: &FireRequest,
    receipt: Option<&Receipt>,
    by: By<'_>,
    check_head: bool,
) -> Result<(FireOutcome, Option<i64>), EngineError> {
    fire_step(model, cached_model_id, tx, req, receipt, by, check_head).map_err(|e| match e {
        EngineError::Rejected(mut v) => {
            v.activity = Some(req.transition.clone());
            EngineError::Rejected(v)
        }
        e => e,
    })
}

/// One firing inside the caller's transaction. Also returns the model row id it used, if it got that far.
/// `check_head`: take the shared head lock and refuse a model that is not the log's head (a batch and `receive` did so before).
#[allow(clippy::too_many_arguments)]
fn fire_step(
    model: &crate::Model,
    cached_model_id: Option<i64>,
    tx: &mut impl postgres::GenericClient,
    req: &FireRequest,
    receipt: Option<&Receipt>,
    by: By<'_>,
    check_head: bool,
) -> Result<(FireOutcome, Option<i64>), EngineError> {
    if req.transition == crate::MIGRATION_EVENT {
        return Err(EngineError::Unsupported(format!(
            "`{}` is reserved for migration events and cannot be fired",
            req.transition
        )));
    }
    if let Some(t) = &req.occurred_at {
        if !is_rfc3339_with_offset(t) {
            return Err(EngineError::BadValue {
                field: "occurred_at".into(),
                reason: format!("`{t}` is not RFC 3339 with an offset (e.g. 2020-01-02T03:04:05Z)"),
            });
        }
    }
    if check_head {
        store::lock_head_and_uuid(tx, req.uuid)?;
    } else {
        store::lock_uuid(tx, req.uuid)?;
    }
    // Against the database, every time: a cached model row id says nothing about the head, and in a
    // batch the head may have been unset at its start and set by another engine since.
    let head_unset = store::check_head(tx, model)?;
    if let Some(out) = dedupe(tx, model, req)? {
        return Ok((out, None));
    }
    let ir = &model.ir;
    let (action_idx, action): (usize, &ActionIr) = ir
        .actions
        .iter()
        .enumerate()
        .find(|(_, a)| a.activity == req.transition)
        .ok_or_else(|| EngineError::UnknownTransition(req.transition.clone()))?;
    let expired = match by {
        By::Clock(ex) => Some(ex),
        By::Caller | By::Engine => None,
    };
    if action.spontaneous && !matches!(by, By::Engine) {
        return Err(EngineError::Unsupported(format!(
            "action `{}` is spontaneous: the engine fires it by itself; use Engine::tick",
            req.transition
        )));
    }
    if expired.is_none() && ir.is_timeout(action_idx) {
        return Err(EngineError::Unsupported(format!(
            "action `{}` is fired by the clock; use Engine::tick",
            req.transition
        )));
    }
    let request = canonical_request(model, action, &req.request)?;
    check_references(model, action, &request)?;
    for arc_variable in req.bindings.keys() {
        match action
            .arc_variables
            .iter()
            .find(|r| &r.name == arc_variable)
        {
            Some(r) if !r.created && !r.whole_place && r.select.is_none() => {}
            _ => {
                return Err(EngineError::BadBinding(format!(
                    "arc variable `{arc_variable}` cannot be bound"
                )))
            }
        }
    }
    for (arc_variable, n) in &req.create {
        match action
            .arc_variables
            .iter()
            .find(|r| &r.name == arc_variable)
        {
            Some(r) if r.created && (r.min..=r.max).contains(n) => {}
            _ => {
                return Err(EngineError::BadBinding(format!(
                    "cannot create {n} objects for arc variable `{arc_variable}`"
                )))
            }
        }
    }
    let ty_name = |arc_variable: &str| {
        let r = action.arc_variables.iter().find(|r| r.name == arc_variable);
        ir.types[r.expect("checked above").ty].name.clone()
    };
    let mut selected = std::borrow::Cow::Borrowed(&req.bindings);
    if action
        .arc_variables
        .iter()
        .any(|r| r.whole_place || r.select.is_some())
    {
        // All writers lock object rows or insert into object. Exclude both until commit so
        // no concurrent firing can add a token between reading the marking and firing.
        tx.batch_execute("LOCK TABLE object IN EXCLUSIVE MODE")?;
        for r in action.arc_variables.iter().filter(|r| r.whole_place) {
            let ty = &ir.types[r.ty];
            let rows = tx.query(
                "SELECT o.external_id FROM object_latest l JOIN object o ON o.id = l.id
                WHERE l.type = $1 AND l.state = $2 ORDER BY l.id",
                &[&ty.name, &ty.states[r.inputs[0]].name],
            )?;
            selected
                .to_mut()
                .insert(r.name.clone(), rows.iter().map(|row| row.get(0)).collect());
        }
        for (ri, r) in action.arc_variables.iter().enumerate() {
            let Some(sel) = &r.select else {
                continue;
            };
            let ty = &ir.types[r.ty];
            let mut sql = String::from(
                "SELECT o.external_id FROM object_latest l JOIN object o ON o.id = l.id WHERE l.type = $1",
            );
            let mut strings: Vec<String> = vec![ty.name.clone()];
            let mut string_lists: Vec<Vec<String>> = vec![];
            let mut ints: Vec<i64> = vec![];
            enum Arg {
                Str(usize),
                List(usize),
                Int(usize),
            }
            let mut args: Vec<Arg> = vec![Arg::Str(0)];
            let mut possible = true;

            if !r.inputs.is_empty() {
                let states: Vec<String> = r
                    .inputs
                    .iter()
                    .map(|&s| ty.states[s].name.clone())
                    .collect();
                let idx = string_lists.len();
                string_lists.push(states);
                args.push(Arg::List(idx));
                sql.push_str(&format!(" AND l.state = ANY(${})", args.len()));
            }
            for v in action
                .vectors
                .iter()
                .filter(|v| v.input && ir.places[v.place].correlation)
            {
                let Some(pos) = v.variables.iter().position(|&x| x == ri) else {
                    continue;
                };
                let other_var = &action.arc_variables[v.variables[1 - pos]];
                let other_ty = &ir.types[other_var.ty].name;
                let Some(other_ext) = selected.get(&other_var.name).and_then(|ids| ids.first())
                else {
                    possible = false;
                    break;
                };
                let other_id: Option<i64> = tx
                    .query_opt(
                        "SELECT id FROM object WHERE type = $1 AND external_id = $2",
                        &[other_ty, other_ext],
                    )?
                    .map(|row| row.get(0));
                let Some(other_id) = other_id else {
                    possible = false;
                    break;
                };
                let p_idx = strings.len();
                strings.push(ir.places[v.place].name.clone());
                args.push(Arg::Str(p_idx));
                let p_arg = args.len();
                let o_idx = ints.len();
                ints.push(other_id);
                args.push(Arg::Int(o_idx));
                let o_arg = args.len();
                if pos == 1 {
                    sql.push_str(&format!(
                        " AND EXISTS (SELECT 1 FROM relation_latest rl WHERE rl.qualifier = ${p_arg} AND rl.source_id = ${o_arg} AND rl.target_id = o.id)"
                    ));
                } else {
                    sql.push_str(&format!(
                        " AND EXISTS (SELECT 1 FROM relation_latest rl WHERE rl.qualifier = ${p_arg} AND rl.source_id = o.id AND rl.target_id = ${o_arg})"
                    ));
                }
            }
            if possible {
                if let Some(filter) = &sel.filter {
                    let target: Option<String> = match filter
                        .value
                        .terms
                        .first()
                        .map(|t| &t.operand)
                    {
                        Some(Operand::Param { name }) => request
                            .get(name)
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        Some(Operand::Id { arc_variable }) => selected
                            .get(arc_variable)
                            .and_then(|ids| ids.first())
                            .cloned(),
                        Some(Operand::Attr {
                            arc_variable,
                            attribute,
                        }) => {
                            if let Some(other_ext) =
                                selected.get(arc_variable).and_then(|ids| ids.first())
                            {
                                let other_ty = ty_name(arc_variable);
                                tx.query_opt(
                                    "SELECT l.attributes->>$3 FROM object_latest l JOIN object o ON o.id = l.id WHERE o.type = $1 AND o.external_id = $2",
                                    &[&other_ty, other_ext, attribute],
                                )?
                                .and_then(|row| row.get::<_, Option<String>>(0))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(target) = target {
                        let a_idx = strings.len();
                        strings.push(filter.attribute.clone());
                        args.push(Arg::Str(a_idx));
                        let a_arg = args.len();
                        let t_idx = strings.len();
                        strings.push(target);
                        args.push(Arg::Str(t_idx));
                        let t_arg = args.len();
                        sql.push_str(&format!(" AND l.attributes->>${a_arg} = ${t_arg}"));
                    } else {
                        possible = false;
                    }
                }
            }
            let ids: Vec<String> = if possible {
                sql.push_str(" ORDER BY o.id");
                let params: Vec<&(dyn postgres::types::ToSql + Sync)> = args
                    .iter()
                    .map(|a| match a {
                        Arg::Str(i) => &strings[*i] as &(dyn postgres::types::ToSql + Sync),
                        Arg::List(i) => &string_lists[*i] as &(dyn postgres::types::ToSql + Sync),
                        Arg::Int(i) => &ints[*i] as &(dyn postgres::types::ToSql + Sync),
                    })
                    .collect();
                tx.query(&sql, &params)?
                    .iter()
                    .map(|row| row.get(0))
                    .collect()
            } else {
                vec![]
            };
            selected.to_mut().insert(r.name.clone(), ids);
        }
        // The request alone cannot predict how large a whole-place or select firing will be.
        crate::commands::check_event_size(model, action, &request, &selected)?;
    }
    let wanted: BTreeSet<(String, String)> = selected
        .iter()
        .flat_map(|(v, ids)| {
            ids.iter()
                .map(|id| (ty_name(v), id.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    if let Some((ty, _)) = wanted.iter().find(|(_, id)| id.contains('\0')) {
        return Err(EngineError::BadValue {
            field: ty.clone(),
            reason: "an id cannot hold the character U+0000".into(),
        });
    }
    let wanted: Vec<(String, String)> = wanted.into_iter().collect();
    let found = store::lock_objects(tx, &wanted)?;
    let resolved: BTreeMap<String, Vec<i64>> = selected
        .iter()
        .map(|(v, ids)| {
            let ty = ty_name(v);
            (
                v.clone(),
                ids.iter()
                    .map(|id| found[&(ty.clone(), id.clone())])
                    .collect(),
            )
        })
        .collect();
    let load_ids: Vec<i64> = found
        .values()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // One reading, after the locks: event ids and times then agree for every object.
    let now = store::clock(tx)?;
    let mut ext: BTreeMap<i64, String> = BTreeMap::new();
    let mut created: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut named = BTreeSet::new();
    for r in action.arc_variables.iter().filter(|r| r.created) {
        let external: Vec<String> = match &r.supplied_by {
            Some(field) => {
                if req.create.contains_key(&r.name) {
                    return Err(EngineError::BadBinding(format!(
                        "the ids of `{}` come from request field `{field}`, not `create`",
                        r.name
                    )));
                }
                let ids = request_ids(&request, field, r.min, r.max)?;
                if let Some(id) = ids.iter().find(|id| !named.insert((r.ty, id.to_string()))) {
                    return Err(EngineError::BadValue {
                        field: field.clone(),
                        reason: format!("{id} is there twice, for two new objects of one type"),
                    });
                }
                ids
            }
            None => (0..req.create.get(&r.name).copied().unwrap_or(r.min))
                .map(|_| uuid::Uuid::new_v4().to_string())
                .collect(),
        };
        let mut ids = vec![];
        for e in external {
            let id = store::next_object_id(tx)?;
            ext.insert(id, e);
            ids.push(id);
        }
        created.insert(r.name.clone(), ids);
    }
    let Loaded { objects, links } = store::load(tx, &load_ids)?;
    let mut state = ExecutionState::initial(&model.normalized);
    tokens::take(tx, ir, &load_ids, links, &mut state)?;
    let mut stored: BTreeMap<i64, Value> = BTreeMap::new();
    for (iid, o) in &objects {
        ext.insert(*iid, o.id.clone());
        let ty = ir
            .types
            .iter()
            .find(|t| t.name == o.object_type)
            .ok_or_else(|| EngineError::Unsupported(format!("unknown type {}", o.object_type)))?;
        let attributes = ty
            .attr_names()
            .filter_map(|n| o.attributes.get(n).map(|v| (n, v)))
            .map(|(n, v)| Ok((n.to_string(), attr_to_checker(ty, n, v)?)))
            .collect::<Result<_, EngineError>>()?;
        let id = iid.to_string();
        let with_others = |s: &StateIr| s.name == o.state && s.place.is_some();
        if !ty.states.iter().any(with_others) {
            state
                .marking
                .entry(place_id(&ty.name, &o.state))
                .or_default()
                .insert(vec![id.clone()]);
        }
        state.objects.insert(
            id.clone(),
            ObjectRecord {
                id,
                object_type: ty.name.clone(),
                attributes,
            },
        );
        stored.insert(*iid, o.attributes.clone());
    }
    let mut bindings = Bindings::new();
    for (arc_variable, ids) in &resolved {
        bindings.insert(
            arc_variable.clone(),
            ids.iter().map(|i| i.to_string()).collect(),
        );
    }
    for (arc_variable, ids) in &created {
        bindings.insert(
            arc_variable.clone(),
            ids.iter().map(|i| i.to_string()).collect(),
        );
    }
    let show = |id: &str| {
        let i = oid(id);
        // Nobody has seen the id that the engine made for an object that is refused.
        let made_here = action.arc_variables.iter().any(|r| {
            r.supplied_by.is_none() && created.get(&r.name).is_some_and(|ids| ids.contains(&i))
        });
        if made_here {
            return "(new)".into();
        }
        ext.get(&i).cloned().unwrap_or_else(|| "(unknown)".into())
    };
    let checker = Checker::new(&model.normalized)
        .map_err(|e| EngineError::Model(vec![e.to_string()]))?
        .with_names(&show);
    let data: BTreeMap<String, Value> = action
        .param_names()
        .filter_map(|n| request.get(n).map(|v| (n, v)))
        .map(|(n, v)| Ok((n.to_string(), param_to_checker(action, n, v)?)))
        .collect::<Result<_, EngineError>>()?;
    let occurred = req.occurred_at.clone().unwrap_or_else(|| now.clone());
    checker
        .check_enabled_at(&state, &action.name, &bindings, &data, Some(&occurred))
        .map_err(EngineError::Rejected)?;
    let meta = EventMeta {
        id: Some(req.uuid.to_string()),
        time: Some(occurred.clone()),
        attributes: data.clone(),
    };
    let before = state.clone();
    let emitted = emitted(model, action, &checker, &before, &bindings, &request, &data)?;
    // The step that a message causes has only ids and numbers from it, so it fits as well.
    for (message, payload) in &emitted {
        check_size(
            &format!("the message {message} that the transition sends"),
            size(payload),
        )?;
    }
    checker
        .fire(&mut state, &action.name, &bindings, &meta)
        .map_err(EngineError::Rejected)?;
    let model_id = match cached_model_id {
        Some(id) => id,
        None => store::model_id(tx, model)?,
    };
    if head_unset {
        store::claim_head(tx, model, model_id)?;
    }
    let mut w = diff(
        model, action, &checker, &req.uuid, &occurred, &now, &before, &state, &stored, &ext,
        &bindings, &request,
    )?;
    w.model_id = model_id;
    w.emitted = emitted;
    w.received = receipt.cloned();
    w.expired = expired.cloned();
    let event_id = store::write(tx, &w)?;
    store::enqueue(tx, event_id, &w, &model.wiring)?;
    crate::deliver::enqueue(
        tx, model, action_idx, event_id, &w, &request, &created, &ext,
    )?;
    let created = created
        .into_iter()
        .map(|(v, ids)| (v, ids.iter().map(|i| ext[i].clone()).collect()))
        .collect();
    Ok((
        FireOutcome {
            event_id,
            created,
            deduplicated: false,
        },
        Some(model_id),
    ))
}

/// The messages the action emits: (message, payload). Numbers are evaluated on the state before
/// the firing, as guards are; an id or text field is a request field or a literal.
pub(crate) fn emitted(
    model: &crate::Model,
    action: &ActionIr,
    checker: &Checker<'_>,
    before: &ExecutionState,
    bindings: &Bindings,
    request: &Value,
    data: &BTreeMap<String, Value>,
) -> Result<Vec<(String, Value)>, EngineError> {
    let mut out = vec![];
    for e in &action.emits {
        let mut fields = Map::new();
        for (field, expr) in &e.set {
            let n = checker
                .eval(before, &action.name, bindings, data, expr)
                .map_err(EngineError::Rejected)?;
            let too_big = || overflow(format!("{n} does not fit {field} of {}", e.message));
            let v = if model.descriptors.is_bool(&e.message, field) {
                json!(n != 0)
            } else {
                json!(i64::try_from(n).or(Err(too_big()))?)
            };
            fields.insert(field.clone(), v);
        }
        for (field, plain) in &e.plain {
            let v = match plain {
                Plain::Request(f) => request.get(f).cloned().unwrap_or(Value::Null),
                Plain::Text(t) => json!(t),
                Plain::Attr { arc, attribute } => bindings
                    .get(arc)
                    .and_then(|s| s.iter().next())
                    .and_then(|id| before.objects.get(id))
                    .and_then(|rec| rec.attributes.get(attribute))
                    .cloned()
                    .unwrap_or(Value::Null),
            };
            fields.insert(field.clone(), v);
        }
        let payload = model
            .descriptors
            .canonical_json(&e.message, &Value::Object(fields))?;
        out.push((e.message.clone(), payload));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn diff(
    model: &crate::Model,
    action: &ActionIr,
    checker: &Checker<'_>,
    uuid: &uuid::Uuid,
    time: &str,
    inserted_at: &str,
    before: &ExecutionState,
    after: &ExecutionState,
    stored: &BTreeMap<i64, Value>,
    ext: &BTreeMap<i64, String>,
    bindings: &Bindings,
    request: &Value,
) -> Result<Writes, EngineError> {
    let ir = &model.ir;
    let mut w = Writes {
        uuid: *uuid,
        model_id: 0, // set by the caller
        time: time.to_string(),
        inserted_at: inserted_at.to_string(),
        transition: action.activity.clone(),
        attributes: json!({ "request": request }),
        created: vec![],
        arc_variables: vec![],
        changes: vec![],
        links: vec![],
        emitted: vec![],
        received: None,
        expired: None,
    };
    for (arc_variable, ids) in bindings {
        for id in ids {
            w.arc_variables.push((oid(id), arc_variable.clone()));
        }
    }
    for (id, rec) in &after.objects {
        let ty = ir
            .types
            .iter()
            .find(|t| t.name == rec.object_type)
            .expect("known type");
        let is_new = !before.objects.contains_key(id);
        let (old_state, old_attrs) = match before.objects.get(id) {
            Some(b) => (
                ir.state_in(before, id, &b.object_type),
                b.attributes
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), attr_to_stored(ty, k, v)?)))
                    .collect::<Result<BTreeMap<_, _>, EngineError>>()?,
            ),
            None => (None, BTreeMap::new()),
        };
        // A new object starts from the message defaults, so that later firings can read every attribute.
        let mut full: Map<String, Value> = if is_new {
            let msg = ty.message.as_deref().expect("checked at load");
            model.attributes_of(ty, &model.descriptors.canonical_json(msg, &json!({}))?)
        } else {
            stored[&oid(id)].as_object().cloned().unwrap_or_default()
        };
        let mut changed: Vec<String> = vec![];
        for name in ty.attr_names() {
            if let Some(v) = rec.attributes.get(name) {
                let shown = v.as_str().map_or(v.to_string(), str::to_string);
                let no_fit =
                    || overflow(format!("the new {name}, {shown}, does not fit its field"));
                let v = attr_to_stored(ty, name, v).map_err(|_| no_fit())?;
                if old_attrs.get(name) != Some(&v) {
                    // An int64 or an int32 holds less than the checker's integers do.
                    let msg = ty.message.as_deref().expect("checked at load");
                    let fits = model.descriptors.canonical_json(msg, &json!({ name: v }));
                    fits.map_err(|_| no_fit())?;
                    changed.push(name.to_string());
                }
                full.insert(name.to_string(), v);
            }
        }
        let state = ir.state_in(after, id, &rec.object_type);
        if state != old_state {
            changed.push("state".into());
        }
        if is_new {
            changed = full.keys().cloned().chain(["state".to_string()]).collect();
            w.created
                .push((oid(id), rec.object_type.clone(), ext[&oid(id)].clone()));
        }
        let leave_by = leave_by_of(checker, after, id)?;
        let old_leave_by = if is_new {
            None
        } else {
            leave_by_of(checker, before, id)?
        };
        if leave_by != old_leave_by {
            changed.push("leave_by".into());
        }
        if changed.is_empty() {
            continue;
        }
        let state = state
            .or(old_state)
            .ok_or_else(|| EngineError::Unsupported(format!("object {id} holds no token")))?;
        let timer = leave_by.is_some()
            && ty
                .states
                .iter()
                .find(|s| s.name == state)
                .is_some_and(|s| !s.on_leave_by.is_empty());
        w.changes.push(ChangeRow {
            object_id: oid(id),
            state,
            attributes: Value::Object(full),
            changed_fields: changed,
            leave_by,
            timer,
        });
    }
    let link = |(source, target, relation, edge_qualifier): &RelationRow, link| LinkRow {
        source: *source,
        target: *target,
        relation: relation.clone(),
        edge_qualifier: edge_qualifier.clone(),
        link,
    };
    let (before, after) = (tokens::links(ir, before), tokens::links(ir, after));
    w.links
        .extend(after.difference(&before).map(|r| link(r, true)));
    w.links
        .extend(before.difference(&after).map(|r| link(r, false)));
    Ok(w)
}

pub(crate) fn leave_by_of(
    checker: &Checker<'_>,
    st: &ExecutionState,
    id: &str,
) -> Result<Option<i64>, EngineError> {
    checker
        .leave_by(st, id)
        .map_err(EngineError::Rejected)?
        .map(|ms| i64::try_from(ms).map_err(|_| overflow("the deadline is out of range".into())))
        .transpose()
}
