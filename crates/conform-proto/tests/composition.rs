//! Recursive composition: a three-level shop (leaves orders, shipments and billing; the composite fulfilment of the
//! first two; the top composite shop of fulfilment and billing) and one failing example per lint rule.
mod common;
use common::*;
use conform_proto::ir::{Expr, IdSource, Ir, ModuleKind, Operand, Term};
use conform_proto::{front, Severity};

const FILES: [(&str, &str); 5] = [
    (
        "orders.proto",
        include_str!("fixtures/composition/orders.proto"),
    ),
    (
        "shipments.proto",
        include_str!("fixtures/composition/shipments.proto"),
    ),
    (
        "billing.proto",
        include_str!("fixtures/composition/billing.proto"),
    ),
    (
        "fulfilment.proto",
        include_str!("fixtures/composition/fulfilment.proto"),
    ),
    (
        "shop.proto",
        include_str!("fixtures/composition/shop.proto"),
    ),
];

fn analyze(edits: &[(&str, &str, &str)], skip: &[&str]) -> conform_proto::Analysis {
    let srcs: Vec<(&str, String)> = FILES
        .iter()
        .filter(|(f, _)| !skip.contains(f))
        .map(|(f, src)| {
            let mut s = src.to_string();
            for (file, from, to) in edits {
                if file == f {
                    assert!(s.contains(from), "{f} has no `{from}`");
                    s = s.replace(from, to);
                }
            }
            (*f, s)
        })
        .collect();
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (ds, cel) = compile_srcs("shop", &srcs);
    front::analyze(&ds, &cel)
}

fn codes(a: &conform_proto::Analysis, severity: Severity) -> Vec<&'static str> {
    a.diagnostics
        .iter()
        .filter(|d| d.severity == severity)
        .map(|d| d.code)
        .collect()
}

fn errors(edits: &[(&str, &str, &str)], skip: &[&str]) -> Vec<&'static str> {
    codes(&analyze(edits, skip), Severity::Error)
}

