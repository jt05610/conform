//! `field NAME: decimal(N)` on protobuf int64 fields: exact scaled arithmetic against real Postgres.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::{json, Value};

const LEDGER: &str = include_str!("fixtures/ledger.proto");

fn engine(dsn: &str, src: &str) -> Engine {
    Engine::connect_unverified(dsn, unverified(src).unwrap()).unwrap()
}

fn fire(
    e: &mut Engine,
    t: &str,
    b: &[(&str, &str)],
    request: Value,
) -> Result<String, EngineError> {
    let r = req(t, b, request);
    e.fire(&r).map(|o| {
        o.created
            .values()
            .next()
            .map_or(String::new(), |ids| ids[0].clone())
    })
}

fn open(e: &mut Engine, opening: i64) -> String {
    fire(e, "OpenStock", NO, json!({"key": "s", "opening": opening})).unwrap()
}

fn attrs(e: &mut Engine, id: &str) -> Value {
    e.get_related("Stock", id)
        .unwrap()
        .unwrap()
        .object
        .attributes
}

fn kind(err: &EngineError) -> &str {
    match err {
        EngineError::Rejected(v) => &v.kind,
        e => panic!("not a rejection: {e:?}"),
    }
}

#[test]
fn arithmetic_is_exact_at_the_scale() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, LEDGER);
    e.migrate().unwrap();
    let s = open(&mut e, 1_500_000); // 1.5
    for _ in 0..10 {
        fire(
            &mut e,
            "AddStock",
            &[("stock", s.as_str())],
            json!({"key": "e", "amount": 100_000}),
        )
        .unwrap();
    }
    fire(
        &mut e,
        "RemoveStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 1}),
    )
    .unwrap(); // 0.000001
    let a = attrs(&mut e, &s);
    assert_eq!(a["added"], 1_000_000);
    assert_eq!(a["removed"], 1);
    assert_eq!(a["quantity"], 2_499_999);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn guards_and_invariants_reject_without_writing() {
    let Some(dsn) = fresh_dsn() else { return };
    let src = LEDGER.replace(
        "  State state = 6",
        "  option (buf.validate.message).cel = { id: \"ceiling\" expression: \"this.quantity <= 10500000\" };\n  State state = 6",
    );
    let mut e = engine(&dsn, &src);
    e.migrate().unwrap();
    let s = open(&mut e, 10_000_000);
    let events = |e: &mut Engine| e.get_related("Stock", &s).unwrap().unwrap().object;
    let before = events(&mut e);
    let err = fire(
        &mut e,
        "AddStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 500_001}),
    )
    .unwrap_err();
    assert_eq!(kind(&err), "invariant_violated", "{err:?}");
    let err = fire(
        &mut e,
        "AddStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 0}),
    )
    .unwrap_err();
    assert_eq!(kind(&err), "guard_failed", "{err:?}");
    assert_eq!(events(&mut e), before);
    fire(
        &mut e,
        "AddStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 500_000}),
    )
    .unwrap();
    assert_eq!(attrs(&mut e, &s)["quantity"], 10_500_000);
}

#[test]
fn negative_values_are_allowed_where_the_model_allows_them() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, LEDGER);
    e.migrate().unwrap();
    let s = open(&mut e, -2_000_000); // opens at -2
    fire(
        &mut e,
        "RemoveStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 250_000}),
    )
    .unwrap();
    let a = attrs(&mut e, &s);
    assert_eq!(
        (&a["opening"], &a["quantity"]),
        (&json!(-2_000_000), &json!(-2_250_000))
    );
    fire(
        &mut e,
        "AddStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 2_250_000}),
    )
    .unwrap();
    assert_eq!(attrs(&mut e, &s)["quantity"], 0);
    assert!(e.replay().unwrap().ok());
}

/// Reading under the new scale only: the upgrade itself (firing under the declaration on old objects)
/// needs a verified migration, which the migration tests cover; the engine refuses it until then.
#[test]
fn stored_int64_micros_read_correctly_under_the_declaration_and_firing_needs_a_migration() {
    let Some(dsn) = fresh_dsn() else { return };
    let old_src = LEDGER.replace(" [(conform.field).decimal = 6]", "");
    let mut old = engine(&dsn, &old_src);
    old.migrate().unwrap();
    let s = open(&mut old, 3_000_000);
    fire(
        &mut old,
        "AddStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 1_250_000}),
    )
    .unwrap();
    let before = attrs(&mut old, &s);
    drop(old);

    let mut new = engine(&dsn, LEDGER);
    assert_eq!(attrs(&mut new, &s), before, "same stored representation");
    assert_eq!(before["quantity"], 4_250_000);
    let err = fire(
        &mut new,
        "RemoveStock",
        &[("stock", s.as_str())],
        json!({"key": "e", "amount": 4_250_001}),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::ModelMismatch { .. }), "{err:?}");
    assert_eq!(attrs(&mut new, &s), before);
    // The old events replay under the model that wrote them, from its stored sources.
    let r = new.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    assert_eq!(r.events, 2);
}

#[test]
fn a_sum_that_does_not_fit_the_field_is_refused() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, LEDGER);
    e.migrate().unwrap();
    let s = open(&mut e, i64::MAX);
    let bound = [("stock", s.as_str())];
    let got = fire(&mut e, "AddStock", &bound, json!({"key": "e", "amount": 1}));
    let refused = got.unwrap_err();
    assert_eq!(kind(&refused), "arithmetic_overflow", "{refused:?}");
    assert!(refused.to_string().contains("quantity"), "{refused}");
    assert_eq!(attrs(&mut e, &s)["quantity"], json!(i64::MAX));
}
