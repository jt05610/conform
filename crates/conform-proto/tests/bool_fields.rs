//! `bool` fields: attributes and data parameters of the IR, guards and invariants that read them, and the type errors
//! CEL reports when a bool meets an integer.
mod common;
use common::*;

const FLAGS: &str = r#"syntax = "proto3";
package flags;
import "buf/validate/validate.proto";
import "conform/options.proto";
message Flag {
  enum State { UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }
  option (buf.validate.message).cel = { id: "done_was_seen" expression: "!this.done || this.seen" };
  State state = 1;
  bool seen = 2;
  bool done = 3 {decimal};
  int64 count = 4;
}
service C {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = {
      output: "Flag.OPEN(f)"
      set: { field: "f.seen" to: "false" }
      set: { field: "f.done" to: "false" }
      set: { field: "f.count" to: "0" }
    };
  }
  rpc Mark(MarkRequest) returns (MarkResponse) {
    option (conform.method).action = { input: "Flag.OPEN(f)" output: "Flag.OPEN(f)" {fields} {guard} };
  }
}
message MakeRequest {}
message MakeResponse {
  string f_id = 1;
}
message MarkRequest {
  string f_id = 1;
  bool seen = 2;
  int64 n = 3;
}
message MarkResponse {}
"#;

const GUARD: &str = r#"guard: "!f.done && request.seen""#;
const SET: &str = r#"set: { field: "f.seen" to: "request.seen" }"#;

fn flags(guard: &str, set: &str, decimal: &str) -> String {
    FLAGS
        .replace("{guard}", guard)
        .replace("{fields}", set)
        .replace("{decimal}", decimal)
}

#[test]
fn bool_fields_are_attributes_and_parameters() {
    let c =
        compile_model(&flags(GUARD, SET, "")).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let attrs = |name: &str| -> Vec<(String, bool)> {
        let t = c.ir.types.iter().find(|t| t.name == name).unwrap();
        t.attrs
            .iter()
            .map(|a| (a.name.clone(), a.boolean))
            .collect()
    };
    assert_eq!(
        attrs("Flag"),
        [
            ("seen".to_string(), true),
            ("done".into(), true),
            ("count".into(), false)
        ]
    );
    let mark = c.ir.actions.iter().find(|a| a.name == "C.Mark").unwrap();
    let params: Vec<_> = mark
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.boolean))
        .collect();
    assert_eq!(params, [("seen", true)]); // `n` is read nowhere
    assert_eq!(mark.guards.len(), 2);
    assert_eq!(c.ir.invariants.len() + c.ir.model_invariants.len(), 1);
}

#[test]
fn guards_read_bools_in_every_form() {
    for guard in [
        r#"guard: "f.seen""#,
        r#"guard: "!f.seen""#,
        r#"guard: "f.seen == true""#,
        r#"guard: "f.seen != request.seen""#,
        r#"guard: "f.seen == f.done""#,
    ] {
        compile_model(&flags(guard, SET, ""))
            .unwrap_or_else(|a| panic!("{guard}: {:#?}", a.diagnostics));
    }
}

#[test]
fn a_bool_and_an_integer_do_not_mix() {
    let cases: &[(&str, &str, &str)] = &[
        ("", r#"set: { field: "f.seen" to: "1" }"#, "cel_type"),
        (
            "",
            r#"set: { field: "f.seen" to: "request.n" }"#,
            "cel_type",
        ),
        (
            "",
            r#"set: { field: "f.count" to: "request.seen" }"#,
            "cel_type",
        ),
        (
            "",
            r#"set: { field: "f.seen" to: "f.seen + true" }"#,
            "cel_type",
        ),
        (r#"guard: "f.seen == 1""#, SET, "cel_type"),
        (r#"guard: "f.seen == request.n""#, SET, "cel_type"),
        (r#"guard: "f.seen > false""#, SET, "cel_type"),
        (r#"guard: "f.count""#, SET, "cel_type"),
    ];
    for (guard, fields, code) in cases {
        assert_eq!(
            error_codes(&flags(guard, fields, "")),
            [*code],
            "{guard} {fields}"
        );
    }
}

#[test]
fn a_bool_has_no_scale() {
    assert_eq!(
        error_codes(&flags(GUARD, SET, " [(conform.field).decimal = 2]")),
        ["unknown_field"]
    );
}
