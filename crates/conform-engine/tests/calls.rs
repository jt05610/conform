//! `Engine::call` and what a caller sees: the texts of refusals, limits of ids, and repeated event ids.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError, FireOutcome};
use serde_json::{json, Value};
use uuid::Uuid;

fn todo() -> Option<Engine> {
    let read = |f: &str| {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../conform-cli/tests/fixtures/todo"
        );
        std::fs::read_to_string(format!("{dir}/{f}")).unwrap()
    };
    let srcs = ["todo.proto", "notify.proto", "app.proto"].map(|f| (f, read(f)));
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (set, cel) = proto::compile_srcs("app", &srcs);
    let model = conform_engine::Model::load_unverified(&set, &cel).unwrap();
    let mut e = Engine::connect_unverified(&fresh_dsn()?, model).unwrap();
    e.migrate().unwrap();
    Some(e)
}

fn call(
    e: &mut Engine,
    rpc: &str,
    id: Uuid,
    r: Value,
) -> Result<(FireOutcome, Value), EngineError> {
    let commands = e.model().commands();
    let command = commands.iter().find(|c| c.rpc == rpc).unwrap();
    e.call(command, id, r)
}

fn text(e: &mut Engine, rpc: &str, r: Value) -> String {
    call(e, rpc, Uuid::new_v4(), r).unwrap_err().to_string()
}

fn ok(e: &mut Engine, rpc: &str, r: Value) -> Value {
    call(e, rpc, Uuid::new_v4(), r).unwrap().1
}

#[test]
fn a_refusal_speaks_of_the_users_objects_and_states() {
    let Some(mut e) = todo() else { return };
    ok(&mut e, "todo.Todo/AddPerson", json!({"person_id": "ann"}));
    for task in ["milk", "bread"] {
        ok(
            &mut e,
            "todo.Todo/AddTask",
            json!({"task_id": task, "person_id": "ann"}),
        );
    }
    let start = |task: &str| json!({"task_id": task, "person_id": "ann"});
    ok(&mut e, "todo.Todo/Start", start("milk"));
    let mut refused = |rpc: &str, r: Value| text(&mut e, rpc, r);
    assert_eq!(
        refused("todo.Todo/Start", start("bread")),
        "Start: ann is busy, not free"
    );
    assert_eq!(
        refused("todo.Todo/Start", start("eggs")),
        "Start: there is no Task eggs"
    );
    assert_eq!(
        refused(
            "todo.Todo/AddTask",
            json!({"task_id": "milk", "person_id": "ann"})
        ),
        "AddTask: there is a Task milk already"
    );
    let long = "x".repeat(513);
    for (id, want) in [
        ("", "it needs one id"),
        (long.as_str(), "512"),
        ("a\0b", "U+0000"),
    ] {
        let text = refused(
            "todo.Todo/AddTask",
            json!({"task_id": id, "person_id": "ann"}),
        );
        assert!(text.contains(want), "{text}");
        assert!(text.contains("task_id"), "{text}");
    }
    assert!(refused("todo.Todo/Start", start("")).contains("task_id"));
    ok(
        &mut e,
        "todo.Todo/AddTask",
        json!({"task_id": "x".repeat(512), "person_id": "ann"}),
    );
    ok(&mut e, "todo.Todo/AddPerson", json!({"person_id": "bo"}));
    let bread = json!({"task_id": "bread", "person_id": "bo"});
    let text = text(&mut e, "todo.Todo/Start", bread);
    assert_eq!(
        text,
        "Start: needs task.person_id == person.id, and the two are ann and bo"
    );
}

