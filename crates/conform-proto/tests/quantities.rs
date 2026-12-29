//! Numeric attributes, guards, updates and invariants: front-end diagnostics, Checker behavior
//! and mutation controls on a real inventory model.
use conform_core::checker::{Checker, EventMeta, ReplayOptions};
use conform_core::contracts::Bindings;
use conform_core::contracts::*;
use serde_json::{json, Value};

mod common;
use common::*;

const INVENTORY: &str = include_str!("fixtures/examples/inventory.proto");

/// A tiny valid quantity model; each diagnostic test breaks one thing in it. `{drain}` are options of Drain.
const TANK: &str = r#"syntax = "proto3";
package tank;
import "conform/options.proto";
message Tank {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 level = 2 [(conform.field).decimal = 2];
}
service C {
  rpc Fill(FillRequest) returns (FillResponse) {
    option (conform.method).action = { output: "Tank.OPEN(t)" set: { field: "t.level" to: "request.amount" } };
  }
  rpc Drain(DrainRequest) returns (DrainResponse) {
    option (conform.method).action = { input: "Tank.OPEN(t)" output: "Tank.CLOSED(t)" {drain} };
  }
}
message FillRequest { int64 amount = 1 [(conform.field).decimal = 2]; }
message FillResponse { string t_id = 1; }
message DrainRequest {
  string t_id = 1;
  int64 amount = 2 [(conform.field).decimal = 2];
  int64 k = 3;
}
message DrainResponse {}
"#;

fn tank(drain: &str) -> String {
    TANK.replace("{drain}", drain)
}

#[test]
fn the_base_tank_model_compiles() {
    let source = tank(
        r#"guard: "t.level >= request.amount" set: { field: "t.level" to: "t.level - request.amount" }"#,
    );
    compile_model(&source).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
}

