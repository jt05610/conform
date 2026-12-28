//! Fixed-point fields: protobuf stores an integer of `10^-scale` units, the checker works on decimal strings.
use crate::EngineError;
use conform_core::contracts::TimeKind;
use conform_core::time;
use conform_proto::ir::{ActionIr, TypeIr};
use serde_json::{json, Value};

pub(crate) fn to_checker(v: &Value, scale: u8) -> Value {
    if scale == 0 {
        return v.clone();
    }
    let n = match (v.as_i64().map(i128::from), v.as_u64().map(i128::from)) {
        (Some(n), _) | (None, Some(n)) => n,
        _ => return v.clone(),
    };
    let digits = n.unsigned_abs().to_string();
    let s = usize::from(scale);
    let digits = format!("{digits:0>width$}", width = s + 1);
    let (int, frac) = digits.split_at(digits.len() - s);
    Value::String(format!("{}{int}.{frac}", if n < 0 { "-" } else { "" }))
}

pub(crate) fn to_stored(field: &str, v: &Value, scale: u8) -> Result<Value, EngineError> {
    let bad = |reason: String| EngineError::BadValue {
        field: field.to_string(),
        reason,
    };
    let Some(s) = v.as_str() else {
        return Ok(v.clone());
    };
    let plain: String = s.chars().filter(|c| *c != '.').collect();
    // A decimal string at a scale other than the declared one cannot be stored exactly.
    let frac = s.split_once('.').map_or(0, |(_, f)| f.len());
    match (frac == usize::from(scale), plain.parse::<i128>()) {
        (true, Ok(n)) => i64::try_from(n)
            .map(|n| json!(n))
            .or_else(|_| u64::try_from(n).map(|n| json!(n)))
            .map_err(|_| bad(format!("{s} does not fit a 64-bit integer field"))),
        _ if scale == 0 => Ok(v.clone()),
        _ => Err(bad(format!(
            "{s} is not a decimal with {scale} fractional digits"
        ))),
    }
}

/// A stored timestamp (RFC 3339) or duration (`3600s`) as the checker's integer of milliseconds.
/// More precision than a millisecond is `BadValue`: nothing is rounded.
fn time_to_checker(field: &str, v: &Value, kind: TimeKind) -> Result<Value, EngineError> {
    let bad = |reason: &str| EngineError::BadValue {
        field: field.to_string(),
        reason: format!("{v}: {reason}"),
    };
    let s = v.as_str().ok_or_else(|| bad("expected a string"))?;
    let ns = match kind {
        TimeKind::Timestamp => time::parse_timestamp(s),
        TimeKind::Duration => time::parse_duration(s),
    }
    .ok_or_else(|| bad("not an RFC 3339 timestamp or a duration like `3600s`"))?;
    let ms = time::exact_ms(ns).ok_or_else(|| bad("more precise than a millisecond"))?;
    Ok(Value::String(ms.to_string()))
}

pub(crate) fn event_ms(time: &str) -> Result<i64, EngineError> {
    let ms = time::parse_timestamp(time).map(time::floor_ms);
    ms.and_then(|ms| i64::try_from(ms).ok())
        .ok_or_else(|| EngineError::BadValue {
            field: "time".into(),
            reason: format!("{time} is not an RFC 3339 timestamp"),
        })
}

fn time_to_stored(field: &str, v: &Value, kind: TimeKind) -> Result<Value, EngineError> {
    let ms = v
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| v.as_i64())
        .ok_or_else(|| EngineError::BadValue {
            field: field.to_string(),
            reason: format!("{v} is not a time in milliseconds"),
        })?;
    Ok(Value::String(match kind {
        TimeKind::Timestamp => time::format_timestamp(ms),
        TimeKind::Duration => time::format_duration(ms),
    }))
}

pub(crate) fn attr_to_checker(ty: &TypeIr, name: &str, v: &Value) -> Result<Value, EngineError> {
    match ty.times.iter().find(|a| a.name == name) {
        Some(t) => time_to_checker(name, v, t.kind),
        None => Ok(to_checker(
            v,
            ty.attrs
                .iter()
                .find(|a| a.name == name)
                .map_or(0, |a| a.scale),
        )),
    }
}

pub(crate) fn attr_to_stored(ty: &TypeIr, name: &str, v: &Value) -> Result<Value, EngineError> {
    match ty.times.iter().find(|a| a.name == name) {
        Some(t) => time_to_stored(name, v, t.kind),
        None => match ty.attrs.iter().find(|a| a.name == name) {
            Some(a) if a.reference.is_some() => Ok(v.clone()),
            Some(a) => to_stored(name, v, a.scale),
            None => to_stored(name, v, 0),
        },
    }
}

pub(crate) fn param_to_checker(
    action: &ActionIr,
    name: &str,
    v: &Value,
) -> Result<Value, EngineError> {
    match action.time_params.iter().find(|p| p.name == name) {
        Some(t) => time_to_checker(name, v, t.kind),
        None => Ok(to_checker(
            v,
            action
                .params
                .iter()
                .find(|p| p.name == name)
                .map_or(0, |p| p.scale),
        )),
    }
}
