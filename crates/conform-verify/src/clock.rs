//! Time in the search. Each step happens later than the one before, by less than any duration of the model. So two
//! times that different steps set are never equal, and of two deadlines equally far ahead the one that was set first
//! comes first. A caller who waits for a while lets more time go by than any number of steps, and still less than any
//! duration. What a clock shows means nothing by itself: a state keeps only the order of what still counts, where
//! somebody waited in between, and the durations.

use crate::runner::{Message, DURATION, START};
use crate::structural::gcd;
use crate::ways::State;
use conform_core::contracts::{parse_decimal, ExecutionState, Expr, Operand, TimeKind, UpdateOp};
use conform_core::time::format_duration;
use conform_proto::ir::{ActionIr, Ir};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// A caller waits for a while: more than all steps take that a state can tell apart.
const WHILE: i64 = 1 << 11;
const ROOM: i64 = WHILE << 11;

pub(crate) fn deadlines(ir: &Ir) -> impl Iterator<Item = (usize, usize, &Expr)> {
    ir.types.iter().enumerate().flat_map(|(ty, t)| {
        let states = t.states.iter().enumerate();
        let states = states.filter(|(_, s)| !s.on_leave_by.is_empty());
        states.filter_map(move |(s, state)| Some((ty, s, state.leave_by.as_ref()?)))
    })
}

fn constant(value: &str) -> i64 {
    let n = parse_decimal(value).and_then(|(n, _)| i64::try_from(n).ok());
    n.expect("a duration of a checked model")
}

fn durations(ir: &Ir) -> Vec<i64> {
    let updates = ir.actions.iter().flat_map(|a| &a.time_updates);
    let times = deadlines(ir).map(|d| d.2).chain(updates.map(|u| &u.value));
    let mut constants: Vec<i64> = times
        .flat_map(|e| &e.terms)
        .filter_map(|t| match &t.operand {
            Operand::Const { value } => Some(constant(value).abs()),
            _ => None,
        })
        .collect();
    for guard in ir.actions.iter().flat_map(|action| &action.guards) {
        if guard.time {
            constants.extend(
                [&guard.left, &guard.right]
                    .into_iter()
                    .flat_map(|e| &e.terms)
                    .filter_map(|t| match &t.operand {
                        Operand::Const { value } => Some(constant(value).abs()),
                        _ => None,
                    }),
            );
        }
    }
    let messages = ir.channels.iter().filter_map(|c| c.leave_after_ms);
    constants
        .into_iter()
        .chain(messages.map(|ms| ms.max(0)))
        .collect()
}

/// `ir` with all durations so many times longer that they have [`ROOM`] in common, how many times that is, and what
/// they have in common then. It has the same runs.
pub(crate) fn with_room(ir: &Ir) -> Result<(Ir, i64, i64), String> {
    let unit = durations(ir)
        .iter()
        .fold(DURATION.into(), |a, b| gcd(a, i128::from(*b)));
    let unit = i64::try_from(unit).expect("at most the first of them");
    let times = (ROOM + unit - 1) / unit;
    let sum = durations(ir)
        .iter()
        .try_fold(DURATION, |a, b| a.checked_add(*b));
    if sum.and_then(|ms| ms.checked_mul(4 * times)).is_none() {
        let all = || durations(ir).into_iter().filter(|ms| *ms > 0);
        let [least, most] = [all().min(), all().max()].map(|ms| format_duration(ms.unwrap_or(0)));
        return Err(if least == most {
            let unit = format_duration(unit);
            format!("its duration {most} is too long beside {unit}, the shortest time that the clock counts")
        } else {
            format!("its durations {least} and {most} are too far apart")
        });
    }
    let mut ir = ir.clone();
    let states = ir.types.iter_mut().flat_map(|t| &mut t.states);
    let deadlines = states.filter_map(|s| s.leave_by.as_mut());
    let updates = ir.actions.iter_mut().flat_map(|a| &mut a.time_updates);
    for t in deadlines
        .chain(updates.map(|u| &mut u.value))
        .flat_map(|e| &mut e.terms)
    {
        if let Operand::Const { value } = &mut t.operand {
            *value = (constant(value) * times).to_string();
        }
    }
    for action in &mut ir.actions {
        for guard in &mut action.guards {
            if !guard.time {
                continue;
            }
            for term in [&mut guard.left, &mut guard.right]
                .into_iter()
                .flat_map(|e| &mut e.terms)
            {
                if let Operand::Const { value } = &mut term.operand {
                    *value = (constant(value) * times).to_string();
                }
            }
        }
    }
    for c in &mut ir.channels {
        c.leave_after_ms = c.leave_after_ms.map(|ms| ms * times);
    }
    Ok((ir, times, unit * times))
}

