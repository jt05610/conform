//! `input: any` arc_variables: one transition, one input arc per listed place, object in any one of them.

#![allow(clippy::result_large_err)]

mod common;

use common::*;
use conform_core::checker::*;
use conform_core::contracts::*;

fn any_model(mode: Option<&str>) -> Result<NormalizedModel, ContractError> {
    let mut v: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/widget.json")).unwrap();
    let mut arc_variable =
        serde_json::json!({"name": "g", "object_type": "Gadget", "min": 1, "max": 1});
    if let Some(m) = mode {
        arc_variable["input"] = m.into();
    }
    v["transitions"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id": "Touch", "activity": "Touch", "arc_variables": [arc_variable],
            "arcs": [
                {"id": "Touch.g.in.GNew", "direction": "input", "place": "GNew", "variables": ["g"]},
                {"id": "Touch.g.in.GPassed", "direction": "input", "place": "GPassed", "variables": ["g"]},
                {"id": "Touch.g.out", "direction": "output", "place": "GShipped", "variables": ["g"]}
            ],
            "creates": []
        }));
    NormalizedModel::from_json_str(&v.to_string())
}

fn ok(c: &Checker, st: &mut ExecutionState, t: &str, pairs: &[(&str, &[&str])]) {
    if let Err(v) = c.fire(st, t, &bind(pairs), &EventMeta::default()) {
        panic!("{t} should fire: {v:?}");
    }
}

#[test]
fn input_any_fires_from_either_place() {
    let m = any_model(Some("any")).expect("any model");
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(
        &c,
        &mut st,
        "Build",
        &[("widget", &["w1"]), ("gadgets", &["g1", "g2"])],
    );
    ok(&c, &mut st, "Pass", &[("gadget", &["g2"])]);
    ok(&c, &mut st, "Touch", &[("g", &["g1"])]);
    ok(&c, &mut st, "Touch", &[("g", &["g2"])]);
    assert!(st.marking["GShipped"].contains("g1") && st.marking["GShipped"].contains("g2"));
    assert!(!st.marking["GNew"].contains("g1") && !st.marking["GPassed"].contains("g2"));
    let err = c
        .fire(
            &mut st,
            "Touch",
            &bind(&[("g", &["g1"])]),
            &EventMeta::default(),
        )
        .unwrap_err();
    assert_eq!(err.kind, "missing_token");
}

#[test]
fn input_any_needs_two_arcs_and_all_stays_default() {
    let mut v: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/widget.json")).unwrap();
    v["transitions"][1]["arc_variables"][0]["input"] = "any".into();
    assert!(NormalizedModel::from_json_str(&v.to_string()).is_err());
    let m = any_model(None).unwrap();
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(
        &c,
        &mut st,
        "Build",
        &[("widget", &["w1"]), ("gadgets", &["g1"])],
    );
    assert!(c
        .check_enabled(&st, "Touch", &bind(&[("g", &["g1"])]))
        .is_err());
}
