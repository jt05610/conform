//! What waits while the model changes. A message in the inbox and a call to a service were written under the
//! old model. The new one may read them only if everything that gives them their meaning is the same.
use crate::{EngineError, Model, MIGRATION_OFFENDER_CAP};
use postgres::GenericClient;
use serde_json::{json, Map, Value};

pub(crate) fn check(
    tx: &mut impl GenericClient,
    old: &Model,
    new: &Model,
) -> Result<(), EngineError> {
    let mut total = 0;
    let mut offending = vec![];
    let mut compare = |(one, many): (&str, &str), at: String, count: i64, from, to| {
        let what = match (from, to) {
            (from, to) if from == to && to.is_some() => return,
            (Some(from), Some(to)) => {
                let mut found = vec![];
                differences("", &from, &to, &mut found);
                format!(
                    "which the new model reads in another way ({})",
                    found.join("; ")
                )
            }
            (None, Some(_)) => "which the old model does not have".into(),
            _ => "which the new model does not have".into(),
        };
        let (thing, them) = if count == 1 {
            (one, "it")
        } else {
            (many, "them")
        };
        total += count as usize;
        offending.push(format!(
            "{count} {thing} {at}, {what}: let the old server deliver {them} first"
        ));
    };
    for r in tx.query(
        "SELECT message, channel, count(*) FROM incoming GROUP BY message, channel ORDER BY min(id)",
        &[],
    )? {
        let (message, channel): (String, String) = (r.get(0), r.get(1));
        let [from, to] = [old, new].map(|m| channel_of(m, &message, &channel));
        let at = format!("of type `{message}` in channel `{channel}`");
        compare(("message waits", "messages wait"), at, r.get(2), from?, to?);
    }
    for r in tx.query(
        "SELECT package, rpc, count(*) FROM call GROUP BY package, rpc ORDER BY min(event_id)",
        &[],
    )? {
        let (package, rpc): (String, String) = (r.get(0), r.get(1));
        let [from, to] = [old, new].map(|m| rpc_of(m, &package, &rpc));
        let at = format!("for the service's rpc `{rpc}`");
        compare(("call waits", "calls wait"), at, r.get(2), from?, to?);
    }
    if !offending.is_empty() {
        offending.truncate(MIGRATION_OFFENDER_CAP);
        return Err(EngineError::MigrationData { total, offending });
    }
    let nets: Vec<&str> = new.packages().into_iter().collect();
    tx.execute("DELETE FROM service WHERE package <> ALL($1)", &[&nets])?;
    Ok(())
}

fn channel_of(model: &Model, message: &str, name: &str) -> Result<Option<Value>, EngineError> {
    let mut channels = model.wiring.channels.iter();
    let Some(channel) = channels.find(|c| c.message == message && c.name == name) else {
        return Ok(None);
    };
    let declared = model.descriptors.declarations(&[message])?;
    Ok(Some(json!({"channel": channel, "message": declared})))
}

fn rpc_of(model: &Model, package: &str, rpc: &str) -> Result<Option<Value>, EngineError> {
    let pool = model.descriptors.pool();
    let method = rpc.split_once('/').and_then(|(service, name)| {
        let service = pool.get_service_by_name(service)?;
        let mut methods = service.methods();
        methods.find(|m| m.name() == name)
    });
    let Some(method) = method.filter(|_| model.packages().contains(package)) else {
        return Ok(None);
    };
    let (request, response) = (method.input(), method.output());
    let messages = [request.full_name(), response.full_name()];
    let declared = model.descriptors.declarations(&messages)?;
    Ok(Some(
        json!({"request": messages[0], "response": messages[1], "message": declared}),
    ))
}

fn by_name(v: &Value) -> Option<Map<String, Value>> {
    match v {
        Value::Object(o) => Some(o.clone()),
        Value::Array(list) => list
            .iter()
            .map(|x| match x {
                Value::Array(pair) if pair.len() == 2 => {
                    Some((pair[0].as_str()?.to_string(), pair[1].clone()))
                }
                _ => Some((x.get("name")?.as_str()?.to_string(), x.clone())),
            })
            .collect(),
        _ => None,
    }
}

fn differences(path: &str, from: &Value, to: &Value, found: &mut Vec<String>) {
    if from == to {
        return;
    }
    let before = found.len();
    if let (Some(from), Some(to)) = (by_name(from), by_name(to)) {
        let added = to.keys().filter(|k| !from.contains_key(*k));
        for k in from.keys().chain(added) {
            let [a, b] = [&from, &to].map(|m| m.get(k).unwrap_or(&Value::Null));
            differences(format!("{path} {k}").trim_start(), a, b, found);
        }
    }
    // Also when only the order of a list differs.
    if found.len() == before {
        let text = |v: &Value| match v {
            Value::Null => "nothing".to_string(),
            v => v.to_string(),
        };
        found.push(format!("{path}: {}, now {}", text(from), text(to)));
    }
}