fn shop() -> Ir {
    let a = analyze(&[], &[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    a.ir.unwrap()
}

fn names(ir: &Ir, actions: &[usize]) -> Vec<String> {
    let mut n: Vec<_> = actions
        .iter()
        .map(|&a| ir.actions[a].name.clone())
        .collect();
    n.sort();
    n
}

fn tops(ir: &Ir) -> Vec<&str> {
    ir.roots()
        .into_iter()
        .map(|i| ir.modules[i].package.as_str())
        .collect()
}

fn module(ir: &Ir, package: &str) -> usize {
    ir.modules
        .iter()
        .position(|m| m.package == package)
        .unwrap()
}

#[test]
fn the_tree_flattens_to_one_model_and_forwards_add_no_transitions() {
    let ir = shop();
    let kind = |p: &str| ir.modules[module(&ir, p)].kind;
    assert_eq!(kind("orders.v1"), ModuleKind::Leaf);
    assert_eq!(kind("fulfilment.v1"), ModuleKind::Composite);
    assert_eq!(kind("shop.v1"), ModuleKind::Composite);
    assert_eq!(tops(&ir), ["shop.v1"]);
    // fulfilment and billing are below shop; orders and shipments are below fulfilment only,
    // though shop imports their files to name request types.
    let children = |p: &str| {
        let mut c: Vec<_> = ir.modules[module(&ir, p)]
            .children
            .iter()
            .map(|&c| ir.modules[c].package.as_str())
            .collect();
        c.sort();
        c
    };
    assert_eq!(children("shop.v1"), ["billing.v1", "fulfilment.v1"]);
    assert_eq!(children("fulfilment.v1"), ["orders.v1", "shipments.v1"]);
    assert_eq!(
        names(&ir, &(0..ir.actions.len()).collect::<Vec<_>>()),
        [
            "Billing.Pay",
            "Billing.Raise",
            "Orders.Place",
            "Shipments.Dispatch",
            "Shipments.Schedule"
        ]
    );
    let forwards: usize = ir.modules.iter().map(|m| m.commands.len()).sum();
    assert_eq!(forwards, 5);
    let (ds, cel) = compile_srcs("shop", &FILES);
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    assert_eq!(c.model.transitions.len(), 5);
    assert_eq!(ir.types.len(), 3);
    assert!(ir
        .modules
        .iter()
        .filter(|m| m.kind == ModuleKind::Composite)
        .all(|m| m.types.is_empty() && m.actions.is_empty()));
}

#[test]
fn exposed_rpcs_at_each_root() {
    let ir = shop();
    let exposed = |p: &str| names(&ir, &ir.exposed(module(&ir, p)));
    assert_eq!(
        exposed("shop.v1"),
        ["Billing.Pay", "Orders.Place", "Shipments.Dispatch"]
    );
    assert_eq!(
        exposed("fulfilment.v1"),
        ["Orders.Place", "Shipments.Dispatch"]
    );
    assert_eq!(
        exposed("shipments.v1"),
        ["Shipments.Dispatch", "Shipments.Schedule"]
    );
    assert_eq!(exposed("billing.v1"), ["Billing.Pay", "Billing.Raise"]);
}

#[test]
fn channels_join_the_emitting_action_to_the_receiving_one_through_republished_outputs() {
    let ir = shop();
    assert_eq!(ir.channels.len(), 2);
    let ch = |to: &str| {
        ir.channels
            .iter()
            .find(|c| c.receivers.iter().any(|r| ir.actions[r.to].name == to))
            .unwrap()
    };
    let emitted_by = |message: &str| -> Vec<String> {
        ir.actions
            .iter()
            .filter(|a| a.emits.iter().any(|e| e.message == message))
            .map(|a| a.name.clone())
            .collect()
    };
    let sched = ch("Shipments.Schedule");
    assert_eq!(ir.modules[sched.module].package, "fulfilment.v1");
    assert_eq!(sched.message, "orders.v1.OrderPlaced");
    assert_eq!(emitted_by(&sched.message), ["Orders.Place"]);
    assert_eq!(
        sched.receivers[0].map,
        // `shipment_id` is an id, which carries no state; only the numeric `weight` is mapped.
        [(
            "weight".to_string(),
            Expr {
                terms: vec![Term {
                    negative: false,
                    operand: Operand::Param {
                        name: "weight".into()
                    }
                }]
            }
        )]
    );
    // shop's channel names fulfilment's republished message; the IR ends at the emitted one.
    let raise = ch("Billing.Raise");
    assert_eq!(ir.modules[raise.module].package, "shop.v1");
    assert_eq!(raise.message, "shipments.v1.ShipmentSent");
    assert_eq!(emitted_by(&raise.message), ["Shipments.Dispatch"]);
    let emit = &ir
        .actions
        .iter()
        .find(|a| a.name == "Shipments.Dispatch")
        .unwrap()
        .emits[0];
    assert!(emit.set.is_empty());
}

#[test]
fn a_module_can_be_the_root_alone() {
    let a = analyze(&[], &["shop.proto", "billing.proto"]);
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    assert_eq!(tops(&ir), ["fulfilment.v1"]);
}

#[test]
fn a_forward_matches_its_targets_types() {
    let e = errors(
        &[(
            "fulfilment.proto",
            "returns (shipments.v1.DispatchResponse)",
            "returns (orders.v1.PlaceResponse)",
        )],
        &["shop.proto", "billing.proto"],
    );
    assert_eq!(e, ["forward_type_mismatch"]);
}

#[test]
fn a_forward_targets_a_module_below() {
    let e = errors(
        &[(
            "shop.proto",
            "billing.v1.Billing.Pay",
            "billing.v1.Billing.Nope",
        )],
        &[],
    );
    assert_eq!(e, ["unknown_rpc"]);
    // orders is below fulfilment, so wiring it from shop too puts it below two modules.
    let e = errors(
        &[(
            "shop.proto",
            "\"fulfilment.v1.Fulfilment.PlaceOrder\"",
            "\"orders.v1.Orders.Place\"",
        )],
        &[],
    );
    assert!(e.contains(&"duplicate_name"), "{e:?}");
}

#[test]
fn two_rpcs_forwarding_to_one_target_are_an_error() {
    let more = "rpc Again(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse) {
      option (conform.method).forward = \"shipments.v1.Shipments.Dispatch\";
    }";
    let e = errors(
        &[("fulfilment.proto", "// MORE_RPCS", more)],
        &["shop.proto", "billing.proto"],
    );
    assert_eq!(e, ["duplicate_name"]);
}

#[test]
fn an_rpc_is_never_both_wired_and_forwarded() {
    let more =
        "rpc Schedule(shipments.v1.ScheduleRequest) returns (shipments.v1.ScheduleResponse) {
      option (conform.method).forward = \"shipments.v1.Shipments.Schedule\";
    }";
    assert_eq!(
        errors(
            &[("fulfilment.proto", "// MORE_RPCS", more)],
            &["shop.proto", "billing.proto"]
        ),
        ["wired_and_forwarded"]
    );
}

#[test]
fn an_rpc_neither_wired_nor_forwarded_is_exposed() {
    let pay = "  rpc Pay(billing.v1.PayRequest) returns (billing.v1.PayResponse) {
    option (conform.method).forward = \"billing.v1.Billing.Pay\";
  }\n";
    let a = analyze(&[("shop.proto", pay, "")], &[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    let shop = &ir.modules[module(&ir, "shop.v1")];
    assert!(shop.commands.iter().any(|c| c.name() == "Pay"));
}

#[test]
fn every_output_is_consumed_or_republished() {
    let republish = "message InvoicePaid {
  option (conform.message).from = \"billing.v1.InvoicePaid\";
  string invoice_id = 1;
}";
    assert_eq!(
        errors(&[("shop.proto", republish, "")], &[]),
        ["output_unused"]
    );
    let e = errors(
        &[(
            "shop.proto",
            "\"billing.v1.InvoicePaid\"",
            "\"billing.v1.Nope\"",
        )],
        &[],
    );
    assert!(e.contains(&"unknown_output"), "{e:?}");
}

#[test]
fn a_composite_rpc_must_forward() {
    let more = "rpc Bare(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse);";
    let e = errors(
        &[("fulfilment.proto", "// MORE_RPCS", more)],
        &["shop.proto", "billing.proto"],
    );
    assert_eq!(e, ["rpc_without_action"]);
}

