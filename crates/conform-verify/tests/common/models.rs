//! Small models made of the options of the contract, and the question that the check of `conform prove` answers, asked
//! of each: in the graph of all runs, can an object that is in a state end?
#![allow(dead_code)]

#[path = "../../../conform-proto/tests/common/mod.rs"]
pub mod proto;
use conform_proto::diag::Span;
use conform_proto::ir::*;
use conform_verify::{compositional_soundness, search, search_each, SearchLimits};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

// What a model is made of: two types, each with the states `a`, `b` and `end`, which is terminal.
pub const STATES: [&str; 3] = ["a", "b", "end"];
pub const TYPES: [&str; 2] = ["T", "P"];
const ARCS: [&str; 2] = ["x", "y"];

/// An object of a step. No `from`: it is new. No `to`: it goes back to the one of several states that it was in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Arc {
    pub ty: usize,
    pub from: Vec<usize>,
    pub to: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Step {
    pub arcs: Vec<Arc>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Model {
    pub steps: Vec<Step>,
}

impl Arc {
    fn size(&self) -> usize {
        1 + self.from.len().saturating_sub(1)
            + usize::from(self.to.is_some_and(|to| self.from == [to]))
    }
}

impl Step {
    fn size(&self) -> usize {
        self.arcs.iter().map(Arc::size).sum()
    }
}

impl Model {
    /// The one that stands for all that are the same but for the names of types and states and the order of arcs and
    /// steps: the least of them.
    pub fn canonical(&self) -> Model {
        let renamed = |n: usize| {
            let state = |ty: usize, s: usize| if s < 2 { s ^ (n >> ty & 1) } else { s };
            let mut m = self.clone();
            for step in &mut m.steps {
                for a in &mut step.arcs {
                    a.from.iter_mut().for_each(|s| *s = state(a.ty, *s));
                    a.from.sort();
                    a.to = a.to.map(|s| state(a.ty, s));
                    a.ty ^= n >> 2;
                }
                step.arcs.sort();
            }
            m.steps.sort();
            m
        };
        (0..8).map(renamed).min().unwrap()
    }

    pub fn ir(&self) -> Ir {
        let span = Span::default();
        let state = |name: &&str| StateIr {
            name: name.to_string(),
            span,
            leave_by: None,
            on_leave_by: vec![],
            place: None,
        };
        let types = TYPES.map(|name| TypeIr {
            name: name.into(),
            span,
            states: STATES.iter().map(state).collect(),
            terminal: vec![2],
            attrs: vec![],
            times: vec![],
            message: Some(format!("m.{name}")),
            terminal_spans: vec![span],
        });
        Ir {
            domain: "m".into(),
            span,
            types: types.into(),
            relations: vec![],
            actions: (self.steps.iter().enumerate())
                .map(|(i, s)| s.ir(i))
                .collect(),
            invariants: vec![],
            model_invariants: vec![],
            modules: vec![],
            channels: vec![],
            places: vec![],
        }
    }

    pub fn text(&self) -> String {
        let mut rpcs = String::new();
        let mut messages = String::new();
        for (n, step) in self.steps.iter().enumerate() {
            let (mut request, mut response) = (String::new(), String::new());
            let mut arcs = String::new();
            for (i, a) in step.arcs.iter().enumerate() {
                let name = ARCS[i];
                let place =
                    |s: &usize| format!("{}.{}({name})", TYPES[a.ty], STATES[*s].to_uppercase());
                let from: Vec<String> = a.from.iter().map(place).collect();
                let side = match from.is_empty() {
                    true => &mut response,
                    false => &mut request,
                };
                *side += &format!(" string {name}_id = {};", i + 1);
                if !from.is_empty() {
                    arcs += &format!(" input: \"{}\"", from.join(" | "));
                }
                let to = a.to.map_or(from.join(" | "), |s| place(&s));
                arcs += &format!(" output: \"{to}\"");
            }
            rpcs += &format!(
                "  rpc S{n}(S{n}Request) returns (S{n}Response) {{ option (conform.method).action = {{{arcs} }}; }}\n"
            );
            messages += &format!(
                "message S{n}Request {{{request} }}\nmessage S{n}Response {{{response} }}\n"
            );
        }
        let types = TYPES.map(|ty| {
            format!(
                "message {ty} {{ enum State {{ UNSPECIFIED = 0; A = 1; B = 2; END = 3 [(conform.state).terminal = true]; }} State state = 1; }}\n"
            )
        });
        // A type that no step moves is no object: a reference makes it one.
        let refer = "message Both { string t_id = 1 [(conform.field).reference = \"T\"]; string p_id = 2 [(conform.field).reference = \"P\"]; }\n";
        format!(
            "syntax = \"proto3\";\npackage m;\nimport \"conform/options.proto\";\n{}{refer}service S {{\n{rpcs}}}\n{messages}",
            types.concat()
        )
    }
}

impl Step {
    // Every field by name, so that a new one has to be thought of here.
    fn ir(&self, n: usize) -> ActionIr {
        let span = Span::default();
        let arc = |(i, a): (usize, &Arc)| ArcVariableIr {
            whole_place: false,
            select: None,
            name: ARCS[i].into(),
            field: format!("{}_id", ARCS[i]),
            ty: a.ty,
            min: 1,
            max: 1,
            created: a.from.is_empty(),
            supplied_by: None,
            bind: None,
            inputs: a.from.clone(),
            output: a.to,
            span,
            output_span: Some(span),
        };
        ActionIr {
            name: format!("S.S{n}"),
            activity: format!("S{n}"),
            span,
            arc_variables: self.arcs.iter().enumerate().map(arc).collect(),
            ops: vec![],
            requires: vec![],
            params: vec![],
            time_params: vec![],
            request: Some(format!("m.S{n}Request")),
            result: Some(format!("m.S{n}Response")),
            guards: vec![],
            updates: vec![],
            time_updates: vec![],
            emits: vec![],
            spontaneous: false,
            vectors: vec![],
        }
    }
}

/// No smaller model stands for that of these steps: one with a `from` state or a step fewer does the same when nothing
/// ever is in a state that is taken from.
pub fn is_least(steps: &[&Step]) -> bool {
    let supplied = |ty: usize, s: usize, but: usize| {
        let mut others = steps.iter().enumerate().filter(|(i, _)| *i != but);
        others.any(|(_, step)| step.arcs.iter().any(|a| a.ty == ty && a.to == Some(s)))
    };
    (steps.iter().enumerate())
        .all(|(i, s)| (s.arcs.iter()).all(|a| a.from.iter().all(|&from| supplied(a.ty, from, i))))
}

/// The steps of each size up to `size`.
pub fn steps(size: usize) -> Vec<Vec<Step>> {
    let mut arcs = vec![];
    for ty in 0..TYPES.len() {
        for from in [&[][..], &[0], &[1], &[0, 1]] {
            for to in [None, Some(0), Some(1), Some(2)] {
                if to.is_some() || from.len() > 1 {
                    let from = from.to_vec();
                    arcs.push(Arc { ty, from, to });
                }
            }
        }
    }
    arcs.sort();
    let singles = arcs.iter().map(|a| vec![a.clone()]);
    let pairs = (arcs.iter().enumerate())
        .flat_map(|(i, a)| arcs[i..].iter().map(|b| vec![a.clone(), b.clone()]));
    let mut out = vec![vec![]; size + 1];
    for arcs in singles.chain(pairs) {
        let step = Step { arcs };
        if step.size() <= size {
            out[step.size()].push(step);
        }
    }
    out.iter_mut().for_each(|s| s.sort());
    out
}

pub fn on_all_cores<R: Send>(n: usize, f: impl Fn(usize) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let work = || {
        let numbers = std::iter::repeat_with(|| next.fetch_add(1, Ordering::Relaxed));
        numbers.take_while(|&i| i < n).map(&f).collect::<Vec<R>>()
    };
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        (threads.into_iter())
            .flat_map(|t| t.join().unwrap())
            .collect()
    })
}

