//! External ids: engine-allocated and caller-supplied, duplicates and unknown ids refused, and the reads, views and
//! replay all speaking in external ids.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::EngineError;
use serde_json::json;

fn kind(r: Result<conform_engine::FireOutcome, EngineError>) -> String {
    match r {
        Err(EngineError::Rejected(v)) => v.kind,
        other => panic!("not a rejection: {other:?}"),
    }
}

#[test]
fn the_engine_allocates_ids_for_a_response_field() {
    let Some((mut e, mut c)) = fresh(MULT) else {
        return;
    };
    e.migrate().unwrap();
    let b = go(&mut e, "MakeB", NO).created["b"][0].clone();
    assert!(uuid::Uuid::parse_str(&b).is_ok(), "{b}");
    assert_eq!(e.get_related("B", &b).unwrap().unwrap().object.id, b);
    assert!(e.get_related("A", &b).unwrap().is_none());
    let seen: String = c
        .query_one("SELECT id FROM object_current", &[])
        .unwrap()
        .get(0);
    assert_eq!(seen, b);
}

#[test]
fn the_caller_supplies_ids_for_a_request_field() {
    let Some((mut e, _c)) = fresh(&supplied()) else {
        return;
    };
    e.migrate().unwrap();
    let out = e.fire(&req("MakeB", NO, json!({"b_id": "B-100"}))).unwrap();
    assert_eq!(out.created["b"], ["B-100"]);
    assert_eq!(
        e.get_related("B", "B-100").unwrap().unwrap().object.state,
        "s"
    );
    let a = go(&mut e, "MakeA", &[("b", "B-100")]).created["a"][0].clone();
    let made = e.get_related("A", &a).unwrap().unwrap().object;
    assert_eq!(made.attributes["b_id"], "B-100");
    let events = e.events(None).unwrap();
    assert_eq!(events[1].bindings["b"], ["B-100"]);
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn a_retried_firing_returns_the_supplied_ids() {
    let Some((mut e, _c)) = fresh(&supplied()) else {
        return;
    };
    e.migrate().unwrap();
    let r = req("MakeB", NO, json!({"b_id": "B-7"}));
    let first = e.fire(&r).unwrap();
    let again = e.fire(&r).unwrap();
    assert!(again.deduplicated);
    assert_eq!(again.created, first.created);
    assert_eq!(again.created["b"], ["B-7"]);
}

#[test]
fn a_duplicate_supplied_id_is_refused_and_writes_nothing() {
    let Some((mut e, mut c)) = fresh(&supplied()) else {
        return;
    };
    e.migrate().unwrap();
    e.fire(&req("MakeB", NO, json!({"b_id": "B-1"}))).unwrap();
    let before = counts(&mut c);
    let r = e.fire(&req("MakeB", NO, json!({"b_id": "B-1"})));
    assert_eq!(kind(r), "duplicate_object");
    assert_eq!(counts(&mut c), before);
    e.fire(&req("MakeB", NO, json!({"b_id": "B-2"}))).unwrap();
}

#[test]
fn a_supplied_id_is_required() {
    let Some((mut e, mut c)) = fresh(&supplied()) else {
        return;
    };
    e.migrate().unwrap();
    let before = counts(&mut c);
    for request in [json!({}), json!({"b_id": ""})] {
        let r = e.fire(&req("MakeB", NO, request));
        assert!(matches!(r, Err(EngineError::BadValue { .. })), "{r:?}");
    }
    assert_eq!(counts(&mut c), before);
}

#[test]
fn an_unknown_id_is_refused_and_writes_nothing() {
    let Some((mut e, mut c)) = fresh(MULT) else {
        return;
    };
    e.migrate().unwrap();
    let b = go(&mut e, "MakeB", NO).created["b"][0].clone();
    let before = counts(&mut c);
    let r = e.fire(&req("MakeA", &[("b", "no-such-id")], json!({})));
    assert_eq!(kind(r), "unknown_object");
    let a = go(&mut e, "MakeA", &[("b", &b)]).created["a"][0].clone();
    let before_wrong_type = counts(&mut c);
    let r = e.fire(&req("MakeA", &[("b", &a)], json!({})));
    assert_eq!(kind(r), "unknown_object");
    assert_ne!(before, before_wrong_type);
    assert_eq!(counts(&mut c), before_wrong_type);
}

#[test]
fn violation_messages_name_objects_by_external_id() {
    let Some((mut e, _c)) = fresh(MULT) else {
        return;
    };
    e.migrate().unwrap();
    let b = go(&mut e, "MakeB", NO).created["b"][0].clone();
    go(&mut e, "RetireB", &[("b", &b)]);
    let r = e.fire(&req("MakeA", &[("b", &b)], json!({})));
    match r {
        Err(EngineError::Rejected(v)) => {
            assert!(v.message.contains(&b), "{}", v.message);
        }
        other => panic!("{other:?}"),
    }
}