#[test]
fn emitted_fields_type_check() {
    let skip = [
        "fulfilment.proto",
        "shop.proto",
        "billing.proto",
        "shipments.proto",
    ];
    let e = errors(
        &[("orders.proto", "order_id: request.order_id", "order_id: 1")],
        &skip,
    );
    assert_eq!(e, ["cel_type"]);
    let e = errors(
        &[("orders.proto", "orders.v1.OrderPlaced{", "orders.v1.Nope{")],
        &skip,
    );
    assert!(e.contains(&"cel_type"), "{e:?}");
}

#[test]
fn arcs_touch_only_their_modules_objects() {
    let e = errors(
        &[
            (
                "shipments.proto",
                "import \"conform/options.proto\";",
                "import \"conform/options.proto\";\nimport \"orders.proto\";",
            ),
            (
                "shipments.proto",
                "input: \"Shipment.SCHEDULED\"\n      output: \"Shipment.SENT\"",
                "input: \"orders.v1.Order.PLACED(shipment)\"\n      output: \"orders.v1.Order.PLACED(shipment)\"",
            ),
        ],
        &["fulfilment.proto", "shop.proto", "billing.proto"],
    );
    assert!(e.contains(&"not_an_interface"), "{e:?}");
}

#[test]
fn two_object_types_with_one_name_are_an_error() {
    let leaf = |package: &str, service: &str| {
        format!(
            r#"syntax = "proto3";
package {package};
import "conform/options.proto";
message Item {{
  enum State {{ UNSPECIFIED = 0; NEW = 1 [(conform.state).terminal = true]; }}
  State state = 1;
}}
service {service} {{
  rpc Add{service}(AddRequest) returns (AddResponse) {{
    option (conform.method).action = {{ output: "Item.NEW" }};
  }}
}}
message AddRequest {{ string item_id = 1; }}
message AddResponse {{}}
"#
        )
    };
    let (a, b) = (leaf("a.v1", "A"), leaf("b.v1", "B"));
    let (ds, cel) = compile_srcs("items", &[("a.proto", &a), ("b.proto", &b)]);
    let a = front::analyze(&ds, &cel);
    let e: Vec<_> = a
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code)
        .collect();
    assert!(e.contains(&"duplicate_name"), "{e:?}");
}

fn channels(ir: &conform_proto::ir::Ir) -> Vec<(String, Vec<&str>)> {
    ir.channels
        .iter()
        .map(|c| {
            let to = c.receivers.iter().map(|r| ir.actions[r.to].name.as_str());
            (c.name(ir), to.collect())
        })
        .collect()
}

#[test]
fn a_channel_is_named_by_its_page_and_the_message_supplies_the_request() {
    let (ds, cel) = compile_srcs("shop", &FILES);
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let names: Vec<String> = channels(&c.ir).into_iter().map(|(n, _)| n).collect();
    for p in [
        "fulfilment.v1/OrderPlaced->Shipments.Schedule",
        "shop.v1/ShipmentSent->Billing.Raise",
    ] {
        assert!(names.iter().any(|x| x == p), "{p} in {names:?}");
    }
    let schedule =
        c.ir.channels
            .iter()
            .flat_map(|c| &c.receivers)
            .find(|r| c.ir.actions[r.to].name == "Shipments.Schedule")
            .unwrap();
    assert!(
        schedule.map.iter().any(|(param, _)| param == "weight"),
        "{:?}",
        schedule.map
    );
}

fn two_receivers() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            "shipments.proto",
            "  rpc Dispatch(",
            "  rpc Discard(ScheduleRequest) returns (ScheduleResponse) {
    option (conform.method).action = {
      output: \"Shipment.SCHEDULED\"
      set: { field: \"shipment.weight\" to: \"0\" }
    };
  }
  rpc Dispatch(",
        ),
        (
            "fulfilment.proto",
            "to: \"shipments.v1.Shipments.Schedule\"",
            "to: [\"shipments.v1.Shipments.Schedule\", \"shipments.v1.Shipments.Discard\"]",
        ),
    ]
}

#[test]
fn a_republished_output_cannot_change_the_emitted_payload_shape() {
    let analysis = analyze(
        &[(
            "shop.proto",
            "string invoice_id = 1;",
            "string different_field = 1;",
        )],
        &[],
    );
    assert!(
        analysis.has_errors(),
        "an adapter must not receive a leaf payload under an incompatible published schema"
    );
}

#[test]
fn a_republished_output_cannot_change_reference_semantics() {
    let analysis = analyze(
        &[(
            "shop.proto",
            "string invoice_id = 1;",
            "string invoice_id = 1 [(conform.field).reference = \"billing.v1.Invoice\"];",
        )],
        &[],
    );
    assert!(
        analysis.has_errors(),
        "republishing must not change the meaning of an emitted id"
    );
}

#[test]
fn a_channel_cannot_choose_between_receivers_in_different_leaves() {
    let a = analyze(
        &[(
            "shop.proto",
            r#"to: "billing.v1.Billing.Raise""#,
            r#"to: ["billing.v1.Billing.Raise", "fulfilment.v1.Fulfilment.PlaceOrder"]"#,
        )],
        &[],
    );
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.code == "bad_option"
                && d.render_files(&a.files).contains("must be in one part")),
        "{:#?}",
        a.diagnostics
    );
}

