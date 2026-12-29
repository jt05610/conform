//! `conform prove`, on the todo app: what it writes, what it says and how it exits.

mod common;
use common::*;
use conform_engine::Model;
use std::path::Path;

fn load(folder: &Path) -> Result<Model, conform_engine::EngineError> {
    let f = files(folder);
    let certificate = std::str::from_utf8(&f["certificate.json"]).unwrap();
    Model::load_verified(&f["model.pb"], &f["model.cel.json"], certificate)
}

fn certificate(folder: &Path) -> serde_json::Value {
    serde_json::from_slice(&files(folder)["certificate.json"]).unwrap()
}

fn needs_every_theorem(folder: &Path) {
    let f = files(folder);
    let full = certificate(folder);
    for (i, theorem) in full["theorems"].as_array().unwrap().iter().enumerate() {
        let mut without = full.clone();
        without["theorems"].as_array_mut().unwrap().remove(i);
        let r = Model::load_verified(&f["model.pb"], &f["model.cel.json"], &without.to_string());
        let said = r.err().expect("refused").to_string();
        let rule = theorem["description"].as_str().unwrap();
        assert!(said.contains(rule), "{theorem}: {said}");
    }
}

fn edit(dir: &TempDir, edits: &[(&str, &str)]) {
    let text = edited(&fixture("todo/todo.proto"), edits);
    std::fs::write(dir.0.join("todo.proto"), text).unwrap();
}

const STAYS_FREE: [(&str, &str); 1] = [(
    r#"["Task.DOING", "Person.BUSY"]
      guard"#,
    r#"["Task.DOING", "Person.FREE"]
      guard"#,
)];

#[test]
fn prove_writes_the_folder() {
    let dir = todo("prove-folder");
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 0, "{r:?}");
    let folder = dir.0.join("todo.conform");
    let names: Vec<String> = files(&folder).into_keys().collect();
    assert_eq!(names, ["certificate.json", "model.cel.json", "model.pb"]);
    load(&folder).unwrap();
    assert_eq!(certificate(&folder)["status"], "proved");
    needs_every_theorem(&folder);
    assert!(r.out.contains("todo.proto is proved."), "{r:?}");
    assert!(r.out.contains("up to 1 object of each type"), "{r:?}");
    assert!(r.out.contains("Wrote todo.conform"), "{r:?}");
    assert_eq!(r.err, "", "a clean model has no warnings");
    let r = conform(&dir.0, "prove todo.proto --objects 1 --json");
    assert_eq!(r.code, 0, "{r:?}");
    let j = r.json();
    assert_eq!(
        (&j["status"], &j["search"]["objects"]),
        (&"proved".into(), &1.into())
    );
    assert_eq!(j["wrote"], "todo.conform");
    assert_eq!(j["model_hash"], load(&folder).unwrap().hash());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 4);
}

