//! Static migration rules: one test per diagnostic code (negative and positive), defaults, scales.
use conform_proto::migration::{BoolValue, ModelSide, Resolved, TimeMigration, TimeValue};
use conform_proto::{front, Descriptors, Diagnostic, Severity};

mod common;
use common::*;

/// An object message `name` with `states` (`*` ends a terminal one), extra field lines `fields`
/// (numbered from 2) and message options `options`. A creation sets every field.
fn object(name: &str, states: &[&str], fields: &[&str], options: &str) -> String {
    let initial = states[0].trim_end_matches('*');
    shape(name, states, fields, options) + &maker(name, initial, fields)
}

/// `field` with its number: `int64 x [(option) = 1]` is `int64 x = 2 [(option) = 1];`.
fn numbered(field: &str, number: usize) -> String {
    match field.split_once(" [") {
        Some((field, options)) => format!("  {field} = {number} [{options};\n"),
        None => format!("  {field} = {number};\n"),
    }
}

fn shape(name: &str, states: &[&str], fields: &[&str], options: &str) -> String {
    let values: String = (states.iter().zip(1..))
        .map(|(s, i)| match s.strip_suffix('*') {
            Some(s) => format!(
                "    {} = {i} [(conform.state).terminal = true];\n",
                s.to_uppercase()
            ),
            None => format!("    {} = {i};\n", s.to_uppercase()),
        })
        .collect();
    let fields: String = (fields.iter().zip(2..))
        .map(|(f, i)| numbered(f, i))
        .collect();
    format!(
        "message {name} {{\n  enum State {{\n    UNSPECIFIED = 0;\n{values}  }}\n  {options}\n  State state = 1;\n{fields}}}\n"
    )
}

/// A service whose one rpc creates a `name` and sets each of `fields`: a model refuses a field
/// that no action sets. The id of a reference comes with the request.
fn maker(name: &str, state: &str, fields: &[&str]) -> String {
    let lower = name.to_lowercase();
    let set: String = fields
        .iter()
        .map(|f| {
            let mut words = f.split_whitespace();
            let (ty, field) = (words.next().unwrap(), words.next().unwrap());
            let value = match ty {
                "bool" => "false".to_string(),
                "string" => format!("request.{field}"),
                "google.protobuf.Timestamp" => "event.time".to_string(),
                "google.protobuf.Duration" => "duration('1s')".to_string(),
                _ => "0".to_string(),
            };
            format!(" set: {{ field: \"{lower}.{field}\" to: \"{value}\" }}")
        })
        .collect();
    let given: String = (fields.iter().filter(|f| f.starts_with("string ")))
        .zip(1..)
        .map(|(f, i)| numbered(f, i))
        .collect();
    format!(
        r#"message Make{name}Request {{ {given} }}
message Make{name}Response {{ string {lower}_id = 1; }}
service Make{name}Service {{
  rpc Make{name}(Make{name}Request) returns (Make{name}Response) {{
    option (conform.method).action = {{ output: "{name}.{state}"{set} }};
  }}
}}
"#,
        state = state.to_uppercase()
    )
}

fn uses(attrs: &[&str]) -> String {
    (attrs.iter())
        .map(|a| format!("option (conform.message).invariant = \"this.{a} >= 0\"; "))
        .collect()
}

fn model(objects: &[String]) -> String {
    format!(
        "syntax = \"proto3\";\npackage d;\nimport \"conform/options.proto\";\nimport \"google/protobuf/duration.proto\";\nimport \"google/protobuf/timestamp.proto\";\n{}service C {{}}\n",
        objects.concat()
    )
}

fn run(old: &str, new: &str, txtpb: &str) -> Result<Resolved, Vec<Diagnostic>> {
    let side = |name: &str, src: &str| {
        let (ds, cel) = compile_src(name, src);
        let a = front::analyze(&ds, &cel);
        let ir =
            a.ir.unwrap_or_else(|| panic!("model does not resolve: {:#?}\n{src}", a.diagnostics));
        let messages = Descriptors::from_descriptor_set(&ds)
            .unwrap()
            .message_fields();
        (ir, messages, ds)
    };
    let (oi, om, ods) = side("old", old);
    let (ni, nm, _) = side("new", new);
    let cel = migration_cel(&ods, txtpb);
    front::check_migration(
        txtpb,
        &ods,
        &cel,
        &ModelSide {
            ir: &oi,
            hash: "from".into(),
            messages: &om,
        },
        &ModelSide {
            ir: &ni,
            hash: "to".into(),
            messages: &nm,
        },
    )
}

