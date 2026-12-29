//! The front end: a descriptor set with conform options gives the model's IR, and its diagnostics point at
//! `file:line:col` of the option.

use conform_proto::front;

mod common;
use common::*;

fn inline(name: &str, src: &str) -> Vec<u8> {
    let dir =
        std::env::temp_dir().join(format!("conform-proto-front-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.proto")), src).unwrap();
    let ds = descriptor_set(&dir, &format!("{name}.proto"));
    let _ = std::fs::remove_dir_all(&dir);
    ds
}

const EXAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/examples");

#[test]
fn the_jobs_model() {
    let ds = descriptor_set(std::path::Path::new(EXAMPLES), "jobs.proto");
    let a = front::analyze(&ds, &celcheck(&ds, "jobs", None));
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    assert_eq!((ir.types.len(), ir.actions.len()), (3, 6));
    let named = |x: &&conform_proto::ir::ActionIr| x.name == "JobCommands.ClaimJob";
    let claim = ir.actions.iter().find(named).unwrap();
    assert_eq!(a.files[claim.span.file as usize], "jobs.proto");
    let line = src_line("jobs.proto", "rpc ClaimJob");
    assert_eq!((claim.span.line, claim.span.col), (line, 7));
}

fn src_line(file: &str, needle: &str) -> u32 {
    std::fs::read_to_string(format!("{EXAMPLES}/{file}"))
        .unwrap()
        .lines()
        .position(|l| l.contains(needle))
        .unwrap() as u32
        + 1
}

const HEADER: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
message Job {
  enum State {
    UNSPECIFIED = 0;
    QUEUED = 1;
    DONE = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
"#;

fn rendered(name: &str, body: &str) -> Vec<String> {
    let ds = inline(name, &format!("{HEADER}{body}"));
    let a = front::analyze(&ds, &celcheck(&ds, name, None));
    assert!(a.ir.is_none());
    a.diagnostics
        .iter()
        .map(|d| d.render_files(&a.files))
        .collect()
}

#[test]
fn structure_errors() {
    let d = rendered(
        "structure",
        r#"service C {
  rpc Plain(Req) returns (Resp);
  rpc Done(Req) returns (Resp) {
    option (conform.method).action = { input: "Job.QUEUED" };
  }
}
message Req {
  string job_id = 1;
}
message Resp {}
"#,
    );
    let first = HEADER.lines().count();
    let at = |line: usize, col: usize, rest: &str| {
        format!("structure.proto:{}:{col}: {rest}", first + line)
    };
    assert_eq!(
        d.iter().map(|x| x.lines().next().unwrap().to_string()).collect::<Vec<_>>(),
        [
            at(2, 7, "error[rpc_without_action]: rpc Plain of the command service has no (conform.method).action"),
            at(4, 5, "error[not_conserved]: rpc Done takes `job` from QUEUED and does not put it anywhere"),
        ]
    );
}

#[test]
fn name_resolution_errors() {
    let d = rendered(
        "resolve",
        r#"service C {
  rpc Run(Req) returns (Resp) {
    option (conform.method).action = {
      input: ["Job.NOPE", "Robot.QUEUED(other)"]
      output: ["Job.DONE", "Robot.DONE(other)"]
    };
  }
}
message Req {
  string job_id = 1;
  string other_id = 2;
}
message Resp {}
"#,
    );
    let first = HEADER.lines().count();
    let codes: Vec<String> = d
        .iter()
        .map(|x| x.split(": ").nth(1).unwrap().to_string())
        .collect();
    assert_eq!(
        codes,
        [
            "error[unknown_state]",
            "error[unknown_type]",
            "error[unknown_type]"
        ]
    );
    assert!(
        d[0].starts_with(&format!("resolve.proto:{}:5:", first + 3)),
        "{}",
        d[0]
    );
    assert!(
        d[1].starts_with(&format!("resolve.proto:{}:5:", first + 3)),
        "{}",
        d[2]
    );
}

