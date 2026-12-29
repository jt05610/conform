//! The search of a small version of a model: what it finds, and what it says it looked at.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_proto::ir::{Formula, Ir, ModelInvariantIr};
use conform_verify::{find_counterexample, search, search_each, Broken, Search, SearchLimits};

const STOCK: &str = include_str!("fixtures/numeric/stock.proto");
const OVERDRAW: &str = include_str!("fixtures/numeric/overdraw.proto");
const TIME_GUARD: &str = r#"syntax = "proto3";
package timed;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Job {
  enum State { UNSPECIFIED = 0; STARTED = 1; FINISHED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  google.protobuf.Timestamp since = 2;
  google.protobuf.Duration lead = 3;
}
service Jobs {
  rpc Start(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      output: "Job.STARTED"
      set: { field: "job.since" to: "event.time" }
      set: { field: "job.lead" to: "request.lead" }
    };
  }
  rpc Finish(JobRequest) returns (Done) {
    option (conform.method).action = {
      input: "Job.STARTED"
      output: "Job.FINISHED"
      guard: "event.time > job.since + job.lead"
    };
  }
}
message StartRequest { google.protobuf.Duration lead = 1; }
message StartResponse { string job_id = 1; }
message JobRequest { string job_id = 1; }
message Done {}
"#;

fn ir_of(srcs: &[(&str, &str)]) -> Ir {
    let (ds, cel) = proto::compile_srcs("search", srcs);
    let a = conform_proto::front::analyze(&ds, &cel);
    a.ir.unwrap_or_else(|| panic!("{:?}", a.diagnostics))
}

fn searched(src: &str, limits: SearchLimits) -> Search {
    search(&ir_of(&[("model.proto", src)]), &limits).unwrap()
}

fn searched_bfs(src: &str, limits: SearchLimits) -> Search {
    search_each(&ir_of(&[("model.proto", src)]), &limits, &mut |_| {}).unwrap()
}

fn objects(objects: usize) -> SearchLimits {
    SearchLimits {
        objects,
        ..Default::default()
    }
}

fn actions(b: &Broken) -> Vec<&str> {
    b.steps.iter().map(|s| s.action.as_str()).collect()
}

fn jobs(dead: bool) -> String {
    let rpc = |n: &str, from: &str, to: &str| {
        format!("  rpc {n}({n}Request) returns (Done) {{\n    option (conform.method).action = {{ input: \"Job.{from}\" output: \"Job.{to}\" }};\n  }}\n")
    };
    let request = |n: &str| format!("message {n}Request {{\n  string job_id = 1;\n}}\n");
    let mut states = String::new();
    let mut rpcs = String::new();
    let mut requests = request("StartJob");
    if dead {
        states.push_str("    PARKED = 4;\n    RESTORED = 5;\n");
        rpcs.push_str(&rpc("UnparkJob", "PARKED", "RESTORED"));
        rpcs.push_str(&rpc("RestoreJob", "RESTORED", "FINISHED"));
        requests.push_str(&request("UnparkJob"));
        requests.push_str(&request("RestoreJob"));
    }
    rpcs.push_str(&rpc("FinishJob", "RUNNING", "FINISHED"));
    requests.push_str(&request("FinishJob"));
    format!(
        r#"syntax = "proto3";
package jobs;
import "conform/options.proto";
message Job {{
  enum State {{
    UNSPECIFIED = 0;
    QUEUED = 1;
    RUNNING = 2;
    FINISHED = 3 [(conform.state).terminal = true];
{states}  }}
  State state = 1;
}}
service Commands {{
  rpc SubmitJob(Empty) returns (SubmitJobResponse) {{
    option (conform.method).action = {{ output: "Job.QUEUED" }};
  }}
{start}{rpcs}}}
message Empty {{}}
message Done {{}}
message SubmitJobResponse {{
  string job_id = 1;
}}
{requests}"#,
        start = rpc("StartJob", "QUEUED", "RUNNING"),
    )
}

