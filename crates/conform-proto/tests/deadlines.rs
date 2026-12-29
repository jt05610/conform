//! `leave_by` and timestamp and duration fields: the IR and the diagnostics.
mod common;
use common::*;
use conform_proto::ir::{Operand, TimeKind};

const MODEL: &str = r#"syntax = "proto3";
package deadline;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Order {
  enum State {
    UNSPECIFIED = 0;
    PLACED = 1;
    PAID = 2 [(conform.state).leave_by = LEAVE_BY];
    SHIPPED = 3 [(conform.state).terminal = trueSHIPPED_BY];
  }
  State state = 1;
  google.protobuf.Timestamp since = 2;
  google.protobuf.Duration lead_time = 3;
  int64 count = 4;
}
service Commands {
  rpc Place(PlaceRequest) returns (PlaceResponse) {
    option (conform.method).action = {
      output: "Order.PLACED"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.lead_time" to: "request.lead_time" }
      set: { field: "order.count" to: "0" }
    };
  }
  rpc Pay(OrderRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PLACED"
      output: "Order.PAID"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.count" to: "order.count + 1" }
    };
  }
  rpc Ship(OrderRequest) returns (Done) {
    option (conform.method).action = { input: "Order.PAID" output: "Order.SHIPPED" };
  }
}
message PlaceRequest { google.protobuf.Duration lead_time = 1; }
message PlaceResponse { string order_id = 1; }
message OrderRequest { string order_id = 1; }
message Done {}
"#;

fn model(leave_by: &str, shipped_by: &str) -> String {
    MODEL
        .replace("LEAVE_BY", leave_by)
        .replace("SHIPPED_BY", shipped_by)
}

const GOOD: &str = r#""this.since + this.lead_time""#;

#[test]
fn time_fields_are_attributes_the_verifier_does_not_see() {
    let c = compile_model(&model(GOOD, "")).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let order = &c.ir.types[0];
    assert_eq!(
        order
            .attrs
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["count"]
    );
    assert_eq!(
        order
            .times
            .iter()
            .map(|a| (a.name.as_str(), a.kind))
            .collect::<Vec<_>>(),
        [
            ("since", TimeKind::Timestamp),
            ("lead_time", TimeKind::Duration)
        ]
    );
    let place = &c.ir.actions[0];
    assert_eq!(
        place
            .time_params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["lead_time"]
    );
    assert_eq!(
        place.updates.len(),
        1,
        "only the number is an update the verifier sees"
    );
    assert_eq!(place.time_updates.len(), 2);
    assert_eq!(
        place.time_updates[0].value.terms[0].operand,
        Operand::EventTime
    );
    let paid = order.states.iter().find(|s| s.name == "paid").unwrap();
    let terms: Vec<_> = paid
        .leave_by
        .as_ref()
        .unwrap()
        .terms
        .iter()
        .map(|t| (t.negative, &t.operand))
        .collect();
    assert_eq!(
        terms,
        [
            (
                false,
                &Operand::Own {
                    attribute: "since".into()
                }
            ),
            (
                false,
                &Operand::Own {
                    attribute: "lead_time".into()
                }
            )
        ]
    );
    let n = &c.model;
    assert!(n
        .places
        .iter()
        .any(|p| p.id == "OrderPaid" && p.leave_by.is_some()));
    assert!(n.object_types[0]
        .attributes
        .iter()
        .any(|a| a.name == "since" && a.time == Some(TimeKind::Timestamp)));
    assert_eq!(n.transitions[0].updates.len(), 3);
}

