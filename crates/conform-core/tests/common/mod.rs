//! Shared helpers for the checker tests: two invented domains (Ticket/Agent and Widget/Gadget) stored as
//! normalized-model JSON, plus binding helpers.
#![allow(dead_code)]

use conform_core::contracts::*;
use std::collections::BTreeMap;

pub fn ticket_model() -> NormalizedModel {
    NormalizedModel::from_json_str(include_str!("../fixtures/ticket.json")).expect("ticket model")
}

pub fn widget_model() -> NormalizedModel {
    NormalizedModel::from_json_str(include_str!("../fixtures/widget.json")).expect("widget model")
}

pub fn order_model() -> NormalizedModel {
    NormalizedModel::from_json_str(include_str!("../fixtures/order.json")).expect("order model")
}

pub fn set(ids: &[&str]) -> ObjectSet {
    ids.iter().map(|s| s.to_string()).collect()
}

pub fn bind(pairs: &[(&str, &[&str])]) -> BTreeMap<String, ObjectSet> {
    pairs
        .iter()
        .map(|(r, ids)| (r.to_string(), set(ids)))
        .collect()
}

pub fn event(seq: u64, activity: &str, pairs: &[(&str, &[&str])]) -> Event {
    Event {
        id: format!("ev{seq}"),
        sequence: seq,
        activity: activity.into(),
        objects: bind(pairs),
        attributes: BTreeMap::new(),
        time: "2026-01-01T00:00:00Z".into(),
    }
}