#[test]
fn a_channel_with_a_deadline_says_when_and_who_takes_the_message_then() {
    let with = |by: &str| {
        let mut edits = two_receivers();
        let to = "to: \"shipments.v1.Shipments.Schedule\"";
        let late = format!("{to}\n  {by}on_leave_by: \"shipments.v1.Shipments.Discard\"");
        edits[1].2 = Box::leak(late.into_boxed_str());
        analyze(&edits, &[])
    };
    let a = with("leave_by: \"event.time + duration('90m')\"\n  ");
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    let c = (ir.channels.iter())
        .find(|c| c.receivers.len() == 2)
        .expect("the channel");
    assert_eq!(c.leave_after_ms, Some(90 * 60 * 1000));
    let late: Vec<bool> = c.receivers.iter().map(|r| r.late).collect();
    assert_eq!(late, [false, true]);
    assert_eq!(c.last_resort().count(), 1);
    let wired = conform_proto::wiring::Wiring::from_ir(&ir);
    assert!(wired
        .channels
        .iter()
        .any(|c| c.leave_after_ms == Some(5_400_000) && c.receivers[1].late));

    for (by, why) in [
        ("", "go together"),
        (
            "leave_by: \"event.time - duration('1s')\"\n  ",
            "not later than the sending",
        ),
        ("leave_by: \"event.time\"\n  ", "not later than the sending"),
    ] {
        let a = with(by);
        assert!(
            (a.diagnostics.iter()).any(|d| d.code == "bad_option" && d.message.contains(why)),
            "{why}: {:#?}",
            a.diagnostics
        );
    }
}

#[test]
fn a_channel_has_several_receivers_and_each_is_wired() {
    let a = analyze(&two_receivers(), &[]);
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    assert_eq!(ir.channels.len(), 2);
    let c = ir
        .channels
        .iter()
        .find(|c| c.receivers.len() == 2)
        .expect("one channel with two receivers");
    let to: Vec<&str> = c
        .receivers
        .iter()
        .map(|r| ir.actions[r.to].name.as_str())
        .collect();
    assert_eq!(to, ["Shipments.Schedule", "Shipments.Discard"]);
    assert_eq!(c.receivers[0].map.len(), 1);
    assert_eq!(c.receivers[1].map.len(), 1);
    let mut twice = two_receivers();
    twice.push((
        "fulfilment.proto",
        "service Fulfilment {",
        "option (conform.file).channel = {
  from: \"orders.v1.OrderPlaced\"
  to: \"shipments.v1.Shipments.Discard\"
};
service Fulfilment {",
    ));
    assert_eq!(errors(&twice, &[]), ["duplicate_name"]);
}

#[test]
fn a_receiver_sets_every_request_field_its_action_reads() {
    let e = errors(
        &[
            ("orders.proto", "  int64 weight = 2;\n", ""),
            ("orders.proto", ", weight: 1}", "}"),
        ],
        &[],
    );
    assert_eq!(e, ["unset_message_field"]);
}

#[test]
fn a_channel_with_two_receivers_is_one_channel() {
    let srcs: Vec<(String, String)> = FILES
        .iter()
        .map(|(f, s)| {
            let mut s = s.to_string();
            for (file, from, to) in two_receivers() {
                if file == *f {
                    s = s.replace(from, to);
                }
            }
            (f.to_string(), s)
        })
        .collect();
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    let (ds, cel) = compile_srcs("shop", &srcs);
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let place = "fulfilment.v1/OrderPlaced->Shipments.Schedule,Shipments.Discard";
    let found: Vec<_> = channels(&c.ir)
        .into_iter()
        .filter(|(name, _)| name == place)
        .collect();
    assert_eq!(found.len(), 1, "{:?}", channels(&c.ir));
    let mut to = found[0].1.clone();
    to.sort();
    assert_eq!(to, ["Shipments.Discard", "Shipments.Schedule"]);
}

const REFS: [(&str, &str); 3] = [
    (
        "orders.proto",
        include_str!("fixtures/composition_refs/orders.proto"),
    ),
    (
        "shipments.proto",
        include_str!("fixtures/composition_refs/shipments.proto"),
    ),
    (
        "fulfilment.proto",
        include_str!("fixtures/composition_refs/fulfilment.proto"),
    ),
];

fn refs(edits: &[(&str, &str, &str)]) -> conform_proto::Analysis {
    let srcs: Vec<(&str, String)> = REFS
        .iter()
        .map(|(f, src)| {
            let mut s = src.to_string();
            for (file, from, to) in edits {
                if file == f {
                    assert!(s.contains(from), "{f} has no `{from}`");
                    s = s.replace(from, to);
                }
            }
            (*f, s)
        })
        .collect();
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (ds, cel) = compile_srcs("refs", &srcs);
    front::analyze(&ds, &cel)
}

fn ref_errors(edits: &[(&str, &str, &str)]) -> Vec<&'static str> {
    codes(&refs(edits), Severity::Error)
}