#[test]
fn a_composite_is_proved_part_by_part_and_its_messages_arrive() {
    let dir = todo("prove-composite");
    let r = conform(&dir.0, "prove app.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("message in flight in each channel"), "{r:?}");
    assert_eq!(r.err, "", "every transition is taken");
    let folder = dir.0.join("app.conform");
    load(&folder).unwrap();
    needs_every_theorem(&folder);
    let certificate = certificate(&folder);
    assert_eq!(certificate["status"], "compositionally_proved");
    let leaves = certificate["leaf_certificates"].as_object().unwrap();
    assert_eq!(leaves.keys().collect::<Vec<_>>(), ["notify", "todo"]);
}

const COUNTER: &str = r#"syntax = "proto3";
package counter;
import "conform/options.proto";
message Count {
  option (conform.message).invariant = "this.n <= 1000";
  enum State { UNSPECIFIED = 0; OPEN = 1; SHUT = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 n = 2;
}
service Counts {
  rpc Open(CountRequest) returns (Empty) {
    option (conform.method).action = { output: "Count.OPEN" set: { field: "count.n" to: "0" } };
  }
  rpc Add(CountRequest) returns (Empty) {
    option (conform.method).action = { input: "Count.OPEN" output: "Count.OPEN" set: { field: "count.n" to: "count.n + 1" } };
  }
  rpc Shut(CountRequest) returns (Empty) {
    option (conform.method).action = { input: "Count.OPEN" output: "Count.SHUT" };
  }
}
message CountRequest { string count_id = 1; }
message Empty {}
"#;

#[test]
fn a_failed_proof_writes_nothing() {
    let dir = todo("prove-fails");
    assert_eq!(conform(&dir.0, "prove todo.proto").code, 0);
    let folder = dir.0.join("todo.conform");
    let before = files(&folder);
    edit(&dir, &STAYS_FREE);
    let r = conform(&dir.0, "prove todo.proto --json");
    assert_eq!(r.code, 1, "{r:?}");
    assert_eq!(r.json()["status"], "not_proved");
    assert_eq!(files(&folder), before);
    let new = std::fs::read_to_string(dir.0.join("todo.proto")).unwrap();
    let (set, cel) = proto::compile_src("todo", &new);
    let certificate = std::str::from_utf8(&before["certificate.json"]).unwrap();
    assert!(Model::load_verified(&set, &cel, certificate).is_err());

    // The search does not get far enough, and Lean does not take its word for it.
    std::fs::write(dir.0.join("counter.proto"), COUNTER).unwrap();
    let r = conform(&dir.0, "prove counter.proto");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(!dir.0.join("counter.conform").exists());
    for said in [
        "invariant Count ",
        "at Counts.Add",
        "No counterexample was found",
    ] {
        assert!(r.out.contains(said), "no `{said}` in {r:?}");
    }
    assert!(!r.out.contains("thm_") && !r.err.contains("thm_"), "{r:?}");
}

#[test]
fn a_state_that_nothing_leaves_is_not_proved() {
    let dir = todo("prove-stuck");
    edit(
        &dir,
        &[
            (
                "DONE = 3 [(conform.state).terminal = true];",
                "DONE = 3 [(conform.state).terminal = true];\n  PAUSED = 4;",
            ),
            (
                "  rpc Leave(",
                r#"  rpc Pause(AddTaskRequest) returns (AddTaskResponse) {
    option (conform.method).action = { input: "Task.TODO" output: "Task.PAUSED" };
  }
  rpc Leave("#,
            ),
        ],
    );
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("Task.paused"), "{r:?}");
    assert!(!dir.0.join("todo.conform").exists());
}

#[test]
fn a_broken_rule_shows_the_shortest_path() {
    let dir = todo("prove-path");
    edit(&dir, &STAYS_FREE);
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 1, "{r:?}");
    let steps: Vec<&str> = r
        .out
        .lines()
        .filter_map(|l| l.trim_start().split_once(". ").map(|(_, step)| step))
        .filter(|l| l.starts_with("Todo."))
        .collect();
    assert_eq!(steps.len(), 3, "{r:?}");
    assert!(steps[2].starts_with("Todo.Start(") && steps[2].contains("person: person1"));
    assert!(
        !r.out.contains("Person/") && !r.out.contains("thm_"),
        "{r:?}"
    );
    let j = conform(&dir.0, "prove todo.proto --json").json();
    let run = j["search"]["broken"]["steps"].as_array().unwrap();
    assert_eq!(run.len(), 3);
    assert_eq!(run[2]["action"], "Todo.Start");
}

#[test]
fn a_step_that_can_never_happen_is_reported() {
    let dir = todo("prove-dead");
    edit(
        &dir,
        &[
            (
                "LEFT = 3 [(conform.state).terminal = true];",
                "LEFT = 3 [(conform.state).terminal = true];\n  AWAY = 4;",
            ),
            (
                "  rpc Leave(",
                r#"  rpc Return(LeaveRequest) returns (LeaveResponse) {
    option (conform.method).action = { input: "Person.AWAY" output: "Person.FREE" };
  }
  rpc Steal(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      input: ["Task.DOING", "Person.FREE"]
      output: ["Task.DOING", "Person.FREE"]
      guard: "task.person_id == person.id"
    };
  }
  rpc Leave("#,
            ),
        ],
    );
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.err.contains("Todo.Return never happens") && r.err.contains("no Person is ever away"),
        "{r:?}"
    );
    assert!(r.err.contains("Person.away is never reached"), "{r:?}");
    assert!(r.err.contains("Todo.Steal never happens"), "{r:?}");
    assert_eq!(r.err.lines().count(), 3, "{r:?}");
}