#[test]
fn a_request_message_is_not_its_own_response() {
    let d = rendered(
        "same",
        r#"service C {
  rpc Same(Req) returns (Req) { option (conform.method).action = {}; }
}
message Req {}
"#,
    );
    let first = HEADER.lines().count();
    assert_eq!(
        d.iter().skip(1).map(|x| x.lines().next().unwrap().to_string()).collect::<Vec<_>>(),
        [format!("same.proto:{}:7: error[bad_arc]: rpc Same uses Req as both request and response; give each its own message", first + 2)]
    );
}

#[test]
fn no_command_service() {
    let a = front::analyze(&inline("empty", HEADER), b"{}");
    let codes: Vec<_> = a.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(codes, ["no_command_service"]);
}

fn analyze_cel(dir: &std::path::Path, file: &str) -> conform_proto::Analysis {
    let ds = descriptor_set(dir, file);
    front::analyze(&ds, &celcheck(&ds, file, None))
}

fn guards(file: &str) -> conform_proto::ir::Ir {
    let a = analyze_cel(std::path::Path::new(&format!("{CRATE}/tests/guards")), file);
    assert!(!a.has_errors(), "{file}: {:#?}", a.diagnostics);
    a.ir.unwrap()
}

#[test]
fn num() {
    // Deposit adds the request's `k` to `a.bal`: CEL over stored integers cannot mix scales, so
    // `k` has bal's scale.
    let p = guards("num.proto");
    let dep = p.actions.iter().find(|a| a.name == "Num.Deposit").unwrap();
    assert_eq!((dep.params[0].name.as_str(), dep.params[0].scale), ("k", 1));
}

#[test]
fn guards_can_join_objects_through_a_shared_reference() {
    let p = guards("references.proto");
    let join = p.actions.iter().find(|a| a.name == "C.Join").unwrap();
    assert_eq!(join.guards.len(), 1);
    let guard = format!("{:?}", join.guards[0]);
    assert!(
        guard.contains("arc_variable: \"left\", attribute: \"resource_id\""),
        "{guard}"
    );
    assert!(
        guard.contains("arc_variable: \"right\", attribute: \"resource_id\""),
        "{guard}"
    );
}

#[test]
fn a_reference_join_must_name_the_same_kind_of_object() {
    let right = r#"message Right {
  enum State { UNSPECIFIED = 0; OPEN = 1; }
  State state = 1;
  string resource_id = 2 [(conform.field).reference = "Resource"];
}"#;
    let other = right.replace("reference = \"Resource\"", "reference = \"OtherResource\"");
    let src = include_str!("guards/references.proto")
        .replace("message Resource {", "message OtherResource { enum State { UNSPECIFIED = 0; OPEN = 1; } State state = 1; }\nmessage Resource {")
        .replace(right, &other);
    let ds = inline("wrong_reference_join", &src);
    let a = front::analyze(&ds, &celcheck(&ds, "wrong_reference_join", None));
    let codes: Vec<_> = a.diagnostics.iter().map(|d| d.code).collect();
    assert!(codes.contains(&"cel_type"), "{:#?}", a.diagnostics);
}

fn cel_model(name: &str, guard: &str, set: &str, rules: &str) -> conform_proto::Analysis {
    let src = format!(
        r#"syntax = "proto3";
package t;
import "buf/validate/validate.proto";
import "conform/options.proto"; import "google/protobuf/timestamp.proto";
message Box {{
  enum State {{ UNSPECIFIED = 0; OPEN = 1; DONE = 2 [(conform.state).terminal = true]; }}
  {rules}
  State state = 1;
  int64 n = 2;
  int64 q = 3 [(conform.field).decimal = 2];
  google.protobuf.Timestamp label = 4;
}}
service C {{
  rpc Run(Req) returns (Resp) {{
    option (conform.method).action = {{
      input: ["Box.OPEN", "Box.OPEN(spare)"]
      output: ["Box.DONE", "Box.OPEN(spare)", "Box.OPEN(new)"]
      {set}
      set: {{ field: "new.n" to: "request.k" }}
      set: {{ field: "new.q" to: "request.amount" }}
      set: {{ field: "new.label" to: "event.time" }}
      guard: "{guard}"
    }};
  }}
}}
message Req {{
  string box_id = 1;
  int64 k = 2;
  int64 amount = 3 [(conform.field).decimal = 2];
  string spare_id = 4;
}}
message Resp {{ string new_id = 1; }}
"#
    );
    let dir = std::env::temp_dir().join(format!("conform-proto-cel-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.proto")), src).unwrap();
    let a = analyze_cel(&dir, &format!("{name}.proto"));
    if name != "stale" {
        let _ = std::fs::remove_dir_all(&dir);
    }
    a
}