fn errs(r: Result<Resolved, Vec<Diagnostic>>) -> Vec<&'static str> {
    r.expect_err("expected errors")
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code)
        .collect()
}

fn ok(r: Result<Resolved, Vec<Diagnostic>>) -> Resolved {
    r.unwrap_or_else(|d| {
        panic!(
            "{}",
            d.iter()
                .map(|x| x.render("m"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
}

fn base() -> String {
    model(&[item(&["open", "done", "gone*"]), stock()])
}

fn item(states: &[&str]) -> String {
    object("Item", states, &[], "")
}

fn stock() -> String {
    object(
        "Stock",
        &["counting", "tracked*"],
        &["int64 qty"],
        &uses(&["qty"]),
    )
}

fn brand() -> String {
    object("Brand", &["live*"], &[], "")
}

#[test]
fn empty_migration_on_identical_models() {
    let r = ok(run(&base(), &base(), ""));
    assert_eq!(r.ir.types.len(), 2);
    assert!(r.warnings.is_empty());
    let item = &r.ir.types[0];
    assert!(item
        .states
        .iter()
        .all(|s| s.from == s.to && s.from_index == s.to_index && !s.revives));
    assert_eq!(r.ir.types[1].attributes[0].name, "qty");
    assert!(r.ir.is_sealed());
    assert_eq!(
        (r.ir.from_hash.as_str(), r.ir.to_hash.as_str()),
        ("from", "to")
    );
}

#[test]
fn empty_migration_when_new_model_only_adds() {
    let new = model(&[item(&["open", "done", "gone*", "extra"]), stock(), brand()]);
    let r = ok(run(&base(), &new, ""));
    assert_eq!(r.ir.new_types, vec!["Brand"]);
    assert_eq!(r.ir.types[0].states.len(), 3);
}

fn s(fields: &[&str], read: &[&str]) -> String {
    model(&[object("S", &["a*"], fields, &uses(read))])
}

#[test]
fn type_removed_and_unknown_type() {
    let new = model(&[item(&["open", "done", "gone*"])]);
    assert_eq!(errs(run(&base(), &new, "")), vec!["type_removed"]);
    let c = errs(run(&base(), &new, r#"type { name: "Stock" }"#));
    assert!(
        c.contains(&"unknown_type") && c.contains(&"type_removed"),
        "{c:?}"
    );
    assert_eq!(
        errs(run(&base(), &base(), r#"type { name: "Nope" }"#)),
        vec!["unknown_type"]
    );
    let new2 = model(&[item(&["open", "done", "gone*"]), stock(), brand()]);
    assert_eq!(
        errs(run(&base(), &new2, r#"type { name: "Brand" }"#)),
        vec!["unknown_type"]
    );
}

#[test]
fn duplicate_type_block() {
    assert_eq!(
        errs(run(
            &base(),
            &base(),
            r#"type { name: "Item" } type { name: "Item" }"#
        )),
        vec!["duplicate_type_block"]
    );
}

fn items(states: &[&str]) -> String {
    model(&[item(states)])
}

fn old_st() -> String {
    items(&["open", "done", "gone*"])
}

fn removed() -> String {
    items(&["open", "done", "removed*"])
}

fn states(lines: &[(&str, &str)]) -> String {
    let lines: String = lines
        .iter()
        .map(|(f, t)| format!(r#" state {{ from: "{f}" to: "{t}" }}"#))
        .collect();
    format!(r#"type {{ name: "Item"{lines} }}"#)
}

#[test]
fn unmapped_state_is_an_error_and_a_line_fixes_it() {
    assert_eq!(errs(run(&old_st(), &removed(), "")), vec!["unmapped_state"]);
    let r = ok(run(&old_st(), &removed(), &states(&[("gone", "removed")])));
    let s = &r.ir.types[0].states;
    assert_eq!(
        (s[2].from.as_str(), s[2].to.as_str(), s[2].to_index),
        ("gone", "removed", 2)
    );
}

#[test]
fn state_line_errors() {
    for (lines, code) in [
        (
            &[("gone", "removed"), ("nope", "open")][..],
            "unknown_old_state",
        ),
        (&[("gone", "nope")][..], "unknown_new_state"),
        (
            &[("gone", "removed"), ("gone", "done")][..],
            "duplicate_state_mapping",
        ),
    ] {
        assert_eq!(errs(run(&old_st(), &removed(), &states(lines))), vec![code]);
    }
}

#[test]
fn explicit_line_overrides_same_name() {
    let r = ok(run(&old_st(), &old_st(), &states(&[("done", "gone")])));
    assert_eq!(r.ir.types[0].states[1].to, "gone");
    assert!(r.warnings.is_empty());
}

#[test]
fn reviving_a_terminal_state_is_a_flag_and_a_warning() {
    let r = ok(run(&old_st(), &old_st(), &states(&[("gone", "open")])));
    let s = &r.ir.types[0].states;
    assert!(s[2].revives && !s[0].revives && !s[1].revives);
    assert_eq!(r.warnings.len(), 1);
    assert_eq!(r.warnings[0].code, "revives_terminal");
    assert_eq!(r.warnings[0].severity, Severity::Warning);
    let r = ok(run(&old_st(), &items(&["open", "done", "gone"]), ""));
    assert!(r.ir.types[0].states[2].revives);
}

fn flagged(fields: &[&str], read: &[&str]) -> String {
    let opts: String = read
        .iter()
        .map(|a| format!(r#"option (conform.message).invariant = "!this.{a} || this.{a}";"#))
        .collect();
    model(&[object("Stock", &["tracked*"], fields, &opts)])
}

#[test]
fn a_bool_is_never_an_integer() {
    let (flag, int) = (flagged(&["bool on"], &["on"]), {
        model(&[object(
            "Stock",
            &["tracked*"],
            &["int64 on"],
            &uses(&["on"]),
        )])
    });
    let set = |v: &str| format!(r#"type {{ name: "Stock" field {{ name: "on" value: "{v}" }} }}"#);
    assert!(errs(run(&flag, &int, "")).contains(&"attribute_kind_changed"));
    assert!(errs(run(&int, &flag, "")).contains(&"attribute_needs_rule"));
    let n = model(&[object("Stock", &["tracked*"], &["int64 n"], &uses(&["n"]))]);
    let rule = r#"type { name: "Stock" field { name: "n" value: "old.on" } }"#;
    assert!(errs(run(&flag, &n, rule)).contains(&"cel_type"));
    for v in ["true", "false", "old.on", "!old.on"] {
        let r = ok(run(&flag, &flag, &set(v)));
        assert!(r.ir.types[0].attributes[0].bool_value.is_some(), "{v}");
    }
    assert_eq!(
        errs(run(&flag, &flag, &set("old.on && old.on"))),
        vec!["cel_type"]
    );
    let r = ok(run(&flag, &flag, ""));
    assert_eq!(
        r.ir.types[0].attributes[0].bool_value,
        Some(BoolValue::Old {
            name: "on".into(),
            negated: false
        })
    );
}

fn micros(scale: &str) -> String {
    model(&[object(
        "Stock",
        &["tracked*"],
        &[&format!("int64 quantity_micros{scale}")],
        &uses(&["quantity_micros"]),
    )])
}

#[test]
fn same_name_different_scale_is_not_defaulted() {
    assert_eq!(
        errs(run(
            &micros(""),
            &micros(" [(conform.field).decimal = 6]"),
            ""
        )),
        vec!["attribute_scale_changed"]
    );
}

#[test]
fn adopting_decimal_six_on_a_micros_field() {
    let r = ok(run(
        &micros(""),
        &micros(" [(conform.field).decimal = 6]"),
        r#"type { name: "Stock" field { name: "quantity_micros" value: "old.quantity_micros" } }"#,
    ));
    let a = &r.ir.types[0].attributes[0];
    assert_eq!((a.name.as_str(), a.scale), ("quantity_micros", 6));
    let t = &a.expr.terms[0];
    assert_eq!(
        (t.coefficient.as_str(), t.coefficient_scale),
        ("0.000001", 6)
    );
    assert_eq!(t.attribute.as_ref().unwrap().scale, 0);
    // The stored integer is unchanged: 2_500_000 micro-units stay 2_500_000 = 2.500000.
    let (_, v) =
        r.ir.apply_object(
            "Stock",
            "tracked",
            &[("quantity_micros".to_string(), 2_500_000)].into(),
        )
        .unwrap();
    assert_eq!(v["quantity_micros"], 2_500_000);
}

#[test]
fn constants_and_sums_count_in_the_new_scale() {
    let old = s(
        &["int64 x [(conform.field).decimal = 2]", "int64 y"],
        &["x", "y"],
    );
    let new = s(
        &[
            "int64 x [(conform.field).decimal = 3]",
            "int64 y",
            "int64 z [(conform.field).decimal = 1]",
        ],
        &["x", "z"],
    );
    let c = errs(run(&old, &new, ""));
    assert_eq!(c, vec!["attribute_scale_changed", "attribute_needs_rule"]);
    // 1.25 + 4 * 0.5 - 0.001, in thousandths: 1250 + 4 * 500 - 1.
    let r = ok(run(
        &old,
        &new,
        r#"type { name: "S" field { name: "x" value: "old.x * 10 + old.y * 500 - 1" } field { name: "z" value: "30" } }"#,
    ));
    assert_eq!(r.ir.types[0].attributes.len(), 3);
    let m: std::collections::BTreeMap<String, i128> =
        [("x".to_string(), 125), ("y".to_string(), 4)].into();
    let (_, v) = r.ir.apply_object("S", "a", &m).unwrap();
    assert_eq!((v["x"], v["z"]), (3249, 30));
}

#[test]
fn new_attribute_without_counterpart_needs_a_constant() {
    let (old, new) = (s(&[], &[]), s(&["int64 n"], &["n"]));
    assert_eq!(errs(run(&old, &new, "")), vec!["attribute_needs_rule"]);
    let r = ok(run(
        &old,
        &new,
        r#"type { name: "S" field { name: "n" value: "7" } }"#,
    ));
    let (_, v) = r.ir.apply_object("S", "a", &Default::default()).unwrap();
    assert_eq!(v["n"], 7);
}

#[test]
fn same_name_same_scale_is_copied() {
    let r = ok(run(&base(), &base(), ""));
    let (s, v) =
        r.ir.apply_object("Stock", "counting", &[("qty".to_string(), 42)].into())
            .unwrap();
    assert_eq!((s.as_str(), v["qty"]), ("counting", 42));
}

#[test]
fn field_rule_errors() {
    let block = |fields: &str| format!(r#"type {{ name: "Stock" {fields} }}"#);
    assert_eq!(
        errs(run(
            &base(),
            &base(),
            &block(r#"field { name: "nope" value: "1" }"#)
        )),
        vec!["unknown_new_attribute"]
    );
    assert_eq!(
        errs(run(
            &base(),
            &base(),
            &block(r#"field { name: "qty" value: "old.qty" } field { name: "qty" value: "1" }"#)
        )),
        vec!["duplicate_field_rule"]
    );
    assert_eq!(
        errs(run(
            &base(),
            &base(),
            &block(r#"field { name: "qty" value: "old.ghost" }"#)
        )),
        vec!["cel_type"]
    );
}

#[test]
fn removed_payload_field_must_be_acknowledged() {
    let old = s(
        &[
            "int64 n",
            "int64 legacy_note",
            "google.protobuf.Timestamp old2",
        ],
        &["n"],
    );
    let new = s(&["int64 n"], &["n"]);
    let d = run(&old, &new, "").unwrap_err();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].code, "missing_drop_field");
    assert!(
        d[0].message.contains("legacy_note") && d[0].message.contains("old2"),
        "{}",
        d[0].message
    );
    let r = ok(run(
        &old,
        &new,
        r#"type { name: "S" drop_field: "old2" drop_field: "legacy_note" }"#,
    ));
    assert_eq!(r.ir.types[0].dropped_fields, vec!["legacy_note", "old2"]);
}

#[test]
fn drop_field_errors() {
    let old = s(&["int64 n", "int64 note"], &["n"]);
    let new = s(&["int64 n"], &["n"]);
    for (to, drops, code) in [
        (&old, &["note"][..], "drop_field_kept"),
        (&new, &["note", "ghost"][..], "drop_unknown_field"),
        (&new, &["note", "note"][..], "duplicate_drop_field"),
    ] {
        let drops: String = drops
            .iter()
            .map(|d| format!(r#" drop_field: "{d}""#))
            .collect();
        let txt = format!(r#"type {{ name: "S"{drops} }}"#);
        assert_eq!(errs(run(&old, to, &txt)), vec![code], "{txt}");
    }
}

#[test]
fn payload_field_type_change_is_an_error() {
    let old = s(&["int64 n", "google.protobuf.Timestamp t"], &["n"]);
    for new in [
        s(&["int64 n", "google.protobuf.Duration t"], &["n"]),
        s(&["int32 n", "google.protobuf.Timestamp t"], &["n"]),
    ] {
        assert_eq!(errs(run(&old, &new, "")), vec!["payload_type_changed"]);
    }
}

// An old field that no rule of the old model named: the engine never stored it, so nothing reads it.
// Only an object that nothing creates can have one.

fn kept(fields: &[&str], read: &[&str]) -> String {
    let to_s = r#"string s_id [(conform.field).reference = "S"]"#;
    let other = object("Other", &["a*"], &[to_s], "");
    model(&[shape("S", &["a*"], fields, &uses(read)), other])
}

#[test]
fn a_field_the_old_model_did_not_name_cannot_be_read() {
    let f = &["int64 n", "string note"];
    let (old, new) = (kept(f, &[]), kept(f, &["n"]));
    assert_eq!(errs(run(&old, &new, "")), vec!["attribute_needs_rule"]);
    let rule = |v: &str| format!(r#"type {{ name: "S" field {{ name: "n" value: "{v}" }} }}"#);
    assert_eq!(
        errs(run(&old, &new, &rule("old.n"))),
        vec!["unknown_old_attribute"]
    );
    ok(run(&old, &new, &rule("0")));
}

#[test]
fn old_modelled_field_that_vanishes_is_discarded_unless_read() {
    let old = s(&["int64 n", "int64 k"], &["n"]);
    let gone = s(&["int64 k"], &[]);
    assert_eq!(errs(run(&old, &gone, "")), vec!["missing_drop_field"]);
    ok(run(&old, &gone, r#"type { name: "S" drop_field: "n" }"#));
    ok(run(
        &old,
        &s(&["int64 k"], &["k"]),
        r#"type { name: "S" field { name: "k" value: "old.n" } }"#,
    ));
    ok(run(&old, &kept(&["int64 n", "int64 k"], &[]), ""));
}

fn hash_models() -> (String, String) {
    let t = object("T", &["p*"], &[], "");
    let old = model(&[
        object(
            "S",
            &["a", "b", "c*"],
            &["int64 x", "int64 y"],
            &uses(&["x", "y"]),
        ),
        t.clone(),
    ]);
    let new = model(&[
        object(
            "S",
            &["a", "b", "z", "c*"],
            &[
                "int64 x [(conform.field).decimal = 3]",
                "int64 y",
                "int64 w",
            ],
            &uses(&["x", "y", "w"]),
        ),
        t,
    ]);
    (old, new)
}

const HASHED: &str = r#"type {
  name: "S"
  field { name: "x" value: "old.x" }
  field { name: "w" value: "0" }
  state { from: "c" to: "c" }
}
"#;

fn mapping_hash(txtpb: &str) -> String {
    let (old, new) = hash_models();
    let r = ok(run(&old, &new, txtpb));
    assert!(r.ir.is_sealed());
    r.ir.mapping_hash
}

#[test]
fn formatting_comments_and_order_do_not_change_the_mapping_hash() {
    let h = mapping_hash(HASHED);
    let reformatted = r#"# the S migration
type { name: "S" state { from: "c" to: "c" }
  field { name: "w" value: "0" } field { name: "x" value: "1 * old.x" } }"#;
    assert_eq!(h, mapping_hash(reformatted));
    assert_eq!(
        h,
        mapping_hash(&HASHED.replace(
            r#"state { from: "c" to: "c" }"#,
            r#"state { from: "a" to: "a" } state { from: "b" to: "b" }"#
        ))
    );
    assert_eq!(h.len(), 64);
}

#[test]
fn any_semantic_change_changes_the_mapping_hash() {
    let h = mapping_hash(HASHED);
    for changed in [
        HASHED.replace(r#""old.x""#, r#""old.x * 10""#),
        HASHED.replace(r#"value: "0""#, r#"value: "1""#),
        HASHED.replace(r#"to: "c""#, r#"to: "z""#),
        HASHED.replace(r#"value: "0""#, r#"value: "old.y""#),
        HASHED.replace(r#"value: "0""#, r#"value: "0 - 0""#),
        HASHED.replace(r#""old.x""#, r#""old.x + old.y""#),
    ] {
        assert_ne!(h, mapping_hash(&changed), "{changed}");
    }
}

fn follow(change: &str, hint: &str) -> String {
    let line = hint.split('`').nth(1).expect("a line in the hint");
    match hint.contains("to the block of type") {
        true => format!("{} {line} }}", change.trim_end().strip_suffix('}').unwrap()),
        false => format!("{change} {line}"),
    }
}

#[test]
fn the_line_that_a_hint_shows_can_be_copied() {
    let ints = |f: &[&str]| s(f, &["x"]);
    let note = "google.protobuf.Timestamp note";
    let cases = [
        ("unmapped_state", old_st(), removed(), "Item"),
        ("attribute_needs_rule", s(&[], &[]), ints(&["int64 x"]), "S"),
        (
            "attribute_needs_rule",
            flagged(&[], &[]),
            flagged(&["bool on"], &["on"]),
            "Stock",
        ),
        ("attribute_needs_rule", s(&[], &[]), s(&[note], &[]), "S"),
        (
            "attribute_scale_changed",
            ints(&["int64 x [(conform.field).decimal = 1]"]),
            ints(&["int64 x [(conform.field).decimal = 3]"]),
            "S",
        ),
        (
            "missing_drop_field",
            ints(&["int64 x", note, "int64 more"]),
            ints(&["int64 x"]),
            "S",
        ),
    ];
    for (code, old, new, ty) in cases {
        for change in [String::new(), format!(r#"type {{ name: "{ty}" }}"#)] {
            let e = run(&old, &new, &change).unwrap_err();
            assert_eq!(e.iter().map(|d| d.code).collect::<Vec<_>>(), [code]);
            let fixed = follow(&change, e[0].hint.as_deref().unwrap());
            let r = ok(run(&old, &new, &fixed));
            if code == "attribute_scale_changed" {
                let stored = [("x".to_string(), 25)].into();
                let (_, v) = r.ir.apply_object("S", "a", &stored).unwrap();
                assert_eq!(v["x"], 2500, "2.5 stays 2.5");
            }
        }
    }
}

#[test]
fn the_hint_for_a_state_names_a_new_one_of_the_same_kind() {
    let new = items(&["open", "paused", "removed*"]);
    let e = run(&old_st(), &new, "").unwrap_err();
    let hints: Vec<&str> = e.iter().filter_map(|d| d.hint.as_deref()).collect();
    assert!(hints[0].contains(r#"state { from: "done" to: "paused" }"#));
    assert!(hints[1].contains(r#"state { from: "gone" to: "removed" }"#));
}

fn timed(fields: &[&str], leave_by: &str) -> String {
    let source = object("Order", &["open", "done*"], fields, "");
    let state = " OPEN = 1";
    assert!(source.contains(state));
    let option = format!("{state} [(conform.state).leave_by = \"{leave_by}\"]");
    model(&[source.replace(state, &option)])
}

fn order(field: &str, value: &str) -> String {
    format!(r#"type {{ name: "Order" field {{ name: "{field}" value: "{value}" }} }}"#)
}

#[test]
fn a_new_time_field_needs_a_rule() {
    let plain = model(&[object("Order", &["open", "done*"], &[], "")]);
    let at = "google.protobuf.Timestamp at";
    let since = timed(&[at], "this.at + duration('1h')");
    let missing = run(&plain, &since, "").unwrap_err();
    assert_eq!(missing[0].code, "attribute_needs_rule", "{missing:?}");
    let hint = missing[0].hint.as_deref().unwrap();
    assert!(hint.contains(&order("at", "event.time")), "{hint}");
    let times = |r: Resolved| r.ir.types[0].times.clone();
    let time = |name: &str, value| TimeMigration {
        name: name.into(),
        value,
    };
    let old = |name: &str| TimeValue::Old(name.into());
    let r = ok(run(&plain, &since, &order("at", "event.time")));
    assert_eq!(times(r), [time("at", TimeValue::EventTime)]);
    assert_eq!(times(ok(run(&since, &since, ""))), [time("at", old("at"))]);
    let begun = timed(
        &["google.protobuf.Timestamp begun"],
        "this.begun + duration('1h')",
    );
    let r = ok(run(&since, &begun, &order("begun", "old.at")));
    assert_eq!(times(r), [time("begun", old("at"))]);
}

#[test]
fn the_value_of_a_time_field_is_a_time() {
    let fields = [
        "google.protobuf.Timestamp at",
        "google.protobuf.Duration lead",
        "int64 n",
    ];
    let old = timed(&fields, "this.at + this.lead").replace(
        "  State state = 1;",
        "  option (conform.message).invariant = \"this.n >= 0\";\n  State state = 1;",
    );
    let new = |field: &str| {
        let fields = [&fields[..], &[field]].concat();
        let read = field.split(' ').nth(1).unwrap();
        let sum = if field.contains("Duration") {
            format!("this.at + this.lead + this.{read}")
        } else {
            format!("this.{read} + this.lead - this.lead")
        };
        old.replace("this.at + this.lead", &sum)
            .replace(
                &format!("  {} = {};", fields[2], 4),
                &format!("  {} = 4;\n  {field} = 5;", fields[2]),
            )
            .replace(
                "to: \"0\" }",
                &format!(
                    "to: \"0\" }} set: {{ field: \"order.{read}\" to: \"{}\" }}",
                    if field.contains("Duration") {
                        "duration('1s')"
                    } else {
                        "event.time"
                    }
                ),
            )
    };
    let (point, span) = (
        new("google.protobuf.Timestamp x"),
        new("google.protobuf.Duration x"),
    );
    for (model, value) in [
        (&point, "event.time"),
        (&point, "old.at"),
        (&span, "old.lead"),
    ] {
        ok(run(&old, model, &order("x", value)));
    }
    for (model, value) in [
        (&point, "old.lead"),
        (&point, "old.n"),
        (&point, "0"),
        (&point, "old.at + old.lead"),
        (&span, "event.time"),
        (&span, "duration('1h')"),
        (&span, "old.at"),
    ] {
        let codes = errs(run(&old, model, &order("x", value)));
        assert!(!codes.is_empty(), "{value}");
    }
    for value in ["event.time", "old.at"] {
        assert_eq!(
            errs(run(&old, &old, &order("n", value))).len(),
            1,
            "{value}"
        );
    }
}

#[test]
fn a_reference_keeps_its_id_and_a_new_one_is_refused() {
    let of = |fields: &[&str]| {
        let item = object("Item", &["open", "gone*"], fields, "");
        model(&[item, brand(), stock()])
    };
    let to = |ty: &str| format!("string owner_id [(conform.field).reference = \"{ty}\"]");
    let (plain, brands) = (of(&[]), of(&[&to("Brand")]));
    let r = ok(run(&brands, &brands, ""));
    assert_eq!(r.ir.types[0].references, ["owner_id"]);
    for (old, new) in [(&plain, &brands), (&brands, &of(&[&to("Stock")]))] {
        assert_eq!(errs(run(old, new, "")), ["reference_changed"]);
    }
}