#[test]
fn errors_name_file_and_line() {
    let dir = todo("prove-errors");
    let line = |needle: &str| {
        let text = std::fs::read_to_string(dir.0.join("todo.proto")).unwrap();
        1 + text.lines().position(|l| l.contains(needle)).unwrap()
    };
    for (from, to) in [
        (r#"["Task.TODO","#, r#"["Task.TODY","#),
        (r#""person.doing + 1""#, r#""person.doing + size""#),
        ("rpc Leave(LeaveRequest)", "rpc Leave(LeafRequest)"),
    ] {
        edit(&dir, &[(from, to)]);
        let r = conform(&dir.0, "prove todo.proto");
        assert_eq!(r.code, 1, "{r:?}");
        let rpc = match to.contains("Leaf") {
            true => line(to),
            false => line("rpc Start"),
        };
        let (l, near) = {
            let at = r.err.split_once("todo.proto:").expect("a file").1;
            (at.split(':').next().unwrap().parse::<usize>().unwrap(), 5)
        };
        assert!((rpc..rpc + near).contains(&l), "line {l}, not {rpc}: {r:?}");
        assert!(!dir.0.join("todo.conform").exists());
    }
    std::fs::remove_file(dir.0.join("notify.proto")).unwrap();
    let r = conform(&dir.0, "prove app.proto");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.err.contains("notify.proto"), "{r:?}");
    let r = conform(&dir.0, "prove absent.proto --json");
    assert_eq!(r.code, 2, "{r:?}");
    assert_eq!(r.json()["errors"][0], "absent.proto: no such file");
    assert_eq!(r.err, "");
}

#[test]
fn missing_lean_says_how_to_install_it() {
    let dir = todo("prove-no-lean");
    let mut c = command(&dir.0, "prove todo.proto");
    let r = ran(c.env_remove("CONFORM_LEAN").env("HOME", &dir.0));
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.err.contains("Lean was not found"), "{r:?}");
    assert!(r.err.contains("installer") && r.err.contains("https://lean-lang.org/install"));
    assert!(r.out.contains("Analyzed runs of the net"), "{r:?}");
    assert!(!dir.0.join("todo.conform").exists());
}

#[test]
fn the_options_file_needs_no_include_path() {
    let dir = todo("prove-include");
    let (app, parts) = (dir.0.join("app"), dir.0.join("parts"));
    std::fs::create_dir(&app).unwrap();
    std::fs::create_dir(&parts).unwrap();
    for (file, to) in [("app", &app), ("todo", &parts), ("notify", &parts)] {
        let file = format!("{file}.proto");
        std::fs::rename(dir.0.join(&file), to.join(&file)).unwrap();
    }
    let r = conform(&dir.0, "prove parts/todo.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(parts.join("todo.conform").is_dir());
    let r = conform(&dir.0, "prove app/app.proto");
    assert_eq!(r.code, 1, "{r:?}");
    let r = conform(&dir.0, "prove app/app.proto -I parts");
    assert_eq!(r.code, 0, "{r:?}");
}

#[test]
fn a_folder_with_other_files_is_not_replaced() {
    let dir = todo("prove-foreign");
    let folder = dir.0.join("todo.conform");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "mine").unwrap();
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(r.err.contains("notes.txt"), "{r:?}");
    assert!(!r.out.contains("Searched"), "before the search: {r:?}");
    assert_eq!(files(&folder).len(), 1);
}

#[test]
fn a_type_without_a_terminal_state_is_refused() {
    let dir = todo("prove-endless");
    edit(
        &dir,
        &[("LEFT = 3 [(conform.state).terminal = true];", "LEFT = 3;")],
    );
    let mut c = command(&dir.0, "prove todo.proto");
    let r = ran(c.env_remove("CONFORM_LEAN").env("HOME", &dir.0));
    assert_eq!(r.code, 1, "{r:?}");
    for said in ["todo.proto:", "Person", "(conform.state).terminal = true"] {
        assert!(r.err.contains(said), "no `{said}` in {r:?}");
    }
    assert!(!r.err.contains("terminal_places"), "{r:?}");
    assert!(!dir.0.join("todo.conform").exists());
}

