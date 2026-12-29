//! Tests for the algebraic net analyzer (`marking equation` + unmarked-cotrap cuts + bounded `Checker` replay + A*
//! counterexample finder).

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_proto::ir::Ir;
use conform_verify::{find_counterexample, search, SearchLimits};
use std::time::Instant;

fn ir_of(srcs: &[(&str, &str)]) -> Ir {
    let (ds, cel) = proto::compile_srcs("algebra", srcs);
    let a = conform_proto::front::analyze(&ds, &cel);
    a.ir.unwrap_or_else(|| panic!("{:?}", a.diagnostics))
}

const FLAG_NEW: &str = r#"syntax = "proto3";
package t;
import "buf/validate/validate.proto";
import "conform/options.proto";
message Task {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  option (buf.validate.message).cel = { id: "approved_was_urgent" expression: "!this.approved || this.urgent" };
  State state = 1;
  bool urgent = 2;
  bool approved = 3;
}
service T {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = {
      output: "Task.OPEN"
      set: { field: "task.urgent" to: "false" }
      set: { field: "task.approved" to: "false" }
    };
  }
  rpc Approve(TaskRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Task.OPEN"
      output: "Task.OPEN"
      guard: "task.urgent && !task.approved"
      set: { field: "task.approved" to: "true" }
    };
  }
  rpc Flag(TaskRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Task.OPEN"
      output: "Task.OPEN"
      guard: "!task.urgent"
      set: { field: "task.urgent" to: "true" }
    };
  }
  rpc Finish(TaskRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Task.OPEN"
      output: "Task.DONE"
      guard: "task.approved"
    };
  }
}
message MakeRequest {}
message MakeResponse { string task_id = 1; }
message TaskRequest { string task_id = 1; }
message Empty {}
"#;

const DELIVERY: &str = r#"syntax = "proto3";
package delivery.v1;
import "buf/validate/validate.proto";
import "conform/options.proto";
message File {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  option (buf.validate.message).cel = { id: "archived_was_picked_up" expression: "!this.archived || this.picked_up" };
  option (buf.validate.message).cel = { id: "removed_was_archived" expression: "!this.source_removed || this.archived" };
  State state = 1;
  bool picked_up = 3;
  bool archived = 4;
  bool source_removed = 5;
}
service Delivery {
  rpc Receive(ReceiveRequest) returns (ReceiveResponse) {
    option (conform.method).action = {
      output: "File.OPEN"
      set: { field: "file.picked_up" to: "false" }
      set: { field: "file.archived" to: "false" }
      set: { field: "file.source_removed" to: "false" }
    };
  }
  rpc PickUp(FileRequest) returns (FileResponse) {
    option (conform.method).action = {
      input: "File.OPEN"
      output: "File.OPEN"
      guard: "!file.picked_up"
      set: { field: "file.picked_up" to: "true" }
    };
  }
  rpc Archive(FileRequest) returns (FileResponse) {
    option (conform.method).action = {
      input: "File.OPEN"
      output: "File.OPEN"
      guard: "file.picked_up && !file.archived"
      set: { field: "file.archived" to: "true" }
    };
  }
  rpc RemoveSource(RemoveRequest) returns (FileResponse) {
    option (conform.method).action = {
      input: "File.OPEN"
      output: "File.OPEN"
      guard: "file.archived && file.source_removed == false"
      set: { field: "file.source_removed" to: "request.removed" }
    };
  }
  rpc Finish(FinishRequest) returns (FileResponse) {
    option (conform.method).action = {
      input: "File.OPEN"
      output: "File.DONE"
      guard: "file.source_removed == true"
    };
  }
}
message ReceiveRequest { string name = 1; }
message ReceiveResponse { string file_id = 1; }
message FileRequest { string file_id = 1; }
message RemoveRequest { string file_id = 1; bool removed = 2; }
message FileResponse {}
message FinishRequest { string file_id = 1; }
"#;

const OVERDRAW: &str = include_str!("fixtures/numeric/overdraw.proto");