fn codes(a: &conform_proto::Analysis) -> Vec<&'static str> {
    a.diagnostics.iter().map(|d| d.code).collect()
}

#[test]
fn literals_count_in_the_scale_of_their_comparison() {
    let a = cel_model(
        "scale",
        "box.q >= 150 && box.n - request.k < -3",
        r#"set: { field: "box.q" to: "box.q - (request.amount + 5)" }"#,
        "",
    );
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    let run = &ir.actions[0];
    let g = without_spans(&run.guards);
    assert!(g.contains(r#"Const { value: "1.5" }"#), "{g}");
    assert!(g.contains(r#"Const { value: "3" }"#), "{g}");
    let u = without_spans(&run.updates);
    assert!(u.contains(r#"Const { value: "0.05" }"#), "{u}");
}

#[test]
fn mixed_scales_are_scale_mismatch() {
    let a = cel_model("mix1", "box.q >= box.n", "", "");
    assert_eq!(codes(&a), ["scale_mismatch"]);
    let a = cel_model(
        "mix2",
        "box.n > 0",
        r#"set: { field: "box.q" to: "box.q + request.k" }"#,
        "",
    );
    assert_eq!(codes(&a), ["scale_mismatch"]);
}

#[test]
fn cel_errors_point_at_the_option_and_into_the_expression() {
    let a = cel_model("err", "box.n * 2 > 0", "", "");
    let d: Vec<String> = a
        .diagnostics
        .iter()
        .map(|d| d.render_files(&a.files))
        .collect();
    assert_eq!(d.len(), 1, "{d:?}");
    let first = d[0].lines().next().unwrap();
    assert!(
        first.starts_with("err.proto:15:5: error[cel_type]:")
            && first.ends_with("(expression line 1, col 7)"),
        "{first}"
    );
}

#[test]
fn invariants_from_protovalidate_and_conform() {
    let a = cel_model(
        "inv",
        "box.n > 0",
        "",
        r#"option (buf.validate.message).cel = { id: "pos" expression: "this.q >= 0" };
  option (conform.message).invariant = "!(this.state == t.Box.State.DONE) || this.n > 0";
  option (buf.validate.message).oneof = { fields: ["label"] };"#,
    );
    assert!(!a.has_errors(), "{:#?}", a.diagnostics);
    let ir = a.ir.unwrap();
    assert_eq!(ir.invariants.len(), 1);
    assert_eq!(ir.model_invariants[0].name, "Box");
}

#[test]
fn rejected_message_rules() {
    // A oneof over an attribute constrains what the net reads; a cel_expression has no id.
    let a = cel_model(
        "rules",
        "box.n > 0",
        "",
        r#"option (buf.validate.message).oneof = { fields: ["n", "label"] };
  option (buf.validate.message).cel_expression = "this.n >= 0";"#,
    );
    assert_eq!(
        codes(&a),
        ["bad_option", "not_supported"],
        "{:#?}",
        a.diagnostics
    );
}

#[test]
fn a_stale_cel_json_is_reported() {
    let dir = std::env::temp_dir().join(format!("conform-proto-cel-{}-stale", std::process::id()));
    let a = cel_model("stale", "box.n > 0", "", "");
    assert!(!a.has_errors());
    let ds = descriptor_set(&dir, "stale.proto");
    let _ = std::fs::remove_dir_all(&dir);
    let a = front::analyze(&ds, b"{}");
    assert_eq!(codes(&a), ["cel_unchecked"; 4]);
}
