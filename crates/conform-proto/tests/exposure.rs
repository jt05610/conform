//! A composite's public commands: every command of a child that no channel of it delivers to, computed bottom-up
//! (docs/model.md, "Parts and messages").
mod common;
use common::*;
use conform_proto::ir::{Ir, ModuleKind};
use conform_proto::{front, Analysis, Compiled};

/// A leaf `<p>.v1` with an object `<P>`: `Open<P>` creates it and `Close<P>` ends it; the second of
/// them in `a`, or the closing one in `b`, sends `<P>Made`. `more` adds rpcs.
fn leaf(p: &str, more: &str) -> String {
    let t = p.to_uppercase();
    let emit = format!("emit: \"{p}.v1.{t}Made{{{p}_id: request.{p}_id}}\"");
    let (on_open, on_close) = if p == "a" {
        (emit.as_str(), "")
    } else {
        ("", emit.as_str())
    };
    let id = format!("string {p}_id = 1;");
    let (open_request, open_response) = if p == "b" {
        ("", id.as_str())
    } else {
        (id.as_str(), "")
    };
    format!(
        r#"syntax = "proto3";
package {p}.v1;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";
message {t} {{
  enum State {{
    UNSPECIFIED = 0;
    OPEN = 1;
    CLOSED = 2 [(conform.state).terminal = true];
  }}
  State state = 1;
  google.protobuf.Timestamp since = 2;
}}
message {t}Made {{ string {p}_id = 1; }}
service {t}s {{
  rpc Open{t}(Open{t}Request) returns (Open{t}Response) {{
    option (conform.method).action = {{
      output: "{t}.OPEN"
      set: {{ field: "{p}.since" to: "event.time" }}
      {on_open}
    }};
  }}
  rpc Close{t}(Close{t}Request) returns (Close{t}Response) {{
    option (conform.method).action = {{
      input: "{t}.OPEN"
      output: "{t}.CLOSED"
      {on_close}
    }};
  }}
{more}}}
message Open{t}Request {{ {open_request} }}
message Open{t}Response {{ {open_response} }}
message Close{t}Request {{ string {p}_id = 1; }}
message Close{t}Response {{}}
"#
    )
}

fn silent(p: &str) -> String {
    let t = p.to_uppercase();
    let emit = format!("emit: \"{p}.v1.{t}Made{{{p}_id: request.{p}_id}}\"");
    let output = format!("message {t}Made {{ string {p}_id = 1; }}");
    leaf(p, "").replace(&emit, "").replace(&output, "")
}

/// An rpc of leaf `p` that takes an open object and leaves it open; `Expire` and `Sweep` close it, as
/// an action the clock or the engine fires has to.
fn touch(p: &str, rpc: &str, options: &str) -> String {
    let t = p.to_uppercase();
    let to = match rpc {
        "Expire" | "Sweep" => "CLOSED",
        _ => "OPEN",
    };
    format!(
        "  rpc {rpc}(Close{t}Request) returns (Close{t}Response) {{
    option (conform.method).action = {{
      {options}
      input: \"{t}.OPEN\"
      output: \"{t}.{to}\"
    }};
  }}\n"
    )
}

fn composite(package: &str, imports: &[&str], file: &str, rpcs: &str, messages: &str) -> String {
    let imports: String = imports
        .iter()
        .map(|i| format!("import \"{i}.proto\";\n"))
        .collect();
    let name = package.split('.').next().unwrap();
    let service = name[..1].to_uppercase() + &name[1..];
    format!(
        "syntax = \"proto3\";\npackage {package};\nimport \"conform/options.proto\";\n{imports}{file}
service {service} {{
{rpcs}}}
{messages}"
    )
}

fn republish(t: &str, from: &str) -> String {
    let p = t.to_lowercase();
    format!(
        "message {t}Made {{\n  option (conform.message).from = \"{from}.{t}Made\";\n  string {p}_id = 1;\n}}\n"
    )
}

fn forward(name: &str, p: &str, rpc: &str, to: &str) -> String {
    let t = p.to_uppercase();
    let response = if rpc.starts_with("Close") {
        "Close"
    } else {
        "Open"
    };
    format!(
        "  rpc {name}({p}.v1.{rpc}{t}Request) returns ({p}.v1.{response}{t}Response) {{
    option (conform.method).forward = \"{to}\";
  }}\n"
    )
}

fn top(rpcs: &str) -> String {
    let outputs = republish("A", "a.v1") + &republish("B", "b.v1");
    composite("top.v1", &["a", "b"], "", rpcs, &outputs)
}

