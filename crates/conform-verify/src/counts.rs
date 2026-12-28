//! Fields that count objects: `station.live` is the number of its sensors in LIVE.
//!
//! Such an equation is a place invariant (Reisig, *Understanding Petri Nets*, ch. 11) of the net of one owner and the
//! objects that refer to it: every step changes both sides by the same amount. The weights of the states are the
//! unknowns, one equation for each step, and the solution is exact. So it holds for any number of objects.
//!
//! It holds until the owner is at an end. Only what a guard or `set` says is known of who refers to whom.

use crate::structural::{eliminate, NotDecided, Rat, OVERFLOW};
use conform_proto::ir::{ActionIr, CmpOp, Expr, Ir, Operand, UpdateOp};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Count {
    pub owner: String,
    pub field: String,
    /// The states that it counts, as (type, state).
    pub of: Vec<(String, String)>,
    /// The steps that do not count, without which the equation holds. Then it does not hold.
    pub broken_by: Vec<String>,
}

/// shortcut: with more steps at fault nothing is said of a field; raise it when a real model needs it.
const MOST_AT_FAULT: usize = 2;

/// The states of a type that refers to the owner by `reference`: one unknown for each.
struct Child {
    ty: usize,
    reference: String,
    first: usize,
}

struct Equation {
    action: usize,
    weights: Vec<i128>,
    change: i128,
}

/// What a step does to the field of one of its owners. `None` is something other than adding a fixed number.
fn change(a: &ActionIr, owner: usize, field: &str) -> Option<i128> {
    let mut of = (a.updates.iter()).filter(|u| u.arc_variable == owner && u.attribute == field);
    let Some(u) = of.next() else { return Some(0) };
    let [term] = &u.value.terms[..] else {
        return None;
    };
    let Operand::Const { value } = &term.operand else {
        return None;
    };
    let n = value.parse::<i128>().ok()? * if term.negative { -1 } else { 1 };
    match u.op {
        UpdateOp::Add => Some(n),
        UpdateOp::Sub => Some(-n),
        UpdateOp::Set => a.arc_variables[owner].created.then_some(n),
    }
}

fn id_of(a: &ActionIr, e: &Expr) -> Option<usize> {
    let name = e.id_of()?;
    a.arc_variables.iter().position(|r| r.name == name)
}

/// The owner that arc variable `child` refers to before the step, when a guard says it.
fn belongs(a: &ActionIr, child: usize, reference: &str) -> Option<usize> {
    let name = &a.arc_variables[child].name;
    a.guards.iter().find_map(|g| {
        let [term] = &g.left.terms[..] else {
            return None;
        };
        let read = matches!(&term.operand, Operand::Attr { arc_variable, attribute }
            if arc_variable == name && attribute == reference);
        id_of(a, &g.right).filter(|_| read && g.op == CmpOp::Eq)
    })
}

fn is_not(a: &ActionIr, child: usize, reference: &str, owner: usize) -> bool {
    let name = &a.arc_variables[child].name;
    a.guards.iter().any(|g| {
        let read = matches!(&g.left.terms[..], [term] if matches!(&term.operand,
            Operand::Attr { arc_variable, attribute } if arc_variable == name && attribute == reference));
        read && g.op == CmpOp::Ne && id_of(a, &g.right) == Some(owner)
    })
}