#[test]
fn type_errors_are_reported_with_stable_codes() {
    let guard = |g: &str| format!(r#"guard: "{g}""#);
    let set = |f: &str, to: &str| format!(r#"set: {{ field: "{f}" to: "{to}" }}"#);
    let cases = [
        (guard("t.level >= request.k"), "scale_mismatch"),
        (set("t.nope", "1"), "unknown_field"),
        (set("t.level", "z.level"), "cel_type"),
        (guard("t.nope >= request.amount"), "cel_type"),
        (guard("t.level >= request.missing"), "cel_type"),
        (guard("z.level >= request.amount"), "cel_type"),
        (
            set("t.level", "request.amount * request.amount"),
            "cel_type",
        ),
        (set("t.level", "request.amount / 2"), "cel_type"),
    ];
    for (drain, code) in cases {
        let codes = error_codes(&tank(&drain));
        assert!(
            codes.contains(&code),
            "`{drain}` should report {code}, got {codes:?}"
        );
    }
}

const CREATE: &str = r#"syntax = "proto3";
package d;
import "conform/options.proto";
message T {
  enum State { UNSPECIFIED = 0; A = 1; B = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 x = 2;
  int64 y = 3;
}
service C {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: "T.A" {make} };
  }
  rpc Done(DoneRequest) returns (DoneResponse) {
    option (conform.method).action = { input: "T.A" output: "T.B" guard: "t.x + t.y > 0" };
  }
}
message MakeRequest { int64 n = 1; }
message MakeResponse { string t_id = 1; }
message DoneRequest { string t_id = 1; }
message DoneResponse {}
"#;

#[test]
fn creation_rules_for_attributes() {
    let make = |m: &str| error_codes(&CREATE.replace("{make}", m));
    let x = |to: &str| format!(r#"set: {{ field: "t.x" to: "{to}" }}"#);
    let y = r#"set: { field: "t.y" to: "0" }"#;
    let both = x("request.n") + y;
    assert_eq!(make(&both), Vec::<&str>::new());
    assert_eq!(make(&x("request.n")), ["attribute_uninitialized"]);
    assert_eq!(make(&(x("t.x + request.n") + y)), ["cel_type"]);
    assert_eq!(make(&(both + r#"guard: "t.x > 0""#)), ["cel_type"]);
}

#[test]
fn inventory_uses_quantities() {
    let model = compile_model(INVENTORY)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    assert!(model.uses_quantities());
}

fn bindings(pairs: &[(&str, &[&str])]) -> Bindings {
    pairs
        .iter()
        .map(|(r, ids)| ((*r).into(), ids.iter().copied().collect()))
        .collect()
}

fn event(seq: u64, activity: &str, pairs: &[(&str, &[&str])], attrs: Value) -> Event {
    let objects: serde_json::Map<String, Value> = pairs
        .iter()
        .map(|(r, ids)| ((*r).to_string(), json!(ids)))
        .collect();
    serde_json::from_value(json!({
        "id": format!("e{seq}"), "sequence": seq, "activity": activity,
        "objects": objects, "attributes": attrs, "time": "2026-01-01T00:00:00Z"
    }))
    .unwrap()
}

fn q(v: &str) -> Value {
    json!({ "quantity": v })
}

fn setup(lot1: &str, lot2: &str) -> Vec<Event> {
    vec![
        event(1, "RegisterFood", &[("food", &["f1"])], json!({})),
        event(
            2,
            "RegisterRecipe",
            &[("food", &["f1"]), ("recipe", &["r1"])],
            json!({}),
        ),
        event(
            3,
            "ReceiveStock",
            &[("food", &["f1"]), ("lot", &["l1"])],
            q(lot1),
        ),
        event(
            4,
            "ReceiveStock",
            &[("food", &["f1"]), ("lot", &["l2"])],
            q(lot2),
        ),
    ]
}

fn begin(seq: u64, meal: &str) -> Event {
    event(
        seq,
        "BeginCook",
        &[("recipe", &["r1"]), ("meal", &[meal])],
        json!({}),
    )
}

fn consume(seq: u64, activity: &str, meal: &str, lot: &str, qty: &str) -> Event {
    event(
        seq,
        activity,
        &[
            ("meal", &[meal]),
            ("recipe", &["r1"]),
            ("food", &["f1"]),
            ("lot", &[lot]),
        ],
        q(qty),
    )
}

fn finish(seq: u64, meal: &str) -> Event {
    event(seq, "FinishCook", &[("meal", &[meal])], json!({}))
}

fn renumber(mut evs: Vec<Event>) -> Vec<Event> {
    for (i, e) in evs.iter_mut().enumerate() {
        e.sequence = i as u64 + 1;
        e.id = format!("e{}", i + 1);
    }
    evs
}

fn good_trace() -> Vec<Event> {
    let mut t = setup("2.500000", "1.500000");
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumePartial", "m1", "l1", "1.000000"));
    t.push(consume(8, "ConsumeFinal", "m1", "l2", "1.500000"));
    t.push(finish(9, "m1"));
    t.push(event(10, "DiscardLot", &[("lot", &["l1"])], json!({})));
    t
}

fn run(src: &str, events: Vec<Event>) -> Result<ExecutionState, String> {
    let model = compile_model(src)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .model;
    let checker = Checker::new(&model).unwrap();
    let r = checker.replay(&renumber(events), &ReplayOptions::default());
    match r.violations.first() {
        None => Ok(r.state),
        Some(v) => Err(v.kind.clone()),
    }
}

fn attr(state: &ExecutionState, id: &str, name: &str) -> String {
    state.objects[id].attributes[name]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn legal_cook_replays_and_tracks_quantities_exactly() {
    let state = run(INVENTORY, good_trace()).expect("good trace");
    assert_eq!(attr(&state, "l1", "remaining"), "1.500000");
    assert_eq!(attr(&state, "l1", "consumed"), "1.000000");
    assert_eq!(attr(&state, "l1", "original"), "2.500000");
    assert_eq!(attr(&state, "l2", "remaining"), "0.000000");
    assert_eq!(attr(&state, "l2", "consumed"), "1.500000");
    let model = compile_model(INVENTORY).ok().unwrap().model;
    let checker = Checker::new(&model).unwrap();
    assert!(checker.check_invariants(&state).is_empty());
    let r = checker.replay(
        &renumber(good_trace()),
        &ReplayOptions {
            require_complete: true,
            ..Default::default()
        },
    );
    assert!(r.ok, "{:?}", r.violations);
}

#[test]
fn accepts_equivalent_encodings_of_the_same_quantity() {
    for (a, b) in [("2.5", "1.5"), ("2.500000", "1.5"), ("2.5", "1.500000")] {
        let mut t = setup(a, b);
        t.push(begin(6, "m1"));
        t.push(consume(7, "ConsumePartial", "m1", "l1", "1"));
        t.push(consume(8, "ConsumeFinal", "m1", "l2", "1.5"));
        t.push(finish(9, "m1"));
        run(INVENTORY, t).unwrap_or_else(|k| panic!("{a} {b}: {k}"));
    }
    let mut t = setup("2", "1");
    t[2].attributes.insert("quantity".into(), json!(2));
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumeFinal", "m1", "l2", "1"));
    t.push(finish(8, "m1"));
    run(INVENTORY, t).expect("integer JSON number");
}

#[test]
fn decimal_strings_keep_numeric_ordering_in_guards() {
    let mut t = setup("10", "2");
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumePartial", "m1", "l1", "2"));
    run(INVENTORY, t).expect("10 is greater than 2 numerically");
}

#[test]
fn bad_quantities_are_rejected_with_clear_kinds() {
    let cases: Vec<(&str, Vec<Event>, &str)> = vec![
        (
            "overdraw partial",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumePartial", "m1", "l1", "3"));
                t
            },
            "guard_failed",
        ),
        (
            "partial that empties the lot",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumePartial", "m1", "l1", "2.5"));
                t
            },
            "guard_failed",
        ),
        (
            "final that leaves stock behind",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumeFinal", "m1", "l1", "1"));
                t
            },
            "guard_failed",
        ),
        (
            "final that claims more than the lot",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumeFinal", "m1", "l1", "9"));
                t
            },
            "guard_failed",
        ),
        (
            "zero consumption",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumePartial", "m1", "l1", "0"));
                t
            },
            "guard_failed",
        ),
        ("zero purchase", setup("0", "1.5"), "guard_failed"),
        ("negative purchase", setup("-3", "1.5"), "guard_failed"),
        (
            "missing quantity",
            {
                let mut t = setup("2.5", "1.5");
                t[2].attributes.clear();
                t
            },
            "missing_parameter",
        ),
        (
            "non-numeric quantity",
            setup("lots", "1.5"),
            "bad_parameter",
        ),
        (
            "too many fractional digits",
            setup("2.5000001", "1.5"),
            "bad_parameter",
        ),
        (
            "binary float",
            {
                let mut t = setup("2.5", "1.5");
                t[2].attributes.insert("quantity".into(), json!(2.5));
                t
            },
            "bad_parameter",
        ),
        (
            "boolean",
            {
                let mut t = setup("2.5", "1.5");
                t[2].attributes.insert("quantity".into(), json!(true));
                t
            },
            "bad_parameter",
        ),
        (
            "cook with no consumption",
            {
                let mut t = setup("2.5", "1.5");
                t.push(begin(6, "m1"));
                t.push(finish(7, "m1"));
                t
            },
            "guard_failed",
        ),
        (
            "second meal overdraws what the first left",
            {
                let mut t = setup("2.0", "1.5");
                t.push(begin(6, "m1"));
                t.push(consume(7, "ConsumePartial", "m1", "l1", "1.5"));
                t.push(begin(8, "m2"));
                t.push(consume(9, "ConsumePartial", "m2", "l1", "1.5"));
                t
            },
            "guard_failed",
        ),
    ];
    for (name, events, kind) in cases {
        match run(INVENTORY, events) {
            Ok(_) => panic!("{name}: accepted a bad trace"),
            Err(k) => assert_eq!(k, kind, "{name}"),
        }
    }
}

#[test]
fn failed_firing_leaves_state_untouched() {
    let model = compile_model(INVENTORY).ok().unwrap().model;
    let checker = Checker::new(&model).unwrap();
    let mut state = checker.initial_state();
    for e in setup("2.5", "1.5").iter().chain([&begin(6, "m1")]) {
        checker.fire_event(&mut state, e).unwrap();
    }
    let before = state.clone();
    let err = checker
        .fire_event(&mut state, &consume(7, "ConsumePartial", "m1", "l1", "9"))
        .unwrap_err();
    assert_eq!(err.kind, "guard_failed");
    assert_eq!(state, before, "a rejected firing must not change anything");
    // check_enabled has no parameters: fail closed instead of skipping the guard
    let b = bindings(&[
        ("meal", &["m1"]),
        ("recipe", &["r1"]),
        ("food", &["f1"]),
        ("lot", &["l1"]),
    ]);
    assert_eq!(
        checker
            .check_enabled(&state, "InventoryCommands.ConsumePartial", &b)
            .unwrap_err()
            .kind,
        "missing_parameter"
    );
    let mut attrs = std::collections::BTreeMap::new();
    attrs.insert("quantity".to_string(), json!("1"));
    checker
        .check_enabled_with(&state, "InventoryCommands.ConsumePartial", &b, &attrs)
        .unwrap();
    attrs.insert("quantity".to_string(), json!("9"));
    assert_eq!(
        checker
            .check_enabled_with(&state, "InventoryCommands.ConsumePartial", &b, &attrs)
            .unwrap_err()
            .kind,
        "guard_failed"
    );
    let mut meta = EventMeta::default();
    meta.attributes.insert("quantity".into(), json!("1"));
    let ev = checker
        .fire(&mut state, "InventoryCommands.ConsumePartial", &b, &meta)
        .unwrap();
    assert_eq!(ev.attributes["quantity"], json!("1"));
    assert_eq!(attr(&state, "l1", "remaining"), "1.500000");
}

#[test]
fn overflow_is_an_error_not_wraparound() {
    let src = r#"syntax = "proto3";
package big;
import "conform/options.proto";
message C {
  enum State { UNSPECIFIED = 0; A = 1; B = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 n = 2 [(conform.field).decimal = 18];
}
service S {
  rpc Mk(MkRequest) returns (MkResponse) {
    option (conform.method).action = { output: "C.A" set: { field: "c.n" to: "request.v" } };
  }
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = {
      input: "C.A"
      output: "C.A"
      set: { field: "c.n" to: "c.n + request.v" }
    };
  }
}
message MkRequest { int64 v = 1 [(conform.field).decimal = 18]; }
message MkResponse { string c_id = 1; }
message AddRequest {
  string c_id = 1;
  int64 v = 2 [(conform.field).decimal = 18];
}
message AddResponse {}
"#;
    let huge = "99999999999999999999.999999999999999999"; // ~1e38, near the i128 limit
    let e = |seq, act: &str, v: &str| event(seq, act, &[("c", &["c1"])], json!({ "v": v }));
    let r = run(
        src,
        vec![
            e(1, "Mk", huge),
            e(2, "Add", huge),
            e(3, "Add", huge),
            e(4, "Add", huge),
        ],
    );
    assert_eq!(r.unwrap_err(), "arithmetic_overflow");
}

fn without(src: &str, text: &str) -> String {
    assert!(src.contains(text), "model has no {text:?}");
    src.replace(text, "")
}

const NEVER_NEGATIVE: &str = r#"  option (buf.validate.message).cel = { id: "lot_never_negative" expression: "this.remaining >= 0" };
"#;
const WITHIN_ORIGINAL: &str = r#"  option (buf.validate.message).cel = { id: "lot_within_original" expression: "this.remaining <= this.original" };
"#;
const CONSERVED: &str = r#"  option (buf.validate.message).cel = { id: "lot_conserved" expression: "this.original == this.remaining + this.consumed" };
"#;

fn overdraw_trace() -> Vec<Event> {
    let mut t = setup("2.5", "1.5");
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumePartial", "m1", "l1", "3"));
    t
}

fn leftover_final_trace() -> Vec<Event> {
    let mut t = setup("2.5", "1.5");
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumeFinal", "m1", "l1", "1"));
    t
}

fn two_meals_trace() -> Vec<Event> {
    let mut t = setup("2.0", "1.5");
    t.push(begin(6, "m1"));
    t.push(consume(7, "ConsumePartial", "m1", "l1", "1.5"));
    t.push(begin(8, "m2"));
    t.push(consume(9, "ConsumePartial", "m2", "l1", "1.5"));
    t
}

fn empty_cook_trace() -> Vec<Event> {
    let mut t = setup("2.5", "1.5");
    t.push(begin(6, "m1"));
    t.push(finish(7, "m1"));
    t
}

#[test]
fn mutation_guard_on_partial_consumption_is_load_bearing() {
    let guard = " && lot.remaining > request.quantity";
    assert_eq!(
        run(INVENTORY, overdraw_trace()).unwrap_err(),
        "guard_failed"
    );
    // guard alone removed: the invariant still stops it (defense in depth, different kind)
    let m = without(INVENTORY, guard);
    assert_eq!(run(&m, overdraw_trace()).unwrap_err(), "invariant_violated");
    let m = without(INVENTORY, NEVER_NEGATIVE);
    assert_eq!(run(&m, overdraw_trace()).unwrap_err(), "guard_failed");
    let m = without(&m, guard);
    run(&m, overdraw_trace()).expect("mutant without guard and invariant must accept the overdraw");
}

#[test]
fn mutation_guard_on_final_consumption_is_load_bearing() {
    assert_eq!(
        run(INVENTORY, leftover_final_trace()).unwrap_err(),
        "guard_failed"
    );
    let m = without(INVENTORY, " && lot.remaining == request.quantity");
    // nothing else expresses "depleted iff zero": the mutant accepts a depleted lot with stock left
    let state = run(&m, leftover_final_trace()).expect("mutant accepts");
    assert_eq!(attr(&state, "l1", "remaining"), "1.500000");
}

#[test]
fn mutation_remaining_update_is_load_bearing() {
    assert_eq!(
        run(INVENTORY, two_meals_trace()).unwrap_err(),
        "guard_failed"
    );
    // update alone removed (both actions): conservation notices at the first consumption
    let m = without(
        INVENTORY,
        "      set: { field: \"lot.remaining\" to: \"lot.remaining - request.quantity\" }\n",
    );
    assert_eq!(
        run(&m, two_meals_trace()).unwrap_err(),
        "invariant_violated"
    );
    // update and conservation removed: the second meal can consume the same stock again
    let m = without(&without(&m, CONSERVED), WITHIN_ORIGINAL);
    run(&m, two_meals_trace()).expect("mutant double-spends the lot");
}

#[test]
fn mutation_conservation_clause_is_evaluated() {
    // dropping the `consumed` ledger update alone breaks conservation on a perfectly good trace
    let m = without(
        INVENTORY,
        "      set: { field: \"lot.consumed\" to: \"lot.consumed + request.quantity\" }\n",
    );
    assert_eq!(run(&m, good_trace()).unwrap_err(), "invariant_violated");
    let m = without(&m, CONSERVED);
    run(&m, good_trace()).expect("without the invariant the broken ledger is not noticed");
    let strict = INVENTORY.replace("this.remaining >= 0", "this.remaining > 1600000");
    assert_eq!(
        run(&strict, good_trace()).unwrap_err(),
        "invariant_violated"
    );
}

#[test]
fn mutation_positive_purchase_guard_is_load_bearing() {
    assert_eq!(
        run(INVENTORY, setup("0", "1.5")).unwrap_err(),
        "guard_failed"
    );
    let m = without(INVENTORY, "      guard: \"request.quantity > 0\"\n");
    run(&m, setup("0", "1.5")).expect("mutant accepts an empty lot");
}

#[test]
fn mutation_guard_on_finishing_is_load_bearing() {
    assert_eq!(
        run(INVENTORY, empty_cook_trace()).unwrap_err(),
        "guard_failed"
    );
    let m = without(INVENTORY, "      guard: \"meal.used\"\n");
    run(&m, empty_cook_trace()).expect("mutant lets an empty cook finish");
}

#[test]
fn exact_decimal_arithmetic_has_no_float_error() {
    // 0.1 + 0.2 == 0.3 exactly (not true in binary floating point); CEL reads stored tenths.
    let src = r#"syntax = "proto3";
package d;
import "buf/validate/validate.proto";
import "conform/options.proto";
message C {
  enum State { UNSPECIFIED = 0; A = 1; B = 2 [(conform.state).terminal = true]; }
  option (buf.validate.message).cel = { id: "sum" expression: "this.n + 2 == this.m" };
  State state = 1;
  int64 n = 2 [(conform.field).decimal = 1];
  int64 m = 3 [(conform.field).decimal = 1];
}
service S {
  rpc Mk(MkRequest) returns (MkResponse) {
    option (conform.method).action = {
      output: "C.A"
      set: { field: "c.n" to: "request.v" }
      set: { field: "c.m" to: "request.w" }
    };
  }
}
message MkRequest {
  int64 v = 1 [(conform.field).decimal = 1];
  int64 w = 2 [(conform.field).decimal = 1];
}
message MkResponse { string c_id = 1; }
"#;
    let ok = event(1, "Mk", &[("c", &["c1"])], json!({"v": "0.1", "w": "0.3"}));
    run(src, vec![ok]).expect("0.1 + 0.2 == 0.3");
    let bad = event(1, "Mk", &[("c", &["c1"])], json!({"v": "0.1", "w": "0.4"}));
    assert_eq!(run(src, vec![bad]).unwrap_err(), "invariant_violated");
}
