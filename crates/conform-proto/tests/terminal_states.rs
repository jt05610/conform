//! No action moves an object out of a terminal state; an action may keep it there.

mod common;
use common::*;
use conform_proto::{Diagnostic, Severity};

const MODEL: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
message Door {
  enum State {
    UNSPECIFIED = 0;
    CLOSED = 1;
    OPEN = 2;
    GONE = 3 [(conform.state).terminal = true];
  }
  State state = 1;
}
service Doors {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: "Door.CLOSED" };
  }
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { input: "Door.CLOSED" output: "Door.OPEN" };
  }
  rpc Remove(RemoveRequest) returns (RemoveResponse) {
    option (conform.method).action = { input: "Door.OPEN" output: "Door.GONE" };
  }
{act}}
message MakeRequest {}
message MakeResponse {
  string door_id = 1;
}
message OpenRequest {
  string door_id = 1;
}
message OpenResponse {}
message RemoveRequest {
  string door_id = 1;
}
message RemoveResponse {}
message ActRequest {
  string door_id = 1;
}
message ActResponse {}
"#;

fn with_action(name: &str, from: &str, to: &str) -> String {
    let act = format!(
        r#"  rpc {name}(ActRequest) returns (ActResponse) {{
    option (conform.method).action = {{ input: "{from}" output: "Door.{to}" }};
  }}
"#
    );
    MODEL.replace("{act}", &act)
}

fn errors(src: &str) -> Vec<Diagnostic> {
    let mut d = analyze_src(src).diagnostics;
    d.retain(|d| d.severity == Severity::Error);
    d
}

fn leaves_terminal(src: &str, rpc: &str) -> Diagnostic {
    let mut d = errors(src);
    assert_eq!(d.len(), 1, "{d:#?}");
    let d = d.remove(0);
    assert_eq!(d.code, "leaves_terminal");
    let line = src
        .lines()
        .position(|l| l.contains(&format!("rpc {rpc}(")))
        .unwrap();
    // `position` counts from 0, spans from 1, and the option is on the line after the rpc.
    assert_eq!(d.span.line as usize, line + 2, "{d:#?}");
    d
}

#[test]
fn an_action_out_of_a_terminal_state_is_refused() {
    let src = with_action("Revive", "Door.GONE", "CLOSED");
    let d = leaves_terminal(&src, "Revive");
    for part in ["`Doors.Revive`", "`door`", "Door", "`gone`", "`closed`"] {
        assert!(d.message.contains(part), "no {part} in: {}", d.message);
    }
    assert!(compile_model(&src).is_err());
}

#[test]
fn a_terminal_state_that_is_only_entered_is_accepted() {
    assert_eq!(errors(&MODEL.replace("{act}", "")), vec![]);
}

#[test]
fn an_action_that_keeps_the_terminal_state_is_accepted() {
    assert_eq!(errors(&with_action("Paint", "Door.GONE", "GONE")), vec![]);
}

#[test]
fn each_from_state_is_judged_on_its_own() {
    let from = "Door.OPEN | Door.GONE";
    let d = leaves_terminal(&with_action("Shut", from, "CLOSED"), "Shut");
    assert!(d.message.contains("`gone`"), "{}", d.message);
    assert!(!d.message.contains("`open`"), "{}", d.message);
    assert_eq!(errors(&with_action("Scrap", from, "GONE")), vec![]);
}

#[test]
fn each_terminal_from_state_has_its_own_error() {
    let src = with_action("Shut", "Door.OPEN | Door.GONE", "CLOSED")
        .replace("OPEN = 2;", "OPEN = 2 [(conform.state).terminal = true];");
    let messages: Vec<String> = errors(&src)
        .into_iter()
        .map(|d| {
            assert_eq!(d.code, "leaves_terminal");
            d.message
        })
        .collect();
    let expected = [
        ("`Doors.Remove`", "terminal state `open`"),
        ("`Doors.Shut`", "terminal state `open`"),
        ("`Doors.Shut`", "terminal state `gone`"),
    ];
    assert_eq!(messages.len(), expected.len(), "{messages:#?}");
    for (m, (action, state)) in messages.iter().zip(expected) {
        assert!(m.contains(action) && m.contains(state), "{m}");
    }
}
