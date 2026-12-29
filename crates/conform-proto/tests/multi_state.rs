//! Arc variables that list several `from` states.

mod common;
use common::*;

const MODEL: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
message Job {
  enum State { UNSPECIFIED = 0; A = 1; B = 2; C = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
service C {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: "Job.A(j)" };
  }
  rpc Mid(MidRequest) returns (MidResponse) {
    option (conform.method).action = { input: "Job.A(j)" output: "Job.B(j)" };
  }
  rpc Fin(FinRequest) returns (FinResponse) {
    option (conform.method).action = { input: "{from}" output: "Job.C(j)" };
  }
}
message MakeRequest {}
message MakeResponse {
  string j_id = 1;
}
message MidRequest {
  string j_id = 1;
}
message MidResponse {}
message FinRequest {
  string j_id = 1;
}
message FinResponse {}
"#;

#[test]
fn valid_multi_state_arc_variable_lowers_to_one_transition_with_any() {
    let model = compile_model(&MODEL.replace("{from}", "Job.A(j) | Job.B(j)"))
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let t = model.transitions.iter().find(|t| t.id == "C.Fin").unwrap();
    assert_eq!(
        t.arc_variables[0].input,
        conform_core::contracts::InputMode::Any
    );
    let ids: Vec<&str> = t.arcs.iter().map(|a| a.id.as_str()).collect();
    assert!(
        ids.contains(&"C.Fin.j.in.a") && ids.contains(&"C.Fin.j.in.b"),
        "{ids:?}"
    );
}

#[test]
fn single_state_stays_all() {
    let model = compile_model(&MODEL.replace("{from}", "Job.B(j)"))
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let t = model.transitions.iter().find(|t| t.id == "C.Fin").unwrap();
    assert_eq!(t.arcs.iter().filter(|a| a.id == "C.Fin.j.in").count(), 1);
}

#[test]
fn all_binds_the_whole_place_and_rejects_an_incomplete_replay() {
    use conform_core::checker::{Checker, EventMeta};
    use conform_core::contracts::{Bindings, ExecutionState};
    let src = MODEL.replace("{from}", "Job.A(j)\" all: \"j").replace(
        "message FinRequest {\n  string j_id = 1;",
        "message FinRequest {",
    );
    let model = compile_model(&src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let checker = Checker::new(&model).unwrap();
    let mut state = ExecutionState::initial(&model);
    let bind = |ids: &[&str]| -> Bindings {
        [("j".into(), ids.iter().copied().collect())]
            .into_iter()
            .collect()
    };
    for id in ["a", "b"] {
        checker
            .fire(&mut state, "C.Make", &bind(&[id]), &EventMeta::default())
            .unwrap();
    }
    let err = checker
        .fire(&mut state, "C.Fin", &bind(&["a"]), &EventMeta::default())
        .unwrap_err();
    assert_eq!(err.kind, "incomplete_binding");
    checker
        .fire(
            &mut state,
            "C.Fin",
            &bind(&["a", "b"]),
            &EventMeta::default(),
        )
        .unwrap();
    assert!(compile_model(&src.replace("all: \"j\"", "all: \"unknown\"")).is_err());
}

#[test]
fn select_reference_join_is_maximal_possibly_empty_and_supports_bulk_set() {
    use conform_core::checker::{Checker, EventMeta};
    use conform_core::contracts::{Bindings, ExecutionState};
    use serde_json::json;

    let src = r#"syntax = "proto3";
package shop;
import "conform/options.proto";

message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}

message Item {
  enum State { UNSPECIFIED = 0; PICKED = 1; PACKED = 2; DROPPED = 3 [(conform.state).terminal = true]; }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "Order"];
  bool flagged = 3;
}