const TODO: &str = r#"syntax = "proto3";
package todo;
import "conform/options.proto";
message Task {
  enum State { UNSPECIFIED = 0; TODO = 1; DOING = 2; DONE = 3 [(conform.state).terminal = true]; }
  State state = 1;
  string person_id = 2 [(conform.field).reference = "Person"];
}
message Person {
  option (conform.message).invariant = "this.doing <= 1";
  enum State { UNSPECIFIED = 0; FREE = 1; BUSY = 2; LEFT = 3 [(conform.state).terminal = true]; }
  State state = 1;
  int64 doing = 2;
}
service Todo {
  rpc AddPerson(PersonRequest) returns (Empty) { option (conform.method).action = {
    output: "Person.FREE"
    set: { field: "person.doing" to: "0" }
  }; }
  rpc AddTask(StartRequest) returns (Empty) { option (conform.method).action = {
    input: "Person.FREE"
    output: ["Person.FREE", "Task.TODO"]
    set: { field: "task.person_id" to: "person.id" }
  }; }
  rpc Start(StartRequest) returns (Empty) { option (conform.method).action = {
    input: ["Task.TODO", "Person.FREE"]
    output: ["Task.DOING", "Person.BUSY"]
    guard: "task.person_id == person.id"
    set: { field: "person.doing" to: "person.doing + 1" }
  }; }
  rpc Finish(StartRequest) returns (Empty) { option (conform.method).action = {
    input: ["Task.DOING", "Person.BUSY"]
    output: ["Task.DONE", "Person.FREE"]
    guard: "task.person_id == person.id"
    set: { field: "person.doing" to: "person.doing - 1" }
  }; }
}
message PersonRequest { string person_id = 1; }
message StartRequest { string task_id = 1; string person_id = 2; }
message Empty {}
"#;