pub(crate) struct Clock {
    pub(crate) times: i64,
    unit: i64,
    pub(crate) duration: i64,
    /// Two times that are further apart than this stay in their order whatever is added to them.
    past: i64,
    pub(crate) ahead: BTreeSet<i64>,
    points: Vec<Vec<String>>,
    counts: BTreeSet<(State, String)>,
}

impl Clock {
    pub(crate) fn of(ir: &Ir, times: i64, unit: i64) -> Clock {
        let duration = DURATION * times;
        let sum = duration + durations(ir).iter().sum::<i64>();
        let of_objects = deadlines(ir)
            .flat_map(|(ty, _, e)| offsets(ir, duration, (ty, None), e, &mut BTreeSet::new()));
        let of_messages = ir.channels.iter().filter_map(|c| c.leave_after_ms);
        let points = ir.types.iter().map(|t| {
            let points = t.times.iter().filter(|t| t.kind == TimeKind::Timestamp);
            points.map(|t| t.name.clone()).collect()
        });
        Clock {
            times,
            unit,
            duration,
            past: (sum / unit + 1) * unit,
            ahead: (of_objects.chain(of_messages))
                .filter(|ms| *ms > 0)
                .collect(),
            points: points.collect(),
            counts: counts(ir),
        }
    }

    pub(crate) fn close(&self, a: i64, b: i64) -> bool {
        let (a, b) = (self.parts(a), self.parts(b));
        (a.0, a.1 / WHILE) == (b.0, b.1 / WHILE)
    }

    pub(crate) fn around(&self, t: i64) -> [i64; 2] {
        let (moment, order) = self.parts(t);
        [-1, 1].map(|whiles| START + moment + (order / WHILE + whiles) * WHILE)
    }

    fn parts(&self, t: i64) -> (i64, i64) {
        let order = (t - START).rem_euclid(self.unit);
        (t - START - order, order)
    }

    /// The same time for all that has the same future: the moment, the times that still count and the deadlines of
    /// messages, moved back to [`START`], with the least distance between those that come after each other in the same
    /// order.
    pub(crate) fn settle<'n>(
        &self,
        now: &mut i64,
        state: &mut ExecutionState,
        held: impl Iterator<Item = (&'n String, State)>,
        messages: &mut [Message],
    ) {
        let mut times: Vec<(&String, &String, i64)> = vec![];
        for (id, at) in held {
            let record = state.objects.get_mut(id).expect("an object of the state");
            for name in &self.points[at.0] {
                let Some(value) = record.attributes.get_mut(name) else {
                    continue;
                };
                match value.as_str().and_then(|ms| ms.parse().ok()) {
                    Some(t) if self.counts.contains(&(at, name.clone())) => {
                        times.push((id, name, t))
                    }
                    _ => *value = json!(START.to_string()),
                }
            }
        }
        let (moment, order) = self.parts(*now);
        let ahead = |due: &i64| *due > *now;
        let dues = messages.iter().filter_map(|m| m.due.filter(ahead));
        let values = times.iter().map(|t| t.2).chain(dues);
        let values: Vec<(i64, i64)> = values.map(|t| self.parts(t)).collect();
        let orders: BTreeSet<i64> = values.iter().map(|v| v.1).collect();
        let since: BTreeSet<i64> = (values.iter().map(|v| moment - v.0))
            .filter(|ago| *ago > 0)
            .collect();
        let (mut before, mut ago) = (0, 0);
        let since: BTreeMap<i64, i64> = since
            .into_iter()
            .map(|real| {
                ago += (real - before).min(self.past);
                before = real;
                (real, ago)
            })
            .collect();
        let whiles: BTreeSet<i64> = orders.iter().chain([&order]).map(|o| o / WHILE).collect();
        let place = |order: i64| {
            let first = order - order % WHILE;
            let whiles = whiles.range(..order / WHILE).count() as i64;
            (2 * whiles + 1) * WHILE + 2 * orders.range(first..=order).count() as i64
        };
        let moved = |t: i64| {
            let (t, order) = self.parts(t);
            let away = since.get(&(moment - t)).map_or(t - moment, |ago| -ago);
            START + away + place(order)
        };
        for (id, name, t) in &times {
            let record = state.objects.get_mut(*id).expect("an object of the state");
            let value = record.attributes.get_mut(*name).expect("a time of it");
            *value = json!(moved(*t).to_string());
        }
        for due in messages.iter_mut().filter_map(|m| m.due.as_mut()) {
            *due = if ahead(due) { moved(*due) } else { START };
        }
        *now = START + place(order);
    }
}