/// Every model of up to three steps with this size, once, and what `f` says of it.
pub fn each<R: Send>(
    steps: &[Vec<Step>],
    size: usize,
    f: impl Fn(&Model) -> R + Sync,
) -> Vec<(Model, R)> {
    let mut pairs: Vec<((usize, usize), Option<(usize, usize)>)> = vec![];
    for a in 1..=size {
        for b in (a..=size - a).filter(|b| size == a + b || size - a - b >= *b) {
            for i in 0..steps[a].len() {
                let from = if b == a { i } else { 0 };
                pairs.extend((from..steps[b].len()).map(|j| ((a, i), Some((b, j)))));
            }
        }
    }
    pairs.extend((0..steps[size].len()).map(|i| ((size, i), None)));
    let of_pair = |n: usize| {
        let ((a, i), second) = pairs[n];
        let mut out = vec![];
        let mut parts = vec![&steps[a][i]];
        let mut thirds = [].iter();
        if let Some((b, j)) = second {
            parts.push(&steps[b][j]);
            let c = size - a - b;
            thirds = steps[c][if c == b { j } else { 0 }..].iter();
        }
        let alone = (parts.iter().map(|s| s.size()).sum::<usize>() == size).then_some(None);
        for third in alone.into_iter().chain(thirds.map(Some)) {
            let mut parts: Vec<&Step> = parts.iter().copied().chain(third).collect();
            if is_least(&parts) {
                parts.sort();
                let m = Model {
                    steps: parts.into_iter().cloned().collect(),
                };
                if m == m.canonical() {
                    let answer = f(&m);
                    out.push((m, answer));
                }
            }
        }
        out
    };
    let all = on_all_cores(pairs.len(), of_pair);
    let mut all: Vec<(Model, R)> = all.into_iter().flatten().collect();
    all.sort_by(|(a, _), (b, _)| a.cmp(b));
    all
}

