//! Places whose tokens are vectors of ids, in Postgres: a kitchen above pizzas and ovens.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError, FireRequest, Model, Uuid};
use serde_json::{json, Value};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(60);

fn file(name: &str) -> String {
    let path = format!("{}/tests/fixtures/kitchen/{name}.proto", proto::CRATE);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn edited(text: String, edits: &[(&str, &str)]) -> String {
    edits.iter().fold(text, |text, (from, to)| {
        assert!(text.contains(from), "no `{from}`");
        text.replace(from, to)
    })
}

fn model(kitchen: &str, more: &[(&str, &str)]) -> Model {
    let (pizza, oven) = (file("pizza"), file("oven"));
    let mut srcs = vec![("pizza.proto", &*pizza), ("oven.proto", &*oven)];
    srcs.extend(more);
    srcs.push(("kitchen.proto", kitchen));
    let (ds, cel) = proto::compile_srcs("vectors", &srcs);
    Model::load_unverified(&ds, &cel).unwrap()
}

fn engine(dsn: &str, model: Model) -> Engine {
    let mut e = Engine::connect_unverified(dsn, model).unwrap();
    e.migrate().unwrap();
    e
}

fn call(e: &mut Engine, rpc: &str, request: Value) -> Result<(), EngineError> {
    let commands = e.model().commands();
    let command = commands.iter().find(|c| c.rpc == rpc);
    let command = command.unwrap_or_else(|| panic!("no {rpc} in {commands:?}"));
    e.call(command, Uuid::new_v4(), request).map(drop)
}

fn refused(e: &mut Engine, rpc: &str, request: Value) -> String {
    match call(e, rpc, request) {
        Err(EngineError::Rejected(v)) => v.to_string(),
        other => panic!("{other:?}"),
    }
}

/// Pizzas that are topped, and ovens that are on.
fn ready(e: &mut Engine, pizzas: &[&str], ovens: &[&str]) {
    for p in pizzas {
        call(e, "pizza.Pizzas/Toss", json!({"pizza_id": p})).unwrap();
        call(e, "pizza.Pizzas/Top", json!({"pizza_id": p})).unwrap();
    }
    for o in ovens {
        call(e, "oven.Ovens/TurnOn", json!({"oven_id": o})).unwrap();
    }
}

fn both(p: &str, o: &str) -> Value {
    json!({"pizza_id": p, "oven_id": o})
}

fn state(e: &mut Engine, ty: &str, id: &str) -> String {
    e.get_related(ty, id)
        .unwrap()
        .expect("it exists")
        .object
        .state
}

fn replays(e: &mut Engine) {
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn the_kitchen_runs_from_start_to_finish() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, model(&file("kitchen"), &[]));
    ready(&mut e, &["p1", "p2"], &["o1", "o2"]);
    call(&mut e, "kitchen.Kitchen/Bake", both("p1", "o1")).unwrap();
    assert_eq!(state(&mut e, "Pizza", "p1"), "Baking");
    assert_eq!(state(&mut e, "Oven", "o1"), "Baking");
    let said = refused(&mut e, "kitchen.Kitchen/Bake", both("p2", "o1"));
    assert!(said.contains("o1 is Baking, not free"), "{said}");
    call(&mut e, "kitchen.Kitchen/Bake", both("p2", "o2")).unwrap();
    let said = refused(&mut e, "kitchen.Kitchen/TakeOut", both("p1", "o2"));
    assert!(said.contains("p1 and o2 are not together"), "{said}");
    replays(&mut e);
    // The same oven again: its earlier link is over.
    call(&mut e, "kitchen.Kitchen/TakeOut", both("p1", "o1")).unwrap();
    call(&mut e, "kitchen.Kitchen/TakeOut", both("p2", "o2")).unwrap();
    ready(&mut e, &["p3"], &[]);
    call(&mut e, "kitchen.Kitchen/Bake", both("p3", "o1")).unwrap();
    replays(&mut e);
    call(&mut e, "kitchen.Kitchen/TakeOut", both("p3", "o1")).unwrap();
    for p in ["p1", "p2", "p3"] {
        call(&mut e, "pizza.Pizzas/Plate", json!({"pizza_id": p})).unwrap();
    }
    for o in ["o1", "o2"] {
        call(&mut e, "oven.Ovens/TurnOff", json!({"oven_id": o})).unwrap();
    }
    assert_eq!(state(&mut e, "Pizza", "p3"), "plated");
    replays(&mut e);
}

