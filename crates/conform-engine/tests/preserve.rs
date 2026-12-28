//! State-preserving arcs at run time: repeated, optional, bound and independent arcs, deadlines, one event per firing,
//! and replay.
#![allow(clippy::result_large_err)]

mod common;
use common::*;
use conform_engine::Engine;
use serde_json::{json, Value};

const MODEL: &str = r#"
syntax = "proto3";
package p;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Item {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1;
    HELD = 2 [(conform.state) = { leave_by: "this.since + this.lead" }];
    SHUT = 3;
    DONE = 4 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 seen = 2;
  google.protobuf.Timestamp since = 3;
  google.protobuf.Duration lead = 4;
}
message Box {
  enum State { UNSPECIFIED = 0; NEW = 1; USED = 2; END = 3 [(conform.state).terminal = true]; }
  State state = 1;
  int64 seen = 2;
}
service C {
  rpc Add(AddReq) returns (Res) { option (conform.method).action = {
    output: "Item.OPEN"
    set: { field: "item.seen" to: "0" }
    set: { field: "item.since" to: "event.time" }
    set: { field: "item.lead" to: "request.lead" }
  }; }
  rpc AddBox(BoxReq) returns (Res) { option (conform.method).action = {
    output: "Box.NEW"
    set: { field: "box.seen" to: "0" }
  }; }
  rpc Hold(One) returns (Res) { option (conform.method).action = {
    input: "Item.OPEN"
    output: "Item.HELD"
    set: { field: "item.since" to: "event.time" }
  }; }
  rpc Shut(One) returns (Res) { option (conform.method).action = { input: "Item.OPEN" output: "Item.SHUT" }; }
  rpc Sweep(Two) returns (Res) { option (conform.method).action = {
    input: ["Item.OPEN(one) | Item.HELD(one)", "Item.OPEN(two) | Item.HELD(two)"]
    output: ["Item.OPEN(one) | Item.HELD(one)", "Item.OPEN(two) | Item.HELD(two)"]
  }; }
  rpc Peek(One) returns (Res) { option (conform.method).action = {
    input: "Item.OPEN | Item.HELD"
    output: "Item.OPEN | Item.HELD"
  }; }
  rpc Weigh(Both) returns (Res) { option (conform.method).action = {
    input: ["Item.OPEN | Item.HELD", "Box.NEW | Box.USED"]
    output: ["Item.OPEN | Item.HELD", "Box.NEW | Box.USED"]
    set: { field: "item.since" to: "event.time" }
    set: { field: "box.seen" to: "3" }
  }; }
}
message AddReq { string item_id = 1; google.protobuf.Duration lead = 2; }
message One { string item_id = 1; }
message BoxReq { string box_id = 1; }
message Both { string box_id = 1; string item_id = 2; }
message Two { string one_id = 1; string two_id = 2; }
message Res {}
"#;

fn run(
    e: &mut Engine,
    t: &str,
    b: &[(&str, &str)],
    request: Value,
    second: u32,
) -> Result<conform_engine::FireOutcome, conform_engine::EngineError> {
    let mut r = req(t, b, request);
    r.occurred_at = Some(format!("2099-01-01T10:00:{second:02}Z"));
    e.fire(&r)
}