#[test]
fn a_lean_that_fails_is_no_verdict() {
    use std::os::unix::fs::PermissionsExt;
    let dir = todo("prove-lean-fails");
    let lean = dir.0.join("lean.sh");
    for (script, said) in [
        ("kill -9 $$", "signal"),
        (
            "echo 'cannot find its library' >&2; exit 1",
            "cannot find its library",
        ),
        ("exit 0", "said nothing"),
    ] {
        std::fs::write(&lean, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&lean, std::fs::Permissions::from_mode(0o755)).unwrap();
        for model in ["todo.proto", "app.proto"] {
            let r = ran(command(&dir.0, &format!("prove {model}")).env("CONFORM_LEAN", &lean));
            assert_eq!(r.code, 2, "{r:?}");
            assert!(r.err.contains("Lean itself failed"), "{r:?}");
            assert!(r.err.contains(said), "no `{said}` in {r:?}");
            assert!(!r.out.contains("Not proved:"), "{r:?}");
        }
    }
    assert!(!dir.0.join("todo.conform").exists());
}

#[test]
fn a_folder_that_cannot_be_written_is_found_before_the_proof() {
    use std::os::unix::fs::PermissionsExt;
    let dir = todo("prove-unwritable");
    let refused = |said: &str| {
        let r = conform(&dir.0, "prove todo.proto");
        assert_eq!(r.code, 2, "{r:?}");
        assert!(
            r.err.contains("todo.conform") && r.err.contains(said),
            "{r:?}"
        );
        assert!(!r.out.contains("Searched"), "after the search: {r:?}");
    };
    std::fs::write(dir.0.join("todo.conform"), "mine").unwrap();
    refused("not a folder");
    std::fs::remove_file(dir.0.join("todo.conform")).unwrap();
    std::fs::create_dir(dir.0.join("todo.conform")).unwrap();
    for folder in [dir.0.join("todo.conform"), dir.0.clone()] {
        let mode =
            |m| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o555);
        // Root writes everywhere.
        if std::fs::write(folder.join("probe"), "").is_err() {
            refused("denied");
        }
        mode(0o755);
    }
}

/// A person who falls ill needs one who is spare to heal, and nobody ever is: `Spare` cannot happen.
#[test]
fn a_way_out_that_only_a_step_that_never_happens_opens_is_not_proved() {
    let dir = todo("prove-spare");
    edit(
        &dir,
        &[
            ("BUSY = 2;", "BUSY = 2;\n    ILL = 4;\n    SPARE = 5;"),
            ("  int64 doing = 2;", "  int64 doing = 2;\n  int64 n = 3;"),
            (
                "      output: \"Person.FREE\"\n",
                "      output: \"Person.FREE\"\n      set: { field: \"person.n\" to: \"0\" }\n",
            ),
            (
                "  rpc Leave(",
                r#"  rpc Fall(LeaveRequest) returns (LeaveResponse) {
    option (conform.method).action = { input: "Person.FREE" output: "Person.ILL" };
  }
  rpc Spare(LeaveRequest) returns (LeaveResponse) {
    option (conform.method).action = { input: "Person.FREE" output: "Person.SPARE" guard: "person.n > 5" };
  }
  rpc Heal(HealRequest) returns (LeaveResponse) {
    option (conform.method).action = {
      input: ["Person.ILL", "Person.SPARE(nurse)"]
      output: ["Person.FREE", "Person.FREE(nurse)"]
    };
  }
  rpc Leave("#,
            ),
            (
                "message LeaveResponse {}",
                "message LeaveResponse {}\nmessage HealRequest { string person_id = 1; string nurse_id = 2; }",
            ),
        ],
    );
    let r = conform(&dir.0, "prove todo.proto");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.err.contains(
            "from state Person.ill no object was seen to get to an end: it needs Todo.Spare or Todo.Heal"
        ),
        "{r:?}"
    );
    assert!(!dir.0.join("todo.conform").exists());
}

