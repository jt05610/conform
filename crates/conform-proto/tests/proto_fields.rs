//! Attributes are the integer fields of an object message, data parameters the integer fields of an rpc's request;
//! `(conform.field).decimal` gives a field its scale.

mod common;
use common::*;

const SRC: &str = r#"syntax = "proto3";
package t;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";
message Item {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  option (conform.message).invariant = "this.quantity > 0";
  State state = 1;
  int64 quantity = 2 [(conform.field).decimal = 6];
  google.protobuf.Timestamp since = 4;
}
service C {
  rpc Add(AddRequest) returns (AddResult) {
    option (conform.method).action = {
      output: "Item.OPEN"
      guard: "request.quantity > 0"
      set: { field: "item.quantity" to: "request.quantity" }
      set: { field: "item.since" to: "event.time" }
    };
  }
  rpc Close(CloseRequest) returns (CloseResult) {
    option (conform.method).action = { input: "Item.OPEN" output: "Item.CLOSED" };
  }
}
message AddRequest {
  int64 quantity = 1 [(conform.field).decimal = 6];
  int64 priority = 2;
  string note = 3;
}
message AddResult {
  string item_id = 1;
}
message CloseRequest {
  string item_id = 1;
}
message CloseResult {}
"#;

#[test]
fn used_integer_fields_become_attributes_and_parameters() {
    let c = compile_model(SRC).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let attrs: Vec<_> = c.ir.types[0]
        .attrs
        .iter()
        .map(|a| (a.name.as_str(), a.scale))
        .collect();
    let params: Vec<_> = c.ir.actions[0]
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.scale))
        .collect();
    assert_eq!(attrs, [("quantity", 6)]);
    assert_eq!(params, [("quantity", 6)]);
    assert_eq!(c.ir.types[0].message.as_deref(), Some("t.Item"));
    assert_eq!(c.ir.actions[0].request.as_deref(), Some("t.AddRequest"));
    assert_eq!(c.ir.actions[0].result.as_deref(), Some("t.AddResult"));
}

#[test]
fn an_arc_literal_field_must_have_the_protobuf_type() {
    let src = SRC.replace("to: \"event.time\"", "to: \"request.quantity\"");
    let a = analyze_src(&src);
    let e = a
        .diagnostics
        .iter()
        .find(|x| x.code == "cel_type")
        .expect("cel_type");
    assert!(
        e.message
            .contains("has type int, want google.protobuf.Timestamp"),
        "{}",
        e.message
    );
}

