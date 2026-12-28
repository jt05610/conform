//! Two command services in two packages, each with a `Create` rpc, fire in one engine.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError, Model};

fn engine() -> Option<Engine> {
    let (ds, cel) = proto::compile_srcs(
        "many",
        &[
            (
                "orders.proto",
                include_str!("fixtures/many_services/orders.proto"),
            ),
            (
                "shipments.proto",
                include_str!("fixtures/many_services/shipments.proto"),
            ),
        ],
    );
    let dsn = fresh_dsn()?;
    let model = Model::load_unverified(&ds, &cel).unwrap();
    let mut e = Engine::connect_unverified(&dsn, model).unwrap();
    e.migrate().unwrap();
    Some(e)
}

#[test]
fn fires_by_activity_and_logs_the_activity() {
    let Some(mut e) = engine() else { return };
    let o = go(&mut e, "Create", NO);
    let s = go(&mut e, "CreateShipment", NO);
    go(
        &mut e,
        "Complete",
        &[("order", o.created["order"][0].clone())],
    );
    go(
        &mut e,
        "Send",
        &[("shipment", s.created["shipment"][0].clone())],
    );
    let names: Vec<_> = e
        .events(None)
        .unwrap()
        .into_iter()
        .map(|x| x.transition)
        .collect();
    assert_eq!(names, ["Create", "CreateShipment", "Complete", "Send"]);
    assert!(e.replay().unwrap().ok());
    let err = e.fire(&req("Shipments.Create", NO, serde_json::json!({})));
    assert!(matches!(err, Err(EngineError::UnknownTransition(_))));
}
