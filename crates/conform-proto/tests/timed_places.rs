//! `set`, a step from one of several states, and deadlines on states and places, in the spelling with places.
mod common;

use common::*;
use conform_proto::{front, Compiled, Severity};

fn sources(edits: &[(&str, &str)]) -> (Vec<u8>, Vec<u8>) {
    let mut srcs = ["pizza.proto", "oven.proto", "kitchen.proto"].map(|f| {
        let path = format!("{CRATE}/tests/fixtures/timed_kitchen/{f}");
        (f, std::fs::read_to_string(path).unwrap())
    });
    for (from, to) in edits {
        let hit = srcs.iter_mut().find(|(_, s)| s.contains(from));
        let (_, s) = hit.unwrap_or_else(|| panic!("no file has `{from}`"));
        *s = s.replacen(from, to, 1);
    }
    compile_srcs("timed_kitchen", &srcs.each_ref().map(|(f, s)| (*f, &**s)))
}

fn compile() -> Compiled {
    let (ds, cel) = sources(&[]);
    front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
}

#[test]
fn a_place_has_the_deadline_of_one_of_its_objects() {
    let c = compile();
    let of = |place: &str| {
        let p = c.model.place(place).unwrap();
        (p.place_type[p.leave_by_of].as_str(), p.on_leave_by.clone())
    };
    assert_eq!(of("Baking"), ("Pizza", vec!["Kitchen.Ding".to_string()]));
    assert_eq!(of("Done"), ("Pizza", vec!["Kitchen.Burn".to_string()]));
    assert_eq!(of("OvenFree"), ("Oven", vec!["Ovens.Idle".to_string()]));
    // Nobody calls the steps of the clock.
    let kitchen = c.ir.modules.iter().find(|m| m.package == "kitchen");
    let mut rpcs: Vec<_> = kitchen.unwrap().commands.iter().map(|c| &c.rpc).collect();
    rpcs.sort();
    let all = ["Bake", "Bin", "Stretch", "TakeOut", "Top", "Toss", "TurnOn"];
    assert_eq!(rpcs, all.map(|r| format!("Kitchen.{r}")).each_ref());
    // The pizza by itself has no steps of the kitchen.
    let pizza = c.ir.modules.iter().position(|m| m.package == "pizza");
    assert_eq!(c.ir.subtree(pizza.unwrap()).actions.len(), 4);
}

#[test]
fn an_action_guard_can_compare_a_timestamp_with_a_duration_offset() {
    let guard = "pizza.since + duration('8m') > event.time";
    let (ds, cel) = sources(&[(
        "guard: \"pizza.stretched < 3\"",
        &format!("guard: \"{guard}\""),
    )]);
    let c = front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let bake =
        c.ir.actions
            .iter()
            .find(|a| a.name == "Kitchen.Bake")
            .unwrap();
    assert_eq!(bake.guards.len(), 1);
}

#[test]
fn a_step_takes_from_one_of_several_states() {
    let ir = compile().ir;
    let step = |name: &str| {
        let a = ir.actions.iter().find(|a| a.name == name).unwrap();
        (a.arc_variables[0].inputs.len(), a.arc_variables[0].output)
    };
    assert_eq!(step("Pizzas.Stretch"), (2, None));
    assert_eq!(step("Pizzas.Bin"), (2, Some(4)));
}

