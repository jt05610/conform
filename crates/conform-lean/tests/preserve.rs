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