#[test]
fn a_lifecycle_is_searched_completely() {
    let r = searched_bfs(&jobs(false), objects(1));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert_eq!((r.states, r.steps), (4, 3), "{r:?}");
    assert!(r.never_taken.is_empty() && r.never_reached.is_empty());
    // Two jobs, whose names make no difference until they exist: job2 only after job1.
    let r = searched_bfs(&jobs(false), objects(2));
    assert_eq!(r.states, 1 + 3 + 9, "{r:?}");
    let r = searched(&jobs(false), objects(2));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert!(r.never_taken.is_empty() && r.never_reached.is_empty());
}

#[test]
fn an_event_time_guard_can_become_true_after_a_caller_waits() {
    for op in [">", "==", ">="] {
        let src = TIME_GUARD.replace("event.time >", &format!("event.time {op}"));
        let r = searched(&src, objects(1));
        assert!(r.complete && r.broken.is_none(), "{op}: {r:?}");
        assert!(
            r.never_taken.is_empty() && r.never_reached.is_empty(),
            "{op}: {r:?}"
        );
    }
}

#[test]
fn steps_and_states_out_of_reach_are_named() {
    let mut r = searched(&jobs(true), objects(1));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    r.never_taken.sort();
    assert_eq!(r.never_taken, ["Commands.RestoreJob", "Commands.UnparkJob"]);
    assert_eq!(r.never_reached, ["Job.parked", "Job.restored"]);
}

#[test]
fn a_broken_invariant_comes_with_the_shortest_run() {
    let ir = ir_of(&[("model.proto", OVERDRAW)]);
    let b = find_counterexample(&ir, &objects(1), &["StockCommands.Overdraw".into()])
        .unwrap()
        .expect("a broken rule");
    assert!(b.shortest, "{b:?}");
    assert_eq!(
        actions(&b),
        ["StockCommands.MakeLot", "StockCommands.Overdraw"],
        "{b:?}"
    );
    assert!(
        b.rule.contains("nonneg") && b.rule.contains("lot1"),
        "{b:?}"
    );
    assert!(!b.rule.contains("Lot/"), "{b:?}");
    assert_eq!(b.steps[0].states["lot1"], "avail");
    assert!(b.steps[1].states.is_empty(), "{b:?}");
}

#[test]
fn the_search_says_what_it_tried_and_where_it_stopped() {
    let limits = SearchLimits {
        states: 10,
        ..objects(1)
    };
    let r = searched_bfs(STOCK, limits);
    assert!(!r.complete && r.broken.is_none(), "{r:?}");
    assert_eq!(r.numbers, ["0", "1", "2"]);
    assert_eq!(r.messages, None);
    assert!(r.states >= 10 && r.steps >= 1, "{r:?}");
    assert!(r.never_taken.is_empty() && r.never_reached.is_empty());
}

const PARENT: &str = r#"syntax = "proto3";
package family;
import "conform/options.proto";
message Parent {
  option (conform.message).invariant = "this.state != family.Parent.State.DONE || this.open == 0";
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 open = 2;
}
message Child {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
  string parent_id = 2 [(conform.field).reference = "Parent"];
}
message Request { string parent_id = 1; string child_id = 2; }
message ParentRequest { string parent_id = 1; }
message Empty {}
service Family {
  rpc Open(ParentRequest) returns (Empty) { option (conform.method).action = {
    output: "Parent.OPEN"
    set: { field: "parent.open" to: "0" }
  }; }
  rpc Add(Request) returns (Empty) { option (conform.method).action = {
    input: "Parent.OPEN"
    output: ["Parent.OPEN", "Child.OPEN"]
    set: { field: "child.parent_id" to: "parent.id" }
    set: { field: "parent.open" to: "parent.open + 1" }
  }; }
  rpc CloseChild(Request) returns (Empty) { option (conform.method).action = {
    input: ["Parent.OPEN", "Child.OPEN"]
    output: ["Parent.OPEN", "Child.DONE"]
    guard: "child.parent_id == parent.id"
    set: { field: "parent.open" to: "parent.open - 1" }
  }; }
  rpc Close(ParentRequest) returns (Empty) { option (conform.method).action = {
    input: "Parent.OPEN"
    output: "Parent.DONE"
  }; }
}
"#;

