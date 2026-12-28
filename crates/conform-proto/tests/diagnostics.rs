//! Each model error has a diagnostic with a stable code, located at the option that causes it, with an actionable
//! hint.

mod common;
use common::*;

/// Job and W, created by Make; `{done}` are the options of Done and `{request}` the body of its request.
const MODEL: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
message Job {
  enum State {
    UNSPECIFIED = 0;
    A = 1;
    B = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
message W {
  enum State { UNSPECIFIED = 0; FREE = 1 [(conform.state).terminal = true]; }
  State state = 1;
}
service S {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: ["Job.A", "W.FREE"] };
  }
  rpc Done(DoneRequest) returns (DoneResponse) {
    option (conform.method).action = { {done} };
  }
}
message MakeRequest {}
message MakeResponse {
  string job_id = 1;
  string w_id = 2;
}
message DoneResponse {
  string out_id = 1;
}
message DoneRequest {
{request}
}
"#;

const AT: &str = "option (conform.method).action = { input";

const JOB_ID: &str = "  string job_id = 1;";

const OUT_ID: &str = "  string out_id = 1;\n";

const CASES: &[(&str, &str, &str)] = &[
    (
        "not_conserved",
        r#"input: ["Job.A", "Job.A"] output: ["Job.B", "Job.B"]"#,
        JOB_ID,
    ),
    (
        "unknown_type",
        r#"input: "Jub.A(job)" output: "Job.B""#,
        JOB_ID,
    ),
    (
        "unknown_state",
        r#"input: "Job.ZZZ" output: "Job.B""#,
        JOB_ID,
    ),
    ("not_conserved", r#"input: "Job.A""#, JOB_ID),
    (
        "bad_arc",
        r#"input: "Job.A(nope)" output: "Job.B(nope)""#,
        JOB_ID,
    ),
    (
        "bad_arc",
        r#"input: "Job.A" output: "Job.B""#,
        "  int32 job_id = 1;",
    ),
    (
        "bad_arc",
        r#"input: "W.FREE(out)" output: "W.FREE(out)""#,
        JOB_ID,
    ),
];

fn model(done: &str, request: &str) -> String {
    MODEL.replace("{done}", done).replace("{request}", request)
}

fn position(src: &str, needle: &str) -> (u32, u32) {
    let at = src
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not in the model"));
    let line = src[..at].matches('\n').count();
    let col = at - src[..at].rfind('\n').map_or(0, |i| i + 1);
    (line as u32 + 1, col as u32 + 1)
}

fn located(code: &str, src: &str, needle: &str) {
    let a = analyze_src(src);
    let hit = a
        .diagnostics
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| {
            panic!(
                "{code}: no diagnostic with that code in {:#?}",
                a.diagnostics
            )
        });
    assert_eq!(
        (hit.span.line, hit.span.col),
        position(src, needle),
        "{code} location"
    );
    assert!(
        a.has_errors() && a.ir.is_none(),
        "{code} must fail analysis"
    );
    assert!(
        hit.hint.is_some(),
        "{code}: diagnostics must carry an actionable hint"
    );
}

#[test]
fn every_error_has_a_located_diagnostic() {
    for &(code, arcs, done) in CASES {
        located(code, &model(arcs, done), AT);
    }
}

#[test]
fn two_states_with_one_place_id() {
    // Job's `a_b` and JobA's `b` are both place `JobAB`.
    let src = model(r#"input: "Job.A" output: "Job.B""#, JOB_ID)
        .replace(OUT_ID, "")
        .replace("    A = 1;", "    A = 1;\n    A_B = 3;")
        .replace(
            "[\"Job.A\", \"W.FREE\"]",
            "[\"Job.A\", \"W.FREE\", \"JobA.B(x)\"]",
        )
        .replace(
            "  string w_id = 2;\n",
            "  string w_id = 2;\n  string x_id = 3;\n",
        )
        + r#"message JobA {
  enum State { UNSPECIFIED = 0; B = 1 [(conform.state).terminal = true]; }
  State state = 1;
}
"#;
    located("place_id_collision", &src, "B = 1 [");
}

#[test]
fn render_is_file_line_col() {
    let src = model(CASES[2].1, CASES[2].2);
    let a = analyze_src(&src);
    let d = a
        .diagnostics
        .iter()
        .find(|d| d.code == "unknown_state")
        .unwrap();
    let (line, col) = position(&src, AT);
    assert!(
        d.render_files(&a.files)
            .starts_with(&format!("model.proto:{line}:{col}: error[unknown_state]: ")),
        "{}",
        d.render_files(&a.files)
    );
}

#[test]
fn binding_a_terminal_object_without_moving_it_is_allowed() {
    let src = model(r#"input: "Job.B" output: "Job.B""#, JOB_ID).replace(OUT_ID, "");
    let a = analyze_src(&src);
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
}

#[test]
fn a_response_field_that_nothing_fills_is_refused() {
    let src = model(r#"input: "Job.A" output: "Job.B""#, JOB_ID);
    located("unfilled_response", &src, "out_id");
    assert_eq!(error_codes(&src), ["unfilled_response"]);
    assert!(error_codes(&src.replace(OUT_ID, "")).is_empty());
}
