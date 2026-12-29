//! Spontaneous actions: a net in which the engine could go round for ever is refused, and for every other one Lean
//! proves that it comes to an end.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit, emit_compositional, resolve_lean, run_lean, run_lean_compositional, LeanConfig,
    LeanRunnerConfig, LeanStatus,
};
use proto::analyze_src;

const JOBS: &str = include_str!("../../conform-engine/tests/fixtures/spontaneous.proto");

fn ir(src: &str) -> conform_proto::ir::Ir {
    let a = analyze_src(src);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    a.ir.expect("ir")
}

fn also(src: &str, rpc: &str) -> String {
    let at = src.find(&format!("rpc {rpc}(")).expect("the rpc");
    let (before, after) = src.split_at(at);
    let open = "(conform.method).action = {\n";
    format!(
        "{before}{}",
        after.replacen(open, &format!("{open}    spontaneous: true\n"), 1)
    )
}

fn refusal(src: &str) -> String {
    let d = emit(&ir(src), &LeanConfig::default()).expect_err("refused");
    assert_eq!(d[0].code, "never_settles", "{d:?}");
    d[0].message.clone()
}

#[test]
fn a_net_that_can_go_round_is_refused_by_name() {
    for rpc in ["Crash", "Clean"] {
        emit(&ir(&also(JOBS, rpc)), &LeanConfig::default()).expect(rpc);
    }
    let round = also(&also(JOBS, "Crash"), "Clean");
    let m = refusal(&round);
    for name in ["Jobs.Clean", "Jobs.Crash", "Jobs.Retry", "Jobs.Start"] {
        assert!(m.contains(name), "{m}");
    }
    assert!(!m.contains("GiveUp"), "{m}");
}