service Shop {
  rpc NewOrder(NewOrderRequest) returns (NewOrderResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc CloseOrder(CloseOrderRequest) returns (CloseOrderResponse) {
    option (conform.method).action = { input: "Order.OPEN" output: "Order.CLOSED" };
  }
  rpc PickItem(PickItemRequest) returns (PickItemResponse) {
    option (conform.method).action = {
      output: "Item.PICKED"
      set: { field: "item.order_id" to: "request.order_id" }
      set: { field: "item.flagged" to: "false" }
    };
  }
  rpc PackItem(PackItemRequest) returns (PackItemResponse) {
    option (conform.method).action = { input: "Item.PICKED" output: "Item.PACKED" };
  }
  rpc FlagOrderItems(FlagOrderItemsRequest) returns (FlagOrderItemsResponse) {
    option (conform.method).action = {
      input: ["Order.OPEN", "Item.PICKED(picked)"]
      output: ["Order.OPEN", "Item.PICKED(picked)"]
      select: { var: "picked" where: "picked.order_id == order.id" }
      set: { field: "picked.flagged" to: "true" }
    };
  }
  rpc DropAll(DropAllRequest) returns (DropAllResponse) {
    option (conform.method).action = {
      input: ["Item.PICKED(picked)", "Item.PACKED(packed)"]
      output: ["Item.DROPPED(picked)", "Item.DROPPED(packed)"]
      select: { var: "picked" where: "picked.order_id == request.order_id" }
      select: { var: "packed" where: "packed.order_id == request.order_id" }
    };
  }
}

message NewOrderRequest { string order_id = 1; }
message NewOrderResponse {}
message CloseOrderRequest { string order_id = 1; }
message CloseOrderResponse {}
message PickItemRequest { string item_id = 1; string order_id = 2 [(conform.field).reference = "Order"]; }
message PickItemResponse {}
message PackItemRequest { string item_id = 1; }
message PackItemResponse {}
message FlagOrderItemsRequest { string order_id = 1; }
message FlagOrderItemsResponse {}
message DropAllRequest { string order_id = 1 [(conform.field).reference = "Order"]; }
message DropAllResponse {}
"#;
    let model = compile_model(src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let checker = Checker::new(&model).unwrap();
    let mut state = ExecutionState::initial(&model);
    let b = |pairs: &[(&str, &[&str])]| -> Bindings {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), v.iter().copied().collect()))
            .collect()
    };
    let meta = |attrs: &[(&str, serde_json::Value)]| EventMeta {
        attributes: attrs
            .iter()
            .map(|(k, v)| ((*k).into(), v.clone()))
            .collect(),
        ..Default::default()
    };
    checker
        .fire(
            &mut state,
            "Shop.NewOrder",
            &b(&[("order", &["o1"])]),
            &meta(&[]),
        )
        .unwrap();
    checker
        .fire(
            &mut state,
            "Shop.NewOrder",
            &b(&[("order", &["o2"])]),
            &meta(&[]),
        )
        .unwrap();
    for (id, ord) in [("i1", "o1"), ("i2", "o1"), ("i3", "o1"), ("i4", "o2")] {
        checker
            .fire(
                &mut state,
                "Shop.PickItem",
                &b(&[("item", &[id])]),
                &meta(&[("order_id", json!(ord))]),
            )
            .unwrap();
    }
    checker
        .fire(
            &mut state,
            "Shop.PackItem",
            &b(&[("item", &["i3"])]),
            &meta(&[]),
        )
        .unwrap();

    // Same-place select + bulk set: must bind both i1 and i2 (rejects subset [i1]).
    let err = checker
        .fire(
            &mut state,
            "Shop.FlagOrderItems",
            &b(&[("order", &["o1"]), ("picked", &["i1"])]),
            &meta(&[]),
        )
        .unwrap_err();
    assert_eq!(err.kind, "incomplete_binding");
    checker
        .fire(
            &mut state,
            "Shop.FlagOrderItems",
            &b(&[("order", &["o1"]), ("picked", &["i1", "i2"])]),
            &meta(&[]),
        )
        .unwrap();
    assert_eq!(state.objects["i1"].attributes["flagged"], json!(true));
    assert_eq!(state.objects["i2"].attributes["flagged"], json!(true));
    assert_eq!(state.objects["i4"].attributes["flagged"], json!(false));

    // Rejects binding an item belonging to another order.
    let err = checker
        .fire(
            &mut state,
            "Shop.DropAll",
            &b(&[("picked", &["i1", "i2", "i4"]), ("packed", &["i3"])]),
            &meta(&[("order_id", json!("o1"))]),
        )
        .unwrap_err();
    assert_eq!(err.kind, "guard_failed");

    // Atomic drop of all matching items for o1.
    checker
        .fire(
            &mut state,
            "Shop.DropAll",
            &b(&[("picked", &["i1", "i2"]), ("packed", &["i3"])]),
            &meta(&[("order_id", json!("o1"))]),
        )
        .unwrap();
    assert!(state.marking["ItemDropped"].contains("i1"));
    assert!(state.marking["ItemDropped"].contains("i2"));
    assert!(state.marking["ItemDropped"].contains("i3"));
    assert!(state.marking["ItemPicked"].contains("i4"));

    // Possibly empty: firing again for o1 (or an order with no items) succeeds with empty bindings.
    checker
        .fire(
            &mut state,
            "Shop.DropAll",
            &b(&[]),
            &meta(&[("order_id", json!("o1"))]),
        )
        .unwrap();

    // Diagnostics: request field for selected var, unknown var, missing where without correlation.
    assert!(compile_model(&src.replace(
        "message DropAllRequest { string order_id = 1 [(conform.field).reference = \"Order\"]; }",
        "message DropAllRequest { string order_id = 1 [(conform.field).reference = \"Order\"]; repeated string picked_id = 2; }",
    ))
    .is_err());
    assert!(compile_model(&src.replace(
        "select: { var: \"picked\" where: \"picked.order_id == request.order_id\" }",
        "select: { var: \"picked\" }",
    ))
    .is_err());
}