fn look(c: &mut postgres::Client, id: &str) -> (String, String, Option<String>) {
    let row = c
        .query_one(
            "SELECT l.state, coalesce(l.attributes->>'seen', ''), l.leave_by::text FROM object_latest l JOIN object o ON o.id = l.id WHERE o.external_id = $1",
            &[&id],
        )
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

fn events(c: &mut postgres::Client) -> i64 {
    c.query_one("SELECT count(*) FROM event", &[])
        .unwrap()
        .get(0)
}

fn setup() -> Option<(Engine, postgres::Client)> {
    let (mut e, c) = fresh(MODEL)?;
    e.migrate().unwrap();
    for id in ["a", "h", "s"] {
        let add = json!({"item_id": id, "lead": "10s"});
        run(&mut e, "Add", &[], add, 0).unwrap();
    }
    run(&mut e, "AddBox", &[], json!({"box_id": "b"}), 0).unwrap();
    run(&mut e, "Hold", &[("item", "h")], json!({"item_id": "h"}), 1).unwrap();
    run(&mut e, "Shut", &[("item", "s")], json!({"item_id": "s"}), 1).unwrap();
    Some((e, c))
}

#[test]
fn two_mixed_arcs_keep_every_state_in_one_event() {
    let Some((mut e, mut c)) = setup() else {
        return;
    };
    let before = events(&mut c);
    let shut = look(&mut c, "s");
    let refused = run(
        &mut e,
        "Sweep",
        &[("one", "a"), ("two", "s")],
        json!({"one_id": "a", "two_id": "s"}),
        2,
    );
    assert!(refused.is_err());
    assert_eq!(events(&mut c), before);
    assert_eq!(look(&mut c, "s"), shut);
    assert_eq!(look(&mut c, "a").0.to_lowercase(), "open");

    let held = look(&mut c, "h");
    run(
        &mut e,
        "Sweep",
        &[("one", "a"), ("two", "h")],
        json!({"one_id": "a", "two_id": "h"}),
        3,
    )
    .unwrap();
    assert_eq!(events(&mut c), before + 1);
    let a = look(&mut c, "a");
    assert_eq!(a.0.to_lowercase(), "open");
    let h = look(&mut c, "h");
    assert_eq!(h.0.to_lowercase(), "held");
    assert_eq!(h.2, held.2);
    assert!(h.2.is_some());
    assert!(e.replay().unwrap().ok());
}

#[test]
fn independent_arcs_keep_their_own_states() {
    let Some((mut e, mut c)) = setup() else {
        return;
    };
    let (a, h) = (look(&mut c, "a"), look(&mut c, "h"));
    run(&mut e, "Peek", &[("item", "h")], json!({"item_id": "h"}), 2).unwrap();
    assert_eq!(look(&mut c, "h"), h);

    let before = events(&mut c);
    run(
        &mut e,
        "Weigh",
        &[("item", "a"), ("box", "b")],
        json!({"item_id": "a", "box_id": "b"}),
        4,
    )
    .unwrap();
    assert_eq!(events(&mut c), before + 1);
    assert_eq!(look(&mut c, "a").0, a.0);
    assert_eq!(look(&mut c, "b").0.to_lowercase(), "new");
    assert_eq!(look(&mut c, "b").1, "3");

    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_time_update_recomputes_the_preserved_deadline() {
    let src = MODEL.replace(
        "output: \"Item.OPEN | Item.HELD\"
  }; }",
        "output: \"Item.OPEN | Item.HELD\"
    set: { field: \"item.since\" to: \"event.time\" }
  }; }",
    );
    assert_ne!(src, MODEL);
    let Some((mut e, mut c)) = fresh(&src) else {
        return;
    };
    e.migrate().unwrap();
    let add = json!({"item_id": "h", "lead": "10s"});
    run(&mut e, "Add", &[], add, 0).unwrap();
    run(&mut e, "Hold", &[("item", "h")], json!({"item_id": "h"}), 1).unwrap();
    let old = look(&mut c, "h");
    run(&mut e, "Peek", &[("item", "h")], json!({"item_id": "h"}), 9).unwrap();
    let new = look(&mut c, "h");
    assert_eq!(new.0, old.0);
    assert_ne!(new.2, old.2);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_preserving_timeout_must_update_a_time_attribute() {
    let timeout = MODEL
        .replace(
            "leave_by: \"this.since + this.lead\"",
            "leave_by: \"this.since + this.lead\" on_leave_by: \"C.Late\"",
        )
        .replace(
            "  rpc Sweep(",
            "  rpc Late(One) returns (Res) {\n    option (conform.method).action = { input: \"Item.HELD\" output: \"Item.HELD\" set: { field: \"item.since\" to: \"event.time\" } };\n  }\n  rpc Sweep(",
        );
    unverified(&timeout).map(|_| ()).unwrap();
    let stuck = timeout.replace(
        "output: \"Item.HELD\" set: { field: \"item.since\" to: \"event.time\" }",
        "output: \"Item.HELD\" set: { field: \"item.seen\" to: \"1\" }",
    );
    assert_ne!(stuck, timeout);
    let a = proto::analyze_src(&stuck);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("fire forever")),
        "{:#?}",
        a.diagnostics
    );
}