fn offsets(
    ir: &Ir,
    duration: i64,
    own: (usize, Option<&ActionIr>),
    e: &Expr,
    within: &mut BTreeSet<(usize, String)>,
) -> BTreeSet<i64> {
    let mut sums = BTreeSet::from([0]);
    for t in &e.terms {
        let of_attribute = match (&t.operand, own.1) {
            (Operand::Own { attribute }, _) => Some((own.0, attribute)),
            (
                Operand::Attr {
                    arc_variable,
                    attribute,
                },
                Some(a),
            ) => {
                let arc = a.arc_variables.iter().find(|v| v.name == *arc_variable);
                Some((arc.expect("a checked model").ty, attribute))
            }
            _ => None,
        };
        let mut values = BTreeSet::new();
        if let Some((ty, attribute)) = of_attribute {
            let attribute = (ty, attribute.clone());
            if within.insert(attribute.clone()) {
                for a in &ir.actions {
                    let sets = a.time_updates.iter().filter(|u| {
                        a.arc_variables[u.arc_variable].ty == ty && u.attribute == attribute.1
                    });
                    for u in sets {
                        values.extend(offsets(ir, duration, (ty, Some(a)), &u.value, within));
                    }
                }
                within.remove(&attribute);
            }
        } else if let Operand::Const { value } = &t.operand {
            values.insert(constant(value));
        } else if let Operand::Param { .. } = &t.operand {
            values.insert(duration);
        }
        if values.is_empty() {
            values.insert(0);
        }
        let sign = if t.negative { -1 } else { 1 };
        let sum = |s: &i64| values.iter().map(|v| s + sign * v).collect::<BTreeSet<_>>();
        sums = sums.iter().flat_map(sum).collect();
    }
    sums
}

fn counts(ir: &Ir) -> BTreeSet<(State, String)> {
    let mut out = BTreeSet::new();
    for (ty, s, e) in deadlines(ir) {
        for t in &e.terms {
            if let Operand::Own { attribute } = &t.operand {
                out.insert(((ty, s), attribute.clone()));
            }
        }
    }
    // Keep timestamps that affect enabledness even if the object has no deadline.
    for action in &ir.actions {
        for guard in action.guards.iter().filter(|g| g.time) {
            for term in guard.left.terms.iter().chain(&guard.right.terms) {
                if let Operand::Attr {
                    arc_variable,
                    attribute,
                } = &term.operand
                {
                    let arc = action
                        .arc_variables
                        .iter()
                        .find(|v| &v.name == arc_variable)
                        .expect("a checked model");
                    out.extend(arc.inputs.iter().map(|&s| ((arc.ty, s), attribute.clone())));
                }
            }
        }
    }
    loop {
        let size = out.len();
        for a in &ir.actions {
            for u in &a.time_updates {
                let read = u.value.terms.iter().filter_map(|t| match &t.operand {
                    Operand::Attr {
                        arc_variable,
                        attribute,
                    } => Some((arc_variable, attribute)),
                    _ => None,
                });
                let read: Vec<_> = read.collect();
                if read.is_empty() {
                    continue;
                }
                // It may write the time that is there already, which is no change. So this one counts too.
                let mut now: Vec<(usize, &String)> = vec![(u.arc_variable, &u.attribute)];
                for (name, attribute) in read {
                    let of = a.arc_variables.iter().position(|v| v.name == *name);
                    now.push((of.expect("a checked model"), attribute));
                }
                for (v, attribute) in now {
                    let v = &a.arc_variables[v];
                    out.extend(v.inputs.iter().map(|&s| ((v.ty, s), attribute.clone())));
                }
            }
            for (v, arc) in a.arc_variables.iter().enumerate() {
                for &s in &arc.inputs {
                    let after = (arc.ty, arc.output.unwrap_or(s));
                    for t in &ir.types[arc.ty].times {
                        let set = a.time_updates.iter().any(|u| {
                            u.arc_variable == v && u.attribute == t.name && u.op == UpdateOp::Set
                        });
                        if !set && out.contains(&(after, t.name.clone())) {
                            out.insert(((arc.ty, s), t.name.clone()));
                        }
                    }
                }
            }
        }
        if out.len() == size {
            return out;
        }
    }
}
