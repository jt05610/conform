//! `leave_by` of a state: the deadline is a column of the row that put the object in the state.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::Engine;
use serde_json::{json, Value};

const DEADLINE: &str = include_str!("fixtures/deadline.proto");

fn fire(
    e: &mut Engine,
    t: &str,
    id: Option<&str>,
    at: Option<&str>,
    request: Value,
) -> Vec<String> {
    let mut r = match id {
        Some(id) => req(t, &[("order", id)], request),
        None => req(t, NO, request),
    };
    r.occurred_at = at.map(str::to_string);
    e.fire(&r)
        .unwrap()
        .created
        .remove("order")
        .unwrap_or_default()
}

fn place(e: &mut Engine, lead: &str) -> String {
    fire(e, "Place", None, None, json!({"lead_time": lead})).remove(0)
}

fn pay(e: &mut Engine, id: &str, at: &str) {
    fire(e, "Pay", Some(id), Some(at), json!({"order_id": id}));
}

fn ship(e: &mut Engine, id: &str) {
    fire(e, "Ship", Some(id), None, json!({"order_id": id}));
}

fn reschedule(e: &mut Engine, id: &str, at: Option<&str>, lead: &str) {
    fire(
        e,
        "Reschedule",
        Some(id),
        at,
        json!({"order_id": id, "lead_time": lead}),
    );
}

const SECONDS: &str = "to_char(leave_by AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')";

fn rows(c: &mut postgres::Client) -> Vec<(String, Option<String>, Vec<String>)> {
    c.query(
        &format!(
            "SELECT c.state, {}, {CHANGED_FIELDS} FROM {CHANGES} ORDER BY c.event_id",
            SECONDS.replace("leave_by", "c.leave_by")
        ),
        &[],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

#[test]
fn entering_the_state_and_updating_an_attribute_write_the_deadline() {
    let Some((mut e, mut c)) = fresh(DEADLINE) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    reschedule(&mut e, &id, Some("2099-01-01T10:30:00Z"), "7200s");
    ship(&mut e, &id);
    let r = rows(&mut c);
    assert_eq!(
        r.iter()
            .map(|(s, d, _)| (s.as_str(), d.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("placed", None),
            ("paid", Some("2099-01-01T11:00:00Z")),
            ("paid", Some("2099-01-01T12:00:00Z")),
            ("shipped", None),
        ]
    );
    assert!(r[1].2.contains(&"leave_by".to_string()) && r[1].2.contains(&"state".to_string()));
    assert!(r[2].2.contains(&"leave_by".to_string()) && r[2].2.contains(&"lead_time".to_string()));
    assert!(
        r[3].2.contains(&"leave_by".to_string()),
        "leaving clears the deadline: {:?}",
        r[3]
    );
    let out = e.replay().unwrap();
    assert!(out.ok(), "{:?} {:?}", out.violations, out.mismatches);
}

#[test]
fn event_time_sets_a_timestamp_attribute() {
    let Some((mut e, _c)) = fresh(DEADLINE) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00.250+02:00");
    let a = e
        .get_related("Order", &id)
        .unwrap()
        .unwrap()
        .object
        .attributes;
    assert_eq!(a["since"], json!("2099-01-01T08:00:00.250Z"));
    assert_eq!(a["lead_time"], json!("3600s"));
}

#[test]
fn replay_checks_the_deadline() {
    let Some((mut e, mut c)) = fresh(DEADLINE) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    assert!(e.replay().unwrap().ok());
    c.batch_execute(
        "ALTER TABLE object_change DISABLE TRIGGER conform_append_only;
         UPDATE object_change SET leave_by = leave_by + interval '1 minute' WHERE state = 'paid';
         ALTER TABLE object_change ENABLE TRIGGER conform_append_only;",
    )
    .unwrap();
    let out = e.replay().unwrap();
    assert!(
        out.mismatches.iter().any(|m| m.contains("deadline")),
        "{:?}",
        out.mismatches
    );
}

#[test]
fn passive_deadline_writes_no_timers_or_expired_rows() {
    let Some((mut e, mut c)) = fresh(DEADLINE) else {
        return;
    };
    e.migrate().unwrap();
    let tables: Vec<String> = c
        .query(
            "SELECT table_name::text FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' ORDER BY 1",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        tables,
        [
            "call",
            "call_object",
            "event",
            "event_emitted",
            "event_object",
            "expired",
            "incoming",
            "log_head",
            "model",
            "object",
            "object_change",
            "object_object",
            "object_value",
            "received",
            "schema_version",
            "service",
            "timers"
        ]
    );
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    let timers: i64 = c
        .query_one("SELECT count(*) FROM timers", &[])
        .unwrap()
        .get(0);
    let expired: i64 = c
        .query_one("SELECT count(*) FROM expired", &[])
        .unwrap()
        .get(0);
    assert_eq!((timers, expired), (0, 0));
}
