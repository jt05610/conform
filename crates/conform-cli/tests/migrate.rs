//! `conform migrate`: a new model and the change of the stored objects to it, up to the engine that applies the change
//! from the files of the two folders.

mod common;
use common::*;
use conform_engine::{Engine, EngineError, FireRequest, MigrationSummary, Model};
use serde_json::{json, Value};
use std::path::Path;

fn shop(name: &str) -> TempDir {
    let dir = temp(name);
    for file in ["old.proto", "new.proto", "change.txtpb"] {
        std::fs::write(dir.0.join(file), fixture(&format!("shop/{file}"))).unwrap();
    }
    let r = conform(&dir.0, &format!("prove old.proto -I {}", validate()));
    assert_eq!(r.code, 0, "{r:?}");
    dir
}

fn migrate(dir: &TempDir, old: &str, file: &str) -> Ran {
    let line = format!("migrate {old} new.proto {file} -I {}", validate());
    conform(&dir.0, &line)
}

fn text(folder: &Path, file: &str) -> String {
    String::from_utf8(files(folder)[file].clone()).unwrap()
}

fn load(folder: &Path) -> Model {
    let f = files(folder);
    let certificate = text(folder, "certificate.json");
    Model::load_verified(&f["model.pb"], &f["model.cel.json"], &certificate).unwrap()
}

fn fire(e: &mut Engine, action: &str, bindings: &[(&str, &str)], request: Value) -> Vec<String> {
    let bindings = bindings
        .iter()
        .map(|(arc, id)| (arc.to_string(), vec![id.to_string()]));
    let request = FireRequest {
        uuid: uuid::Uuid::new_v4(),
        transition: action.into(),
        bindings: bindings.collect(),
        create: Default::default(),
        request,
        occurred_at: None,
    };
    let done = e.fire(&request).unwrap();
    done.created.into_values().flatten().collect()
}

#[allow(clippy::result_large_err)]
fn apply(e: &mut Engine, dir: &Path, other: Option<&str>) -> Result<MigrationSummary, EngineError> {
    let old = files(&dir.join("old.conform"));
    let report = text(&dir.join("new.conform"), "migration.json");
    let written: Value = serde_json::from_str(&report).unwrap();
    let change = other.unwrap_or(written["change"].as_str().unwrap());
    let cel = match other {
        Some(text) => proto::migration_cel(&old["model.pb"], text),
        None => serde_json::to_vec(&written["change_cel"]).unwrap(),
    };
    let id = uuid::Uuid::new_v4();
    e.apply_migration(
        id,
        &old["model.pb"],
        &old["model.cel.json"],
        change,
        &cel,
        &report,
    )
}

#[test]
fn migrate_writes_the_new_folder() {
    let dir = shop("migrate-folder");
    let r = migrate(&dir, "old.conform", "change.txtpb");
    assert_eq!(r.code, 0, "{r:?}");
    let (old, new) = (dir.0.join("old.conform"), dir.0.join("new.conform"));
    let names: Vec<String> = files(&new).into_keys().collect();
    assert_eq!(
        names,
        [
            "certificate.json",
            "migration.json",
            "model.cel.json",
            "model.pb"
        ]
    );
    let migration: Value = serde_json::from_str(&text(&new, "migration.json")).unwrap();
    assert_eq!(migration["from_hash"], load(&old).hash());
    assert_eq!(migration["to_hash"], load(&new).hash());

    let dsn = std::env::var("CONFORM_ENGINE_PG_DSN").expect("the test's own Postgres");
    let mut e = Engine::connect(&dsn, load(&old)).unwrap();
    e.migrate().unwrap();
    let bx = fire(&mut e, "MakeBox", &[], json!({})).remove(0);
    let order = fire(&mut e, "MakeOrder", &[("box", &bx)], json!({"qty": 3})).remove(0);
    fire(&mut e, "Pack", &[("order", &order)], json!({}));
    let mut e = Engine::connect(&dsn, load(&new)).unwrap();
    let edited = fixture("shop/change.txtpb").replace("+ 5", "+ 6");
    match apply(&mut e, &dir.0, Some(&edited)) {
        Err(EngineError::MigrationReport { check, .. }) => assert_eq!(check, "mapping_hash"),
        other => panic!("{other:?}"),
    }
    assert!(apply(&mut e, &dir.0, None).unwrap().applied);
    let stored = e.get_related("Order", &order).unwrap().unwrap().object;
    assert_eq!(
        (stored.state.as_str(), &stored.attributes["total"]),
        ("open", &json!(305))
    );
    fire(&mut e, "Hold", &[("order", &order)], json!({}));
    let replay = e.replay().unwrap();
    assert!(
        replay.ok(),
        "{:?} {:?}",
        replay.violations,
        replay.mismatches
    );
}