/// The equations that step `ai` gives for the owners of type `ty`.
fn equations(
    ir: &Ir,
    ai: usize,
    ty: usize,
    field: &str,
    children: &[Child],
    unknowns: usize,
    out: &mut Vec<Equation>,
) {
    let a = &ir.actions[ai];
    let ends = &ir.types[ty].terminal;
    let zero = || vec![0; unknowns];
    let mut push = |weights: Vec<i128>, change: i128| {
        out.push(Equation {
            action: ai,
            weights,
            change,
        });
    };
    // What the step adds to each owner's side, for each choice of the states that its objects come from.
    let owners: Vec<usize> = (0..a.arc_variables.len())
        .filter(|&i| a.arc_variables[i].ty == ty)
        .collect();
    let mut sums: Vec<Vec<Vec<i128>>> = vec![vec![zero()]; owners.len()];
    for child in children {
        for (i, arc) in a.arc_variables.iter().enumerate() {
            if arc.ty != child.ty {
                continue;
            }
            let set =
                (a.updates.iter()).find(|u| u.arc_variable == i && u.attribute == child.reference);
            let one = (arc.min, arc.max) == (1, 1);
            let before = belongs(a, i, &child.reference).filter(|_| one);
            let after = match set {
                Some(u) => id_of(a, &u.value).filter(|_| one),
                None => before,
            };
            let moves: Vec<(Option<usize>, Option<usize>)> = match arc.created {
                true => vec![(None, arc.output)],
                false => (arc.inputs.iter())
                    .map(|&s| (Some(s), Some(arc.output.unwrap_or(s))))
                    .collect(),
            };
            // The part of a move that one owner sees.
            let part = |(from, to): (Option<usize>, Option<usize>), leaves: bool, enters: bool| {
                let mut w = zero();
                if let Some(s) = from.filter(|_| leaves) {
                    w[child.first + s] -= 1;
                }
                if let Some(s) = to.filter(|_| enters) {
                    w[child.first + s] += 1;
                }
                w
            };
            let same = set.is_none();
            // An owner that the step does not name is not changed by it.
            for &m in &moves {
                match (before, after) {
                    (None, None) if same => push(part(m, true, true), 0),
                    (b, x) => {
                        if b.is_none() {
                            push(part(m, true, false), 0);
                        }
                        if x.is_none() {
                            push(part(m, false, true), 0);
                        }
                    }
                }
            }
            for (o, &owner) in owners.iter().enumerate() {
                let (was, is) = (before == Some(owner), after == Some(owner));
                let mut choices: Vec<Vec<i128>> = vec![];
                for &m in &moves {
                    let sure = part(m, was, is);
                    if !choices.contains(&sure) {
                        choices.push(sure);
                    }
                    // It may be this owner's, and nothing says so.
                    let maybe = !arc.created
                        && before.is_none()
                        && !a.arc_variables[owner].created
                        && !is_not(a, i, &child.reference, owner);
                    if maybe {
                        choices.push(part(m, true, is || same));
                    }
                }
                let add = |x: &Vec<i128>, y: &Vec<i128>| -> Vec<i128> {
                    x.iter().zip(y).map(|(a, b)| a + b).collect()
                };
                sums[o] = (sums[o].iter())
                    .flat_map(|x| choices.iter().map(|y| add(x, y)).collect::<Vec<_>>())
                    .collect();
            }
        }
    }
    for (sums, &owner) in sums.into_iter().zip(&owners) {
        let arc = &a.arc_variables[owner];
        let at_end = match arc.output {
            Some(s) => ends.contains(&s),
            None => arc.inputs.iter().all(|s| ends.contains(s)),
        };
        if at_end {
            continue;
        }
        for weights in sums {
            match change(a, owner, field) {
                Some(n) => push(weights, n),
                // No weights fit: the step is at fault.
                None => push(zero(), 1),
            }
        }
    }
}