fn analyze(files: &[(&str, String)]) -> (Analysis, Vec<u8>, Vec<u8>) {
    let srcs: Vec<(&str, &str)> = files.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let (ds, cel) = compile_srcs("exposure", &srcs);
    (front::analyze(&ds, &cel), ds, cel)
}

fn compiled(files: &[(&str, String)]) -> Compiled {
    let (_, ds, cel) = analyze(files);
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    assert!(c.diagnostics.is_empty(), "{:#?}", c.diagnostics);
    c
}

fn errors(files: &[(&str, String)]) -> Vec<(&'static str, String)> {
    analyze(files)
        .0
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == conform_proto::Severity::Error)
        .map(|d| (d.code, d.message))
        .collect()
}

fn commands(ir: &Ir, package: &str) -> Vec<String> {
    let m = ir.modules.iter().find(|m| m.package == package).unwrap();
    assert_eq!(m.kind, ModuleKind::Composite);
    let mut out: Vec<String> = m
        .commands
        .iter()
        .map(|c| {
            let action = &ir.actions[c.action].name;
            format!("{} {} {} {action}", c.name(), c.request, c.response)
        })
        .collect();
    out.sort();
    out
}

fn command(name: &str, p: &str, rpc: &str, action: &str) -> String {
    let t = p.to_uppercase();
    format!("{name} {p}.v1.{rpc}Request {p}.v1.{rpc}Response {t}s.{action}")
}

fn plain() -> Vec<String> {
    vec![
        command("CloseA", "a", "CloseA", "CloseA"),
        command("CloseB", "b", "CloseB", "CloseB"),
        command("OpenA", "a", "OpenA", "OpenA"),
        command("OpenB", "b", "OpenB", "OpenB"),
    ]
}

fn files(a: String, b: String, top: String) -> Vec<(&'static str, String)> {
    vec![("a.proto", a), ("b.proto", b), ("top.proto", top)]
}

#[test]
fn republished_outputs_make_a_composite_that_exposes_every_child_command() {
    let c = compiled(&files(leaf("a", ""), leaf("b", ""), top("")));
    assert_eq!(commands(&c.ir, "top.v1"), plain());
}

#[test]
fn a_command_added_to_a_child_needs_no_edit_of_the_composite() {
    let c = compiled(&files(
        leaf("a", &touch("a", "Poke", "")),
        leaf("b", ""),
        top(""),
    ));
    let poke = "Poke a.v1.CloseARequest a.v1.CloseAResponse As.Poke".to_string();
    assert!(commands(&c.ir, "top.v1").contains(&poke));
}

#[test]
fn channels_alone_make_a_composite_and_a_wired_command_is_not_exposed() {
    let channel = "option (conform.file).channel = {
  from: \"a.v1.AMade\"
  to: \"b.v1.Bs.OpenB\"
};\n";
    let top = composite("top.v1", &["a", "b"], channel, "", "");
    let c = compiled(&files(leaf("a", ""), silent("b"), top));
    let mut expected = plain();
    expected.retain(|c| !c.starts_with("OpenB "));
    assert_eq!(commands(&c.ir, "top.v1"), expected);
}

#[test]
fn a_forward_names_an_otherwise_unreferenced_child_and_an_import_does_not() {
    let outputs = republish("A", "a.v1");
    let named = composite(
        "top.v1",
        &["a", "b", "c"],
        "",
        &forward("Start", "b", "Open", "b.v1.Bs.OpenB"),
        &outputs,
    );
    let mut srcs = files(leaf("a", ""), silent("b"), named);
    srcs.push(("c.proto", silent("c")));
    let c = compiled(&srcs);
    let mut expected = plain();
    expected.retain(|c| !c.starts_with("OpenB "));
    expected.push(command("Start", "b", "OpenB", "OpenB"));
    expected.sort();
    assert_eq!(commands(&c.ir, "top.v1"), expected);
}

#[test]
fn colliding_names_are_refused_until_a_forward_renames_one() {
    let b = leaf("b", &touch("b", "CloseA", "activity: \"CloseAOfB\""));
    let e = errors(&files(leaf("a", ""), b.clone(), top("")));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].0, "duplicate_name");
    for part in ["`CloseA`", "a.v1", "b.v1"] {
        assert!(e[0].1.contains(part), "{e:?}");
    }
    let rename = "  rpc Nudge(b.v1.CloseBRequest) returns (b.v1.CloseBResponse) {\n    option (conform.method).forward = \"b.v1.Bs.CloseA\";\n  }\n";
    let c = compiled(&files(leaf("a", ""), b, top(rename)));
    let names = commands(&c.ir, "top.v1");
    assert!(names.contains(&command("CloseA", "a", "CloseA", "CloseA")));
    assert!(names.iter().any(|n| n.starts_with("Nudge ")), "{names:?}");
    assert_eq!(names.len(), 5, "{names:?}");
}