#[test]
fn references_and_ids_in_messages_resolve() {
    let a = refs(&[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    let ty = |n: &str| ir.type_index(n).unwrap();
    let act = |n: &str| ir.actions.iter().position(|a| a.name == n).unwrap();
    let order = &ir.types[ty("Shipment")].attrs[0];
    assert_eq!(
        (order.name.as_str(), order.reference),
        ("order_id", Some(ty("Order")))
    );
    let schedule = &ir.actions[act("Shipments.Schedule")];
    assert_eq!(schedule.params[0].reference, Some(ty("Order")));
    let place = &ir.actions[act("Orders.Place")].emits[0];
    assert_eq!(place.ids, [("order_id".to_string(), IdSource::Arc(0))]);
    let sent = &ir.actions[act("Shipments.Dispatch")].emits[0];
    assert_eq!(
        sent.ids,
        [(
            "order_id".to_string(),
            IdSource::Attr {
                arc: 0,
                attribute: "order_id".into()
            }
        )]
    );
    let ch = |to: &str| {
        ir.channels
            .iter()
            .find(|c| ir.actions[c.receivers[0].to].name == to)
            .unwrap()
    };
    assert_eq!(
        ch("Orders.Ship").receivers[0].arcs,
        [(0, "order_id".to_string())]
    );
    assert!(ch("Orders.Ship").receivers[0].map.is_empty());
    assert_eq!(ch("Shipments.Schedule").receivers[0].map[0].0, "order_id");
    assert_eq!(ch("Shipments.Schedule").fields(), ["order_id"]);
    assert!(ir.invariants.is_empty());
}

#[test]
fn a_module_alone_has_the_types_that_it_refers_to() {
    let a = refs(&[]);
    let ir = a.ir.unwrap();
    let module = |p: &str| ir.modules.iter().position(|m| m.package == p).unwrap();
    let leaf = ir.subtree(module("shipments.v1"));
    let order = &leaf.types[leaf.type_index("Order").unwrap()];
    assert!(order.attrs.is_empty());
    let shipment = &leaf.types[leaf.type_index("Shipment").unwrap()];
    assert_eq!(shipment.attrs[0].reference, leaf.type_index("Order"));
    assert!(leaf.channels.is_empty());
}

#[test]
fn references_are_checked() {
    let on = "string order_id = 2 [(conform.field).reference = \"orders.v1.Order\"];";
    let e = ref_errors(&[(
        "shipments.proto",
        on,
        "string order_id = 2 [(conform.field).reference = \"orders.v1.Nope\"];",
    )]);
    assert!(e.contains(&"unknown_type"), "{e:?}");
    let e = ref_errors(&[(
        "shipments.proto",
        on,
        "int64 order_id = 2 [(conform.field).reference = \"orders.v1.Order\"];",
    )]);
    assert!(e.contains(&"bad_option"), "{e:?}");
    let from = "string order_id = 2 [(conform.field).reference = \"orders.v1.Order\"];\n}\nmessage ScheduleResponse";
    let text = "string order_id = 2;\n}\nmessage ScheduleResponse";
    assert!(ref_errors(&[("shipments.proto", from, text)]).contains(&"cel_type"));
}

#[test]
fn ids_in_messages_are_checked() {
    let e = ref_errors(&[(
        "shipments.proto",
        "message ShipmentSent {\n  string order_id = 1 [(conform.field).reference = \"orders.v1.Order\"];",
        "message ShipmentSent {\n  string order_id = 1 [(conform.field).reference = \"shipments.v1.Shipment\"];",
    )]);
    assert_eq!(e, ["cel_type", "cel_type"]);
}

fn with_shipment_timeout() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            "shipments.proto",
            "import \"conform/options.proto\";",
            "import \"conform/options.proto\";\nimport \"google/protobuf/timestamp.proto\";",
        ),
        (
            "shipments.proto",
            "    SCHEDULED = 1;\n    SENT = 2 [(conform.state).terminal = true];",
            "    SCHEDULED = 1 [(conform.state) = { leave_by: \"this.since\" on_leave_by: \"Shipments.Expire\" }];\n    SENT = 2 [(conform.state).terminal = true];\n    EXPIRED = 3 [(conform.state).terminal = true];",
        ),
        (
            "shipments.proto",
            "  int64 weight = 2;",
            "  int64 weight = 2;\n  google.protobuf.Timestamp since = 3;",
        ),
        (
            "shipments.proto",
            "set: { field: \"shipment.weight\"",
            "set: { field: \"shipment.since\" to: \"event.time\" } set: { field: \"shipment.weight\"",
        ),
        (
            "shipments.proto",
            "  rpc Dispatch(",
            "  rpc Expire(DispatchRequest) returns (DispatchResponse) {\n    option (conform.method).action = { input: \"Shipment.SCHEDULED\" output: \"Shipment.EXPIRED\" };\n  }\n  rpc Dispatch(",
        ),
    ]
}