#[test]
fn a_request_names_each_object_and_the_history_shows_who_was_together() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, model(&file("kitchen"), &[]));
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    ready(&mut e, &["p1"], &["o1"]);
    call(&mut e, "kitchen.Kitchen/Bake", both("p1", "o1")).unwrap();
    let r = call(&mut e, "kitchen.Kitchen/TakeOut", json!({"pizza_id": "p1"}));
    assert!(matches!(r, Err(EngineError::BadValue { .. })), "{r:?}");
    let together = "SELECT source_id, target_id, qualifier FROM relation_current";
    let row = c.query_one(together, &[]).unwrap();
    let row: (String, String, String) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(row, ("p1".into(), "o1".into(), "Baking".into()));
    replays(&mut e);
    // Replay notices that a link is gone and no step has ended it.
    ready(&mut e, &["p2"], &[]);
    c.batch_execute(
        "INSERT INTO object_object SELECT (SELECT max(id) FROM event), source_id, target_id, qualifier,
           edge_qualifier, 'unlink' FROM object_object",
    )
    .unwrap();
    assert!(!e.replay().unwrap().ok());
}

#[test]
fn a_token_of_three_objects_is_whole_again_after_reading_it() {
    let Some(dsn) = fresh_dsn() else { return };
    let names = [("Oven", "Tray"), ("oven", "tray"), ("Turn", "Slide")];
    let tray = edited(file("oven"), &names);
    let kitchen = edited(
        file("kitchen"),
        &[
            ("import \"oven.proto\";", "import \"oven.proto\";\nimport \"tray.proto\";"),
            (
                "[(conform.field).reference = \"oven.Oven\"];",
                "[(conform.field).reference = \"oven.Oven\"];\n  string tray_id = 3 [(conform.field).reference = \"tray.Tray\"];",
            ),
            ("\"oven.Oven.FREE\"]", "\"oven.Oven.FREE\", \"tray.Tray.FREE\"]"),
            ("string oven_id = 2; }", "string oven_id = 2; string tray_id = 3; }"),
        ],
    );
    let mut e = engine(&dsn, model(&kitchen, &[("tray.proto", &tray)]));
    ready(&mut e, &["p1", "p2"], &["o1", "o2"]);
    let three = |p: &str, o: &str, t: &str| json!({"pizza_id": p, "oven_id": o, "tray_id": t});
    for t in ["t1", "t2"] {
        call(&mut e, "tray.Trays/SlideOn", json!({"tray_id": t})).unwrap();
    }
    call(&mut e, "kitchen.Kitchen/Bake", three("p1", "o1", "t1")).unwrap();
    call(&mut e, "kitchen.Kitchen/Bake", three("p2", "o2", "t2")).unwrap();
    replays(&mut e);
    // The first object of the token of t2 is not named.
    let said = refused(&mut e, "kitchen.Kitchen/TakeOut", three("p1", "o1", "t2"));
    assert!(said.contains("p1 and o1 and t2 are not together"), "{said}");
    call(&mut e, "kitchen.Kitchen/TakeOut", three("p2", "o2", "t2")).unwrap();
    assert_eq!(state(&mut e, "Tray", "t2"), "free");
    assert_eq!(state(&mut e, "Tray", "t1"), "Baking");
    replays(&mut e);
}

#[test]
fn many_want_one_oven_and_one_gets_it() {
    let Some(dsn) = fresh_dsn() else { return };
    let m = model(&file("kitchen"), &[]);
    let mut e = engine(&dsn, m.clone());
    let pizzas: Vec<String> = (0..8).map(|i| format!("p{i}")).collect();
    let names: Vec<&str> = pizzas.iter().map(String::as_str).collect();
    ready(&mut e, &names, &["o1"]);
    let baked = std::thread::scope(|s| {
        let bakers: Vec<_> = (pizzas.iter())
            .map(|p| {
                let mut e = Engine::connect_unverified(&dsn, m.clone()).unwrap();
                s.spawn(
                    move || match call(&mut e, "kitchen.Kitchen/Bake", both(p, "o1")) {
                        Ok(()) => 1,
                        Err(EngineError::Rejected(v)) if v.kind == "missing_token" => 0,
                        Err(e) => panic!("{e}"),
                    },
                )
            })
            .collect();
        bakers.into_iter().map(|b| b.join().unwrap()).sum::<i32>()
    });
    assert_eq!(baked, 1);
    replays(&mut e);
}