#[test]
fn correlation_place_select_joins_through_a_second_place() {
    use conform_core::checker::{Checker, EventMeta};
    use conform_core::contracts::{Bindings, ExecutionState};

    let src = r#"syntax = "proto3";
package dispatch;
import "conform/options.proto";

message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message Courier {
  enum State { UNSPECIFIED = 0; ON_SHIFT = 1; OFF_SHIFT = 2; RETIRED = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Assigned {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
message Delivered {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
service Dispatch {
  rpc OpenOrder(OpenOrderRequest) returns (OpenOrderResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc CloseOrder(CloseOrderRequest) returns (CloseOrderResponse) {
    option (conform.method).action = { input: "Order.OPEN" output: "Order.CLOSED" };
  }
  rpc AddCourier(AddCourierRequest) returns (AddCourierResponse) {
    option (conform.method).action = { output: "Courier.ON_SHIFT" };
  }
  rpc GoOffShift(GoOffShiftRequest) returns (GoOffShiftResponse) {
    option (conform.method).action = { input: "Courier.ON_SHIFT" output: "Courier.OFF_SHIFT" };
  }
  rpc Retire(RetireRequest) returns (RetireResponse) {
    option (conform.method).action = { input: "Courier.ON_SHIFT | Courier.OFF_SHIFT" output: "Courier.RETIRED" };
  }
  rpc Assign(AssignRequest) returns (AssignResponse) {
    option (conform.method).action = {
      input: ["Courier.ON_SHIFT"]
      output: ["Courier.ON_SHIFT", "Assigned"]
    };
  }
  rpc DeliverOnShift(DeliverOnShiftRequest) returns (DeliverOnShiftResponse) {
    option (conform.method).action = {
      input: ["Assigned(order, c)", "Courier.ON_SHIFT(c)"]
      output: ["Delivered(order, c)", "Courier.ON_SHIFT(c)"]
      select: { var: "c" }
    };
  }
}
message OpenOrderRequest { string order_id = 1; }
message OpenOrderResponse {}
message CloseOrderRequest { string order_id = 1; }
message CloseOrderResponse {}
message AddCourierRequest { string courier_id = 1; }
message AddCourierResponse {}
message GoOffShiftRequest { string courier_id = 1; }
message GoOffShiftResponse {}
message RetireRequest { string courier_id = 1; }
message RetireResponse {}
message AssignRequest { string order_id = 1 [(conform.field).reference = "Order"]; string courier_id = 2; }
message AssignResponse {}
message DeliverOnShiftRequest { string order_id = 1 [(conform.field).reference = "Order"]; }
message DeliverOnShiftResponse {}
"#;
    let model = compile_model(src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let checker = Checker::new(&model).unwrap();
    let mut state = ExecutionState::initial(&model);
    let b = |pairs: &[(&str, &[&str])]| -> Bindings {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), v.iter().copied().collect()))
            .collect()
    };
    checker
        .fire(
            &mut state,
            "Dispatch.OpenOrder",
            &b(&[("order", &["o1"])]),
            &EventMeta::default(),
        )
        .unwrap();
    for c in ["c1", "c2"] {
        checker
            .fire(
                &mut state,
                "Dispatch.AddCourier",
                &b(&[("courier", &[c])]),
                &EventMeta::default(),
            )
            .unwrap();
        checker
            .fire(
                &mut state,
                "Dispatch.Assign",
                &b(&[("order", &["o1"]), ("courier", &[c])]),
                &EventMeta::default(),
            )
            .unwrap();
    }
    checker
        .fire(
            &mut state,
            "Dispatch.GoOffShift",
            &b(&[("courier", &["c2"])]),
            &EventMeta::default(),
        )
        .unwrap();

    // Must bind exactly c1 (on-shift), not empty and not c2 (off-shift).
    assert_eq!(
        checker
            .fire(
                &mut state,
                "Dispatch.DeliverOnShift",
                &b(&[("order", &["o1"]), ("c", &[])]),
                &EventMeta::default(),
            )
            .unwrap_err()
            .kind,
        "incomplete_binding"
    );
    assert!(checker
        .fire(
            &mut state,
            "Dispatch.DeliverOnShift",
            &b(&[("order", &["o1"]), ("c", &["c1", "c2"])]),
            &EventMeta::default(),
        )
        .is_err());
    checker
        .fire(
            &mut state,
            "Dispatch.DeliverOnShift",
            &b(&[("order", &["o1"]), ("c", &["c1"])]),
            &EventMeta::default(),
        )
        .unwrap();
    assert!(state.marking["Delivered"].has(&["o1".into(), "c1".into()]));
    assert!(!state.marking["Assigned"].has(&["o1".into(), "c1".into()]));
    assert!(state.marking["Assigned"].has(&["o1".into(), "c2".into()]));
    assert!(state.marking["CourierOnShift"].contains("c1"));

    // Firing again with no on-shift pairs left succeeds with empty c.
    checker
        .fire(
            &mut state,
            "Dispatch.DeliverOnShift",
            &b(&[("order", &["o1"])]),
            &EventMeta::default(),
        )
        .unwrap();

    // Completion ignores correlation places once objects reach terminal states.
    checker
        .fire(
            &mut state,
            "Dispatch.CloseOrder",
            &b(&[("order", &["o1"])]),
            &EventMeta::default(),
        )
        .unwrap();
    for c in ["c1", "c2"] {
        checker
            .fire(
                &mut state,
                "Dispatch.Retire",
                &b(&[("courier", &[c])]),
                &EventMeta::default(),
            )
            .unwrap();
    }
    assert_eq!(checker.check_completion(&state), vec![]);
}