struct Runs {
    complete: bool,
    ends: BTreeMap<(usize, usize), (bool, bool)>,
}

fn runs(ir: &Ir, objects: usize) -> Runs {
    let places = (0..ir.types.len())
        .flat_map(|ty| (0..ir.types[ty].states.len()).map(move |s| (ir.place_id(ty, s), (ty, s))));
    let places: BTreeMap<String, (usize, usize)> = places.collect();
    let mut held: BTreeMap<usize, Vec<(String, (usize, usize))>> = BTreeMap::new();
    let mut edges = BTreeSet::new();
    let limits = SearchLimits {
        objects,
        ..SearchLimits::default()
    };
    let found = search_each(ir, &limits, &mut |step| {
        if step.early.is_none() {
            edges.insert((step.to, step.from));
        }
        held.entry(step.to).or_insert_with(|| {
            let all = step.after.marking.iter();
            all.flat_map(|(place, ids)| ids.iter().map(|id| (id.clone(), places[place])))
                .collect()
        });
    })
    .unwrap();
    let ended = |p: &(usize, usize)| ir.types[p.0].terminal.contains(&p.1);
    let mut todo: Vec<(usize, &str)> = vec![];
    for (n, held) in &held {
        let ended = held.iter().filter(|(_, p)| ended(p));
        todo.extend(ended.map(|(id, _)| (*n, id.as_str())));
    }
    let mut can: BTreeSet<(usize, &str)> = todo.iter().copied().collect();
    while let Some((n, id)) = todo.pop() {
        for &(_, from) in edges.range((n, 0)..(n + 1, 0)) {
            let there = held
                .get(&from)
                .is_some_and(|held| held.iter().any(|(other, _)| other == id));
            if there && can.insert((from, id)) {
                todo.push((from, id));
            }
        }
    }
    let mut ends = BTreeMap::new();
    for (n, held) in &held {
        for (id, place) in held {
            let can = can.contains(&(*n, id.as_str()));
            let (one, each) = ends.entry(*place).or_insert((false, true));
            *one |= can;
            *each &= can;
        }
    }
    Runs {
        complete: found.complete,
        ends,
    }
}

#[derive(Debug, Default)]
pub struct Verdict {
    pub broken: bool,
    pub stuck: BTreeSet<String>,
    pub refused: BTreeSet<String>,
    pub uncovered: Vec<String>,
    /// States that it lets pass since some object ends from there, although another one does not in runs with two
    /// objects of each type: the exception that `prove` prints.
    pub excused: BTreeSet<String>,
    pub wrong: Vec<String>,
    pub net: Option<String>,
    pub taken: BTreeSet<usize>,
    pub reached: BTreeSet<(usize, usize)>,
}

