//! The model's rpcs: those that a caller can call, and how a request names objects.
use crate::fire::{
    canonical_request, check_size, ids_in, request_ids, FireOutcome, FireRequest, MAX_ID,
};
use crate::{Engine, EngineError, Model};
use conform_proto::ir::ActionIr;
use conform_proto::Descriptors;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const MAX_CALL: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub rpc: String,
    pub step: String,
    pub request: String,
    pub response: String,
}

impl Model {
    pub fn descriptors(&self) -> &Descriptors {
        &self.descriptors
    }

    pub fn descriptor_set(&self) -> &[u8] {
        &self.descriptor_set
    }

    pub fn types(&self) -> Vec<&str> {
        self.ir.types.iter().map(|t| t.name.as_str()).collect()
    }

    pub fn commands(&self) -> Vec<Command> {
        let command = |(rpc, action): (String, usize)| {
            let action = &self.ir.actions[action];
            Command {
                rpc,
                step: action.activity.clone(),
                request: action.request.clone().unwrap_or_default(),
                response: action.result.clone().unwrap_or_default(),
            }
        };
        self.public().into_iter().map(command).collect()
    }

    fn public(&self) -> Vec<(String, usize)> {
        let roots = self.ir.roots().into_iter();
        let all = roots.flat_map(|m| self.ir.exposed(m).into_iter().map(move |a| (m, a)));
        all.map(|(m, a)| (self.declared(m, a), a)).collect()
    }

    fn has_rpc(&self, rpc: &str) -> bool {
        let Some((service, method)) = rpc.split_once('/') else {
            return false;
        };
        let service = self.descriptors.pool().get_service_by_name(service);
        service.is_some_and(|s| s.methods().any(|m| m.name() == method))
    }

    fn declared(&self, module: usize, action: usize) -> String {
        let m = &self.ir.modules[module];
        let own = m.commands.iter().find(|c| c.action == action);
        if let Some(c) = own.filter(|c| self.has_rpc(&c.id)) {
            return c.id.clone();
        }
        let holds = |&&child: &&usize| {
            let below = &self.ir.modules[child];
            below.actions.contains(&action) || below.commands.iter().any(|c| c.action == action)
        };
        match m.children.iter().find(holds) {
            Some(&child) => self.declared(child, action),
            None => {
                let name = self.ir.actions[action].name.replacen('.', "/", 1);
                format!("{}.{name}", m.package)
            }
        }
    }

    pub fn why_not_a_command(&self, rpc: &str) -> Option<String> {
        if !self.has_rpc(rpc) {
            return None;
        }
        let (service, method) = rpc.split_once('/')?;
        let service = self.descriptors.pool().get_service_by_name(service)?;
        let id = format!("{}.{method}", service.name());
        let of_package = |m: &&conform_proto::ir::ModuleIr| m.package == service.package_name();
        let module = self.ir.modules.iter().find(of_package)?;
        let actions = &self.ir.actions;
        let action = module.actions.iter().find(|&&a| actions[a].name == id);
        let Some(&action) = action else {
            return Some(format!("{rpc} is internal to a part of the model"));
        };
        if let Some(c) = self.public().iter().find(|(_, a)| *a == action) {
            return Some(format!("{rpc} is called as {}", c.0));
        }
        let taker = |c: &&conform_proto::ir::ChannelIr| c.receivers.iter().any(|r| r.to == action);
        Some(if actions[action].spontaneous {
            format!("nobody calls {rpc}: Conform fires this transition by itself as soon as it can")
        } else if self.ir.is_timeout(action) {
            format!("nobody calls {rpc}: Conform fires this transition at a deadline")
        } else if let Some(c) = self.ir.channels.iter().find(taker) {
            format!(
                "nobody calls {rpc}: Conform fires this transition for each {}",
                c.message
            )
        } else {
            format!("{rpc} is internal to a part of the model")
        })
    }
}

fn bindings(
    action: &ActionIr,
    request: &Value,
) -> Result<BTreeMap<String, Vec<String>>, EngineError> {
    let mut out = BTreeMap::new();
    let arcs = action.arc_variables.iter();
    for a in arcs.filter(|a| !a.created && !a.whole_place && a.select.is_none() && a.bind.is_none())
    {
        out.insert(
            a.name.clone(),
            request_ids(request, &a.field, a.min, a.max)?,
        );
    }
    Ok(out)
}

pub(crate) fn size(v: &Value) -> usize {
    const HEAD: usize = 12;
    HEAD + match v {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(size).sum(),
        Value::Object(o) => o.iter().map(|(k, v)| HEAD + k.len() + size(v)).sum(),
        _ => 20,
    }
}

pub(crate) fn size_of_event(
    step: &str,
    request: &Value,
    objects: impl Iterator<Item = (usize, usize, usize)>,
) -> usize {
    let objects = objects.map(|(names, count, ids)| count * (24 + names) + ids);
    100 + step.len() + size(request) + objects.sum::<usize>()
}

pub(crate) fn check_event_size(
    model: &Model,
    action: &ActionIr,
    request: &Value,
    bindings: &BTreeMap<String, Vec<String>>,
) -> Result<(), EngineError> {
    let types = &model.ir.types;
    let objects = action.arc_variables.iter().map(|a| {
        let length = |ids: &[String]| (ids.len(), ids.iter().map(String::len).sum());
        let (count, ids) = match (bindings.get(&a.name), &a.supplied_by) {
            (Some(ids), _) => length(ids),
            (None, Some(field)) => length(&ids_in(request, field)),
            (None, None) if a.created => (a.min as usize, 36 * a.min as usize),
            (None, None) => (1, MAX_ID),
        };
        (a.name.len() + types[a.ty].name.len(), count, ids)
    });
    let size = size_of_event(&action.activity, request, objects);
    check_size("it", size)
}

impl Engine {
    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn call(
        &mut self,
        command: &Command,
        uuid: uuid::Uuid,
        request: Value,
    ) -> Result<(FireOutcome, Value), EngineError> {
        let mut actions = self.model.ir.actions.iter();
        let action = actions
            .find(|a| a.activity == command.step)
            .ok_or_else(|| EngineError::UnknownTransition(command.step.clone()))?;
        let request = canonical_request(&self.model, action, &request)?;
        let bindings = bindings(action, &request)?;
        if !action
            .arc_variables
            .iter()
            .any(|r| r.whole_place || r.select.is_some())
        {
            check_event_size(&self.model, action, &request, &bindings)?;
        }
        let pool = self.model.descriptors.pool();
        let answer = pool.get_message_by_name(&command.response);
        let is_list = |field: &str| {
            let field = answer.as_ref().and_then(|m| m.get_field_by_name(field));
            field.is_some_and(|f| f.is_list())
        };
        let made = action.arc_variables.iter();
        let made: Vec<(String, String, bool)> = made
            .filter(|a| a.created && a.supplied_by.is_none())
            .map(|a| (a.name.clone(), a.field.clone(), is_list(&a.field)))
            .collect();
        let done = self.fire(&FireRequest {
            uuid,
            transition: command.step.clone(),
            bindings,
            create: BTreeMap::new(),
            request,
            occurred_at: None,
        })?;
        let mut response = Map::new();
        for (arc, field, list) in made {
            let ids = done.created.get(&arc).cloned().unwrap_or_default();
            if list {
                response.insert(field, json!(ids));
            } else if let Some(id) = ids.first() {
                response.insert(field, json!(id));
            }
        }
        Ok((done, response.into()))
    }
}
