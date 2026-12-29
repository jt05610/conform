//! What the search saw of the steps, the states and the ways to an end. All of it comes from steps that the
//! checker took. The model as it is written only tells where to look, and where there is nothing to find.

use crate::runner::Faster;
use conform_proto::ir::{ActionIr, ArcVariableIr, ChannelIr, Ir};
use std::collections::{BTreeMap, BTreeSet};

pub type State = (usize, usize);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub taken: BTreeSet<usize>,
    pub reached: BTreeSet<State>,
    /// States from which a run brought one and the same object to a terminal state, and the terminal ones. It does
    /// not rest on a [`Faster`] step.
    pub ways: BTreeSet<State>,
    pub early: BTreeMap<State, Faster>,
}

pub(crate) fn label(ir: &Ir, (ty, s): State) -> String {
    format!("{}.{}", ir.types[ty].name, ir.types[ty].states[s].name)
}

pub(crate) fn needs(a: &ActionIr) -> usize {
    let of = |ty| a.arc_variables.iter().filter(move |v| v.ty == ty);
    let sums = (a.arc_variables.iter()).map(|v| of(v.ty).map(|v| v.min as usize).sum());
    sums.max().unwrap_or(0)
}

pub(crate) fn moves(ir: &Ir) -> Vec<(usize, State, State)> {
    let arcs =
        (0..ir.actions.len()).flat_map(|a| ir.actions[a].arc_variables.iter().map(move |v| (a, v)));
    let moves = arcs.flat_map(|(a, v)| {
        let to = v.output.into_iter();
        to.flat_map(move |o| v.inputs.iter().map(move |&i| (a, (v.ty, i), (v.ty, o))))
    });
    moves.filter(|(_, from, to)| from != to).collect()
}

/// The actions of all `moves` that are on a path from `at` to a terminal state. Without one, an object in `at` is
/// stuck, however many others there are.
pub(crate) fn way(ir: &Ir, moves: &[(usize, State, State)], at: State) -> BTreeSet<usize> {
    let grown = |mut states: BTreeSet<State>, back: bool| loop {
        let before = states.len();
        for &(_, from, to) in moves {
            let (from, to) = if back { (to, from) } else { (from, to) };
            if states.contains(&from) {
                states.insert(to);
            }
        }
        if states.len() == before {
            return states;
        }
    };
    let ahead = grown(BTreeSet::from([at]), false);
    let ends = ir.types[at.0].terminal.iter().map(|&s| (at.0, s));
    let ends = grown(ends.collect(), true);
    let on = moves
        .iter()
        .filter(|(_, from, to)| ahead.contains(from) && ends.contains(to));
    on.map(|&(a, ..)| a).collect()
}

pub(crate) fn into(ir: &Ir, at: State) -> BTreeSet<usize> {
    let brings = |v: &ArcVariableIr| {
        let elsewhere = v.created || v.inputs.iter().any(|&s| s != at.1);
        v.ty == at.0 && v.output == Some(at.1) && elsewhere
    };
    let brings = |a: &usize| ir.actions[*a].arc_variables.iter().any(brings);
    (0..ir.actions.len()).filter(brings).collect()
}

/// The states that an object can get to as the model is written, by its arcs and messages alone. To the others no run
/// leads, however many objects there are.
pub(crate) fn within_reach(ir: &Ir) -> BTreeSet<State> {
    let (mut states, mut messages) = (BTreeSet::new(), BTreeSet::new());
    loop {
        let size = (states.len(), messages.len());
        for a in 0..ir.actions.len() {
            let sent = |(c, _): (&ChannelIr, _)| messages.contains(&c.message);
            let a = match ir.receiver(a).is_none_or(sent) {
                true => &ir.actions[a],
                false => continue,
            };
            let there = |v: &ArcVariableIr, states: &BTreeSet<State>| {
                v.created
                    || if v.inputs.is_empty() {
                        (0..ir.types[v.ty].states.len()).any(|s| states.contains(&(v.ty, s)))
                    } else {
                        v.inputs.iter().any(|&s| states.contains(&(v.ty, s)))
                    }
            };
            let arcs = a.arc_variables.iter();
            if arcs.clone().all(|v| v.min == 0 || there(v, &states)) {
                let moved: Vec<&ArcVariableIr> = arcs.filter(|v| there(v, &states)).collect();
                states.extend(moved.iter().filter_map(|v| Some((v.ty, v.output?))));
                messages.extend(a.emits.iter().map(|e| e.message.clone()));
            }
        }
        if (states.len(), messages.len()) == size {
            return states;
        }
    }
}

pub(crate) fn lacked(ir: &Ir, seen: &Seen, a: &ActionIr) -> Option<String> {
    let needs = (a.arc_variables.iter()).filter(|v| v.min > 0 && !v.created);
    let reached = |v: &ArcVariableIr| {
        if v.inputs.is_empty() {
            (0..ir.types[v.ty].states.len()).any(|s| seen.reached.contains(&(v.ty, s)))
        } else {
            v.inputs.iter().any(|&s| seen.reached.contains(&(v.ty, s)))
        }
    };
    let v = needs.into_iter().find(|v| !reached(v))?;
    let ty = &ir.types[v.ty];
    if v.inputs.is_empty() {
        return Some(format!("no {} is ever created", ty.name));
    }
    let from: Vec<&str> = (v.inputs.iter())
        .map(|&s| ty.states[s].name.as_str())
        .collect();
    Some(format!("no {} is ever {}", ty.name, from.join(" or ")))
}