#[test]
fn an_invariant_over_a_count_is_searched() {
    let ir = ir_of(&[("model.proto", PARENT)]);
    let b = find_counterexample(&ir, &objects(2), &["Family.Close".into()])
        .unwrap()
        .expect("a broken rule");
    assert_eq!(
        actions(&b),
        ["Family.Open", "Family.Add", "Family.Close"],
        "{b:?}"
    );
    assert!(
        b.rule.contains("Parent") && b.rule.contains("parent1"),
        "{b:?}"
    );
    let last = &b.steps[2];
    assert_eq!(last.objects["parent"], ["parent1"]);
    assert_eq!(last.states["parent1"], "done");
}

const LEASE: &str = r#"syntax = "proto3";
package lease;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Lease {
  enum State {
    UNSPECIFIED = 0;
    FREE = 1;
    HELD = 2 [(conform.state) = {
      leave_by: "this.until"
      on_leave_by: "Commands.Expire"
    }];
    CLOSED = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp until = 2;
}
service Commands {
  rpc Open(Empty) returns (OpenResponse) {
    option (conform.method).action = { output: "Lease.FREE" set: { field: "lease.until" to: "event.time" } };
  }
  rpc Take(TakeRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Lease.FREE"
      output: "Lease.HELD"
      set: { field: "lease.until" to: "event.time + request.window" }
    };
  }
  rpc Expire(LeaseRequest) returns (Empty) {
    option (conform.method).action = { input: "Lease.HELD" output: "Lease.FREE" };
  }
  rpc Close(LeaseRequest) returns (Empty) {
    option (conform.method).action = { input: "Lease.FREE" output: "Lease.CLOSED" };
  }
}
message Empty {}
message OpenResponse { string lease_id = 1; }
message LeaseRequest { string lease_id = 1; }
message TakeRequest { string lease_id = 1; google.protobuf.Duration window = 2; }
"#;

#[test]
fn a_duration_parameter_and_a_deadline_step_both_fire() {
    let r = searched(LEASE, objects(1));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert!(
        r.never_taken.is_empty() && r.never_reached.is_empty(),
        "{r:?}"
    );
}

