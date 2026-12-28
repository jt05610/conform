//! A model with several command services: actions are `<Service>.<rpc>`, the log names them by activity, and two
//! actions may not share an activity.
mod common;
use common::*;
use conform_proto::front;

/// The fixtures live with the engine's; read at run time, where Bazel supplies them as data.
fn fixture(name: &str) -> String {
    let p = format!(
        "{}/../conform-engine/tests/fixtures/many_services/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

fn codes(shipments: &str) -> Vec<&'static str> {
    let (ds, cel) = compile_srcs(
        "many",
        &[
            ("orders.proto", &fixture("orders.proto")),
            ("shipments.proto", shipments),
        ],
    );
    let a = front::analyze(&ds, &cel);
    a.diagnostics
        .iter()
        .filter(|d| d.severity == conform_proto::Severity::Error)
        .map(|d| d.code)
        .collect()
}

#[test]
fn two_services_are_one_net_with_qualified_ids_and_activity_names() {
    let (ds, cel) = compile_srcs(
        "many",
        &[
            ("orders.proto", &fixture("orders.proto")),
            ("shipments.proto", &fixture("shipments.proto")),
        ],
    );
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let mut t: Vec<_> = c
        .model
        .transitions
        .iter()
        .map(|t| (t.id.as_str(), t.activity.as_str()))
        .collect();
    t.sort();
    assert_eq!(
        t,
        [
            ("Orders.Complete", "Complete"),
            ("Orders.Create", "Create"),
            ("Shipments.Create", "CreateShipment"),
            ("Shipments.Send", "Send"),
        ]
    );
}

#[test]
fn two_actions_with_one_activity_are_an_error() {
    let clash = fixture("shipments.proto").replace("activity: \"CreateShipment\" ", "");
    assert_eq!(codes(&clash), ["duplicate_name"]);
    assert!(codes(&fixture("shipments.proto")).is_empty());
}