#[test]
fn timeout_rpcs_in_composites_do_not_warn_and_are_preserved_in_subtrees() {
    let a = analyze(&with_shipment_timeout(), &[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();

    for pkg in ["shipments.v1", "fulfilment.v1", "shop.v1"] {
        let exp = names(&ir, &ir.exposed(module(&ir, pkg)));
        assert!(
            !exp.iter().any(|n| n == "Shipments.Expire"),
            "{pkg}: {exp:?}"
        );
    }

    let sub = ir.subtree(module(&ir, "fulfilment.v1"));
    assert!(sub.actions.iter().any(|a| a.name == "Shipments.Expire"));
    let shipment = &sub.types[sub.type_index("Shipment").unwrap()];
    let scheduled = shipment
        .states
        .iter()
        .find(|s| s.name == "scheduled")
        .unwrap();
    assert_eq!(scheduled.on_leave_by.len(), 1);
    assert_eq!(
        sub.actions[scheduled.on_leave_by[0]].name,
        "Shipments.Expire"
    );
    conform_proto::lower::lower(&sub)
        .validate()
        .unwrap_or_else(|e| panic!("subtree validate: {e:?}"));

    // Reference-only types in a sibling subtree clear on_leave_by so they don't dangle.
    let a = refs(&[
        (
            "orders.proto",
            "import \"conform/options.proto\";",
            "import \"conform/options.proto\";\nimport \"google/protobuf/timestamp.proto\";",
        ),
        (
            "orders.proto",
            "    PLACED = 1;",
            "    PLACED = 1 [(conform.state) = { leave_by: \"this.since\" on_leave_by: \"Orders.Expire\" }];",
        ),
        (
            "orders.proto",
            "    SHIPPED = 2 [(conform.state).terminal = true];",
            "    SHIPPED = 2 [(conform.state).terminal = true];\n    EXPIRED = 3 [(conform.state).terminal = true];",
        ),
        (
            "orders.proto",
            "  State state = 1;",
            "  State state = 1;\n  google.protobuf.Timestamp since = 2;",
        ),
        (
            "orders.proto",
            "output: \"Order.PLACED\"",
            "output: \"Order.PLACED\"\n      set: { field: \"order.since\" to: \"event.time\" }",
        ),
        (
            "orders.proto",
            "  rpc Ship(",
            "  rpc Expire(ShipRequest) returns (ShipResponse) {\n    option (conform.method).action = { input: \"Order.PLACED\" output: \"Order.EXPIRED\" };\n  }\n  rpc Ship(",
        ),
    ]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    let leaf = ir.subtree(module(&ir, "shipments.v1"));
    assert!(!leaf.actions.iter().any(|a| a.name == "Orders.Expire"));
    let order = &leaf.types[leaf.type_index("Order").unwrap()];
    assert!(order.states.iter().all(|s| s.on_leave_by.is_empty()));
    conform_proto::lower::lower(&leaf)
        .validate()
        .unwrap_or_else(|e| panic!("sibling leaf validate: {e:?}"));
}

#[test]
fn a_timeout_rpc_cannot_be_forwarded_or_wired_by_a_composite() {
    let mut fwd = with_shipment_timeout();
    fwd.push((
        "fulfilment.proto",
        "// MORE_RPCS",
        "rpc Expire(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse) {\n      option (conform.method).forward = \"shipments.v1.Shipments.Expire\";\n    }",
    ));
    assert_eq!(
        errors(&fwd, &["shop.proto", "billing.proto"]),
        ["wired_and_forwarded"]
    );

    let mut wire = with_shipment_timeout();
    wire.push((
        "fulfilment.proto",
        "to: \"shipments.v1.Shipments.Schedule\"",
        "to: [\"shipments.v1.Shipments.Schedule\", \"shipments.v1.Shipments.Expire\"]",
    ));
    let a = analyze(&wire, &["shop.proto", "billing.proto"]);
    assert_eq!(codes(&a, Severity::Error), ["bad_option", "bad_option"]);
    assert!(
        (a.diagnostics.iter()).any(|d| d.message.contains("cannot also be wired")),
        "{:#?}",
        a.diagnostics
    );
}

const BILLED_ORDERS: &str = r#"
syntax = "proto3";
package orders.v1;
import "conform/options.proto";
message Order {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1;
    UPDATED = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
message OrderUpdated {
  string billing_order_id = 1 [(conform.field).reference = "billing.v1.BillingOrder"];
}
service Orders {
  rpc Place(PlaceRequest) returns (PlaceResponse) {
    option (conform.method).action = {
      output: "Order.OPEN"
      emit: "orders.v1.OrderUpdated{billing_order_id: request.billing_order_id}"
    };
  }
  rpc Update(UpdateRequest) returns (UpdateResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.UPDATED"
      emit: "orders.v1.OrderUpdated{billing_order_id: request.billing_order_id}"
    };
  }
}
message PlaceRequest {
  string order_id = 1;
  string billing_order_id = 2 [(conform.field).reference = "billing.v1.BillingOrder"];
}
message PlaceResponse {}
message UpdateRequest {
  string order_id = 1;
  string billing_order_id = 2 [(conform.field).reference = "billing.v1.BillingOrder"];
}
message UpdateResponse {}
"#;

const BILLED_BILLING: &str = r#"
syntax = "proto3";
package billing.v1;
import "conform/options.proto";
message BillingOrder {
  enum State {
    UNSPECIFIED = 0;
    DRAFT = 1;
    BILLED = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
service Billing {
  rpc CreateBillingOrder(CreateRequest) returns (CreateResponse) {
    option (conform.method).action = { output: "BillingOrder.DRAFT" };
  }
  rpc ApplyUpdate(ApplyRequest) returns (ApplyResponse) {
    option (conform.method).action = { input: "BillingOrder.DRAFT" output: "BillingOrder.BILLED" };
  }
}
message CreateRequest { string billing_order_id = 1; }
message CreateResponse {}
message ApplyRequest { string billing_order_id = 1; }
message ApplyResponse {}
"#;

const BILLED_SHOP: &str = r#"
syntax = "proto3";
package shop.v1;
import "conform/options.proto";
import "orders.proto";
import "billing.proto";
option (conform.file).channel = {
  from: "orders.v1.OrderUpdated"
  to: ["billing.v1.Billing.CreateBillingOrder", "billing.v1.Billing.ApplyUpdate"]
};
service Shop {
  rpc Place(orders.v1.PlaceRequest) returns (orders.v1.PlaceResponse) {
    option (conform.method).forward = "orders.v1.Orders.Place";
  }
  rpc Update(orders.v1.UpdateRequest) returns (orders.v1.UpdateResponse) {
    option (conform.method).forward = "orders.v1.Orders.Update";
  }
}
"#;

fn billed(edits: &[(&str, &str)]) -> conform_proto::Analysis {
    let mut billing = BILLED_BILLING.to_string();
    let mut orders = BILLED_ORDERS.to_string();
    for (from, to) in edits {
        if billing.contains(from) {
            billing = billing.replacen(from, to, 1);
        } else {
            assert!(orders.contains(from), "no `{from}`");
            orders = orders.replacen(from, to, 1);
        }
    }
    let (ds, cel) = compile_srcs(
        "billed",
        &[
            ("orders.proto", &orders),
            ("billing.proto", &billing),
            ("shop.proto", BILLED_SHOP),
        ],
    );
    front::analyze(&ds, &cel)
}

#[test]
fn an_id_does_not_fit_another_type() {
    let a = billed(&[(
        r#"billing_order_id = 1 [(conform.field).reference = "billing.v1.BillingOrder"]"#,
        r#"billing_order_id = 1 [(conform.field).reference = "Order"]"#,
    )]);
    assert!(
        codes(&a, Severity::Error).contains(&"cel_type"),
        "{:#?}",
        a.diagnostics
    );
}

#[test]
fn a_spontaneous_action_is_internal_and_reads_only_ids() {
    // The engine's fixture; read at run time, where Bazel supplies it as data.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../conform-engine/tests/fixtures/spontaneous.proto"
    );
    let jobs = std::fs::read_to_string(path).unwrap();
    let ir = analyze_src(&jobs).ir.unwrap();
    let exposed = names(&ir, &ir.exposed(0));
    assert!(
        exposed.iter().any(|n| n == "Jobs.Submit") && !exposed.iter().any(|n| n == "Jobs.Start")
    );
    let refused = |from: &str, to: &str, why: &str| {
        assert!(jobs.contains(from));
        let d = analyze_src(&jobs.replacen(from, to, 1)).diagnostics;
        assert!(
            d.iter()
                .any(|d| d.code == "bad_option" && d.message.contains(why)),
            "{why}: {d:?}"
        );
    };
    let submit =
        "rpc Submit(SubmitRequest) returns (Empty) {\n    option (conform.method).action = {\n";
    let spontaneous = format!("{submit}    spontaneous: true\n");
    refused(submit, &spontaneous, "reads a request parameter");
    refused(submit, &spontaneous, "consumes no existing object");
}

#[test]
fn channel_text_that_would_be_lost_is_refused() {
    let a = analyze(
        &[
            (
                "orders.proto",
                "  int64 weight = 2;\n}\n\nservice",
                "  int64 weight = 2;\n  string note = 3;\n}\n\nservice",
            ),
            (
                "shipments.proto",
                "  int64 weight = 2;\n}\nmessage ScheduleResponse",
                "  int64 weight = 2;\n  string note = 3;\n}\nmessage ScheduleResponse",
            ),
            ("orders.proto", "weight: 1}", "weight: 1, note: ''}"),
        ],
        &[],
    );
    assert_eq!(codes(&a, Severity::Error), ["bad_option"]);
    let text = a.diagnostics[0].render_files(&a.files);
    assert!(
        text.contains("fulfilment.proto")
            && text.contains("`note`")
            && text.contains("(conform.field).reference"),
        "{text}"
    );
}

#[test]
fn channel_reference_is_accepted() {
    let a = refs(&[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
}

#[test]
fn a_channel_must_set_the_id_of_the_object_it_creates() {
    let a = refs(&[
        (
            "shipments.proto",
            "message ScheduleRequest {\n",
            "message ScheduleRequest {\n  string shipment_id = 1;\n",
        ),
        (
            "shipments.proto",
            "message ScheduleResponse {\n  string shipment_id = 1;\n}",
            "message ScheduleResponse {}",
        ),
    ]);
    assert_eq!(codes(&a, Severity::Error), ["bad_option"]);
    let text = a.diagnostics[0].render_files(&a.files);
    assert!(
        text.contains("fulfilment.proto")
            && text.contains("`shipments.v1.Shipments/Schedule`")
            && text.contains("`shipment_id`"),
        "{text}"
    );
}

#[test]
fn a_field_that_nothing_sets_is_refused() {
    let a = analyze(
        &[(
            "shipments.proto",
            "int64 weight = 2;\n}\n\nmessage ShipmentSent",
            "int64 weight = 2;\n  string note = 3;\n}\n\nmessage ShipmentSent",
        )],
        &[],
    );
    assert_eq!(codes(&a, Severity::Error), ["unset_field"]);
    let text = a.diagnostics[0].render_files(&a.files);
    let line = FILES[1]
        .1
        .lines()
        .position(|l| l.contains("int64 weight = 2;"))
        .unwrap();
    assert!(
        text.contains(&format!("shipments.proto:{}:", line + 2))
            && text.contains("`Shipment.note`")
            && text.contains("the service's own database"),
        "{text}"
    );
}

#[test]
fn a_channel_must_set_the_id_of_an_object_its_receiver_binds() {
    let a = refs(&[
        (
            "orders.proto",
            "message ShipRequest {\n  string order_id",
            "message ShipRequest {\n  string other_id",
        ),
        (
            "orders.proto",
            "input: \"Order.PLACED\" output: \"Order.SHIPPED\"",
            "input: \"Order.PLACED(other)\" output: \"Order.SHIPPED(other)\"",
        ),
    ]);
    assert_eq!(codes(&a, Severity::Error), ["bad_option"]);
    let text = a.diagnostics[0].render_files(&a.files);
    assert!(
        text.contains("fulfilment.proto")
            && text.contains("`orders.v1.Orders/Ship`")
            && text.contains("`other_id`"),
        "{text}"
    );
}

fn emit_leaves_out(a: conform_proto::Analysis, file: &str, fields: &str) {
    assert_eq!(codes(&a, Severity::Error), ["unset_message_field"]);
    let text = a.diagnostics[0].render_files(&a.files);
    assert!(text.contains(file) && text.contains(fields), "{text}");
}

#[test]
fn an_emit_that_leaves_out_a_reference_is_refused() {
    let a = refs(&[(
        "orders.proto",
        "orders.v1.OrderPlaced{order_id: request.order_id}",
        "orders.v1.OrderPlaced{}",
    )]);
    emit_leaves_out(a, "orders.proto", "`order_id`");
}

#[test]
fn an_emit_sets_every_field_of_its_message_also_a_zero() {
    let more = (
        "orders.proto",
        "  int64 weight = 2;\n}\n\nservice",
        "  int64 weight = 2;\n  int64 count = 3;\n  string note = 4;\n}\n\nservice",
    );
    emit_leaves_out(analyze(&[more], &[]), "orders.proto", "`count`, `note`");
    let complete = (
        "orders.proto",
        "weight: 1}",
        "weight: 1, count: 0, note: ''}",
    );
    let a = analyze(&[more, complete], &[]);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
}

#[test]
fn an_object_that_nothing_here_creates_may_have_fields_nothing_sets() {
    // Its Orders service is in a file this compile does not take in.
    let types = r#"syntax = "proto3";
package orders;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1 [(conform.state).terminal = true]; }
  State state = 1;
  int64 total = 2;
  string note = 3;
}
"#;
    let ship = r#"syntax = "proto3";
package ship;
import "conform/options.proto";
import "order_types.proto";
message Parcel {
  enum State { UNSPECIFIED = 0; SENT = 1 [(conform.state).terminal = true]; }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "orders.Order"];
}
service Ship {
  rpc Send(SendRequest) returns (SendResponse) {
    option (conform.method).action = {
      output: "Parcel.SENT"
      set: { field: "parcel.order_id" to: "request.order_id" }
    };
  }
}
message SendRequest { string parcel_id = 1; string order_id = 2 [(conform.field).reference = "orders.Order"]; }
message SendResponse {}
"#;
    let (ds, cel) = compile_srcs(
        "ship",
        &[("ship.proto", ship), ("order_types.proto", types)],
    );
    let a = front::analyze(&ds, &cel);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
}

#[test]
fn a_creation_that_was_retired_leaves_its_fields_to_the_objects_that_exist() {
    let src = r#"syntax = "proto3";
package lots;
import "conform/options.proto";
message Lot {
  enum State { UNSPECIFIED = 0; OPEN = 1; USED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 weight = 2;
}
service Lots {
  rpc Use(UseRequest) returns (UseResponse) {
    option (conform.method).action = {
      input: "Lot.OPEN"
      output: "Lot.USED"
      guard: "lot.weight > 0"
    };
  }
}
message UseRequest { string lot_id = 1; }
message UseResponse {}
"#;
    let a = analyze_src(src);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
}

#[test]
fn an_emitted_message_may_have_only_fields_that_an_emit_can_carry() {
    let message = "  int64 weight = 2;\n}\n\nservice";
    let emit = "weight: 1}";
    let timestamp = (
        "orders.proto",
        "import \"conform/options.proto\";",
        "import \"conform/options.proto\";\nimport \"google/protobuf/timestamp.proto\";",
    );
    for (fields, set, named) in [
        (
            "oneof who { string a = 3; int64 b = 4; }",
            "a: 'x', b: 1",
            "`a` (in a oneof), `b` (in a oneof)",
        ),
        (
            "google.protobuf.Timestamp at = 3;",
            "at: event.time",
            "`at` (google.protobuf.Timestamp)",
        ),
        ("repeated string tags = 3;", "", "`tags` (repeated)"),
    ] {
        let with_field = format!("  int64 weight = 2;\n  {fields}\n}}\n\nservice");
        let with_set = emit.replace('}', &format!(", {set}}}"));
        let mut edits = vec![timestamp, ("orders.proto", message, with_field.as_str())];
        if !set.is_empty() {
            edits.push(("orders.proto", emit, with_set.as_str()));
        }
        let a = analyze(&edits, &[]);
        assert_eq!(codes(&a, Severity::Error), ["cel_type"], "{fields}");
        let text = a.diagnostics[0].render_files(&a.files);
        assert!(
            text.contains(named) && text.contains("carry an id"),
            "{text}"
        );
    }
}
