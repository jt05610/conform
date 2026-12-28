//! JSON documents for events, objects and violations.

use super::ids::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

fn is_none<T>(o: &Option<T>) -> bool {
    o.is_none()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRecord {
    pub id: ObjectId,
    pub object_type: ObjectTypeName,
    #[serde(default)]
    pub attributes: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    #[serde(default)]
    pub sequence: u64,
    pub activity: String,
    pub objects: BTreeMap<ArcVariableName, ObjectSet>,
    #[serde(default)]
    pub attributes: BTreeMap<String, Value>,
    pub time: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "is_none")]
    pub expected: Option<Value>,
    #[serde(default, skip_serializing_if = "is_none")]
    pub observed: Option<Value>,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(step) = &self.activity {
            write!(f, "{step}: ")?;
        }
        f.write_str(&self.message)
    }
}
