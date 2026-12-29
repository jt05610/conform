//! Graphviz rendering of the resolved net. An arrow that breaks a check of the model is red and names the error.

use crate::ir::{ActionIr, ArcVariableIr, Ir, ModuleKind};
use std::collections::BTreeSet;
use std::fmt::Write;

fn quoted(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

const MAX_INPUT_VARIANTS: usize = 64;

struct InputVariants {
    /// Outer None means the arc is not a scalar choice; Some(None) is the optional empty choice;
    /// Some(Some(state)) selects one input state.
    choices: Vec<Vec<Option<Option<usize>>>>,
    compact: bool,
    mixed: bool,
}

fn input_variants(action: &ActionIr) -> InputVariants {
    let mut choices = vec![vec![None; action.arc_variables.len()]];
    let mut compact = false;
    for (ri, arc) in action.arc_variables.iter().enumerate() {
        if arc.inputs.len() < 2 || arc.max > 1 {
            continue;
        }
        let mut states: Vec<Option<usize>> = arc.inputs.iter().copied().map(Some).collect();
        if arc.min == 0 {
            states.push(None);
        }
        if choices.len().saturating_mul(states.len()) > MAX_INPUT_VARIANTS {
            compact = true;
            choices = vec![vec![None; action.arc_variables.len()]];
            break;
        }
        choices = choices
            .into_iter()
            .flat_map(|prior| {
                states.iter().map(move |state| {
                    let mut choice = prior.clone();
                    choice[ri] = Some(*state);
                    choice
                })
            })
            .collect();
    }
    InputVariants {
        choices,
        compact,
        mixed: action
            .arc_variables
            .iter()
            .any(|arc| arc.inputs.len() > 1 && arc.max > 1),
    }
}

fn action_node(action: usize, variant: usize, variants: usize) -> String {
    if variants == 1 {
        format!("a{action}")
    } else {
        format!("a{action}_v{variant}")
    }
}

pub fn to_dot(ir: &Ir) -> String {
    const COLORS: [&str; 6] = [
        "#1f5fbf", "#a13232", "#23733c", "#80539b", "#946000", "#006d75",
    ];
    const ERROR: &str = "#ff0000";
    let mut out = String::from("digraph conform {\n  rankdir=TB;\n  node [fontname=Helvetica];\n");
    let place = |t: usize, s: usize| format!("p{t}_{s}");
    let unused = |t: usize| format!("n{t}");
    let variants: Vec<_> = ir.actions.iter().map(input_variants).collect();
    let shared = |p: usize| format!("v{p}");
    // An object in a shared place is drawn there once, together with the others.
    let alone = |t: usize, s: usize| ir.types[t].states[s].place.is_none();
    let leaves: Vec<_> = ir
        .modules
        .iter()
        .enumerate()
        .filter(|(_, m)| m.kind == ModuleKind::Leaf)
        .collect();
    let clustered = leaves.len() > 1;
    let mut types = BTreeSet::new();
    let mut places = BTreeSet::new();
    let mut actions = BTreeSet::new();
    let mut nodes = |out: &mut String, ts: &[usize], ps: &[usize], acts: &[usize]| {
        for &t in ts {
            if !types.insert(t) {
                continue;
            }
            let ty = &ir.types[t];
            // The start place: the ids that no object has yet. A step that creates an object takes one.
            let created = |v: &ArcVariableIr| v.created && v.ty == t;
            if ir
                .actions
                .iter()
                .any(|a| a.arc_variables.iter().any(created))
            {
                writeln!(
                    out,
                    "  {} [shape=circle, label={}, color=\"{color}\", fontcolor=\"{color}\"];",
                    quoted(&unused(t)),
                    quoted(&format!("new\n{}", ty.name)),
                    color = COLORS[t % COLORS.len()]
                )
                .unwrap();
            }
            for (s, state) in ty.states.iter().enumerate().filter(|(s, _)| alone(t, *s)) {
                let label = format!("{}\n{}", ty.name, state.name);
                writeln!(
                    out,
                    "  {} [shape={}, label={}, color=\"{}\", fontcolor=\"{}\"];",
                    quoted(&place(t, s)),
                    if ty.terminal.contains(&s) {
                        "doublecircle"
                    } else {
                        "circle"
                    },
                    quoted(&label),
                    COLORS[t % COLORS.len()],
                    COLORS[t % COLORS.len()]
                )
                .unwrap();
            }
        }
        for &p in ps {
            if !places.insert(p) {
                continue;
            }
            let types = ir.places[p].types.iter().map(|&t| &*ir.types[t].name);
            let types = types.collect::<Vec<_>>().join(" and ");
            let style = if ir.places[p].correlation {
                ", style=dashed"
            } else {
                ""
            };
            writeln!(
                out,
                "  {} [shape=circle{style}, label={}];",
                quoted(&shared(p)),
                quoted(&format!("{}\n{types}", ir.places[p].name))
            )
            .unwrap();
        }
        for &a in acts {
            if !actions.insert(a) {
                continue;
            }
            let mut label = ir.actions[a].activity.clone();
            if ir
                .types
                .iter()
                .flat_map(|t| &t.states)
                .any(|s| s.on_leave_by.contains(&a))
            {
                label.push_str("\nat the deadline");
            }
            if ir.actions[a].spontaneous {
                label.push_str("\nby itself");
            }
            if variants[a].compact {
                label.push_str("\nXOR input alternatives summarized");
            }
            if variants[a].mixed {
                label.push_str("\nmay mix input states");
            }
            for vi in 0..variants[a].choices.len() {
                writeln!(
                    out,
                    "  {} [shape=box, style=filled, fillcolor=\"#222222\", fontcolor=white, label={}];",
                    quoted(&action_node(a, vi, variants[a].choices.len())),
                    quoted(&label)
                )
                .unwrap();
            }
        }
    };
    if clustered {
        for (i, module) in leaves {
            writeln!(
                out,
                "  subgraph cluster_{i} {{\n    label={};\n    style=rounded;",
                quoted(&module.package)
            )
            .unwrap();
            let own = |p: &usize| ir.places[*p].package == module.package;
            let own: Vec<_> = (0..ir.places.len()).filter(own).collect();
            nodes(&mut out, &module.types, &own, &module.actions);
            out.push_str("  }\n");
        }
    }
    nodes(
        &mut out,
        &(0..ir.types.len()).collect::<Vec<_>>(),
        &(0..ir.places.len()).collect::<Vec<_>>(),
        &(0..ir.actions.len()).collect::<Vec<_>>(),
    );
    for (a, step) in ir.actions.iter().enumerate() {
        for (vi, choice) in variants[a].choices.iter().enumerate() {
            let node = action_node(a, vi, variants[a].choices.len());
            for (ri, arc) in step.arc_variables.iter().enumerate() {
                let ty = &ir.types[arc.ty];
                let count = match (arc.min, arc.max) {
                    (1, 1) => String::new(),
                    _ if arc.whole_place => "All".into(),
                    _ if arc.select.is_some() => "All (select)".into(),
                    (0, u32::MAX) => "0..*".into(),
                    (min, max) if min == max => min.to_string(),
                    (min, max) => format!("{min}..{max}"),
                };
                let count = if arc.inputs.len() > 1 && arc.max > 1 {
                    format!("{count} total across input states")
                } else {
                    count
                };
                let mut edge = |from: &str, to: &str, label: &str, error: Option<&str>| {
                    write!(
                        out,
                        "  {} -> {} [color=\"{}\"",
                        quoted(from),
                        quoted(to),
                        error.map_or(COLORS[arc.ty % COLORS.len()], |_| ERROR)
                    )
                    .unwrap();
                    if error.is_some() {
                        write!(out, ", fontcolor=\"{ERROR}\", penwidth=3").unwrap();
                    }
                    let label = [label, error.unwrap_or_default()];
                    let label = label.iter().filter(|s| !s.is_empty());
                    let label = label.copied().collect::<Vec<_>>().join("\n");
                    if !label.is_empty() {
                        write!(out, ", label={}", quoted(&label)).unwrap();
                    }
                    out.push_str("];\n");
                };
                if arc.created {
                    edge(&unused(arc.ty), &node, &count, None);
                }
                let input_states = match choice[ri] {
                    Some(Some(s)) => vec![s],
                    Some(None) => vec![],
                    None => arc.inputs.clone(),
                };
                for s in input_states.into_iter().filter(|s| alone(arc.ty, *s)) {
                    let error = arc.leaves_terminal(ty, s).then_some("leaves_terminal");
                    edge(&place(arc.ty, s), &node, &count, error);
                    if arc.preserves() {
                        edge(&node, &place(arc.ty, s), &count, None);
                    }
                }
                if let Some(s) = arc.output.filter(|s| alone(arc.ty, *s)) {
                    let error = arc.created_at_an_end(ty).then_some("created_at_an_end");
                    edge(&node, &place(arc.ty, s), &count, error);
                }
            }
            for arc in &step.vectors {
                let (from, to) = match arc.input {
                    true => (shared(arc.place), node.clone()),
                    false => (node.clone(), shared(arc.place)),
                };
                let is_select = arc
                    .variables
                    .iter()
                    .any(|&ri| step.arc_variables[ri].select.is_some());
                if is_select {
                    writeln!(
                        out,
                        "  {} -> {} [label=\"All (select)\"];",
                        quoted(&from),
                        quoted(&to)
                    )
                    .unwrap();
                } else {
                    writeln!(out, "  {} -> {};", quoted(&from), quoted(&to)).unwrap();
                }
            }
        }
    }
    for (i, channel) in ir.channels.iter().enumerate() {
        let message = format!("m{i}");
        writeln!(
            out,
            "  {} [shape=ellipse, style=dashed, label={}];",
            quoted(&message),
            quoted(&channel.message)
        )
        .unwrap();
        for (a, step) in ir.actions.iter().enumerate() {
            if step.emits.iter().any(|e| e.message == channel.message) {
                for vi in 0..variants[a].choices.len() {
                    writeln!(
                        out,
                        "  {} -> {} [style=dashed];",
                        quoted(&action_node(a, vi, variants[a].choices.len())),
                        quoted(&message)
                    )
                    .unwrap();
                }
            }
        }
        for receiver in &channel.receivers {
            let label = if receiver.late {
                ", label=\"after the deadline\""
            } else {
                ""
            };
            for vi in 0..variants[receiver.to].choices.len() {
                writeln!(
                    out,
                    "  {} -> {} [style=dashed{label}];",
                    quoted(&message),
                    quoted(&action_node(
                        receiver.to,
                        vi,
                        variants[receiver.to].choices.len()
                    ))
                )
                .unwrap();
            }
        }
    }
    out.push_str("}\n");
    out
}