#[test]
fn mistakes_are_named() {
    let from = "input: \"Pizza.TOSSED | Pizza.TOPPED\" output: \"Pizza.BINNED\"";
    let ding = "on_leave_by: \"Kitchen.Ding\"";
    let set = "field: \"pizza.stretched\" to: \"pizza.stretched + 1\"";
    let cases = [
        // Only the same choice says where the object goes back to.
        (
            from,
            "input: \"Pizza.TOSSED\" output: \"Pizza.TOPPED | Pizza.BINNED\"",
            "bad_place",
        ),
        (
            from,
            "input: \"Pizza.TOSSED | Pizza.TOSSED\" output: \"Pizza.BINNED\"",
            "bad_place",
        ),
        (
            from,
            "input: \"Pizza.TOSSED | Pizza.GONE\" output: \"Pizza.BINNED\"",
            "unknown_state",
        ),
        ("input: \"Baking\"", "input: \"Baking | Done\"", "bad_place"),
        (set, "field: \"pizza.state\" to: \"1\"", "bad_set"),
        (set, "field: \"stretched\" to: \"1\"", "bad_set"),
        (
            set,
            "field: \"oven.idle_since\" to: \"event.time\"",
            "bad_set",
        ),
        (set, "field: \"pizza.size\" to: \"1\"", "unknown_field"),
        (
            set,
            "field: \"pizza.stretched\" to: \"event.time\"",
            "cel_type",
        ),
        (
            set,
            "field: \"pizza.stretched\" to: \"1\" } set: { field: \"pizza.stretched\" to: \"2\"",
            "bad_set",
        ),
        // A new object has no values yet.
        ("to: \"0\"", "to: \"pizza.stretched\"", "cel_type"),
        (ding, "on_leave_by: \"Kitchen.Dong\"", "unknown_rpc"),
        // What bakes is not what Burn takes.
        (ding, "on_leave_by: \"Kitchen.Burn\"", "bad_option"),
        (
            "leave_by: \"pizza.since + duration('8m')\"\n",
            "",
            "bad_option",
        ),
        (
            "pizza.since + duration('8m')",
            "tray.since + duration('8m')",
            "cel_type",
        ),
        (
            "this.idle_since + duration('2h')",
            "this.idle_since",
            "none",
        ),
        (
            "pizza.stretched <= 2\"",
            "oven.idle_since == pizza.since\"",
            "cel_type",
        ),
        ("pizza.stretched <= 2\"", "pizza.size <= 2\"", "cel_type"),
        ("pizza.stretched <= 2\"", "1 <= 2\"", "bad_option"),
    ];
    for (from, to, code) in cases {
        let (ds, cel) = sources(&[(from, to)]);
        let d = front::analyze(&ds, &cel).diagnostics;
        let errors: Vec<_> = d.iter().filter(|d| d.severity == Severity::Error).collect();
        let found = errors.iter().any(|d| d.code == code);
        assert!(
            found || code == "none" && errors.is_empty(),
            "{code} for {to}: {errors:#?}"
        );
    }
}

#[test]
fn a_reference_is_compared_only_with_the_id_of_its_object() {
    let path = format!("{CRATE}/tests/fixtures/stations/stations.proto");
    let text = std::fs::read_to_string(path).unwrap();
    let guard = "\"sensor.station_id == station.id\"";
    let set = "to: \"station.id\"";
    let cases = [
        (guard, guard, "none"),
        (guard, "\"sensor.station_id == sensor.id\"", "cel_type"),
        (guard, "\"sensor.station_id == 'a'\"", "cel_type"),
        (guard, "\"sensor.id == station.id\"", "cel_type"),
        (guard, "\"sensor.station_id < station.id\"", "cel_type"),
        (guard, "\"sensor.station_id == station.name\"", "cel_type"),
        (set, "to: \"sensor.id\"", "cel_type"),
        (set, "to: \"'a'\"", "cel_type"),
        ("\"this.broken == 0\"", "\"this.id == 'a'\"", "cel_type"),
        (
            "int64 broken = 3;",
            "int64 broken = 3; string id = 4;",
            "cel_type",
        ),
    ];
    for (from, to, code) in cases {
        assert!(text.contains(from), "no `{from}`");
        let text = text.replacen(from, to, 1);
        let (ds, cel) = compile_srcs("stations", &[("stations.proto", &text)]);
        let d = front::analyze(&ds, &cel).diagnostics;
        let errors: Vec<_> = d.iter().filter(|d| d.severity == Severity::Error).collect();
        let found = errors.iter().any(|d| d.code == code);
        assert!(
            found || code == "none" && errors.is_empty(),
            "{code} for {to}: {errors:#?}"
        );
    }
}
