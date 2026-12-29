//! Spontaneous actions (`spontaneous: true`): the engine finds an enabled one and fires it.
use crate::fire::{fire_in, By, FireRequest};
use crate::store;
use crate::tick::TickOutcome;
use crate::{Engine, EngineError};
use conform_proto::ir::{ActionIr, CmpOp, Expr, Ir, Operand};
use serde_json::{json, Map};
use std::collections::BTreeMap;

fn literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `e` as SQL over the joined objects `v0, v1, ...` (one per arc variable), or `None` when it reads
/// something other than whole or decimal numbers and flags: then the firing alone judges it.
fn number(ir: &Ir, a: &ActionIr, e: &Expr) -> Option<String> {
    let mut out = String::from("0");
    for t in &e.terms {
        let value = match &t.operand {
            Operand::Const { value } => {
                let digits = |c: char| c.is_ascii_digit() || c == '.' || c == '-';
                (!value.is_empty() && value.chars().all(digits)).then(|| value.clone())?
            }
            Operand::Attr {
                arc_variable,
                attribute,
            } => {
                let i = a
                    .arc_variables
                    .iter()
                    .position(|r| &r.name == arc_variable)?;
                let ty = &ir.types[a.arc_variables[i].ty];
                let x = ty.attrs.iter().find(|x| &x.name == attribute)?;
                if x.reference.is_some() || a.arc_variables[i].created {
                    return None;
                }
                let text = format!("v{i}.attributes->>{}", literal(attribute));
                if x.boolean {
                    format!("({text})::boolean::int")
                } else {
                    format!("({text})::numeric / 1e{}::numeric", x.scale)
                }
            }
            _ => return None,
        };
        out.push_str(if t.negative { " - (" } else { " + (" });
        out.push_str(&value);
        out.push(')');
    }
    Some(out)
}

/// A query for the external ids of the objects each arc the engine must choose for could take, those
/// that have waited longest first; and the indices of those arcs.
/// shortcut: reads every object of the types and all tokens, each time it is asked; when that is
/// slow, keep the objects in non-terminal states in a table of their own.
fn candidates(ir: &Ir, a: &ActionIr) -> (String, Vec<usize>) {
    let mut from = vec![];
    let mut conditions = vec![];
    let mut free = vec![];
    for (i, r) in a.arc_variables.iter().enumerate() {
        if r.created || r.select.is_some() {
            continue;
        }
        let ty = &ir.types[r.ty];
        from.push(format!("object_latest v{i}"));
        conditions.push(format!("v{i}.type = {}", literal(&ty.name)));
        if !r.inputs.is_empty() {
            let states: Vec<String> = r
                .inputs
                .iter()
                .map(|&s| literal(&ty.states[s].name))
                .collect();
            conditions.push(format!("v{i}.state IN ({})", states.join(", ")));
        }
        for (j, other) in a.arc_variables.iter().enumerate().take(i) {
            if !other.created && other.select.is_none() && other.ty == r.ty {
                conditions.push(format!("v{i}.id <> v{j}.id"));
            }
        }
        free.push(i);
    }
    for arc in a.vectors.iter().filter(|v| {
        v.input
            && v.variables
                .iter()
                .all(|&vi| a.arc_variables[vi].select.is_none())
    }) {
        let p = &ir.places[arc.place];
        for (i, variable) in arc.variables.iter().zip(&p.variables).skip(1) {
            conditions.push(format!(
                "(v{}.id, v{i}.id) IN (SELECT source_id, target_id FROM relation_latest WHERE qualifier = {} AND edge_qualifier = {})",
                arc.variables[0],
                literal(&p.name),
                literal(variable)
            ));
        }
    }
    for g in &a.guards {
        if let (Some(l), Some(r)) = (number(ir, a, &g.left), number(ir, a, &g.right)) {
            let op = match g.op {
                CmpOp::Eq => "=",
                CmpOp::Ne => "<>",
                CmpOp::Lt => "<",
                CmpOp::Le => "<=",
                CmpOp::Gt => ">",
                CmpOp::Ge => ">=",
            };
            conditions.push(format!("coalesce({l} {op} {r}, true)"));
        }
    }
    let list = |f: &dyn Fn(usize) -> String| -> String {
        free.iter().map(|&i| f(i)).collect::<Vec<_>>().join(", ")
    };
    let ids = list(&|i| format!("(SELECT external_id FROM object WHERE id = v{i}.id)"));
    let order = list(&|i| format!("v{i}.event_id, v{i}.id"));
    let sql = format!(
        "SELECT {ids} FROM {} WHERE {} ORDER BY {order}",
        from.join(", "),
        conditions.join(" AND ")
    );
    (sql, free)
}

impl Engine {
    pub fn take_skipped(&mut self) -> Vec<String> {
        std::mem::take(&mut self.skipped)
    }

    pub(crate) fn fire_spontaneous(
        &mut self,
        now: Option<&str>,
    ) -> Result<Option<TickOutcome>, EngineError> {
        for a in self.model.ir.actions.iter().filter(|a| a.spontaneous) {
            let mut tx = self
                .client
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::ReadCommitted)
                .start()?;
            store::lock_head_shared(&mut tx)?;
            store::check_head(&mut tx, &self.model)?;
            let (sql, free) = candidates(&self.model.ir, a);
            let found = tx.bind(&sql, &[])?;
            // Few at a time: there can be very many, and mostly the first one is taken.
            loop {
                let rows = tx.query_portal(&found, 32)?;
                if rows.is_empty() {
                    break;
                }
                for row in rows {
                    let mut request = Map::new();
                    let mut bindings = BTreeMap::new();
                    for (column, &i) in free.iter().enumerate() {
                        let (arc, id) = (&a.arc_variables[i], row.get::<_, String>(column));
                        request.insert(arc.field.clone(), json!(id));
                        bindings.insert(arc.name.clone(), vec![id]);
                    }
                    for field in a
                        .arc_variables
                        .iter()
                        .filter_map(|r| r.supplied_by.as_ref())
                    {
                        request.insert(field.clone(), json!(uuid::Uuid::new_v4().to_string()));
                    }
                    let first = &a.arc_variables[free[0]];
                    let object = bindings[&first.name][0].clone();
                    let req = FireRequest {
                        uuid: uuid::Uuid::new_v4(),
                        transition: a.activity.clone(),
                        bindings,
                        create: BTreeMap::new(),
                        request: request.into(),
                        occurred_at: now.map(str::to_owned),
                    };
                    let mut attempt = tx.transaction()?;
                    match fire_in(
                        &self.model,
                        self.model_id,
                        &mut attempt,
                        &req,
                        None,
                        By::Engine,
                        true,
                    ) {
                        Ok((outcome, model_id)) => {
                            attempt.commit()?;
                            tx.commit()?;
                            let out = TickOutcome {
                                outcome,
                                object_type: self.model.ir.types[first.ty].name.clone(),
                                object,
                                action: a.activity.clone(),
                                leave_by: None,
                            };
                            if model_id.is_some() {
                                self.model_id = model_id;
                            }
                            return Ok(Some(out));
                        }
                        // It would stay so, and nobody else hears of it.
                        Err(EngineError::Rejected(v)) if v.kind == "arithmetic_overflow" => {
                            attempt.rollback()?;
                            let ty = &self.model.ir.types[first.ty].name;
                            self.skipped.push(format!("{ty} {object}: {v}"));
                        }
                        // Not enabled after all, or another worker was first.
                        Err(EngineError::Rejected(_) | EngineError::BadBinding(_)) => {
                            attempt.rollback()?
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(None)
    }
}