#[test]
fn lean_proves_that_the_engine_comes_to_an_end() {
    let Some(bin) = resolve_lean(None) else {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "no lean"
        );
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        return;
    };
    let bundle = emit(&ir(JOBS), &LeanConfig::default()).expect("emit");
    let cfg = LeanRunnerConfig {
        executable: Some(bin),
        ..Default::default()
    };
    let r = run_lean(&bundle, &cfg);
    assert_eq!(r.status, LeanStatus::Proved, "{:?}", r.raw_output);
    assert!(r.theorems.iter().any(|t| t.name == "thm_settles"));

    // The numbers are checked, not trusted: with one of them changed nothing is proved.
    let mut wrong = bundle.clone();
    wrong.source = (bundle.source.lines())
        .map(|l| {
            if l.contains("(match st.state_Machine x with") {
                "  0".to_owned()
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(wrong.source, bundle.source);
    assert_ne!(run_lean(&wrong, &cfg).status, LeanStatus::Proved);
}

/// A type whose last state is terminal.
fn object(name: &str, states: &[&str], more: &str) -> String {
    let mut values = String::from("UNSPECIFIED = 0;");
    for (i, s) in states.iter().enumerate() {
        let last = match i + 1 == states.len() {
            true => " [(conform.state).terminal = true]",
            false => "",
        };
        values += &format!(" {s} = {}{last};", i + 1);
    }
    format!("message {name} {{\n  enum State {{ {values} }}\n  State state = 1;\n{more}}}\n")
}

fn tasks(states: &[&str], rpcs: &str) -> String {
    let size = match rpcs.contains("size") {
        true => "  int64 size = 2;\n",
        false => "",
    };
    let mut objects = object("Task", states, size);
    if rpcs.contains("Helper") {
        objects += &object("Helper", &["FREE", "GONE"], "");
    }
    format!(
        r#"syntax = "proto3";
package tasks.v1;
import "conform/options.proto";
{objects}message One {{ string t_id = 1; int64 size = 2; }}
message Two {{ string t_id = 1; string other_id = 2; }}
message Empty {{}}
service Tasks {{
{rpcs}}}
"#
    )
}

fn step(name: &str, request: &str, body: &str) -> String {
    format!("  rpc {name}({request}) returns (Empty) {{ option (conform.method).action = {{ {body} }}; }}\n")
}

const ADD: &str = r#"output: "Task.A(t)""#;

fn small() -> Vec<(&'static str, String)> {
    let end = r#"spontaneous: true input: "Task.A(t)" output: "Task.END(t)""#;
    let with = |from: &str, to: &str| {
        format!(
            r#"spontaneous: true input: ["Task.A(t)", "{from}(other)"] output: ["Task.END(t)", "{to}(other)"]"#
        )
    };
    let add = step("Add", "One", ADD);
    let hire = step("Hire", "One", r#"output: "Helper.FREE(t)""#);
    let two = ["A", "END"];
    let three = ["A", "B", "END"];
    vec![
        (
            "one step",
            tasks(&two, &(add.clone() + &step("Finish", "One", end))),
        ),
        (
            "two transitions in a row",
            tasks(
                &three,
                &(add.clone()
                    + &step("Begin", "One", &end.replace("END", "B"))
                    + &step("Finish", "One", &end.replace("Task.A", "Task.B"))),
            ),
        ),
        (
            "two objects of two types",
            tasks(
                &two,
                &(add.clone()
                    + &hire
                    + &step("Finish", "Two", &with("Helper.FREE", "Helper.GONE"))),
            ),
        ),
        (
            "two objects, one only read",
            tasks(
                &two,
                &(add.clone()
                    + &hire
                    + &step(
                        "Leave",
                        "One",
                        r#"input: "Helper.FREE(t)" output: "Helper.GONE(t)""#,
                    )
                    + &step("Finish", "Two", &with("Helper.FREE", "Helper.FREE"))),
            ),
        ),
        (
            "two objects of one type",
            tasks(
                &two,
                &(add.clone() + &step("Finish", "Two", &with("Task.A", "Task.END"))),
            ),
        ),
        (
            "a guard",
            tasks(
                &two,
                &(step(
                    "Add",
                    "One",
                    &format!(r#"{ADD} set: {{ field: "t.size" to: "request.size" }}"#),
                ) + &step("Stop", "One", &end.replace("spontaneous: true ", ""))
                    + &step("Finish", "One", &format!("{end} guard: \"t.size > 3\""))),
            ),
        ),
        (
            "from two states",
            tasks(
                &three,
                &(add
                    + &step("Move", "One", r#"input: "Task.A(t)" output: "Task.B(t)""#)
                    + &step(
                        "Finish",
                        "One",
                        &end.replace("Task.A(t)", "Task.A(t) | Task.B(t)"),
                    )),
            ),
        ),
    ]
}

#[test]
fn lean_settles_every_small_model() {
    let Some(bin) = resolve_lean(None) else {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "no lean"
        );
        return;
    };
    let cfg = LeanRunnerConfig {
        executable: Some(bin),
        ..Default::default()
    };
    let mut wrong = Vec::new();
    let mut models = small();
    for name in ["n", "x", "h", "e", "v", "st"] {
        let src = models[0].1.replace("t_id", &format!("{name}_id"));
        models.push((name, src.replace("(t)", &format!("({name})"))));
    }
    models.push(("the fixture", JOBS.to_owned()));
    for (what, src) in &models {
        let a = analyze_src(src);
        if !a.diagnostics.is_empty() {
            wrong.push(format!("{what}: {:?}", a.diagnostics));
            continue;
        }
        let r = match emit(&a.ir.expect("ir"), &LeanConfig::default()) {
            Ok(b) => run_lean(&b, &cfg),
            Err(d) => {
                wrong.push(format!("{what}: {d:?}"));
                continue;
            }
        };
        if r.status != LeanStatus::Proved {
            wrong.push(format!("{what}: {:?} {:?}", r.diagnostics, r.raw_output));
        }
    }
    let root = r#"syntax = "proto3";
package both.v1;
import "conform/options.proto";
import "tasks.proto";
import "other.proto";
option (conform.file).channel = {
  from: "other.v1.Told"
  to: "tasks.v1.Tasks.Add"
};
"#;
    for spontaneous in [false, true] {
        let tell = if spontaneous { "spontaneous: true" } else { "" };
        let mut other = tasks(&["A", "END"], &(step("Add", "One", ADD)
            + &step("Finish", "One", &format!(r#"{tell} input: "Task.A(t)" output: "Task.END(t)" emit: "tasks.v1.Told{{t_id: request.t_id}}""#))))
            .replace("tasks.v1", "other.v1")
            .replace("Tasks", "Others")
            .replace("Task", "Note")
            .replace("rpc Add", "rpc Write")
            .replace("rpc Finish", "rpc Tell");
        other += "message Told { string t_id = 1 [(conform.field).reference = \"other.v1.Note\"]; }
";
        let leaf = small().remove(0).1;
        let leaf = leaf.replace(
            "rpc Add(One) returns (Empty)",
            "rpc Add(Empty) returns (Made)",
        ) + "message Made { string t_id = 1; }\n";
        let (ds, cel) = proto::compile_srcs(
            "both",
            &[
                ("tasks.proto", &leaf),
                ("other.proto", &other),
                ("both.proto", root),
            ],
        );
        let a = conform_proto::front::analyze(&ds, &cel);
        if !a.diagnostics.is_empty() {
            wrong.push(format!("composite: {:?}", a.diagnostics));
            continue;
        }
        let config = LeanConfig {
            module_name: "Composite".into(),
            ..Default::default()
        };
        let r = run_lean_compositional(
            &emit_compositional(&a.ir.expect("ir"), &config).expect("emit"),
            &cfg,
        );
        if r.status != LeanStatus::Proved {
            wrong.push(format!("composite {spontaneous}: {:?}", r));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

#[test]
fn a_refusal_says_what_to_change() {
    let count = JOBS.replace("rpc Crash", "rpc Halt");
    let m = refusal(&also(&also(&count, "Halt"), "Clean"));
    assert!(m.contains("Counters and guards do not count"), "{m}");
    assert!(m.contains("wait for something outside"), "{m}");
}
