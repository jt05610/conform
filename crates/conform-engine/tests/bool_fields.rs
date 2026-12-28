//! `bool` fields end to end: stored as JSON booleans, read by guards and invariants, replayed, and refused when a
//! request sends another JSON type.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::{json, Value};

const DELIVERY: &str = include_str!("fixtures/delivery.proto");

fn setup() -> Option<(Engine, String)> {
    let (mut e, _) = fresh(DELIVERY)?;
    e.migrate().unwrap();
    let out = e.fire(&req("Receive", NO, json!({"name": "a"}))).unwrap();
    let id = out.created["file"][0].clone();
    Some((e, id))
}

fn fire(e: &mut Engine, t: &str, id: &str, request: Value) -> Result<(), EngineError> {
    e.fire(&req(t, &[("file", id)], request)).map(|_| ())
}

fn kind(err: &EngineError) -> &str {
    match err {
        EngineError::Rejected(v) => &v.kind,
        e => panic!("not a rejection: {e:?}"),
    }
}

#[test]
fn bools_are_stored_as_json_booleans_and_replay() {
    let Some((mut e, f)) = setup() else { return };
    let attrs = |e: &mut Engine| {
        e.get_related("File", &f)
            .unwrap()
            .unwrap()
            .object
            .attributes
    };
    let a = attrs(&mut e);
    assert_eq!(
        (&a["picked_up"], &a["archived"], &a["source_removed"]),
        (&json!(false), &json!(false), &json!(false))
    );
    fire(&mut e, "PickUp", &f, json!({})).unwrap();
    fire(&mut e, "Archive", &f, json!({})).unwrap();
    fire(&mut e, "RemoveSource", &f, json!({"removed": true})).unwrap();
    let a = attrs(&mut e);
    assert_eq!(
        (&a["picked_up"], &a["archived"], &a["source_removed"]),
        (&json!(true), &json!(true), &json!(true))
    );
    fire(&mut e, "Finish", &f, json!({})).unwrap();
    assert!(e.replay().unwrap().ok());
}

#[test]
fn guards_read_bools() {
    let Some((mut e, f)) = setup() else { return };
    let err = fire(&mut e, "Archive", &f, json!({})).unwrap_err();
    assert_eq!(kind(&err), "guard_failed", "{err:?}");
    fire(&mut e, "PickUp", &f, json!({})).unwrap();
    let err = fire(&mut e, "PickUp", &f, json!({})).unwrap_err();
    assert_eq!(kind(&err), "guard_failed", "{err:?}");
    let err = fire(&mut e, "Finish", &f, json!({})).unwrap_err();
    assert_eq!(kind(&err), "guard_failed", "{err:?}");
    fire(&mut e, "Archive", &f, json!({})).unwrap();
    fire(&mut e, "RemoveSource", &f, json!({"removed": false})).unwrap();
    let a = e
        .get_related("File", &f)
        .unwrap()
        .unwrap()
        .object
        .attributes;
    assert_eq!(a["source_removed"], json!(false));
}

#[test]
fn a_value_of_the_wrong_json_type_is_refused() {
    let Some((mut e, f)) = setup() else { return };
    fire(&mut e, "PickUp", &f, json!({})).unwrap();
    fire(&mut e, "Archive", &f, json!({})).unwrap();
    let events = |e: &mut Engine| e.events(None).unwrap().len();
    let before = events(&mut e);
    for bad in [json!(1), json!(2), json!("true")] {
        let r = fire(&mut e, "RemoveSource", &f, json!({ "removed": bad }));
        assert!(
            matches!(r, Err(EngineError::Proto(_))),
            "{bad} was not refused as invalid JSON: {r:?}"
        );
    }
    assert_eq!(events(&mut e), before);
    assert_eq!(
        e.get_related("File", &f)
            .unwrap()
            .unwrap()
            .object
            .attributes["source_removed"],
        json!(false)
    );
}
