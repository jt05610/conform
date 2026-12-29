//! A place whose tokens are vectors of ids: `Baking` holds a pizza together with the oven it is in.
#![allow(clippy::result_large_err)] // `Violation` is the frozen G0 contract type

mod common;

use common::*;
use conform_core::checker::*;
use conform_core::contracts::*;

fn model() -> NormalizedModel {
    NormalizedModel::from_json_str(include_str!("fixtures/kitchen.json")).expect("kitchen model")
}

fn fire(
    c: &Checker,
    st: &mut ExecutionState,
    t: &str,
    pairs: &[(&str, &str)],
) -> Result<Event, Violation> {
    let ids = pairs
        .iter()
        .map(|(v, id)| (v.to_string(), set(&[id])))
        .collect();
    c.fire(st, t, &ids, &EventMeta::default())
}

/// Two pizzas are topped, two ovens are on, and p1 is in o1.
fn baking(c: &Checker) -> ExecutionState {
    let mut st = c.initial_state();
    for (t, v, id) in [
        ("TurnOn", "oven", "o1"),
        ("TurnOn", "oven", "o2"),
        ("Toss", "pizza", "p1"),
        ("Toss", "pizza", "p2"),
        ("Top", "pizza", "p1"),
        ("Top", "pizza", "p2"),
    ] {
        fire(c, &mut st, t, &[(v, id)]).unwrap();
    }
    fire(c, &mut st, "Bake", &[("pizza", "p1"), ("oven", "o1")]).unwrap();
    st
}

fn refused(c: &Checker, st: &ExecutionState, t: &str, pairs: &[(&str, &str)]) -> Violation {
    let mut after = st.clone();
    let v = fire(c, &mut after, t, pairs).expect_err("refused");
    assert_eq!(&after, st, "a refused transition changes nothing");
    v
}

#[test]
fn the_kitchen_runs_from_start_to_finish() {
    let m = model();
    let c = Checker::new(&m).unwrap();
    let mut st = baking(&c);
    assert!(st.marking["Baking"].has(&["p1".into(), "o1".into()]));
    assert!(!st.marking["PizzaTopped"].contains("p1") && !st.marking["OvenFree"].contains("o1"));
    fire(&c, &mut st, "Bake", &[("pizza", "p2"), ("oven", "o2")]).unwrap();
    fire(&c, &mut st, "TakeOut", &[("pizza", "p1"), ("oven", "o1")]).unwrap();
    fire(&c, &mut st, "TakeOut", &[("pizza", "p2"), ("oven", "o2")]).unwrap();
    assert!(st.marking["Baking"].is_empty());
    assert!(!c.check_completion(&st).is_empty());
    for (t, v, id) in [
        ("Plate", "pizza", "p1"),
        ("Plate", "pizza", "p2"),
        ("TurnOff", "oven", "o1"),
        ("TurnOff", "oven", "o2"),
    ] {
        fire(&c, &mut st, t, &[(v, id)]).unwrap();
    }
    assert_eq!(c.check_completion(&st), vec![]);
    let opts = ReplayOptions {
        require_complete: true,
        ..ReplayOptions::default()
    };
    let again = c.replay(&st.events, &opts);
    assert!(again.ok, "{:?}", again.violations);
    assert_eq!(again.state, st);
}

#[test]
fn an_oven_in_use_is_refused() {
    let m = model();
    let c = Checker::new(&m).unwrap();
    let st = baking(&c);
    let v = refused(&c, &st, "Bake", &[("pizza", "p2"), ("oven", "o1")]);
    assert_eq!(
        (v.kind.as_str(), v.message.as_str()),
        ("missing_token", "o1 is Baking, not FREE")
    );
    let v = refused(&c, &st, "TurnOff", &[("oven", "o1")]);
    assert_eq!(v.message, "o1 is Baking, not FREE");
}

#[test]
fn a_pizza_comes_out_of_its_own_oven_only() {
    let m = model();
    let c = Checker::new(&m).unwrap();
    let mut st = baking(&c);
    fire(&c, &mut st, "Bake", &[("pizza", "p2"), ("oven", "o2")]).unwrap();
    let v = refused(&c, &st, "TakeOut", &[("pizza", "p1"), ("oven", "o2")]);
    assert_eq!(v.message, "p1 and o2 are not together in Baking");
    fire(&c, &mut st, "TakeOut", &[("pizza", "p1"), ("oven", "o1")]).unwrap();
    let v = refused(&c, &st, "TakeOut", &[("pizza", "p1"), ("oven", "o2")]);
    assert_eq!(v.message, "p1 is OUT, not Baking");
    assert_eq!(
        refused(&c, &st, "TakeOut", &[("pizza", "p2")]).kind,
        "binding_names"
    );
}

fn code(change: impl Fn(&mut NormalizedModel)) -> String {
    let mut m = model();
    change(&mut m);
    format!("{:?}", m.validate().expect_err("not a valid model"))
}

#[test]
fn a_model_that_would_lose_or_double_an_object_is_refused() {
    let step =
        |m: &mut NormalizedModel, id: &str| m.transitions.iter().position(|t| t.id == id).unwrap();
    let lost = code(|m| {
        let i = step(m, "TakeOut");
        m.transitions[i].arcs.retain(|a| a.place != "OvenFree");
    });
    assert!(lost.contains("object_not_conserved"), "{lost}");
    let twice = code(|m| {
        let i = step(m, "Bake");
        let mut arc = m.transitions[i].arcs[1].clone();
        (arc.id, arc.direction) = ("again".into(), ArcDirection::Output);
        m.transitions[i].arcs.push(arc);
    });
    assert!(twice.contains("object_not_conserved"), "{twice}");
}

#[test]
fn an_arc_has_to_fit_the_type_of_its_place() {
    let swapped = code(|m| {
        for a in m.transitions.iter_mut().flat_map(|t| &mut t.arcs) {
            a.variables.reverse();
        }
    });
    assert!(swapped.contains("arc_type_mismatch"), "{swapped}");
    let many = code(|m| {
        for t in m.transitions.iter_mut().filter(|t| t.id == "Bake") {
            t.arc_variables[0].max = 2;
        }
    });
    assert!(many.contains("joint_arc_not_single"), "{many}");
}