/// Weights that fit all equations, 0 for a state that they leave open.
fn solve<'a>(
    equations: impl Iterator<Item = &'a Equation>,
    unknowns: usize,
) -> Result<Option<Vec<Rat>>, NotDecided> {
    let mut rows: Vec<(usize, Vec<Rat>)> = vec![];
    for e in equations {
        let mut row: Vec<Rat> = (e.weights.iter().chain([&e.change]))
            .map(|&n| Rat::int(n))
            .collect();
        for (pivot, done) in &rows {
            let f = row[*pivot];
            eliminate(&mut row, f, done).ok_or(OVERFLOW)?;
        }
        let Some(pivot) = (0..unknowns).find(|&i| row[i].sign() != 0) else {
            if row[unknowns].sign() != 0 {
                return Ok(None);
            }
            continue;
        };
        let by = row[pivot];
        for x in &mut row {
            *x = x.div(by).ok_or(OVERFLOW)?;
        }
        for (_, done) in &mut rows {
            let f = done[pivot];
            eliminate(done, f, &row).ok_or(OVERFLOW)?;
        }
        rows.push((pivot, row));
    }
    let mut weights = vec![Rat::ZERO; unknowns];
    for (pivot, row) in rows {
        weights[pivot] = row[unknowns];
    }
    Ok(Some(weights))
}

/// The states with weight 1, when all others have 0.
fn counted(weights: Option<Vec<Rat>>) -> Option<Vec<usize>> {
    let weights = weights?;
    let plain = weights.iter().all(|&w| w == Rat::ZERO || w == Rat::ONE);
    let of: Vec<usize> = (0..weights.len())
        .filter(|&i| weights[i] == Rat::ONE)
        .collect();
    (plain && !of.is_empty()).then_some(of)
}

pub fn counts(ir: &Ir) -> Result<Vec<Count>, NotDecided> {
    let mut out = vec![];
    for (ty, owner) in ir.types.iter().enumerate() {
        let mut children = vec![];
        let mut unknowns = 0;
        for (c, t) in ir.types.iter().enumerate() {
            for a in t.attrs.iter().filter(|a| a.reference == Some(ty)) {
                children.push(Child {
                    ty: c,
                    reference: a.name.clone(),
                    first: unknowns,
                });
                unknowns += t.states.len();
            }
        }
        let names = |of: Vec<usize>| -> Vec<(String, String)> {
            let name = |i: usize| {
                let child = children.iter().rev().find(|c| c.first <= i).expect("its");
                let t = &ir.types[child.ty];
                (t.name.clone(), t.states[i - child.first].name.clone())
            };
            of.into_iter().map(name).collect()
        };
        let plain = |a: &&conform_proto::ir::AttrIr| !a.boolean && a.reference.is_none();
        for field in owner.attrs.iter().filter(plain) {
            let moved = ir.actions.iter().any(|a| {
                a.updates.iter().any(|u| {
                    a.arc_variables[u.arc_variable].ty == ty
                        && u.attribute == field.name
                        && u.op != UpdateOp::Set
                })
            });
            if !moved || children.is_empty() {
                continue;
            }
            let mut all = vec![];
            for ai in 0..ir.actions.len() {
                equations(ir, ai, ty, &field.name, &children, unknowns, &mut all);
            }
            let mut found = |of, broken_by| {
                out.push(Count {
                    owner: owner.name.clone(),
                    field: field.name.clone(),
                    of: names(of),
                    broken_by,
                });
            };
            if let Some(of) = counted(solve(all.iter(), unknowns)?) {
                found(of, vec![]);
                continue;
            }
            // The fewest steps without which it is a count.
            let steps: Vec<usize> = BTreeSet::from_iter(all.iter().map(|e| e.action))
                .into_iter()
                .collect();
            let mut without: Vec<Vec<usize>> = vec![vec![]];
            'more: for _ in 0..MOST_AT_FAULT {
                without = (without.iter())
                    .flat_map(|w| {
                        let last = w.last().copied();
                        let next = steps.iter().filter(move |&&s| last.is_none_or(|l| s > l));
                        next.map(move |&s| [&w[..], &[s]].concat())
                    })
                    .collect();
                for w in &without {
                    let rest = all.iter().filter(|e| !w.contains(&e.action));
                    if let Some(of) = counted(solve(rest, unknowns)?) {
                        let at_fault = w.iter().map(|&s| ir.actions[s].name.clone());
                        found(of, at_fault.collect());
                        break 'more;
                    }
                }
            }
        }
    }
    Ok(out)
}
