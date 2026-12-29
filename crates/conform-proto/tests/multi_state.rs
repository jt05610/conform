//! Arc variables that list several `from` states.

mod common;
use common::*;

const MODEL: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
message Job {
  enum State { UNSPECIFIED = 0; A = 1; B = 2; C = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
service C {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: "Job.A(j)" };
  }
  rpc Mid(MidRequest) returns (MidResponse) {
    option (conform.method).action = { input: "Job.A(j)" output: "Job.B(j)" };
  }
  rpc Fin(FinRequest) returns (FinResponse) {
    option (conform.method).action = { input: "{from}" output: "Job.C(j)" };
  }
}
message MakeRequest {}
message MakeResponse {
  string j_id = 1;
}
message MidRequest {
  string j_id = 1;
}
message MidResponse {}
message FinRequest {
  string j_id = 1;
}
message FinResponse {}
"#;

#[test]
fn valid_multi_state_arc_variable_lowers_to_one_transition_with_any() {
    let model = compile_model(&MODEL.replace("{from}", "Job.A(j) | Job.B(j)"))
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let t = model.transitions.iter().find(|t| t.id == "C.Fin").unwrap();
    assert_eq!(
        t.arc_variables[0].input,
        conform_core::contracts::InputMode::Any
    );
    let ids: Vec<&str> = t.arcs.iter().map(|a| a.id.as_str()).collect();
    assert!(
        ids.contains(&"C.Fin.j.in.a") && ids.contains(&"C.Fin.j.in.b"),
        "{ids:?}"
    );
}

#[test]
fn single_state_stays_all() {
    let model = compile_model(&MODEL.replace("{from}", "Job.B(j)"))
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let t = model.transitions.iter().find(|t| t.id == "C.Fin").unwrap();
    assert_eq!(t.arcs.iter().filter(|a| a.id == "C.Fin.j.in").count(), 1);
}

#[test]
fn all_binds_the_whole_place_and_rejects_an_incomplete_replay() {
    use conform_core::checker::{Checker, EventMeta};
    use conform_core::contracts::{Bindings, ExecutionState};
    let src = MODEL.replace("{from}", "Job.A(j)\" all: \"j").replace(
        "message FinRequest {\n  string j_id = 1;",
        "message FinRequest {",
    );
    let model = compile_model(&src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let checker = Checker::new(&model).unwrap();
    let mut state = ExecutionState::initial(&model);
    let bind = |ids: &[&str]| -> Bindings {
        [("j".into(), ids.iter().copied().collect())]
            .into_iter()
            .collect()
    };
    for id in ["a", "b"] {
        checker
            .fire(&mut state, "C.Make", &bind(&[id]), &EventMeta::default())
            .unwrap();
    }
    let err = checker
        .fire(&mut state, "C.Fin", &bind(&["a"]), &EventMeta::default())
        .unwrap_err();
    assert_eq!(err.kind, "incomplete_binding");
    checker
        .fire(
            &mut state,
            "C.Fin",
            &bind(&["a", "b"]),
            &EventMeta::default(),
        )
        .unwrap();
    assert!(compile_model(&src.replace("all: \"j\"", "all: \"unknown\"")).is_err());
}