#[test]
fn a_step_is_told_to_the_service_of_each_object_that_it_moves() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, model(&file("kitchen"), &[]));
    let packages: Vec<&str> = e.model().packages().into_iter().collect();
    assert_eq!(packages, ["kitchen", "oven", "pizza"]);
    ready(&mut e, &["p1"], &["o1"]);
    call(&mut e, "kitchen.Kitchen/Bake", both("p1", "o1")).unwrap();
    for package in ["oven", "pizza"] {
        e.name_service(package).unwrap();
    }
    let unsent: Vec<i64> = e.services().unwrap().iter().map(|s| s.unsent).collect();
    assert_eq!(unsent, [2, 3], "TurnOn and Bake; Toss, Top and Bake");
    call(&mut e, "kitchen.Kitchen/TakeOut", both("p1", "o1")).unwrap();
    call(&mut e, "pizza.Pizzas/Plate", json!({"pizza_id": "p1"})).unwrap();
    // The oven's service is down. That holds up its own calls, and not those of the pizza's.
    let down = e.deliver("oven", LONG, |c| {
        assert_eq!(c.rpc, "kitchen.Kitchen/TakeOut");
        Err("down".into())
    });
    assert!(down.unwrap());
    let mut heard = vec![];
    while e
        .deliver("pizza", LONG, |c| {
            assert_eq!(c.attempts, 0);
            heard.push(c.rpc.clone());
            Ok(())
        })
        .unwrap()
    {}
    assert_eq!(heard, ["kitchen.Kitchen/TakeOut", "pizza.Pizzas/Plate"]);
    let waiting: Vec<i64> = e.services().unwrap().iter().map(|s| s.waiting).collect();
    assert_eq!(waiting, [1, 0]);
}

#[test]
fn conform_takes_out_what_is_together_by_itself() {
    let Some(dsn) = fresh_dsn() else { return };
    let kitchen = edited(
        file("kitchen"),
        &[(
            "input: \"Baking\"",
            "spontaneous: true\n      input: \"Baking\"",
        )],
    );
    let mut e = engine(&dsn, model(&kitchen, &[]));
    ready(&mut e, &["p1", "p2", "p3"], &["o1", "o2", "o3"]);
    for (p, o) in [("p1", "o3"), ("p2", "o1"), ("p3", "o2")] {
        call(&mut e, "kitchen.Kitchen/Bake", both(p, o)).unwrap();
    }
    let mut taken = 0;
    while let Some(t) = e.tick(None).unwrap() {
        assert_eq!(t.action, "TakeOut");
        taken += 1;
    }
    assert_eq!(taken, 3);
    replays(&mut e);
}

fn timed_kitchen() -> Model {
    let srcs = ["pizza.proto", "oven.proto", "kitchen.proto"].map(|f| {
        let path = format!("{}/tests/fixtures/timed_kitchen/{f}", proto::CRATE);
        (f, std::fs::read_to_string(path).unwrap())
    });
    let srcs = srcs.each_ref().map(|(f, s)| (*f, s.as_str()));
    let (ds, cel) = proto::compile_srcs("timed_vectors", &srcs);
    Model::load_unverified(&ds, &cel).unwrap()
}

