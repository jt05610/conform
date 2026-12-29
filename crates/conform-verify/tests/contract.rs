//! The check of the ways to an end against the graph of all runs, on every small model made of the options in
//! `COVERED`: each once up to renaming, in order of size.

#[path = "common/models.rs"]
mod models;
use conform_proto::ir::*;
use models::*;
use std::collections::BTreeSet;

const SIZE: usize = 7;

/// Many models pass although an object is stuck, since another one in the same state is not.
const FOUND: Sum = Sum {
    models: 28_009,
    broken: 0,
    refused: 13_790,
    undecided: 276,
    uncovered: 0,
    excused: 5_483,
    net: 0,
};

#[test]
fn the_check_agrees_with_the_runs_of_every_small_model() {
    let steps = steps(SIZE);
    let mut sum = Sum::default();
    for size in 1..=SIZE {
        for (m, v) in each(&steps, size, |m| judge(&m.ir(), size < SIZE)) {
            sum.add(&v, || m.text());
        }
    }
    assert_eq!(sum, FOUND);
}

/// The generator writes the IR itself, for speed. The front end reads the same from the model's text, for the
/// first models that together have every kind of arc.
#[test]
fn the_models_are_what_the_front_end_makes_of_their_text() {
    let mut known = BTreeSet::new();
    let steps = steps(4);
    let mut compared = 0;
    let mut refusal_seen = false;
    let models = (1..=4).flat_map(|size| each(&steps, size, |_| ()));
    for (m, _) in models {
        let at_an_end = |a: &Arc| a.from.is_empty() && a.to.is_some_and(|s| STATES[s] == "end");
        if m.steps.iter().any(|s| s.arcs.iter().any(at_an_end)) {
            if !refusal_seen {
                refusal_seen = true;
                let read = proto::analyze_src(&m.text());
                let codes: Vec<_> = read.diagnostics.iter().map(|d| d.code).collect();
                assert!(codes.contains(&"created_at_an_end"), "{codes:?}");
            }
            continue;
        }
        let arcs = m.steps.iter().flat_map(|s| &s.arcs);
        let new = arcs.fold(false, |new, a| new | known.insert(a.clone()));
        if !new {
            continue;
        }
        compared += 1;
        let text = m.text();
        let read = proto::analyze_src(&text);
        let ir = read
            .ir
            .unwrap_or_else(|| panic!("{:?}\n{text}", read.diagnostics));
        let parts = |ir: &Ir| {
            let of = |a: &ActionIr| {
                let mut arcs = a.arc_variables.clone();
                arcs.sort_by(|a, b| a.name.cmp(&b.name));
                format!("{:?}{arcs:?}", a.name)
            };
            let actions: Vec<String> = ir.actions.iter().map(of).collect();
            let types = ir.types.iter();
            let states: Vec<_> = types.map(|t| (&t.name, &t.states, &t.terminal)).collect();
            proto::without_spans((actions, states)).replace("\\", "")
        };
        assert_eq!(parts(&m.ir()), parts(&ir), "{text}");
    }
    assert!(compared > 5, "{compared}");
}

const COVERED: &str = "Method.action Action.input Action.output State.terminal MethodOptions.method EnumValueOptions.state";

#[test]
fn every_step_has_a_model_that_stands_for_it() {
    let steps = steps(4);
    for size in 1..=4 {
        let tried: BTreeSet<Model> = each(&steps, size, |_| ())
            .into_iter()
            .map(|t| t.0)
            .collect();
        for step in &steps[size] {
            let model = Model {
                steps: vec![step.clone()],
            };
            assert!(
                !is_least(&[step]) || tried.contains(&model.canonical()),
                "{}",
                model.text()
            );
        }
    }
}

const LEFT_OUT: [(&str, &str); 7] = [
    (
        "Action.all Action.select Select.var Select.where",
        "variable and exact-synchronization arcs are covered by multi_state, search, preserve, and the engine tests",
    ),
    (
        "Action.guard Action.set Set.field Set.to Field.decimal Field.reference FieldOptions.field",
        "they only forbid steps, or hold the values that do, and the search asks the checker about both: \
         prove.rs has the guards that leave a model undecided",
    ),
    (
        "Place.invariant Message.invariant MessageOptions.message",
        "rules that are proved and that stop no step",
    ),
    (
        "Action.emit FileOptions.file File.channel Wire.from Wire.to Wire.fan_out Wire.leave_by Wire.on_leave_by Method.forward \
         Message.from",
        "they join several files: the test `runs` of conform-cli has models with messages",
    ),
    (
        "State.leave_by State.on_leave_by Place.leave_by Place.on_leave_by Action.spontaneous Action.activity",
        "who fires a transition and when, and a name: the test `runs` of conform-cli has them, with the engine to ask",
    ),
    (
        "State.interface Message.place Place.correlation",
        "a place of several objects: prove.rs of conform-cli, multi_state, preserve, and engine tests have the models",
    ),
    (
        "Migration.type TypeMigration.name TypeMigration.state TypeMigration.field \
         TypeMigration.drop_field StateMap.from StateMap.to FieldRule.name FieldRule.value",
        "they are in the file of a migration, not in a model",
    ),
];

#[test]
fn every_option_is_used_or_left_out_for_a_reason() {
    let text = std::fs::read_to_string(format!("{}/conform/options.proto", proto::PROTO)).unwrap();
    let mut fields = BTreeSet::new();
    let mut message = "";
    // How deep in the braces of the message a line is: a `oneof` or an `enum` in it has its own.
    let mut depth = 0;
    for line in text.lines().map(|l| l.split("//").next().unwrap().trim()) {
        depth += line.matches('{').count();
        depth -= line.matches('}').count();
        if let Some(name) = line
            .strip_prefix("message ")
            .or(line.strip_prefix("extend "))
        {
            message = name.trim_end_matches(" {").rsplit('.').next().unwrap();
        } else if let Some((field, _)) = line.split_once(" = ").filter(|_| !message.is_empty()) {
            fields.insert(format!("{message}.{}", field.rsplit(' ').next().unwrap()));
        } else if depth == 0 {
            message = "";
        }
    }
    let covered = COVERED.split_whitespace().map(str::to_owned);
    let left_out = LEFT_OUT
        .iter()
        .flat_map(|(names, _)| names.split_whitespace());
    let listed: Vec<String> = covered.chain(left_out.map(str::to_owned)).collect();
    let once: BTreeSet<String> = listed.iter().cloned().collect();
    assert_eq!(once.len(), listed.len(), "a field is listed twice");
    assert_eq!(
        fields, once,
        "options.proto on the left, the lists of this test on the right"
    );
}