#[test]
fn the_commands_are_those_that_no_channel_takes() {
    let Some(mut e) = todo() else { return };
    let rpcs: Vec<String> = e.model().commands().into_iter().map(|c| c.rpc).collect();
    let names = ["AddPerson", "AddTask", "Finish", "Leave", "Start"];
    let mut want: Vec<String> = names.map(|n| format!("todo.Todo/{n}")).into();
    want.insert(0, "notify.Notify/MarkSent".into());
    let mut got = rpcs.clone();
    got.sort();
    assert_eq!(got, want);
    let why = |rpc: &str| e.model().why_not_a_command(rpc);
    let text = why("notify.Notify/AddNotice").unwrap();
    assert!(text.contains("todo.TaskFinished"), "{text}");
    assert_eq!(why("notify.Notify/Nope"), None);
    ok(
        &mut e,
        "todo.Todo/AddTask",
        json!({"task_id": "milk", "person_id": "ann"}),
    );
    let shop = proto::compile_src("model", MULT);
    let model = conform_engine::Model::load_unverified(&shop.0, &shop.1).unwrap();
    let mut e = Engine::connect_unverified(&fresh_dsn().unwrap(), model).unwrap();
    e.migrate().unwrap();
    let commands = e.model().commands();
    let make = commands.iter().find(|c| c.step == "MakeB").unwrap();
    let id = Uuid::new_v4();
    let (_, first) = e.call(make, id, json!({})).unwrap();
    let b = first["b_id"].as_str().unwrap().to_string();
    assert!(e.get_related("B", &b).unwrap().is_some());
    assert_eq!(e.call(make, id, json!({})).unwrap().1, first);
}

#[test]
fn an_event_id_belongs_to_one_call() {
    let Some(mut e) = todo() else { return };
    let id = Uuid::new_v4();
    let milk = json!({"task_id": "milk", "person_id": "ann"});
    let first = call(&mut e, "todo.Todo/AddTask", id, milk.clone())
        .unwrap()
        .0;
    let again = call(&mut e, "todo.Todo/AddTask", id, milk).unwrap().0;
    assert!(again.deduplicated);
    assert_eq!(again.event_id, first.event_id);
    for (rpc, r) in [
        (
            "todo.Todo/AddTask",
            json!({"task_id": "bread", "person_id": "ann"}),
        ),
        ("todo.Todo/AddPerson", json!({"person_id": "milk"})),
        (
            "todo.Todo/Start",
            json!({"task_id": "milk", "person_id": "zed"}),
        ),
    ] {
        let got = call(&mut e, rpc, id, r);
        assert!(
            matches!(&got, Err(EngineError::EventIdReused { step, .. }) if step == "AddTask"),
            "{got:?}"
        );
    }
    assert_eq!(e.events(None).unwrap().len(), 1);
}

#[test]
fn history_waits_for_an_event_that_is_being_recorded() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = unverified_engine(&dsn, MULT);
    e.migrate().unwrap();
    let mut slow = unverified_engine(&dsn, MULT);
    go(&mut e, "MakeB", NO);
    // Its event has the lower id, and is committed last.
    slow.begin_batch().unwrap();
    go(&mut slow, "MakeB", NO);
    go(&mut e, "MakeB", NO);
    let reader = std::thread::spawn(move || e.history(None, None, 10, usize::MAX).unwrap().len());
    std::thread::sleep(std::time::Duration::from_millis(300));
    slow.commit_batch().unwrap();
    assert_eq!(reader.join().unwrap(), 3);
}

#[test]
fn history_is_read_page_by_page_and_for_one_object() {
    let Some(mut e) = todo() else { return };
    ok(&mut e, "todo.Todo/AddPerson", json!({"person_id": "ann"}));
    ok(
        &mut e,
        "todo.Todo/AddTask",
        json!({"task_id": "milk", "person_id": "ann"}),
    );
    ok(
        &mut e,
        "todo.Todo/AddTask",
        json!({"task_id": "ann", "person_id": "ann"}),
    );
    let start = json!({"task_id": "milk", "person_id": "ann"});
    ok(&mut e, "todo.Todo/Start", start.clone());
    let steps = |events: &[conform_engine::LoggedEvent]| {
        let steps = events.iter().map(|e| e.transition.clone());
        steps.collect::<Vec<_>>()
    };
    let first = e.history(None, None, 2, usize::MAX).unwrap();
    assert_eq!(steps(&first), ["AddPerson", "AddTask"]);
    let rest = e.history(Some(first[1].uuid), None, 2, usize::MAX).unwrap();
    assert_eq!(steps(&rest), ["AddTask", "Start"]);
    assert_eq!(rest[1].request, start);
    assert_eq!(rest[1].types["person"], "Person");
    let of_ann = e
        .history(None, Some(("Person", "ann")), 10, usize::MAX)
        .unwrap();
    assert_eq!(steps(&of_ann), ["AddPerson", "Start"]);
    let ann = e.get_related("Person", "ann").unwrap().unwrap();
    assert_eq!(ann.object.state, "busy");
    assert_eq!(e.get_related("Person", "bo").unwrap(), None);
}