#[test]
fn an_explicit_name_that_collides_with_an_implicit_one_is_refused() {
    let rpcs = forward("OpenA", "b", "Open", "b.v1.Bs.OpenB");
    let e = errors(&files(leaf("a", ""), leaf("b", ""), top(&rpcs)));
    assert_eq!(e.len(), 1, "{e:?}");
    for part in ["`OpenA`", "a.v1", "b.v1"] {
        assert!(e[0].1.contains(part), "{e:?}");
    }
}

#[test]
fn implicit_and_same_name_explicit_forwards_are_the_same_model() {
    let rpcs: String = ["a", "b"]
        .iter()
        .flat_map(|p| {
            let t = p.to_uppercase();
            ["Open", "Close"].map(|rpc| {
                let to = format!("{p}.v1.{t}s.{rpc}{t}");
                forward(&format!("{rpc}{t}"), p, rpc, &to)
            })
        })
        .collect();
    let implicit = compiled(&files(leaf("a", ""), leaf("b", ""), top("")));
    let explicit = compiled(&files(leaf("a", ""), leaf("b", ""), top(&rpcs)));
    assert_eq!(
        commands(&implicit.ir, "top.v1"),
        commands(&explicit.ir, "top.v1")
    );
    assert_eq!(
        without_spans(&implicit.model),
        without_spans(&explicit.model)
    );
}

#[test]
fn spontaneous_and_timeout_actions_are_not_commands() {
    let more = touch("a", "Expire", "") + &touch("a", "Sweep", "spontaneous: true");
    let a = leaf("a", &more).replace(
        "OPEN = 1;",
        "OPEN = 1 [(conform.state) = { leave_by: \"this.since\" on_leave_by: \"As.Expire\" }];",
    );
    let c = compiled(&files(a, leaf("b", ""), top("")));
    assert_eq!(commands(&c.ir, "top.v1"), plain());
}

fn nested(mid_rpcs: &str, top_rpcs: &str, receiver: Option<&str>) -> Vec<(&'static str, String)> {
    let outputs = republish("A", "a.v1") + &republish("B", "b.v1");
    let mid = composite("mid.v1", &["a", "b"], "", mid_rpcs, &outputs);
    let (channel, outputs) = match receiver {
        Some(rpc) => (
            format!(
                "option (conform.file).channel = {{
  from: \"mid.v1.AMade\"
  to: \"{rpc}\"
}};\n"
            ),
            republish("B", "mid.v1"),
        ),
        None => (
            String::new(),
            republish("A", "mid.v1") + &republish("B", "mid.v1"),
        ),
    };
    let top = composite("top.v1", &["a", "b", "mid"], &channel, top_rpcs, &outputs);
    vec![
        ("a.proto", leaf("a", "")),
        ("b.proto", leaf("b", "")),
        ("mid.proto", mid),
        ("top.proto", top),
    ]
}

#[test]
fn nested_implicit_commands_are_exposed_and_can_be_forwarded() {
    let c = compiled(&nested("", "", None));
    assert_eq!(commands(&c.ir, "mid.v1"), plain());
    assert_eq!(commands(&c.ir, "top.v1"), plain());

    let rename = forward("Start", "b", "Open", "mid.v1.Mid.OpenB");
    let c = compiled(&nested("", &rename, None));
    let names = commands(&c.ir, "top.v1");
    assert!(names.contains(&command("Start", "b", "OpenB", "OpenB")));
    assert_eq!(names.len(), 4, "{names:?}");
}

#[test]
fn a_nested_implicit_command_is_wired_only_through_a_declared_forward() {
    let e = errors(&nested("", "", Some("mid.v1.Mid.OpenB")));
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0].0, "implicit_receiver");
    for part in ["mid.v1.Mid/OpenB", "declare the forward"] {
        assert!(e[0].1.contains(part), "{e:?}");
    }

    let unknown = errors(&nested("", "", Some("mid.v1.Mid.Nope")));
    assert!(unknown.iter().any(|e| e.0 == "unknown_rpc"), "{unknown:?}");
    assert!(unknown.iter().all(|e| e.0 != "implicit_receiver"));

    let declared = forward("OpenB", "b", "Open", "b.v1.Bs.OpenB");
    let c = compiled(&nested(&declared, "", Some("mid.v1.Mid.OpenB")));
    let mut expected = plain();
    assert_eq!(commands(&c.ir, "mid.v1"), expected);
    expected.retain(|c| !c.starts_with("OpenB "));
    assert_eq!(commands(&c.ir, "top.v1"), expected);
}