#[test]
fn an_unproved_rule_of_a_composite_is_printed_once() {
    let dir = todo("prove-once");
    let rule = "  option (conform.message).invariant = \"this.n <= 1000\";\n  int64 n = 3;\n  State state = 1";
    let notify = edited(
        &fixture("todo/notify.proto"),
        &[
            ("  State state = 1", rule),
            (
                r#"set: { field: "notice.task_id""#,
                r#"set: { field: "notice.n" to: "0" } set: { field: "notice.task_id""#,
            ),
            (
                "  rpc MarkSent(",
                r#"  rpc Bump(MarkSentRequest) returns (MarkSentResponse) {
    option (conform.method).action = { input: "Notice.WAITING" output: "Notice.WAITING" set: { field: "notice.n" to: "notice.n + 1" } };
  }
  rpc MarkSent("#,
            ),
        ],
    );
    std::fs::write(dir.0.join("notify.proto"), notify).unwrap();
    let r = conform(&dir.0, "prove app.proto");
    assert_eq!(r.code, 1, "{r:?}");
    let unproved = r.out.split_once("Not proved:").expect("unproved rules").1;
    let mut rules: Vec<&str> = (unproved.split("\n\n").next().unwrap().lines())
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .collect();
    assert!(rules.iter().any(|l| l.contains("Notice")), "{rules:?}");
    let all = rules.len();
    rules.sort();
    rules.dedup();
    assert_eq!(rules.len(), all, "{r:?}");
}

const COVERS: &str = "Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.";

#[test]
fn what_is_checked_is_said() {
    let dir = todo("prove-checked");
    let r = conform(&dir.0, "prove todo.proto");
    assert!(r.out.contains(COVERS), "{r:?}");
}