/// Holds what the check says of `ir` against the graph of the runs with as many objects as it had, and with one more
/// if `more`.
///
/// The graph comes from [`search_each`], the code that is judged too: this finds what the check makes of the steps
/// wrongly, and not a step that the search takes and the engine does not. The test `runs` of conform-cli asks the
/// engine about those.
pub fn judge(ir: &Ir, more: bool) -> Verdict {
    let found = search(ir, &SearchLimits::default()).unwrap();
    let mut out = Verdict {
        broken: found.broken.is_some(),
        taken: found.seen.taken.clone(),
        reached: found.seen.reached.clone(),
        ..Verdict::default()
    };
    if out.broken {
        return out;
    }
    let check = compositional_soundness(ir, &found).unwrap();
    out.stuck = (check.leaves.iter())
        .flat_map(|l| l.stuck_states.iter().cloned())
        .collect();
    let refused = |name: &&String| {
        let said = format!("from state {name} no object gets to an end");
        check.issues.iter().any(|i| i.starts_with(&said))
    };
    out.refused = out.stuck.iter().filter(refused).cloned().collect();
    if out.stuck.is_empty() {
        out.net = check.issues.first().cloned();
    }
    let blocked = check
        .channels
        .iter()
        .filter(|c| !c.unmarked_siphon.is_empty());
    for c in blocked {
        assert!(!c.producer_reachable || !c.consumer_reachable, "{c:?}");
    }
    let name =
        |(ty, s): (usize, usize)| format!("{}.{}", ir.types[ty].name, ir.types[ty].states[s].name);
    let few = runs(ir, 2);
    assert!(few.complete);
    let (mut can, mut all) = (BTreeSet::new(), BTreeSet::new());
    let mut add = |runs: &Runs| -> Vec<String> {
        can.extend(runs.ends.iter().filter(|(_, e)| e.0).map(|(s, _)| *s));
        all.extend(runs.ends.keys().copied());
        let wrong = |s: &&(usize, usize)| {
            let state = name(**s);
            match can.contains(*s) {
                // A search that stopped at its limit may miss a way.
                true => {
                    out.refused.contains(&state)
                        || found.cut.is_none() && out.stuck.contains(&state)
                }
                false if found.seen.reached.contains(*s) => !out.stuck.contains(&state),
                false => {
                    let said = format!("state {state} ");
                    let undecided = check.undecided.iter().any(|u| u.contains(&said));
                    !undecided && !check.uncovered.contains(&state)
                }
            }
        };
        all.iter().filter(wrong).map(|s| name(*s)).collect()
    };
    let mut wrong = add(&few);
    // With two objects of a type there may be none left to help the last one to its end.
    for objects in 3..=found.objects_for_ways {
        if wrong.is_empty() {
            break;
        }
        wrong = add(&runs(ir, objects));
    }
    out.wrong = wrong;
    if more {
        // With more objects there can be a way, but not from a state of which the check says that there is none.
        let one_more = runs(ir, found.objects_for_ways + 1);
        for (s, _) in one_more.ends.iter().filter(|(_, e)| e.0) {
            let state = name(*s);
            out.wrong.extend(out.refused.get(&state).cloned());
        }
        let new = one_more
            .ends
            .keys()
            .filter(|s| !found.seen.reached.contains(s));
        let said = |s: &&(usize, usize)| {
            let said = format!("state {} ", name(**s));
            check.uncovered.contains(&name(**s))
                || check.undecided.iter().any(|u| u.contains(&said))
        };
        out.wrong.extend(new.filter(|s| !said(s)).map(|s| name(*s)));
    }
    let excused = few
        .ends
        .iter()
        .filter(|(s, e)| !e.1 && !out.stuck.contains(&name(**s)));
    out.excused = excused.map(|(s, _)| name(*s)).collect();
    out.uncovered = check.uncovered;
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub models: usize,
    pub broken: usize,
    pub refused: usize,
    pub undecided: usize,
    pub uncovered: usize,
    pub excused: usize,
    pub net: usize,
}

impl Sum {
    pub fn add(&mut self, v: &Verdict, text: impl Fn() -> String) {
        assert!(v.wrong.is_empty(), "{v:?}\n{}", text());
        self.models += 1;
        self.broken += usize::from(v.broken);
        self.refused += usize::from(!v.refused.is_empty());
        self.undecided += usize::from(v.refused.is_empty() && !v.stuck.is_empty());
        self.uncovered += usize::from(!v.uncovered.is_empty());
        self.excused += usize::from(!v.excused.is_empty());
        self.net += usize::from(v.net.is_some());
    }
}
