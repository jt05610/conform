//! Invariants apply to an object's first state, including actions with no data guards or updates.

use conform_core::checker::{Checker, EventMeta};
use conform_core::contracts::Bindings;
use conform_core::contracts::ExecutionState;
use std::collections::BTreeMap;

mod common;

fn source(invariant: Option<&str>) -> String {
    format!(
        r#"syntax = "proto3";
package creation;
import "conform/options.proto";
import "buf/validate/validate.proto";
message P {{
  enum State {{ UNSPECIFIED = 0; A = 1; B = 2 [(conform.state).terminal = true]; }}
  {}
  State state = 1;
}}
service C {{
  rpc Make(MakeRequest) returns (MakeResponse) {{
    option (conform.method).action = {{ output: ["P.A(p)", "P.A(q)"] }};
  }}
  rpc Done(DoneRequest) returns (DoneResponse) {{
    option (conform.method).action = {{ input: "P.A" output: "P.B" }};
  }}
}}
message MakeRequest {{}}
message MakeResponse {{ string p_id = 1; string q_id = 2; }}
message DoneRequest {{
  string p_id = 1;
}}
message DoneResponse {{}}
"#,
        invariant.unwrap_or_default()
    )
}

fn bindings() -> Bindings {
    let one =
        |variable: &str, id: &str| (variable.to_string(), [id.to_string()].into_iter().collect());
    BTreeMap::from([one("p", "p1"), one("q", "p2")])
}

fn model(invariant: Option<&str>) -> conform_core::contracts::NormalizedModel {
    common::compile_model(&source(invariant))
        .unwrap_or_else(|a| panic!("compile failed: {:#?}", a.diagnostics))
        .model
}

#[test]
fn false_constant_invariant_rejects_all_created_objects_atomically() {
    let model = model(Some(
        r#"option (buf.validate.message).cel = { id: "impossible" expression: "0 > 1" };"#,
    ));
    let checker = Checker::new(&model).expect("valid checker");
    let mut state = checker.initial_state();
    let before = state.clone();

    let violation = checker
        .fire(&mut state, "C.Make", &bindings(), &EventMeta::default())
        .expect_err("false invariant must reject creation");

    assert_eq!(violation.kind, "invariant_violated");
    assert_eq!(
        state, before,
        "rejection must leave the full state unchanged"
    );
}

#[test]
fn true_constant_invariant_allows_multiple_created_objects() {
    let model = model(Some(
        r#"option (buf.validate.message).cel = { id: "possible" expression: "0 <= 1" };"#,
    ));
    let checker = Checker::new(&model).expect("valid checker");
    let mut state = checker.initial_state();

    checker
        .fire(&mut state, "C.Make", &bindings(), &EventMeta::default())
        .expect("true invariant permits creation");

    assert_eq!(state.objects.len(), 2);
    for id in ["p1", "p2"] {
        assert_eq!(state.objects[id].object_type, "P");
        assert!(state.marking["PA"].contains(id));
    }
}

#[test]
fn removing_the_invariant_admits_the_same_creation_trace() {
    let model = model(None);
    let checker = Checker::new(&model).expect("valid checker");
    let mut state: ExecutionState = checker.initial_state();

    checker
        .fire(&mut state, "C.Make", &bindings(), &EventMeta::default())
        .expect("without an invariant, creation is admitted");

    assert!(state.objects.contains_key("p1"));
    assert!(state.marking["PA"].contains("p1"));
}