#[test]
fn a_call_too_big_for_the_history_is_refused() {
    let Some((mut e, _)) = fresh(include_str!("fixtures/ledger.proto")) else {
        return;
    };
    e.migrate().unwrap();
    let open = |key: usize| json!({"key": "x".repeat(key), "opening": 1});
    let big = conform_engine::MAX_CALL - 1000;
    ok(&mut e, "ledger.v1.Ledger/OpenStock", open(big));
    let text = text(&mut e, "ledger.v1.Ledger/OpenStock", open(big + 1000));
    assert!(text.contains("1048576 bytes are the most"), "{text}");
    assert_eq!(e.events(None).unwrap().len(), 1);
}

fn soon<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(f()));
    let wait = wait.recv_timeout(std::time::Duration::from_secs(10));
    wait.unwrap_or_else(|_| panic!("{what} waits"))
}

#[test]
fn reading_the_history_stops_no_writer() {
    let Some(dsn) = fresh_dsn() else { return };
    let connect = || unverified_engine(&dsn, &supplied());
    let mut e = connect();
    e.migrate().unwrap();
    let add = |id: &str| json!({ "b_id": id });
    ok(&mut e, "mult.v1.MultCommands/MakeB", add("a"));
    let refused = call(
        &mut e,
        "mult.v1.MultCommands/MakeB",
        Uuid::new_v4(),
        add("a"),
    );
    assert!(refused.is_err());
    ok(&mut e, "mult.v1.MultCommands/MakeB", add("b"));
    let mut slow = connect();
    slow.begin_batch().unwrap();
    let request = add("c");
    slow.fire(&req("MakeB", NO, request)).unwrap();
    ok(&mut e, "mult.v1.MultCommands/MakeB", add("d"));

    // Of one object: its events are recorded one after the other.
    let mut reader = connect();
    let of_a = soon("the history of one object", move || {
        reader.history(None, Some(("B", "a")), 10, usize::MAX)
    });
    assert_eq!(of_a.unwrap().len(), 1);

    // Of all: it waits for the open one, and nobody waits for the reader.
    let mut reader = connect();
    let reader = std::thread::spawn(move || reader.events(None).unwrap().len());
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(!reader.is_finished());
    soon("a writer", move || {
        ok(&mut e, "mult.v1.MultCommands/MakeB", add("e"));
    });
    slow.commit_batch().unwrap();
    assert_eq!(reader.join().unwrap(), 4);
}

#[test]
fn a_page_ends_at_its_size() {
    let Some((mut e, _)) = fresh(include_str!("fixtures/ledger.proto")) else {
        return;
    };
    e.migrate().unwrap();
    for _ in 0..5 {
        let r = json!({"key": "x".repeat(1000), "opening": 1});
        ok(&mut e, "ledger.v1.Ledger/OpenStock", r);
    }
    let mut last = None;
    let mut pages = vec![];
    loop {
        let page = e.history(last, None, 100, 3000).unwrap();
        let Some(event) = page.last() else { break };
        last = Some(event.uuid);
        pages.push(page.len());
    }
    assert_eq!(pages, [2, 2, 1]);
    assert_eq!(e.history(None, None, 100, 1).unwrap().len(), 1);
}