#[test]
fn a_step_that_renews_a_deadline_ends_the_search() {
    let renewing = LEASE
        .replace(
            r#"input: "Lease.HELD" output: "Lease.FREE""#,
            r#"input: "Lease.HELD" output: "Lease.HELD" set: { field: "lease.until" to: "event.time + duration(\"60s\")" }"#,
        )
        .replace(
            r#"input: "Lease.FREE" output: "Lease.CLOSED""#,
            r#"input: "Lease.FREE | Lease.HELD" output: "Lease.CLOSED""#,
        );
    assert_ne!(renewing, LEASE);
    let r = searched(&renewing, objects(2));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    // Free, held or closed, times the orders in which two were made, changed and can be due.
    assert!(r.states < 100, "{r:?}");
    // However short its durations are, there is time for steps in between.
    let short = searched(&renewing.replace("60s", "1ms"), objects(1));
    assert!(short.complete && short.never_taken.is_empty(), "{short:?}");
    // But 1 ms beside 23 years is more than the clock can tell apart.
    let far = renewing.replace(r#"\"60s\")"#, r#"\"1ms\") + duration(\"200000h\")"#);
    assert_ne!(far, renewing);
    let refused = search(&ir_of(&[("model.proto", &far)]), &objects(1)).unwrap_err();
    assert!(
        refused.contains("0.001s and 720000000s are too far apart"),
        "{refused}"
    );
}

#[test]
fn a_duration_that_is_too_long_for_the_clock_is_named_once() {
    let long = LEASE.replace(
        r#"to: "event.time" }"#,
        r#"to: "event.time + duration(\"2000000h1ms\")" }"#,
    );
    assert_ne!(long, LEASE);
    let refused = search(&ir_of(&[("model.proto", &long)]), &objects(1)).unwrap_err();
    assert!(
        refused.contains("its duration 7200000000.001s is too long beside 0.001s, the shortest time that the clock counts"),
        "{refused}"
    );
}

#[test]
fn a_step_that_creates_two_objects_of_a_type_is_taken() {
    let pair = jobs(false)
        .replace(
            r#"output: "Job.QUEUED" }"#,
            r#"output: ["Job.QUEUED", "Job.QUEUED(other)"] }"#,
        )
        .replace(
            "message SubmitJobResponse {",
            "message SubmitJobResponse { string other_id = 2;",
        );
    let r = searched_bfs(&pair, objects(2));
    assert!(r.complete && r.never_taken.is_empty(), "{r:?}");
    assert_eq!(r.states, 1 + 9, "{r:?}");
    let r = searched(&pair, objects(2));
    assert!(r.complete && r.never_taken.is_empty(), "{r:?}");
}

fn many_numbers(guard: &str) -> String {
    let each = |f: &dyn Fn(usize) -> String| (0..12).map(f).collect::<Vec<_>>();
    format!(
        r#"syntax = "proto3";
package boxes;
import "conform/options.proto";
message Box {{
  enum State {{ UNSPECIFIED = 0; SHUT = 1 [(conform.state).terminal = true]; }}
  State state = 1;
{fields}}}
service Boxes {{
  rpc Make(MakeRequest) returns (Empty) {{
    option (conform.method).action = {{ output: "Box.SHUT" {set} {guard} }};
  }}
}}
message MakeRequest {{ string box_id = 1;
{fields}}}
message Empty {{}}
"#,
        fields = each(&|i| format!("  int64 n{i} = {};\n", i + 2)).concat(),
        set = each(&|i| format!("set: {{ field: \"box.n{i}\" to: \"request.n{i}\" }}")).join(" "),
    )
}

#[test]
fn the_search_stops_when_a_request_has_too_many_values_to_try() {
    let sum: Vec<String> = (0..12).map(|i| format!("request.n{i}")).collect();
    let guard = format!("guard: \"{} >= 0\"", sum.join(" + "));
    let limits = SearchLimits {
        attempts: 1_000,
        ..objects(1)
    };
    let r = searched_bfs(&many_numbers(&guard), limits);
    assert!(!r.complete && r.broken.is_none(), "{r:?}");
    assert_eq!((r.tried, r.steps), (1_000, 0), "{r:?}");
    assert_eq!(r.numbers, ["0", "1", "2"]);
}

#[test]
fn a_number_that_no_rule_reads_is_tried_once() {
    let r = searched(&many_numbers(""), objects(1));
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert_eq!((r.tried, r.states), (1, 2), "{r:?}");
    assert!(r.numbers.is_empty(), "{r:?}");
}

const SHOP: [(&str, &str); 5] = [
    (
        "orders.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/orders.proto"),
    ),
    (
        "shipments.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/shipments.proto"),
    ),
    (
        "billing.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/billing.proto"),
    ),
    (
        "fulfilment.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/fulfilment.proto"),
    ),
    (
        "shop.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/shop.proto"),
    ),
];

#[test]
fn messages_reach_their_receivers() {
    let ir = ir_of(&SHOP);
    let r = search(&ir, &objects(1)).unwrap();
    assert!(r.complete && r.broken.is_none(), "{r:?}");
    assert_eq!(r.messages, Some(1));
    assert!(
        r.never_taken.is_empty() && r.never_reached.is_empty(),
        "{r:?}"
    );
    let bfs = search_each(&ir, &objects(1), &mut |_| {}).unwrap();
    assert_eq!(bfs.messages, Some(2));
}

fn kitchen() -> Ir {
    kitchen_in("kitchen")
}

fn kitchen_in(fixture: &str) -> Ir {
    let files = ["pizza.proto", "oven.proto", "kitchen.proto"].map(|f| {
        let path = format!("{}/tests/fixtures/{fixture}/{f}", proto::CRATE);
        (f, std::fs::read_to_string(path).unwrap())
    });
    ir_of(&files.each_ref().map(|(f, text)| (*f, text.as_str())))
}

#[test]
fn a_run_takes_out_only_what_is_in_an_oven_together() {
    let mut most = 0;
    let found = search_each(&kitchen(), &objects(2), &mut |f| {
        let Some(tokens) = f.after.marking.get("Baking") else {
            return;
        };
        let ids: Vec<_> = tokens.iter().collect();
        let once: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(ids.len(), once.len(), "an object is in two tokens: {ids:?}");
        most = most.max(tokens.len());
    })
    .unwrap();
    assert!(found.complete && found.broken.is_none(), "{found:?}");
    assert!(found.never_taken.is_empty() && found.never_reached.is_empty());
    assert_eq!(most, 2, "two ovens are in use at once");
}

