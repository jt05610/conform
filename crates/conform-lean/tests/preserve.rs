//! State-preserving output arcs: an existing-object arc whose literal omits the state field keeps each bound object's
//! own state.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_core::checker::{Checker, EventMeta};
use conform_core::contracts::{ArcDirection, ExecutionState, NormalizedModel};
use conform_lean::{emit, resolve_lean, run_lean, LeanConfig, LeanRunnerConfig, LeanStatus};
use conform_proto::ir::Ir;
use conform_verify::structural::Net;
use conform_verify::{search, SearchLimits};
use proto::{analyze_src, compile_model};
use std::collections::BTreeMap;

const MODEL: &str = r#"
syntax = "proto3";
package p;
import "conform/options.proto";
message Item {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1;
    HELD = 2;
    SHUT = 3;
    DONE = 4 [(conform.state).terminal = true];
  }
  option (conform.message).invariant = "this.state != p.Item.State.OPEN || this.tag == 1";
  option (conform.message).invariant = "this.state != p.Item.State.HELD || this.tag == 2";
  State state = 1;
  int64 tag = 2;
  int64 hits = 3;
  int64 prev = 4;
}
service C {
  rpc Add(Req) returns (Res) {
    option (conform.method).action = {
      output: "Item.OPEN"
      set: { field: "item.tag" to: "1" }
      set: { field: "item.hits" to: "0" }
      set: { field: "item.prev" to: "0" }
    };
  }
  rpc Hold(Req) returns (Res) {
    option (conform.method).action = {
      input: "Item.OPEN"
      output: "Item.HELD"
      set: { field: "item.tag" to: "2" }
    };
  }
  rpc Shut(Req) returns (Res) {
    option (conform.method).action = { input: "Item.HELD" output: "Item.SHUT" };
  }
  rpc Touch(Req) returns (Res) {
    option (conform.method).action = {
      input: "Item.OPEN | Item.HELD"
      output: "Item.OPEN | Item.HELD"
      guard: "item.hits < 1"
      set: { field: "item.hits" to: "item.hits + 1" }
      set: { field: "item.prev" to: "item.hits" }
    };
  }
  rpc Finish(Req) returns (Res) {
    option (conform.method).action = { input: "Item.OPEN | Item.HELD | Item.SHUT" output: "Item.DONE" };
  }
}
message Req { string item_id = 1; }
message Res {}
"#;

const TOUCH: &str = r#"set: { field: "item.prev" to: "item.hits" }"#;