#[test]
fn a_duration_literal_and_timestamp_arithmetic_are_whole_milliseconds() {
    for (leave_by, ms) in [
        (r#""this.since + duration(\"24h\")""#, 86_400_000i128),
        (
            r#""this.since - duration(\"90m\") + this.lead_time""#,
            -5_400_000,
        ),
        (r#""this.since + duration(\"1.5s\")""#, 1500),
    ] {
        let c = compile_model(&model(leave_by, ""))
            .unwrap_or_else(|a| panic!("{leave_by}: {:#?}", a.diagnostics));
        let e = c.ir.types[0].states[1].leave_by.as_ref().unwrap();
        let lit = e.terms.iter().find_map(|t| match &t.operand {
            Operand::Const { value } => {
                Some(value.parse::<i128>().unwrap() * if t.negative { -1 } else { 1 })
            }
            _ => None,
        });
        assert_eq!(lit, Some(ms), "{leave_by}");
    }
}

#[test]
fn the_difference_of_two_times_is_rejected() {
    let refused = |src: &str| {
        let refused = compile_model(src).err().expect("it is refused");
        let of_time = |d: &&conform_proto::Diagnostic| d.code == "cel_unsupported";
        let found = refused.diagnostics.iter().find(of_time);
        let message = &found.expect("cel_unsupported").message;
        assert_eq!(
            message,
            "a time is a timestamp plus or minus durations, and not the difference of two times"
        );
    };
    refused(&model(r#""this.since + (this.since - this.since)""#, ""));
    let set = model(GOOD, "").replace(
        "to: \"request.lead_time\"",
        "to: \"event.time - event.time\"",
    );
    assert_ne!(set, model(GOOD, ""));
    refused(&set);
}

#[test]
fn leave_by_on_a_terminal_state_or_reading_more_than_this_is_rejected() {
    assert_eq!(
        error_codes(&model(GOOD, r#", (conform.state).leave_by = "this.since""#)),
        ["bad_option"]
    );
    assert_eq!(
        error_codes(&model(r#""this.since + request.lead_time""#, "")),
        ["cel_type"]
    );
    assert_eq!(error_codes(&model(r#""this.lead_time""#, "")), ["cel_type"]);
    assert_eq!(error_codes(&model(r#""this.count""#, "")), ["cel_type"]);
    // Action guards can compare timestamps, including the firing time.
    for guard in [
        r#"guard: "event.time == event.time""#,
        r#"guard: "order.since == order.since""#,
        r#"guard: "order.lead_time >= duration('1s')""#,
    ] {
        let src = model(GOOD, "").replace(
            "input: \"Order.PAID\" output: \"Order.SHIPPED\"",
            &format!("input: \"Order.PAID\" output: \"Order.SHIPPED\" {guard}"),
        );
        assert!(src.contains(guard));
        assert!(error_codes(&src).is_empty(), "{guard}");
        let compiled = compile_model(&src).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
        let ship = compiled
            .ir
            .actions
            .iter()
            .find(|a| a.name == "Commands.Ship")
            .unwrap();
        assert!(ship.guards[0].time, "{guard}");
    }
}

const TIMEOUT_BASE: &str = r#"syntax = "proto3";
package deadline;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Order {
  enum State {
    UNSPECIFIED = 0;
    PLACED = 1;
    PAID = 2 [(conform.state) = { leave_by: "this.since + this.lead_time" ON_LEAVE_BY }];
    SHIPPED = 3 [(conform.state).terminal = true];
    CANCELLED = 4 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp since = 2;
  google.protobuf.Duration lead_time = 3;
  int64 count = 4;
}
service Commands {
  rpc Place(PlaceRequest) returns (PlaceResponse) {
    option (conform.method).action = {
      output: "Order.PLACED"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.lead_time" to: "request.lead_time" }
      set: { field: "order.count" to: "0" }
    };
  }
  rpc Pay(OrderRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PLACED"
      output: "Order.PAID"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.count" to: "order.count + 1" }
    };
  }
  rpc Ship(OrderRequest) returns (Done) {
    option (conform.method).action = { input: "Order.PAID" output: "Order.SHIPPED" };
  }
  EXTRA_RPCS
}
message PlaceRequest { google.protobuf.Duration lead_time = 1; }
message PlaceResponse { string order_id = 1; }
message OrderRequest { string order_id = 1; }
message Done {}
"#;

fn timeout_model(on_leave_by: &str, extra_rpcs: &str) -> String {
    TIMEOUT_BASE
        .replace("ON_LEAVE_BY", on_leave_by)
        .replace("EXTRA_RPCS", extra_rpcs)
}

#[test]
fn on_leave_by_lowers_for_one_and_for_several_actions() {
    let expire = r#"
  rpc Expire(OrderRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.CANCELLED"
      emit: "deadline.OrderExpired{order_id: request.order_id}"
    };
  }"#;
    let single = format!(
        "{}\nmessage OrderExpired {{ string order_id = 1; }}\n",
        timeout_model(r#"on_leave_by: "Commands.Expire""#, expire)
    );
    let c = compile_model(&single).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let act = |name: &str| c.ir.actions.iter().position(|a| a.name == name).unwrap();
    let expire_idx = act("Commands.Expire");
    assert!(c.ir.is_timeout(expire_idx));
    assert!(!c.ir.is_timeout(act("Commands.Pay")));
    assert_eq!(c.ir.types[0].states[1].on_leave_by, [expire_idx]);
    let exposed: Vec<_> =
        c.ir.exposed(0)
            .into_iter()
            .map(|i| c.ir.actions[i].name.as_str())
            .collect();
    assert_eq!(exposed, ["Commands.Place", "Commands.Pay", "Commands.Ship"]);
    let paid_place = c.model.places.iter().find(|p| p.id == "OrderPaid").unwrap();
    assert_eq!(paid_place.on_leave_by, ["Commands.Expire"]);

    let retry_and_expire = format!(
        r#"
  rpc Retry(OrderRequest) returns (Done) {{
    option (conform.method).action = {{
      input: "Order.PAID"
      output: "Order.PAID"
      guard: "order.count < 3"
      set: {{ field: "order.since" to: "event.time" }}
      set: {{ field: "order.count" to: "order.count + 1" }}
    }};
  }}
  {expire}"#
    );
    let multi = format!(
        "{}\nmessage OrderExpired {{ string order_id = 1; }}\n",
        timeout_model(
            r#"on_leave_by: ["Commands.Retry", "Commands.Expire"]"#,
            &retry_and_expire,
        )
    );
    let c = compile_model(&multi).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let retry_idx =
        c.ir.actions
            .iter()
            .position(|a| a.name == "Commands.Retry")
            .unwrap();
    let expire_idx =
        c.ir.actions
            .iter()
            .position(|a| a.name == "Commands.Expire")
            .unwrap();
    assert!(c.ir.is_timeout(retry_idx));
    assert!(c.ir.is_timeout(expire_idx));
    assert_eq!(c.ir.types[0].states[1].on_leave_by, [retry_idx, expire_idx]);
    let paid_place = c.model.places.iter().find(|p| p.id == "OrderPaid").unwrap();
    assert_eq!(
        paid_place.on_leave_by,
        ["Commands.Retry", "Commands.Expire"]
    );
    let exposed: Vec<_> =
        c.ir.exposed(0)
            .into_iter()
            .map(|i| c.ir.actions[i].name.as_str())
            .collect();
    assert_eq!(exposed, ["Commands.Place", "Commands.Pay", "Commands.Ship"]);
}

#[test]
fn on_leave_by_diagnostics() {
    let expire = r#"
  rpc Expire(OrderRequest) returns (Done) {
    option (conform.method).action = { input: "Order.PAID" output: "Order.CANCELLED" };
  }"#;

    let no_leave_by = timeout_model("", expire)
        .replace(
            "PLACED = 1;",
            r#"PLACED = 1 [(conform.state) = { on_leave_by: "Commands.Expire" }];"#,
        )
        .replace(r#"input: "Order.PAID""#, r#"input: "Order.PLACED""#)
        .replace(
            r#"[(conform.state) = { leave_by: "this.since + this.lead_time"  }]"#,
            "",
        );
    assert_eq!(error_codes(&no_leave_by), ["bad_option"]);

    let on_terminal = timeout_model(r#"on_leave_by: "Commands.Expire""#, expire)
        .replace(
            "SHIPPED = 3 [(conform.state).terminal = true];",
            r#"SHIPPED = 3 [(conform.state) = { terminal: true leave_by: "this.since" on_leave_by: "Commands.Expire" }];"#,
        );
    assert!(error_codes(&on_terminal).contains(&"bad_option"));

    let unknown = timeout_model(r#"on_leave_by: "Commands.Nope""#, "");
    assert_eq!(error_codes(&unknown), ["unknown_rpc"]);

    let dup = timeout_model(
        r#"on_leave_by: ["Commands.Expire", "Commands.Expire"]"#,
        expire,
    );
    assert_eq!(error_codes(&dup), ["duplicate_name"]);

    let multi_arc = format!(
        "{}\nmessage TwoOrdersRequest {{ string order_id = 1; string other_id = 2; }}\n",
        timeout_model(
            r#"on_leave_by: "Commands.Expire""#,
            r#"
  rpc Expire(TwoOrdersRequest) returns (Done) {
    option (conform.method).action = {
      input: ["Order.PAID", "Order.PLACED(other)"]
      output: ["Order.CANCELLED", "Order.CANCELLED(other)"]
    };
  }"#,
        )
    );
    assert_eq!(error_codes(&multi_arc), ["bad_option"]);

    let created_arc = format!(
        "{}\nmessage CreateOut {{ string order_id = 1; }}\n",
        timeout_model(
            r#"on_leave_by: "Commands.Expire""#,
            r#"
  rpc Expire(Done) returns (CreateOut) {
    option (conform.method).action = {
      output: "Order.CANCELLED"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.lead_time" to: "duration('1h')" }
      set: { field: "order.count" to: "0" }
    };
  }"#,
        )
    );
    assert_eq!(error_codes(&created_arc), ["bad_option"]);

    let read_param = format!(
        "{}\nmessage FeeRequest {{ string order_id = 1; int64 fee = 2; }}\n",
        timeout_model(
            r#"on_leave_by: "Commands.Expire""#,
            r#"
  rpc Expire(FeeRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.CANCELLED"
      guard: "request.fee > 0"
    };
  }"#,
        )
    );
    assert_eq!(error_codes(&read_param), ["bad_option"]);

    let read_time_param = format!(
        "{}\nmessage TimeRequest {{ string order_id = 1; google.protobuf.Timestamp at = 2; }}\n",
        timeout_model(
            r#"on_leave_by: "Commands.Expire""#,
            r#"
  rpc Expire(TimeRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.CANCELLED"
      set: { field: "order.since" to: "request.at" }
    };
  }"#,
        )
    );
    assert_eq!(error_codes(&read_time_param), ["bad_option"]);

    let emit_req_field = format!(
        "{}\nmessage OrderExpired {{ string order_id = 1; string reason = 2; }}\nmessage ReasonRequest {{ string order_id = 1; string reason = 2; }}\n",
        timeout_model(
            r#"on_leave_by: "Commands.Expire""#,
            r#"
  rpc Expire(ReasonRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.CANCELLED"
      emit: "deadline.OrderExpired{order_id: request.order_id, reason: request.reason}"
    };
  }"#,
        )
    );
    assert_eq!(error_codes(&emit_req_field), ["bad_option"]);

    let self_loop = timeout_model(
        r#"on_leave_by: "Commands.Retry""#,
        r#"
  rpc Retry(OrderRequest) returns (Done) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.PAID"
      set: { field: "order.count" to: "order.count + 1" }
    };
  }"#,
    );
    assert_eq!(error_codes(&self_loop), ["bad_option"]);

    let half_timeout = timeout_model(
        r#"on_leave_by: "Commands.Expire""#,
        r#"
  rpc Expire(OrderRequest) returns (Done) {
    option (conform.method).action = { input: "Order.PLACED | Order.PAID" output: "Order.CANCELLED" };
  }"#,
    );
    assert_eq!(error_codes(&half_timeout), ["bad_option"]);
}