const STORE: &str = r#"syntax = "proto3";
package store;
import "conform/options.proto";
message Bag {
  enum State { UNSPECIFIED = 0; STOCKED = 1; SOLD = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message BagSold { }
service Store {
  rpc Restock(RestockRequest) returns (RestockResponse) {
    option (conform.method).action = { output: "Bag.STOCKED" };
  }
  rpc Buy(BuyRequest) returns (BuyResponse) {
    option (conform.method).action = {
      input: "Bag.STOCKED"
      output: "Bag.SOLD"
      emit: "store.BagSold{}"
    };
  }
}
message RestockRequest {}
message RestockResponse { string bag_id = 1; }
message BuyRequest { string bag_id = 1; }
message BuyResponse {}
"#;

const KITCHEN: &str = r#"syntax = "proto3";
package kitchen;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";
message Ingredient {
  enum State { UNSPECIFIED = 0; DOUGH = 1; SAUCE = 2; CHEESE = 3; USED = 4 [(conform.state).terminal = true]; }
  State state = 1;
}
message Oven {
  enum State { UNSPECIFIED = 0; FREE = 1; BUSY = 2; OFF = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Pizza {
  enum State {
    UNSPECIFIED = 0;
    BAKING = 1 [(conform.state) = { leave_by: "this.since + duration(\"8m\")" on_leave_by: "Kitchen.Ring" }];
    DUE = 2;
    OUT = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp since = 2;
  string oven_id = 3 [(conform.field).reference = "Oven"];
}
message PizzaBaked {}
service Kitchen {
  rpc Unpack(Empty) returns (UnpackResponse) { option (conform.method).action = {
    output: ["Ingredient.DOUGH(d)", "Ingredient.SAUCE(s)", "Ingredient.CHEESE(c)"]
  }; }
  rpc TurnOn(Empty) returns (OvenResponse) { option (conform.method).action = {
    output: "Oven.FREE(o)"
  }; }
  rpc Bake(BakeRequest) returns (BakeResponse) { option (conform.method).action = {
    input: ["Ingredient.DOUGH(d)", "Ingredient.SAUCE(s)", "Ingredient.CHEESE(c)", "Oven.FREE(o)"]
    output: ["Ingredient.USED(d)", "Ingredient.USED(s)", "Ingredient.USED(c)", "Oven.BUSY(o)", "Pizza.BAKING(p)"]
    set: { field: "p.since" to: "event.time" }
    set: { field: "p.oven_id" to: "o.id" }
  }; }
  rpc Ring(PizzaRequest) returns (Empty) { option (conform.method).action = {
    input: "Pizza.BAKING(p)"
    output: "Pizza.DUE(p)"
  }; }
  rpc TakeOut(TakeOutRequest) returns (Empty) { option (conform.method).action = {
    input: ["Pizza.DUE(p)", "Oven.BUSY(o)"]
    output: ["Pizza.OUT(p)", "Oven.FREE(o)"]
    guard: "p.oven_id == o.id"
    emit: "kitchen.PizzaBaked{}"
  }; }
  rpc TurnOff(OvenRequest) returns (Empty) { option (conform.method).action = {
    input: "Oven.FREE(o)"
    output: "Oven.OFF(o)"
  }; }
}
message Empty {}
message UnpackResponse { string d_id = 1; string s_id = 2; string c_id = 3; }
message OvenResponse { string o_id = 1; }
message OvenRequest { string o_id = 1; }
message BakeRequest { string d_id = 1; string s_id = 2; string c_id = 3; string o_id = 4; }
message BakeResponse { string p_id = 1; }
message PizzaRequest { string p_id = 1; }
message TakeOutRequest { string p_id = 1; string o_id = 2; }
"#;

const SHOP: &str = r#"syntax = "proto3";
package shop;
import "conform/options.proto";
message Meal {
  enum State { UNSPECIFIED = 0; READY = 1; EATEN = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
service Shop {
  rpc Plate(Empty) returns (MealResponse) {
    option (conform.method).action = { output: "Meal.READY(m)" };
  }
  rpc Eat(MealRequest) returns (Empty) {
    option (conform.method).action = { input: "Meal.READY(m)" output: "Meal.EATEN(m)" };
  }
}
message Empty {}
message MealResponse { string m_id = 1; }
message MealRequest { string m_id = 1; }
"#;

const PIZZERIA: &str = r#"syntax = "proto3";
package pizzeria;
import "conform/options.proto";
import "store.proto";
import "kitchen.proto";
import "shop.proto";
option (conform.file).channel = {
  from: "store.BagSold"
  to: "kitchen.Kitchen.Unpack"
};
option (conform.file).channel = {
  from: "kitchen.PizzaBaked"
  to: "shop.Shop.Plate"
};
"#;

#[test]
fn joined_composite_with_cycle_and_ingredients_is_decided_deterministically() {
    let ir = ir_of(&[
        ("store.proto", STORE),
        ("kitchen.proto", KITCHEN),
        ("shop.proto", SHOP),
        ("pizzeria.proto", PIZZERIA),
    ]);
    let first = search(&ir, &SearchLimits::default()).unwrap();
    let second = search(&ir, &SearchLimits::default()).unwrap();
    assert_eq!(first, second, "analysis must be deterministic");
    assert!(first.complete, "{first:?}");
    assert!(first.broken.is_none(), "{first:?}");
    assert!(first.never_taken.is_empty(), "{first:?}");
    assert!(first.never_reached.is_empty(), "{first:?}");
    assert!(
        first.states < 100,
        "expected additive state count, got {}",
        first.states
    );
    for ty in 0..ir.types.len() {
        for s in 0..ir.types[ty].states.len() {
            assert!(
                first.seen.ways.contains(&(ty, s)),
                "missing way from {}.{}",
                ir.types[ty].name,
                ir.types[ty].states[s].name
            );
        }
    }
}

#[test]
fn boolean_self_loop_chains_are_decided() {
    for (name, src) in [("flag_new", FLAG_NEW), ("delivery", DELIVERY)] {
        let ir = ir_of(&[("model.proto", src)]);
        let found = search(&ir, &SearchLimits::default()).unwrap();
        assert!(found.complete, "{name}: {found:?}");
        assert!(found.broken.is_none(), "{name}: {found:?}");
        assert!(found.never_taken.is_empty(), "{name}: {found:?}");
        assert!(found.never_reached.is_empty(), "{name}: {found:?}");
        for ty in 0..ir.types.len() {
            for s in 0..ir.types[ty].states.len() {
                assert!(
                    found.seen.ways.contains(&(ty, s)),
                    "{name}: missing way from ({ty}, {s})"
                );
            }
        }
    }
}

#[test]
fn fractional_lp_resolves_to_integer_steps() {
    let src = r#"syntax = "proto3";
package frac;
import "conform/options.proto";
message Item {
  enum State { UNSPECIFIED = 0; RAW = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
service Items {
  rpc Make(Empty) returns (MakeResponse) {
    option (conform.method).action = { output: "Item.RAW(a)" };
  }
  rpc FinishPair(PairRequest) returns (Empty) {
    option (conform.method).action = {
      input: ["Item.RAW(a)", "Item.RAW(b)"]
      output: ["Item.DONE(a)", "Item.DONE(b)"]
    };
  }
}
message Empty {}
message MakeResponse { string a_id = 1; }
message PairRequest { string a_id = 1; string b_id = 2; }
"#;
    let ir = ir_of(&[("frac.proto", src)]);
    let found = search(&ir, &SearchLimits::default()).unwrap();
    assert!(found.complete, "{found:?}");
    assert!(found.never_taken.is_empty(), "{found:?}");
    assert!(found.never_reached.is_empty(), "{found:?}");
}

#[test]
fn unmarked_cotrap_proves_step_unreachable() {
    let src = r#"syntax = "proto3";
package dead;
import "conform/options.proto";
message A {
  enum State { UNSPECIFIED = 0; ONE = 1; TWO = 2; THREE = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
service Dead {
  rpc Cycle(ARequest) returns (Empty) {
    option (conform.method).action = { input: "A.ONE" output: "A.TWO" };
  }
  rpc Back(ARequest) returns (Empty) {
    option (conform.method).action = { input: "A.TWO" output: "A.ONE" };
  }
}
message ARequest { string a_id = 1; }
message Empty {}
"#;
    let ir = ir_of(&[("dead.proto", src)]);
    let found = search(&ir, &SearchLimits::default()).unwrap();
    assert!(found.complete, "{found:?}");
    assert_eq!(found.never_taken, ["Dead.Cycle", "Dead.Back"]);
}

#[test]
fn counterexample_finder_returns_shortest_and_stops_quickly_on_counter() {
    let stays_free = TODO.replace(
        r#""Person.BUSY"]
    guard: "task.person_id == person.id"
    set: { field: "person.doing" to: "person.doing + 1""#,
        r#""Person.FREE"]
    guard: "task.person_id == person.id"
    set: { field: "person.doing" to: "person.doing + 1""#,
    );
    assert_ne!(stays_free, TODO);
    let ir = ir_of(&[("todo.proto", &stays_free)]);
    let b = find_counterexample(&ir, &SearchLimits::default(), &["Todo.Start".into()])
        .unwrap()
        .expect("counterexample");
    assert!(b.shortest, "{b:?}");
    assert_eq!(b.steps.len(), 5, "{b:?}");

    let ir = ir_of(&[("overdraw.proto", OVERDRAW)]);
    let b = find_counterexample(
        &ir,
        &SearchLimits::default(),
        &["StockCommands.Overdraw".into()],
    )
    .unwrap()
    .expect("counterexample");
    assert!(b.shortest, "{b:?}");
    assert_eq!(b.steps.len(), 2, "{b:?}");

    let counter = r#"syntax = "proto3";
package counter;
import "conform/options.proto";
message Count {
  enum State { UNSPECIFIED = 0; OPEN = 1; SHUT = 2 [(conform.state).terminal = true]; }
  option (conform.message).invariant = "this.n <= 1000";
  State state = 1;
  int64 n = 2;
}
service Counts {
  rpc Open(CountRequest) returns (Empty) {
    option (conform.method).action = { output: "Count.OPEN" set: { field: "count.n" to: "0" } };
  }
  rpc Add(CountRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Count.OPEN"
      output: "Count.OPEN"
      set: { field: "count.n" to: "count.n + 1" }
    };
  }
  rpc Shut(CountRequest) returns (Empty) {
    option (conform.method).action = { input: "Count.OPEN" output: "Count.SHUT" };
  }
}
message CountRequest { string count_id = 1; }
message Empty {}
"#;
    let ir = ir_of(&[("counter.proto", counter)]);
    let t0 = Instant::now();
    let res = find_counterexample(&ir, &SearchLimits::default(), &["Counts.Add".into()]).unwrap();
    assert!(res.is_none(), "{res:?}");
    assert!(t0.elapsed().as_secs() < 5, "took {:?}", t0.elapsed());
}

#[test]
fn unguarded_dynamic_bool_update_is_reachable() {
    let src = r#"syntax = "proto3";
package dynbool;
import "conform/options.proto";
message Task {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  option (conform.message).invariant = "this.state != dynbool.Task.State.DONE";
  State state = 1;
  bool flag = 2;
}
service T {
  rpc Make(Empty) returns (MakeResponse) {
    option (conform.method).action = { output: "Task.OPEN" set: { field: "task.flag" to: "false" } };
  }
  rpc SetFlag(SetRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Task.OPEN"
      output: "Task.OPEN"
      set: { field: "task.flag" to: "request.flag" }
    };
  }
  rpc Finish(TaskRequest) returns (Empty) {
    option (conform.method).action = {
      input: "Task.OPEN"
      output: "Task.DONE"
      guard: "task.flag"
    };
  }
}
message Empty {}
message MakeResponse { string task_id = 1; }
message SetRequest { string task_id = 1; bool flag = 2; }
message TaskRequest { string task_id = 1; }
"#;
    let ir = ir_of(&[("dynbool.proto", src)]);
    let found = search(&ir, &SearchLimits::default()).unwrap();
    assert!(
        found.broken.is_some(),
        "expected Finish to be reachable: {found:?}"
    );
}

#[test]
fn batch_create_finds_true_two_step_shortest_counterexample() {
    let src = r#"syntax = "proto3";
package batch;
import "conform/options.proto";
message Item {
  option (conform.message).invariant = "this.state != batch.Item.State.DONE";
  enum State { UNSPECIFIED = 0; RAW = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
}

service B {
  rpc MakePair(Empty) returns (Pair) { option (conform.method).action = { output: ["Item.RAW(a)", "Item.RAW(b)"] }; }
  rpc FinishPair(Pair) returns (Empty) { option (conform.method).action = {
    input: ["Item.RAW(a)", "Item.RAW(b)"]
    output: ["Item.DONE(a)", "Item.DONE(b)"]
  }; }
}
message Empty {}
message Pair { string a_id = 1; string b_id = 2; }
"#;
    let ir = ir_of(&[("batch.proto", src)]);
    let b = find_counterexample(&ir, &SearchLimits::default(), &["B.FinishPair".into()])
        .unwrap()
        .expect("expected 2-transition counterexample");
    assert_eq!(b.steps.len(), 2, "{b:?}");
    assert!(b.shortest, "{b:?}");
}

#[test]
fn search_handles_steps_joined_by_equal_reference_fields() {
    let src = r#"syntax = "proto3";
package refs;
import "conform/options.proto";
message Left {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
  string resource_id = 2 [(conform.field).reference = "Resource"];
}
message Right {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
  string resource_id = 2 [(conform.field).reference = "Resource"];
}
message Resource {
  enum State { UNSPECIFIED = 0; OPEN = 1 [(conform.state).terminal = true]; }
  State state = 1;
}
service C {
  rpc Make(MakeRequest) returns (MakeResponse) { option (conform.method).action = {
    output: ["Left.OPEN(left)", "Right.OPEN(right)"]
    set: { field: "left.resource_id" to: "request.resource_id" }
    set: { field: "right.resource_id" to: "request.resource_id" }
  }; }
  rpc Join(JoinRequest) returns (Empty) { option (conform.method).action = {
    input: ["Left.OPEN(left)", "Right.OPEN(right)"]
    output: ["Left.DONE(left)", "Right.DONE(right)"]
    guard: "left.resource_id == right.resource_id"
  }; }
}
message MakeRequest { string resource_id = 1 [(conform.field).reference = "Resource"]; }
message MakeResponse { string left_id = 1; string right_id = 2; }
message JoinRequest { string left_id = 1; string right_id = 2; }
message Empty {}
"#;
    let ir = ir_of(&[("refs.proto", src)]);
    let found = search(&ir, &SearchLimits::default()).unwrap();
    assert!(found.complete, "{found:?}");
    assert!(found.broken.is_none(), "{found:?}");
    assert!(found.never_taken.is_empty(), "{found:?}");
}