fn ir(src: &str) -> Ir {
    compile_model(src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir
}

fn model(src: &str) -> NormalizedModel {
    conform_proto::lower::lower(&ir(src))
}

fn touch(ir: &mut Ir) -> &mut conform_proto::ir::ArcVariableIr {
    let a = ir.actions.iter_mut().find(|a| a.name.ends_with("Touch"));
    &mut a.unwrap().arc_variables[0]
}

#[test]
fn the_front_end_marks_the_arc_and_keeps_fixed_outputs() {
    let ir = ir(MODEL);
    let arc = |name: &str| {
        let a = ir.actions.iter().find(|a| a.name.ends_with(name)).unwrap();
        a.arc_variables[0].clone()
    };
    assert!(arc("Touch").preserves());
    assert_eq!(arc("Touch").output, None);
    assert!(!arc("Hold").preserves() && arc("Hold").output.is_some());
    let m = conform_proto::lower::lower(&ir);
    let t = m
        .transitions
        .iter()
        .find(|t| t.activity == "Touch")
        .unwrap();
    assert!(t.arc_variables[0].preserve);
    assert_eq!(t.output_places("item").count(), 0);
    assert_eq!(t.input_places("item").count(), 2);
    let json = serde_json::to_string(&m).unwrap();
    assert_eq!(json.matches("\"preserve\"").count(), 1);
}

#[test]
fn a_set_of_no_attribute_is_rejected() {
    let cases = [
        (
            TOUCH,
            r#"set: { field: "item.nope" to: "1" }"#,
            "unknown_field",
        ),
        (TOUCH, r#"set: { field: "item.state" to: "0" }"#, "bad_set"),
    ];
    for (old, new, code) in cases {
        let src = MODEL.replace(old, new);
        assert_ne!(src, MODEL);
        let a = analyze_src(&src);
        assert!(
            a.diagnostics.iter().any(|d| d.code == code),
            "{new}: {:#?}",
            a.diagnostics
        );
    }
}

fn fire(c: &Checker, st: &mut ExecutionState, activity: &str) -> Result<Vec<String>, String> {
    let t = c
        .model()
        .transitions
        .iter()
        .find(|t| t.activity == activity);
    let ids = BTreeMap::from([("item".to_string(), ["i1"].into_iter().collect())]);
    c.fire(st, &t.unwrap().id, &ids, &EventMeta::default())
        .map_err(|e| format!("{e:?}"))?;
    Ok(st
        .marking
        .iter()
        .filter(|(_, held)| held.contains("i1"))
        .map(|(p, _)| p.clone())
        .collect())
}

#[test]
fn the_checker_keeps_each_state_and_fires_once() {
    let m = model(MODEL);
    let c = Checker::new(&m).unwrap();
    for (moves, place) in [(&["Add"][..], "ItemOpen"), (&["Add", "Hold"], "ItemHeld")] {
        let mut st = c.initial_state();
        for a in moves {
            fire(&c, &mut st, a).unwrap();
        }
        assert_eq!(fire(&c, &mut st, "Touch").unwrap(), [place]);
        assert_eq!(st.events.len(), moves.len() + 1);
    }
    let mut st = c.initial_state();
    for a in ["Add", "Hold", "Shut"] {
        fire(&c, &mut st, a).unwrap();
    }
    let before = st.clone();
    assert!(fire(&c, &mut st, "Touch")
        .unwrap_err()
        .contains("missing_token"));
    assert_eq!(st, before);
}

#[test]
fn a_fixed_or_multiple_output_changes_what_the_checker_does() {
    // `open` is state 0 and `held` state 1: either one moves the object that started in the other.
    for (output, moves, kept) in [
        (0, &["Add", "Hold"][..], "ItemHeld"),
        (1, &["Add"][..], "ItemOpen"),
    ] {
        let mut mutant = ir(MODEL);
        touch(&mut mutant).output = Some(output);
        let m = conform_proto::lower::lower(&mutant);
        let c = Checker::new(&m).unwrap();
        let mut st = c.initial_state();
        for a in moves {
            fire(&c, &mut st, a).unwrap();
        }
        assert_ne!(fire(&c, &mut st, "Touch").unwrap(), [kept]);
    }
    let mut mutant = model(MODEL);
    let t = mutant
        .transitions
        .iter_mut()
        .find(|t| t.activity == "Touch");
    let t = t.unwrap();
    t.arc_variables[0].preserve = false;
    let outputs: Vec<_> = t
        .arcs
        .iter()
        .map(|a| {
            let mut out = a.clone();
            out.id = format!("{}.out", a.id);
            out.direction = ArcDirection::Output;
            out
        })
        .collect();
    t.arcs.extend(outputs);
    let c = Checker::new(&mutant).unwrap();
    let mut st = c.initial_state();
    fire(&c, &mut st, "Add").unwrap();
    let places = fire(&c, &mut st, "Touch");
    assert_ne!(places, Ok(vec!["ItemOpen".to_string()]));
}

#[test]
fn a_preserve_mark_with_an_output_arc_is_invalid() {
    let mut m = model(MODEL);
    let t = m.transitions.iter_mut().find(|t| t.activity == "Hold");
    t.unwrap().arc_variables[0].preserve = true;
    assert!(Checker::new(&m).is_err());
}

#[test]
fn the_verifier_checks_the_preserving_model() {
    let limits = SearchLimits {
        objects: 1,
        ..Default::default()
    };
    let r = search(&ir(MODEL), &limits).unwrap();
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert!(r.never_taken.is_empty(), "{r:?}");
}

#[test]
fn the_export_returns_each_token_to_its_own_place() {
    let net = Net::from_ir(&ir(MODEL)).unwrap();
    let touches: Vec<usize> = (0..net.transitions.len())
        .filter(|&t| net.action_of(t).ends_with("Touch"))
        .collect();
    assert_eq!(touches.len(), 2, "{:?}", net.transitions);
    for t in touches {
        let column = |m: &Vec<Vec<i64>>| m.iter().map(|row| row[t]).collect::<Vec<_>>();
        assert_eq!(column(&net.pre), column(&net.post));
        assert_eq!(column(&net.post).iter().sum::<i64>(), 1);
    }
}

#[test]
fn lean_proves_the_preserving_model_and_not_a_fixed_output() {
    let bundle = emit(&ir(MODEL), &LeanConfig::default()).expect("emit");
    let Some(bin) = resolve_lean(None) else {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "CONFORM_REQUIRE_LEAN is set but lean is unavailable"
        );
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        return;
    };
    let cfg = LeanRunnerConfig {
        executable: Some(bin),
        ..Default::default()
    };
    let r = run_lean(&bundle, &cfg);
    assert_eq!(r.status, LeanStatus::Proved, "{r:?}");
    for output in [0, 1] {
        let mut mutant = ir(MODEL);
        touch(&mut mutant).output = Some(output);
        let bundle = emit(&mutant, &LeanConfig::default()).expect("emit");
        assert_ne!(run_lean(&bundle, &cfg).status, LeanStatus::Proved);
    }
}

#[test]
fn transfer_and_variable_bindings_preserve_invariants() {
    let src = MODEL
        .replace("rpc Finish(Req)", "rpc Finish(Batch)")
        .replace("rpc Shut(Req)", "rpc Shut(Drain)")
        .replace(
            "input: \"Item.HELD\" output: \"Item.SHUT\"",
            "input: \"Item.HELD\" all: \"item\" output: \"Item.SHUT\"",
        )
        + "message Batch { repeated string item_id = 1; } message Drain {}";
    let net = ir(&src);
    let report = search(&net, &SearchLimits::default()).unwrap();
    assert!(
        report.broken.is_none() && report.never_taken.is_empty(),
        "{report:?}"
    );
    let bundle = emit(&net, &LeanConfig::default()).unwrap();
    let Some(bin) = resolve_lean(None) else {
        assert!(std::env::var_os("CONFORM_REQUIRE_LEAN").is_none());
        return;
    };
    let result = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(result.status, LeanStatus::Proved, "{result:?}");
}

fn prove_srcs(name: &str, srcs: &[(&str, &str)]) {
    let (ds, cel) = proto::compile_srcs(name, srcs);
    let ir = conform_proto::front::compile(&ds, &cel)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir;
    let whole = conform_lean::whole(&ir);
    let Some(bin) = resolve_lean(None) else {
        assert!(std::env::var_os("CONFORM_REQUIRE_LEAN").is_none());
        return;
    };
    let cfg = LeanRunnerConfig {
        executable: Some(bin),
        ..Default::default()
    };
    match conform_lean::emit_whole(&whole).expect("emit_whole") {
        conform_lean::WholeBundle::One(b) => {
            let r = run_lean(&b, &cfg);
            assert_eq!(r.status, LeanStatus::Proved, "{r:#?}");
        }
        conform_lean::WholeBundle::Parts(p) => {
            let r = conform_lean::run_lean_compositional(&p, &cfg);
            assert_eq!(r.status, LeanStatus::Proved, "{r:#?}");
        }
    }
}

#[test]
fn select_channel_receiver_is_proved_receivable_in_lean() {
    let orders = r#"syntax = "proto3";
package orders;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message OrderCancelled { string order_id = 1 [(conform.field).reference = "Order"]; }
service Orders {
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc Cancel(CancelRequest) returns (CancelResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.CLOSED"
      emit: "orders.OrderCancelled{order_id: request.order_id}"
    };
  }
}
message OpenRequest { string order_id = 1; }
message OpenResponse {}
message CancelRequest { string order_id = 1; }
message CancelResponse {}
"#;
    let items = r#"syntax = "proto3";
package items;
import "conform/options.proto";
import "orders.proto";
message Item {
  enum State { UNSPECIFIED = 0; PICKED = 1; PACKED = 2; DROPPED = 3 [(conform.state).terminal = true]; }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "orders.Order"];
  int64 flags = 3;
  option (conform.message).invariant = "this.flags >= 0";
}
service Items {
  rpc Pick(PickRequest) returns (PickResponse) {
    option (conform.method).action = {
      output: "Item.PICKED"
      set: { field: "item.order_id" to: "request.order_id" }
      set: { field: "item.flags" to: "0" }
    };
  }
  rpc Pack(PackRequest) returns (PackResponse) {
    option (conform.method).action = { input: "Item.PICKED" output: "Item.PACKED" };
  }
  rpc MarkPicked(MarkPickedRequest) returns (MarkPickedResponse) {
    option (conform.method).action = {
      input: "Item.PICKED(picked)"
      output: "Item.PICKED(picked)"
      select: { var: "picked" where: "picked.order_id == request.order_id" }
      set: { field: "picked.flags" to: "picked.flags + 1" }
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
message PickRequest { string item_id = 1; string order_id = 2 [(conform.field).reference = "orders.Order"]; }
message PickResponse {}
message PackRequest { string item_id = 1; }
message PackResponse {}
message MarkPickedRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message MarkPickedResponse {}
message DropAllRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message DropAllResponse {}
"#;
    let shop = r#"syntax = "proto3";
package shop;
import "conform/options.proto";
import "orders.proto";
import "items.proto";
option (conform.file).channel = {
  from: "orders.OrderCancelled"
  to: "items.Items.DropAll"
};
"#;
    prove_srcs(
        "select_rx",
        &[
            ("orders.proto", orders),
            ("items.proto", items),
            ("shop.proto", shop),
        ],
    );
}

#[test]
fn correlation_place_channel_receiver_is_proved_in_lean() {
    let orders = r#"syntax = "proto3";
package orders;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message RouteClosed { string order_id = 1 [(conform.field).reference = "Order"]; }
service Orders {
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc Close(CloseRequest) returns (CloseResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.CLOSED"
      emit: "orders.RouteClosed{order_id: request.order_id}"
    };
  }
}
message OpenRequest { string order_id = 1; }
message OpenResponse {}
message CloseRequest { string order_id = 1; }
message CloseResponse {}
"#;
    let couriers = r#"syntax = "proto3";
package couriers;
import "conform/options.proto";
import "orders.proto";
message Courier {
  enum State { UNSPECIFIED = 0; ON_SHIFT = 1; OFF_SHIFT = 2; RETIRED = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Assigned {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "orders.Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
message Delivered {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "orders.Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
service Couriers {
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = { output: "Courier.ON_SHIFT" };
  }
  rpc OffShift(OffShiftRequest) returns (OffShiftResponse) {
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
message AddRequest { string courier_id = 1; }
message AddResponse {}
message OffShiftRequest { string courier_id = 1; }
message OffShiftResponse {}
message RetireRequest { string courier_id = 1; }
message RetireResponse {}
message AssignRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; string courier_id = 2; }
message AssignResponse {}
message DeliverOnShiftRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message DeliverOnShiftResponse {}
"#;
    let dispatch = r#"syntax = "proto3";
package dispatch;
import "conform/options.proto";
import "orders.proto";
import "couriers.proto";
option (conform.file).channel = {
  from: "orders.RouteClosed"
  to: "couriers.Couriers.DeliverOnShift"
};
"#;
    prove_srcs(
        "corr_rx",
        &[
            ("orders.proto", orders),
            ("couriers.proto", couriers),
            ("dispatch.proto", dispatch),
        ],
    );
}

#[test]
fn spontaneous_select_settles_in_lean() {
    let src = r#"syntax = "proto3";
package clean;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CANCELLING = 2; CLOSED = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Item {
  enum State { UNSPECIFIED = 0; PICKED = 1; DROPPED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "Order"];
}
service Clean {
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc Pick(PickRequest) returns (PickResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: ["Order.OPEN", "Item.PICKED"]
      set: { field: "item.order_id" to: "order.id" }
    };
  }
  rpc Cancel(CancelRequest) returns (CancelResponse) {
    option (conform.method).action = { input: "Order.OPEN" output: "Order.CANCELLING" };
  }
  rpc FinishCancel(FinishCancelRequest) returns (FinishCancelResponse) {
    option (conform.method).action = {
      input: ["Order.CANCELLING", "Item.PICKED(picked)"]
      output: ["Order.CLOSED", "Item.DROPPED(picked)"]
      select: { var: "picked" where: "picked.order_id == order.id" }
      spontaneous: true
    };
  }
}
message OpenRequest { string order_id = 1; }
message OpenResponse {}
message PickRequest { string order_id = 1; string item_id = 2; }
message PickResponse {}
message CancelRequest { string order_id = 1; }
message CancelResponse {}
message FinishCancelRequest { string order_id = 1; }
message FinishCancelResponse {}
"#;
    prove_srcs("spont_select", &[("clean.proto", src)]);
}