#[test]
fn an_arc_literal_has_the_object_type_and_no_state() {
    let literal = r#"output: "Item.CLOSED""#;
    let with = |arc: &str| {
        let src = SRC.replace(literal, arc);
        assert_ne!(src, SRC);
        error_codes(&src)
    };
    assert_eq!(
        with(r#"output: "Item.CLOSED" set: { field: "item.nope" to: "1" }"#),
        ["unknown_field"]
    );
    assert!(with(r#"output: "Item.OPEN" set: { field: "item.quantity" to: "1" }"#).is_empty());
    assert_eq!(with(""), ["not_conserved"]);
    assert!(with(r#"output: "Item.GONE""#).contains(&"unknown_state"));
    assert_eq!(
        with(r#"output: "Item.CLOSED" set: { field: "item.state" to: "2" }"#),
        ["bad_set"]
    );
}

#[test]
fn a_scale_needs_an_integer_field() {
    for (from, to) in [
        (
            "  google.protobuf.Timestamp since = 4;",
            "  google.protobuf.Timestamp since = 4 [(conform.field).decimal = 2];",
        ),
        (
            "  string note = 3;",
            "  string note = 3 [(conform.field).decimal = 2];",
        ),
    ] {
        let codes = error_codes(&SRC.replace(from, to));
        assert!(codes.contains(&"unknown_field"), "{to}: {codes:?}");
    }
}

#[test]
fn fields_without_a_scale_keep_scale_0() {
    let src = SRC.replace(" [(conform.field).decimal = 6]", "");
    let c = compile_model(&src).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    assert_eq!(c.ir.types[0].attrs[0].scale, 0);
    assert_eq!(c.ir.actions[0].params[0].scale, 0);
}

#[test]
fn scale_mismatch_between_request_field_and_attribute() {
    // The request field keeps 2 digits, the attribute 6: CEL reads stored integers.
    let src = SRC.replacen(
        "int64 quantity = 1 [(conform.field).decimal = 6]",
        "int64 quantity = 1 [(conform.field).decimal = 2]",
        1,
    );
    let codes = error_codes(&src);
    assert!(codes.contains(&"scale_mismatch"), "{codes:?}");
}

#[test]
fn a_parameter_shares_the_names_of_arc_variables() {
    let src = SRC.replace(
        "  int64 priority = 2;",
        "  int64 priority = 2;\n  int64 item = 4;",
    );
    let codes = error_codes(&src);
    assert!(codes.contains(&"duplicate_name"), "{codes:?}");
}

#[test]
fn an_unsigned_field_that_a_rule_reads_is_named_where_it_is_declared() {
    let object = "int64 quantity = 2 [(conform.field).decimal = 6];";
    let request = "int64 quantity = 1 [(conform.field).decimal = 6];";
    for (field, unsigned, owner) in [
        (object, "uint64 quantity = 2;", "Item"),
        (request, "fixed32 quantity = 1;", "AddRequest"),
    ] {
        let src = SRC.replace(field, unsigned);
        let line = 1 + src.lines().position(|l| l.contains(unsigned)).unwrap();
        let a = analyze_src(&src);
        let mut found = a.diagnostics.iter().filter(|d| d.code == "unsigned_field");
        let d = found
            .next()
            .unwrap_or_else(|| panic!("{:#?}", a.diagnostics));
        assert_eq!(d.span.line as usize, line);
        assert!(d.message.contains(&format!("{owner}.quantity")), "{d:?}");
        assert!(found.next().is_none(), "said once");
    }
    let unread = SRC.replace("int64 priority = 2;", "uint32 priority = 2;");
    assert!(error_codes(&unread).is_empty());
}

#[test]
fn an_arc_finds_the_id_by_the_name_of_its_object() {
    let renamed = SRC.replace(
        "message CloseRequest {\n  string item_id",
        "message CloseRequest {\n  string it_id",
    );
    assert_ne!(renamed, SRC);
    assert_eq!(error_codes(&renamed), ["bad_arc"]);
    let named = renamed.replace(
        "input: \"Item.OPEN\" output: \"Item.CLOSED\"",
        "input: \"Item.OPEN(it)\" output: \"Item.CLOSED(it)\"",
    );
    assert_eq!(error_codes(&named), Vec::<&str>::new());
    let both = SRC.replace(
        "message AddRequest {",
        "message AddRequest {\n  string item_id = 9;",
    );
    assert!(error_codes(&both).contains(&"bad_arc"));
}

#[test]
fn a_forgotten_from_is_not_taken_for_a_new_object() {
    let forgotten = SRC.replace(
        "input: \"Item.OPEN\" output: \"Item.CLOSED\"",
        "output: \"Item.CLOSED\" set: { field: \"item.quantity\" to: \"1\" } set: { field: \"item.since\" to: \"event.time\" }",
    );
    assert_ne!(forgotten, SRC);
    assert_eq!(error_codes(&forgotten), ["created_at_an_end"]);
}

#[test]
fn a_rule_that_nothing_checks_is_refused() {
    let with = |text: &str| {
        let src = SRC.replace("service C {", &format!("{text}\nservice C {{"));
        assert_ne!(src, SRC);
        error_codes(&src)
    };
    let state = "enum BoxState { UNSPECIFIED = 0; FULL = 1; }";
    let rule = "option (conform.message).invariant = \"this.n > 0\";";
    let message = |rule: &str| format!("message Box {{ {rule} BoxState state = 1; int64 n = 2; }}");
    assert_eq!(
        with(&format!("{state}\n{}", message(""))),
        Vec::<&str>::new()
    );
    assert_eq!(
        with(&format!("{state}\n{}", message(rule))),
        ["rule_without_object"]
    );
    let ends = state.replace("FULL = 1", "FULL = 1 [(conform.state).terminal = true]");
    assert_eq!(
        with(&format!("{ends}\n{}", message(""))),
        ["rule_without_object"]
    );
}

#[test]
fn a_named_field_in_request_and_response_is_refused_too() {
    let both = SRC
        .replace(
            "message AddRequest {",
            "message AddRequest {\n  string item_id = 9;",
        )
        .replace("output: \"Item.OPEN\"", "output: \"Item.OPEN(item)\"");
    assert!(error_codes(&both).contains(&"bad_arc"));
}

#[test]
fn a_kind_that_does_not_exist_is_named_before_its_field() {
    let typo = SRC.replace("input: \"Item.OPEN\"", "input: \"Itemm.OPEN\"");
    assert_ne!(typo, SRC);
    assert_eq!(error_codes(&typo), ["unknown_type"]);
}

#[test]
fn an_arc_cannot_have_a_name_that_expressions_use() {
    for name in ["event", "request"] {
        let src = SRC.replace(
            "input: \"Item.OPEN\" output: \"Item.CLOSED\"",
            &format!("input: \"Item.OPEN({name})\" output: \"Item.CLOSED({name})\""),
        );
        assert_ne!(src, SRC);
        assert_eq!(error_codes(&src), ["bad_place"; 2], "{name}");
    }
}

#[test]
fn an_existing_object_can_have_a_set_binding_but_not_an_optional_id() {
    let field = |kind| {
        SRC.replace(
            "message CloseRequest {\n  string",
            &format!("message CloseRequest {{\n  {kind} string"),
        )
    };
    assert!(error_codes(&field("optional")).contains(&"bad_arc"));
    let batch =
        compile_model(&field("repeated")).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let arc = &batch
        .ir
        .actions
        .iter()
        .find(|a| a.activity == "Close")
        .unwrap()
        .arc_variables[0];
    assert_eq!((arc.min, arc.max), (0, u32::MAX));
    assert!(!arc.whole_place);
    let created = SRC.replace(
        "message AddResult {\n  string",
        "message AddResult {\n  repeated string",
    );
    assert!(error_codes(&created).contains(&"bad_arc"));
}