#[test]
fn the_clock_takes_the_whole_token_when_its_time_has_come() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = engine(&dsn, timed_kitchen());
    let at = |e: &mut Engine, step: &str, ids: Value, time: &str| {
        let taken = ids.as_object().unwrap().iter();
        let taken = taken.filter(|_| !["Toss", "TurnOn"].contains(&step));
        let id = |id: &Value| vec![id.as_str().unwrap().to_string()];
        let variable = |field: &str| field.strip_suffix("_id").unwrap().to_string();
        e.fire(&FireRequest {
            uuid: Uuid::new_v4(),
            transition: step.to_string(),
            bindings: taken.map(|(f, v)| (variable(f), id(v))).collect(),
            create: Default::default(),
            request: ids.clone(),
            occurred_at: Some(format!("2026-01-01T{time}Z")),
        })
        .map(drop)
    };
    let tick = |e: &mut Engine, time: &str| {
        let now = format!("2026-01-01T{time}Z");
        e.tick(Some(&now)).unwrap().map(|t| (t.action, t.object))
    };
    let did = |a: &str, id: &str| Some((a.to_string(), id.to_string()));
    for (p, o) in [("p1", "o2"), ("p2", "o1")] {
        at(&mut e, "Toss", json!({"pizza_id": p}), "10:00:00").unwrap();
        at(&mut e, "Stretch", json!({"pizza_id": p}), "10:00:00").unwrap();
        assert_eq!(state(&mut e, "Pizza", p), "tossed", "it stays where it was");
        at(&mut e, "Top", json!({"pizza_id": p}), "10:00:00").unwrap();
        at(&mut e, "Stretch", json!({"pizza_id": p}), "10:00:00").unwrap();
        assert_eq!(state(&mut e, "Pizza", p), "topped", "it stays where it was");
        at(&mut e, "TurnOn", json!({"oven_id": o}), "10:00:00").unwrap();
    }
    // A pizza without toppings goes into an oven too.
    at(&mut e, "Toss", json!({"pizza_id": "plain"}), "10:00:00").unwrap();
    at(&mut e, "TurnOn", json!({"oven_id": "o3"}), "10:00:00").unwrap();
    let again = at(&mut e, "Stretch", json!({"pizza_id": "p1"}), "10:00:00");
    assert!(matches!(again, Err(EngineError::Rejected(_))), "{again:?}");
    at(&mut e, "Bake", both("p1", "o2"), "10:00:00").unwrap();
    at(&mut e, "Bake", both("p2", "o1"), "10:01:00").unwrap();
    at(&mut e, "Bake", both("plain", "o3"), "11:00:00").unwrap();
    assert_eq!(tick(&mut e, "10:07:59"), None);
    assert_eq!(tick(&mut e, "10:08:00"), did("Ding", "p1"));
    assert_eq!(
        tick(&mut e, "10:08:00"),
        None,
        "p2 bakes for another minute"
    );
    assert_eq!(state(&mut e, "Oven", "o2"), "Done");
    assert_eq!(state(&mut e, "Oven", "o1"), "Baking");
    replays(&mut e);
    assert_eq!(tick(&mut e, "10:09:00"), did("Ding", "p2"));
    at(&mut e, "TakeOut", both("p2", "o1"), "10:09:30").unwrap();
    // The pizza is the second object in Done, and still the clock finds its oven.
    assert_eq!(tick(&mut e, "10:10:00"), did("Burn", "p1"));
    assert_eq!(state(&mut e, "Pizza", "p1"), "burnt");
    assert_eq!(state(&mut e, "Oven", "o2"), "free");
    assert_eq!(tick(&mut e, "11:08:00"), did("Ding", "plain"));
    at(&mut e, "TakeOut", both("plain", "o3"), "11:09:00").unwrap();
    assert_eq!(tick(&mut e, "12:09:29"), None);
    assert_eq!(tick(&mut e, "12:09:30"), did("Idle", "o1"));
    assert_eq!(tick(&mut e, "12:10:00"), did("Idle", "o2"));
    assert_eq!(tick(&mut e, "23:00:00"), did("Idle", "o3"));
    assert_eq!(tick(&mut e, "23:00:00"), None);
    replays(&mut e);
}

#[test]
fn a_sensor_counts_only_at_its_own_station() {
    let Some(dsn) = fresh_dsn() else { return };
    let path = format!("{}/tests/fixtures/stations/stations.proto", proto::CRATE);
    let text = std::fs::read_to_string(path).unwrap();
    let (ds, cel) = proto::compile_srcs("stations", &[("stations.proto", &text)]);
    let mut e = engine(&dsn, Model::load_unverified(&ds, &cel).unwrap());
    let at = |e: &mut Engine, step: &str, taken: &[&str], ids: Value| {
        let id = |v: &str| vec![ids[format!("{v}_id")].as_str().unwrap().to_string()];
        e.fire(&FireRequest {
            uuid: Uuid::new_v4(),
            transition: step.to_string(),
            bindings: taken.iter().map(|v| (v.to_string(), id(v))).collect(),
            create: Default::default(),
            request: ids.clone(),
            occurred_at: None,
        })
        .map(drop)
    };
    let pair = |station: &str| json!({"station_id": station, "sensor_id": "tray"});
    let both = ["station", "sensor"];
    for s in ["a", "b"] {
        at(&mut e, "Open", &[], json!({ "station_id": s })).unwrap();
    }
    at(&mut e, "Add", &["station"], pair("a")).unwrap();
    at(&mut e, "See", &both, pair("a")).unwrap();
    let Err(EngineError::Rejected(why)) = at(&mut e, "See", &both, pair("b")) else {
        panic!("a sensor of another station")
    };
    assert_eq!(
        why.message,
        "needs sensor.station_id == station.id, and the two are a and b"
    );
    let same = at(&mut e, "Move", &both, pair("a"));
    assert!(matches!(same, Err(EngineError::Rejected(_))), "{same:?}");
    at(&mut e, "Move", &both, pair("b")).unwrap();
    at(&mut e, "See", &both, pair("b")).unwrap();
    let old = at(&mut e, "See", &both, pair("a"));
    assert!(matches!(old, Err(EngineError::Rejected(_))), "{old:?}");
    replays(&mut e);
}