fn things(steps: &[(&str, &str, &str)]) -> String {
    let (mut rpcs, mut messages) = (String::new(), String::new());
    for (name, fields, action) in steps {
        rpcs += &format!("  rpc {name}({name}Request) returns (Empty) {{ option (conform.method).action = {{ {action} }}; }}
");
        messages += &format!(
            "message {name}Request {{ {fields} }}
"
        );
    }
    format!(
        r#"syntax = "proto3";
package m;
import "conform/options.proto";
message T {{
  enum State {{ UNSPECIFIED = 0; A = 1; B = 2; END = 3 [(conform.state).terminal = true]; }}
  State state = 1;
  int64 n = 2;
}}
service S {{
{rpcs}}}
message Empty {{}}
{messages}"#
    )
}

const X: &str = "string t_id = 1;";

fn made(state: &str, n: u8) -> String {
    format!(r#"output: "T.{state}" set: {{ field: "t.n" to: "{n}" }}"#)
}

fn moved(from: &str, to: &str) -> String {
    format!(r#"input: "T.{from}" output: "T.{to}""#)
}

#[test]
fn a_type_whose_objects_are_all_stuck_is_not_proved() {
    let one = r#" guard: "t.n == 1""#;
    let never_one = things(&[
        ("Make", X, &made("A", 0)),
        ("Finish", X, &(moved("A", "END") + one)),
    ]);
    let other_object = things(&[
        ("Plain", X, &made("A", 0)),
        ("Ready", X, &made("B", 1)),
        ("Go", X, &moved("A", "B")),
        ("Finish", X, &(moved("B", "END") + one)),
    ]);
    let dir = temp("prove-all-stuck");
    for (model, said) in [
        (never_one, "it needs S.Finish, which no run takes"),
        (
            other_object,
            "it needs S.Go or S.Finish, which only other objects take",
        ),
    ] {
        std::fs::write(dir.0.join("m.proto"), model).unwrap();
        let r = conform(&dir.0, "prove m.proto");
        assert_eq!(r.code, 2, "{r:?}");
        assert!(
            r.err
                .contains("from state T.a no object was seen to get to an end: "),
            "{r:?}"
        );
        assert!(r.err.contains(said) && !r.out.contains("Checked"), "{r:?}");
        assert!(!dir.0.join("m.conform").exists());
    }
}

#[test]
fn a_way_out_that_the_search_may_have_missed_is_not_decided() {
    let guarded = |guard: &str| {
        let count = moved("A", "A") + r#" guard: "t.n < 1" set: { field: "t.n" to: "t.n + 1" }"#;
        things(&[
            ("Plain", X, &made("A", 0)),
            ("Count", X, &count),
            ("Finish", X, &format!("{} {guard}", moved("A", "END"))),
        ])
    };
    let dir = temp("prove-undecided");
    std::fs::write(dir.0.join("m.proto"), guarded(r#"guard: "t.n > 7""#)).unwrap();
    let r = conform(&dir.0, "prove m.proto");
    assert_eq!(r.code, 2, "{r:?}");
    for said in ["not decided", "from state T.a", "S.Finish"] {
        assert!(r.err.contains(said), "no `{said}` in {r:?}");
    }
    assert!(!dir.0.join("m.conform").exists());
    std::fs::write(dir.0.join("m.proto"), guarded(r#"guard: "t.n > 0""#)).unwrap();
    assert_eq!(conform(&dir.0, "prove m.proto").code, 0);
}

/// The files of `runs/`, each a model by which some way to tell stuck objects was wrong once.
#[test]
fn a_state_without_a_run_to_an_end_is_not_proved() {
    let shop = ["orders.proto", "bills.proto", "shop.proto"];
    let no_run = "no object was seen to get to an end: it needs";
    for (name, code, said) in [
        // A receiver, a step that the engine takes by itself, a message or a deadline always comes before the
        // one that would bring the object to its end.
        (
            "first_receiver",
            2,
            vec!["Bill.draft", no_run, "Bills.Send", "stopped at its limit"],
        ),
        (
            "first_by_itself.proto",
            2,
            vec!["T.a", "T.b", no_run, "Steps.S2"],
        ),
        ("first_message", 2, vec!["Bill.draft", no_run, "Bills.Send"]),
        ("other_order", 2, vec!["Bill.draft", no_run, "Bills.Send"]),
        (
            "first_deadline.proto",
            2,
            vec!["Whole.open", no_run, "Steps.Finish"],
        ),
        // The one that was set first is due first, whatever the order of the arcs that made the two.
        (
            "armed_later.proto",
            2,
            vec!["Whole.open", no_run, "Steps.Finish"],
        ),
        (
            "armed_later_swapped.proto",
            2,
            vec!["Whole.open", no_run, "Steps.Finish"],
        ),
        // But a caller can wait until the new one comes after the old.
        ("armed_late.proto", 0, vec![]),
        // Only a caller that is faster than Conform gets there.
        (
            "faster_caller.proto",
            2,
            vec![
                "from state T.b an object was seen to get to an end only when a caller was faster than Conform",
                "it needs Steps.Close at a moment when Conform takes Steps.Park by itself",
            ],
        ),
        // Two deadlines come one right after the other, and the step in between has to be faster than the second one.
        (
            "burst.proto",
            2,
            vec![
                "from state X.x14 an object was seen to get to an end only when a transition was faster than a deadline",
                "before the deadline of Y.y1, which comes a moment later",
            ],
        ),
        (
            "burst_called.proto",
            2,
            vec![
                "from state X.x2 an object was seen to get to an end only when a transition was faster than a deadline",
                "it needs Steps.Win before the deadline of Y.y1, which comes a moment later",
            ],
        ),
        // The way does not mind which one comes first, or a caller can keep them apart.
        ("burst_either.proto", 0, vec![]),
        ("burst_apart.proto", 0, vec![]),
        // A message that waits comes between two steps of Conform, and before the first one after a pause.
        (
            "turns",
            2,
            vec![
                "from state Bill.b2 an object was seen to get to an end only when messages and the transitions that Conform takes by itself did not take turns",
                "at a moment when it is the turn of Bills.Stop",
            ],
        ),
        (
            "turns_idle",
            2,
            vec!["it needs Orders.Ship at a moment when it is the turn of"],
        ),
        // Unless nobody takes it yet.
        ("turns_apart", 0, vec![]),
        ("one_of_each.proto", 0, vec![]),
        // Nothing leaves the state that three objects together get to.
        (
            "pairs_stuck.proto",
            1,
            vec!["from state T.d no object gets to an end: no transitions lead from there"],
        ),
        ("pairs.proto", 0, vec![]),
        ("pairs_and_others.proto", 0, vec![]),
        // It takes eight objects, which the algebraic solver finds directly.
        ("pairs_of_eight.proto", 0, vec![]),
    ] {
        let dir = temp("prove-runs");
        let (files, model) = match name.strip_suffix(".proto") {
            Some(_) => (vec![name.to_owned()], name),
            None => (shop.map(|f| format!("{name}/{f}")).to_vec(), shop[2]),
        };
        for file in files {
            let to = file.rsplit('/').next().unwrap();
            std::fs::write(dir.0.join(to), fixture(&format!("runs/{file}"))).unwrap();
        }
        let r = conform(&dir.0, &format!("prove {model}"));
        assert_eq!(r.code, code, "{name}: {r:?}");
        for said in said {
            assert!(r.err.contains(said), "no `{said}` in {r:?}");
        }
        assert_eq!(r.out.contains("Checked"), code == 0, "{r:?}");
    }
}

/// A thing needs one more part than the search has to get to `b`, and from there it could end.
#[test]
fn a_state_that_no_run_gets_to_is_named() {
    let model = |end: &str| {
        let ids: String = (1..8)
            .map(|i| format!(" string p{i}_id = {};", i + 1))
            .collect();
        let parts: String = (1..8).map(|i| format!(r#", "P.END(p{i})""#)).collect();
        let go = format!(r#"input: ["T.A"{parts}] output: ["T.B"{parts}]"#);
        things(&[
            ("Make", X, &made("A", 0)),
            ("Part", "string p_id = 1;", r#"output: "P.END""#),
            ("Go", &format!("{X}{ids}"), &go),
            ("Finish", X, &moved("A", "END")),
            ("Leave", X, &moved("B", end)),
        ]) + r#"message P {
  enum State { UNSPECIFIED = 0; END = 1 [(conform.state).terminal = true]; }
  State state = 1;
}
"#
    };
    let dir = temp("prove-uncovered");
    let prove = |end: &str| {
        std::fs::write(dir.0.join("m.proto"), model(end)).unwrap();
        conform(&dir.0, "prove m.proto")
    };
    let r = prove("END");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.out
            .contains("Not covered, since no object got there: T.b."),
        "{r:?}"
    );
    let r = prove("B");
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.err
            .contains("no transitions lead from state T.b to a terminal state"),
        "{r:?}"
    );
}

fn kitchen(name: &str, edits: &[(&str, &str, &str)]) -> TempDir {
    kitchen_in("kitchen", name, edits)
}

fn kitchen_in(fixture: &str, name: &str, edits: &[(&str, &str, &str)]) -> TempDir {
    let dir = temp(name);
    for file in ["pizza.proto", "oven.proto", "kitchen.proto"] {
        let edits: Vec<_> = (edits.iter().filter(|e| e.0 == file))
            .map(|e| (e.1, e.2))
            .collect();
        let text =
            std::fs::read_to_string(format!("{}/tests/fixtures/{fixture}/{file}", proto::CRATE));
        std::fs::write(dir.0.join(file), edited(&text.unwrap(), &edits)).unwrap();
    }
    dir
}

#[test]
fn a_place_with_two_objects_is_proved() {
    let dir = kitchen("prove-kitchen", &[]);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("kitchen.proto is proved."), "{r:?}");
    assert_eq!(
        r.err, "",
        "every transition is taken and every state reached"
    );
    let folder = dir.0.join("kitchen.conform");
    load(&folder).unwrap();
    needs_every_theorem(&folder);
}

#[test]
fn a_pizza_that_stays_in_the_oven_is_found() {
    let take_out = "  rpc TakeOut(TakeOutRequest) returns (TakeOutResponse) {
    option (conform.method).action = {
      input: \"Baking\"
      output: [\"pizza.Pizza.OUT\", \"oven.Oven.FREE\"]
    };
  }
";
    let dir = kitchen("prove-kitchen-stuck", &[("kitchen.proto", take_out, "")]);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_ne!(r.code, 0, "{r:?}");
    assert!(!dir.0.join("kitchen.conform").exists());
}

#[test]
fn a_place_with_a_deadline_is_proved() {
    let dir = kitchen_in("timed_kitchen", "prove-timed-kitchen", &[]);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(
        r.err, "",
        "every transition is taken and every state reached"
    );
    needs_every_theorem(&dir.0.join("kitchen.conform"));
}

#[test]
fn a_deadline_that_the_clock_cannot_meet_is_not_proved() {
    let guard = (
        "input: \"Baking\"",
        "input: \"Baking\"\n      guard: \"pizza.stretched > 0\"",
    );
    let edits = [("kitchen.proto", guard.0, guard.1)];
    let dir = kitchen_in("timed_kitchen", "prove-timed-kitchen-stuck", &edits);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_ne!(r.code, 0, "{r:?}");
    assert!(r.out.contains("Ding") || r.err.contains("Ding"), "{r:?}");
}

#[test]
fn an_invariant_of_a_place_is_proved_and_a_step_that_breaks_it_is_found() {
    let dir = kitchen_in("timed_kitchen", "prove-place-invariant", &[]);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.out.contains("invariant Baking holds"), "{r:?}");
    // A pizza that was stretched twice goes into the oven too.
    let rule = "invariant: \"pizza.stretched <= 2\"";
    let edits = [("kitchen.proto", rule, "invariant: \"pizza.stretched <= 1\"")];
    let dir = kitchen_in("timed_kitchen", "prove-place-invariant-broken", &edits);
    let r = conform(&dir.0, "prove kitchen.proto");
    assert_eq!(r.code, 1, "{r:?}");
    assert!(r.out.contains("\"Baking\" fails for Pizza"), "{r:?}");
}

#[test]
fn the_proof_and_the_search_use_a_guard_on_a_reference() {
    let path = format!("{}/tests/fixtures/stations/stations.proto", proto::CRATE);
    let text = std::fs::read_to_string(path).unwrap();
    let breaks = |guards: &str| {
        let step = "  rpc Remove(";
        let more = format!(
            "  rpc Break(SeeRequest) returns (SeeResponse) {{ option (conform.method).action = {{
    input: [\"Sensor.LIVE\", \"Station.OPEN\"]
    output: [\"Sensor.LIVE\", \"Station.OPEN\"]
    {guards}
    set: {{ field: \"station.broken\" to: \"1\" }}
  }}; }}
{step}"
        );
        edited(&text, &[(step, &more)])
    };
    let is = "guard: \"sensor.station_id == station.id\"";
    let is_not = "guard: \"sensor.station_id != station.id\"";
    for (name, text, says) in [
        ("prove-stations", text.clone(), "is proved."),
        (
            "prove-stations-both",
            breaks(&format!("{is} {is_not}")),
            "Station_1 holds",
        ),
        (
            "prove-stations-one",
            breaks(is_not),
            "\"Station_1\" fails for Station",
        ),
    ] {
        let dir = temp(name);
        std::fs::write(dir.0.join("stations.proto"), text).unwrap();
        let r = conform(&dir.0, "prove stations.proto");
        assert!(r.out.contains(says), "{name}: {r:?}");
    }
}

#[test]
fn a_step_that_forgets_to_count_is_a_warning() {
    let path = format!("{}/tests/fixtures/stations/stations.proto", proto::CRATE);
    let text = std::fs::read_to_string(path).unwrap();
    let add = "    set: { field: \"sensor.station_id\" to: \"station.id\" }\n  }; }\n  rpc See";
    let count = "    set: { field: \"station.sensors\" to: \"station.sensors + 1\" }\n";
    let none = "    set: { field: \"station.sensors\" to: \"0\" }\n";
    let zero = "    set: { field: \"station.seen\" to: \"0\" }\n";
    // Neither `Move` nor `Remove` counts, and a sensor is never gone for this number until they do.
    let edits = [
        (
            "  int64 seen = 2;\n",
            "  int64 seen = 2;\n  int64 sensors = 4;\n",
        ),
        (zero, &format!("{zero}{none}")),
        (add, &add.replacen("  }; }", &format!("{count}  }}; }}"), 1)),
    ];
    let dir = temp("prove-counts");
    std::fs::write(dir.0.join("stations.proto"), edited(&text, &edits)).unwrap();
    let r = conform(&dir.0, "prove stations.proto");
    assert_eq!(r.code, 0, "{r:?}");
    let says = "Station.sensors is the number of its Sensor objects in live or retired, except for Stations.Move";
    assert!(r.err.contains(says), "{r:?}");
    assert!(!r.out.contains("Station.sensors"), "{r:?}");
}