#[test]
fn migrate_names_the_rule_that_the_change_breaks() {
    let dir = shop("migrate-breaks");
    let change = fixture("shop/change.txtpb").replace("old.qty * 100 + 5", "old.qty - 1");
    std::fs::write(dir.0.join("change.txtpb"), change).unwrap();
    let r = migrate(&dir, "old.conform", "change.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.out.contains("total_nonneg"), "{r:?}");
    assert!(
        !r.out.contains("qty_nonneg holds for every Order\n    "),
        "{r:?}"
    );
    assert!(!dir.0.join("new.conform").exists());
}

#[test]
fn errors_in_the_change_and_the_folders_are_told() {
    let dir = shop("migrate-errors");
    let change = fixture("shop/change.txtpb").replace("old.qty * 100 + 5", "old.qty / 10");
    std::fs::write(dir.0.join("bad.txtpb"), change).unwrap();
    let r = migrate(&dir, "old.conform", "bad.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("bad.txtpb: error[cel_type]"), "{r:?}");
    std::fs::write(dir.0.join("broken.txtpb"), "rename {").unwrap();
    let r = migrate(&dir, "old.conform", "broken.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("broken.txtpb: celcheck:"), "{r:?}");
    std::fs::rename(dir.0.join("old.conform"), dir.0.join("new.conform")).unwrap();
    let r = migrate(&dir, "new.conform", "change.txtpb");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.err.contains("rename it first"), "{r:?}");
    let r = migrate(&dir, "old.conform", "change.txtpb");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.err.contains("old.conform is not a folder"), "{r:?}");
    let r = conform(&dir.0, "serve app.conform --db postgres://nobody");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.err
            .contains("app.conform does not exist: run `conform prove app.proto` first"),
        "{r:?}"
    );
    let other = proto::compile_src("todo", &fixture("todo/todo.proto")).1;
    std::fs::write(dir.0.join("new.conform/model.cel.json"), other).unwrap();
    std::fs::rename(dir.0.join("new.conform"), dir.0.join("old.conform")).unwrap();
    let r = migrate(&dir, "old.conform", "change.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("cel_unchecked"), "{r:?}");
}

const HOLD: [(&str, &str); 2] = [
    (
        "DONE = 3 [(conform.state).terminal = true];",
        "DONE = 3 [(conform.state).terminal = true];\n  PAUSED = 4;",
    ),
    (
        "  rpc Leave(",
        r#"  rpc Pause(AddTaskRequest) returns (AddTaskResponse) {
    option (conform.method).action = { input: "Task.TODO" output: "Task.PAUSED" };
  }
  rpc Resume(AddTaskRequest) returns (AddTaskResponse) {
    option (conform.method).action = { input: "Task.PAUSED" output: "Task.TODO" };
  }
  rpc Leave("#,
    ),
];

#[test]
fn migrate_refuses_a_stranded_object() {
    let dir = temp("migrate-stranded");
    let todo = fixture("todo/todo.proto");
    std::fs::write(dir.0.join("v1.proto"), edited(&todo, &HOLD)).unwrap();
    assert_eq!(conform(&dir.0, "prove v1.proto").code, 0);
    std::fs::write(dir.0.join("v2.proto"), edited(&todo, &HOLD[..1])).unwrap();
    std::fs::write(dir.0.join("change.txtpb"), "").unwrap();
    let r = conform(&dir.0, "migrate v1.conform v2.proto change.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.out.contains("A Task that is paused now"), "{r:?}");
    assert!(!dir.0.join("v2.conform").exists());
    let back = r#"type { name: "Task" state { from: "paused" to: "todo" } }"#;
    std::fs::write(dir.0.join("change.txtpb"), back).unwrap();
    let r = conform(&dir.0, "migrate v1.conform v2.proto change.txtpb --json");
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(r.json()["wrote"], "v2.conform");
}

fn jobs(field: &str) -> String {
    let deadline = format!(
        "[(conform.state) = {{ leave_by: \"this.{field} + duration('1h')\" on_leave_by: \"Jobs.Lose\" }}]"
    );
    edited(
        r#"syntax = "proto3";
package jobs;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";
message Job {
  enum State {
    UNSPECIFIED = 0;
    RUNNING = 1 DEADLINE;
    LOST = 2 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp FIELD = 2;
}
service Jobs {
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = { output: "Job.RUNNING" set: { field: "job.FIELD" to: "event.time" } };
  }
  rpc Lose(LoseRequest) returns (LoseResponse) {
    option (conform.method).action = { input: "Job.RUNNING" output: "Job.LOST" };
  }
}
message AddRequest { string job_id = 1; }
message AddResponse {}
message LoseRequest { string job_id = 1; }
message LoseResponse {}
"#,
        &[("DEADLINE", &deadline), ("FIELD", field)],
    )
}

#[test]
fn migrate_proves_a_change_that_fills_a_time_field() {
    let dir = temp("migrate-times");
    let write = |file: &str, text: &str| std::fs::write(dir.0.join(file), text).unwrap();
    let started = jobs("started");
    let none = edited(
        &started,
        &[
            ("  google.protobuf.Timestamp started = 2;\n", ""),
            (" set: { field: \"job.started\" to: \"event.time\" }", ""),
            (
                " [(conform.state) = { leave_by: \"this.started + duration('1h')\" on_leave_by: \"Jobs.Lose\" }]",
                "",
            ),
        ],
    );
    write("none.proto", &none);
    write("started.proto", &started);
    write("begun.proto", &jobs("begun"));
    write("change.txtpb", "");
    assert_eq!(conform(&dir.0, "prove none.proto").code, 0);
    let r = conform(&dir.0, "migrate none.conform started.proto change.txtpb");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("value: \"event.time\""), "{r:?}");
    for (old, new, field, value) in [
        ("none", "started", "started", "event.time"),
        ("started", "begun", "begun", "old.started"),
    ] {
        let change =
            format!(r#"type {{ name: "Job" field {{ name: "{field}" value: "{value}" }} }}"#);
        write("change.txtpb", &change);
        let r = conform(
            &dir.0,
            &format!("migrate {old}.conform {new}.proto change.txtpb"),
        );
        assert_eq!(r.code, 0, "{r:?}");
    }
}