#[test]
fn a_run_through_a_place_of_two_objects_is_told() {
    let mut ir = kitchen();
    let ty = ir.type_index("Pizza").unwrap();
    let states = &ir.types[ty].states;
    let state = states.iter().position(|s| s.name == "plated").unwrap();
    ir.model_invariants.push(ModelInvariantIr {
        name: "never_plated".to_owned(),
        module: None,
        ty,
        formula: Formula::Not(Box::new(Formula::InState { var: 0, ty, state })),
        span: ir.types[ty].span,
    });
    let broken = find_counterexample(&ir, &objects(2), &[]).unwrap().unwrap();
    let steps = ["Toss", "Top", "Bake", "TakeOut", "Plate"];
    let taken = actions(&broken);
    let taken = taken.iter().map(|a| a.rsplit('.').next().unwrap());
    let taken: Vec<_> = taken.filter(|a| *a != "TurnOn").collect();
    assert_eq!(taken, steps, "{broken:?}");
    let bake = broken.steps.iter().find(|s| s.action.ends_with("Bake"));
    let states: Vec<_> = bake.unwrap().states.values().collect();
    assert_eq!(states, ["Baking", "Baking"]);
}

#[test]
fn the_clock_of_the_search_takes_whole_tokens() {
    let found = search_each(&kitchen_in("timed_kitchen"), &objects(1), &mut |_| {}).unwrap();
    assert!(found.complete && found.broken.is_none(), "{found:?}");
    let missed = (&found.never_taken, &found.never_reached);
    assert!(missed.0.is_empty() && missed.1.is_empty(), "{missed:?}");
}

#[test]
fn select_channel_receiver_does_not_branch_over_subsets() {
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
}
service Items {
  rpc Pick(PickRequest) returns (PickResponse) {
    option (conform.method).action = {
      output: "Item.PICKED"
      set: { field: "item.order_id" to: "request.order_id" }
    };
  }
  rpc Pack(PackRequest) returns (PackResponse) {
    option (conform.method).action = { input: "Item.PICKED" output: "Item.PACKED" };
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
    let ir = ir_of(&[
        ("orders.proto", orders),
        ("items.proto", items),
        ("shop.proto", shop),
    ]);
    let mut saw_two_at_once = false;
    let found = search_each(&ir, &objects(2), &mut |f| {
        let Some(step) = f.step else { return };
        if step.action != "Items.DropAll" {
            return;
        }
        let moved = step.objects.get("picked").map_or(0, Vec::len)
            + step.objects.get("packed").map_or(0, Vec::len);
        if moved == 2 {
            saw_two_at_once = true;
        }
        // After DropAll for order_id, NO item of that order may remain in PICKED or PACKED.
        let ord = f.data["order_id"].as_str().unwrap();
        for place in ["ItemPicked", "ItemPacked"] {
            if let Some(tokens) = f.after.marking.get(place) {
                for id in tokens {
                    assert_ne!(
                        f.after.objects[id]
                            .attributes
                            .get("order_id")
                            .and_then(|v| v.as_str()),
                        Some(ord),
                        "DropAll left a matching item behind: {step:?}"
                    );
                }
            }
        }
    })
    .unwrap();
    assert!(found.broken.is_none(), "{found:?}");
    assert!(found.never_taken.is_empty(), "{:?}", found.never_taken);
    assert!(found.never_reached.is_empty(), "{:?}", found.never_reached);
    assert!(
        saw_two_at_once,
        "expected DropAll to move two matching items atomically"
    );
}

#[test]
fn correlation_place_channel_receiver_moves_matching_pairs_only() {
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
    let ir = ir_of(&[
        ("orders.proto", orders),
        ("couriers.proto", couriers),
        ("dispatch.proto", dispatch),
    ]);
    let found = search(&ir, &objects(2)).unwrap();
    assert!(found.broken.is_none(), "{found:?}");
    assert!(found.never_taken.is_empty(), "{:?}", found.never_taken);
    assert!(found.never_reached.is_empty(), "{:?}", found.never_reached);
    let sound = conform_verify::compositional::compositional_soundness(&ir, &found).unwrap();
    assert!(sound.ok, "{sound:#?}");
}