#[test]
fn one_new_id_for_two_objects_is_the_fault_of_the_request() {
    let source = r#"syntax = "proto3";
package pairs;
import "conform/options.proto";
message End {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1 [(conform.state).terminal = true];
  }
  State state = 1;
}
message AddRequest {
  string left_id = 1;
  string right_id = 2;
}
message AddResponse {}
service Pairs {
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = { output: ["End.OPEN(left)", "End.OPEN(right)"] };
  }
}
"#;
    let Some((mut e, _)) = fresh(source) else {
        return;
    };
    e.migrate().unwrap();
    let pair = |left: &str, right: &str| json!({"left_id": left, "right_id": right});
    let refused = call(&mut e, "pairs.Pairs/Add", Uuid::new_v4(), pair("a", "a")).unwrap_err();
    assert!(
        matches!(&refused, EngineError::BadValue { reason, .. } if reason.contains("a is there twice")),
        "{refused:?}"
    );
    ok(&mut e, "pairs.Pairs/Add", pair("a", "b"));
    let text = text(&mut e, "pairs.Pairs/Add", pair("c", "a"));
    assert!(text.contains("there is a End a already"), "{text}");
}

#[test]
fn variable_arcs_select_a_set_or_the_entire_place() {
    let model = r#"syntax = "proto3";
package jobs;
import "conform/options.proto";
message Job {
  enum State { UNSPECIFIED = 0; READY = 1; DONE = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
service Jobs {
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = { output: "Job.READY" };
  }
  rpc Finish(FinishRequest) returns (FinishResponse) {
    option (conform.method).action = { input: "Job.READY" output: "Job.DONE" };
  }
  rpc Drain(DrainRequest) returns (DrainResponse) {
    option (conform.method).action = { input: "Job.READY" all: "job" output: "Job.DONE" };
  }
}
message AddRequest { string job_id = 1; }
message AddResponse {}
message FinishRequest { repeated string job_id = 1; }
message FinishResponse {}
message DrainRequest {}
message DrainResponse {}
"#;
    let Some((mut e, mut db)) = fresh(model) else {
        return;
    };
    e.migrate().unwrap();
    for id in ["a", "b", "c", "d"] {
        ok(&mut e, "jobs.Jobs/Add", json!({"job_id":id}));
    }
    let finish = "jobs.Jobs/Finish";
    ok(&mut e, finish, json!({"job_id":[]}));
    assert!(text(&mut e, finish, json!({"job_id":["a","a"]})).contains("twice"));
    ok(&mut e, finish, json!({"job_id":["a","c"]}));
    let remaining = |db: &mut postgres::Client| {
        db.query_one(
            "SELECT count(*) FROM object_latest WHERE state = 'ready'",
            &[],
        )
        .unwrap()
        .get::<_, i64>(0)
    };
    assert_eq!(remaining(&mut db), 2);
    let uuid = Uuid::new_v4();
    let drain = "jobs.Jobs/Drain";
    call(&mut e, drain, uuid, json!({})).unwrap();
    assert_eq!(remaining(&mut db), 0);
    assert!(call(&mut e, drain, uuid, json!({})).unwrap().0.deduplicated);
    assert!(call(&mut e, drain, Uuid::new_v4(), json!({})).is_err());
    assert!(e.replay().unwrap().ok());
}

#[test]
fn spontaneous_select_fires_atomically_via_tick_and_replays() {
    let model = r#"syntax = "proto3";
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
    let Some((mut e, _db)) = fresh(model) else {
        return;
    };
    e.migrate().unwrap();
    for o in ["o1", "o2"] {
        ok(&mut e, "clean.Clean/Open", json!({"order_id": o}));
    }
    for (o, i) in [("o1", "i1"), ("o1", "i2"), ("o2", "i3")] {
        ok(
            &mut e,
            "clean.Clean/Pick",
            json!({"order_id": o, "item_id": i}),
        );
    }
    ok(&mut e, "clean.Clean/Cancel", json!({"order_id": "o1"}));
    let ticked = e.tick(None).unwrap().expect("FinishCancel fires");
    assert_eq!(ticked.action, "FinishCancel");
    assert!(e.tick(None).unwrap().is_none());
    assert_eq!(
        e.get_related("Order", "o1").unwrap().unwrap().object.state,
        "closed"
    );
    assert_eq!(
        e.get_related("Item", "i1").unwrap().unwrap().object.state,
        "dropped"
    );
    assert_eq!(
        e.get_related("Item", "i2").unwrap().unwrap().object.state,
        "dropped"
    );
    assert_eq!(
        e.get_related("Item", "i3").unwrap().unwrap().object.state,
        "picked"
    );
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}
