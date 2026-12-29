//! Breadth-first search of a small version of a model. The checker itself takes the steps, and the search
//! chooses among those that nobody calls as one engine does (`Engine::receive`, `Engine::tick`): the oldest
//! message first, receivers and spontaneous actions in declared order, objects by how long they have waited,
//! deadlines by their time. The test `runs` of conform-cli holds the two against each other.

use crate::clock::{deadlines, with_room, Clock};
use crate::formula::broken_invariant;
use crate::ways::{label, needs, Seen, State};
use conform_core::checker::{Checker, EventMeta};
use conform_core::contracts::Bindings;
use conform_core::contracts::{
    format_decimal, parse_decimal, ExecutionState, Expr, ObjectSet, Operand, TimeKind, UpdateOp,
};
use conform_proto::ir::{
    ActionIr, ArcVariableIr, FOperand, Formula, IdSource, Ir, ParamIr, ReceiverIr,
};
use conform_proto::wiring::in_turn;
use serde::Serialize;
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

mod algebra;

pub use algebra::find_counterexample;

#[derive(Clone, Copy, Debug)]
pub struct SearchLimits {
    pub objects: usize,
    pub messages: usize,
    pub states: usize,
    pub attempts: usize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        SearchLimits {
            objects: 2,
            messages: 2,
            states: 20_000,
            attempts: 1_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step {
    pub action: String,
    pub objects: BTreeMap<String, Vec<String>>,
    pub values: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub states: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Broken {
    pub rule: String,
    pub steps: Vec<Step>,
    /// No shorter run breaks a rule: the first search goes by length, those after it do not.
    pub shortest: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Search {
    pub complete: bool,
    pub objects: usize,
    pub messages: Option<usize>,
    pub numbers: Vec<String>,
    pub states: usize,
    pub tried: usize,
    pub steps: usize,
    pub broken: Option<Broken>,
    pub never_taken: Vec<String>,
    pub never_reached: Vec<String>,
    /// The most objects of each type in any search. After the first one, which the numbers above are about, more
    /// follow while a state has no way to an end yet.
    pub objects_for_ways: usize,
    pub cut: Option<usize>,
    #[serde(skip)]
    pub seen: Seen,
}

pub const MOST_OBJECTS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Call,
    Receive,
    Tick,
    Wait,
}

pub(crate) const START: i64 = 1_577_836_800_000;
pub const DURATION: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Until {
    /// This one of the [`Firing::dues`] before it. If only the time that steps take is left until then, it comes at once,
    /// even if the engine has something to do.
    Due(usize),
    Before(usize, i64),
    After(usize, i64),
    /// Delay to a guard boundary in model milliseconds. Fire at equality or just after it.
    Guard {
        delay: i64,
        at_equality: bool,
    },
}

pub struct Firing<'a> {
    pub by: By,
    pub step: Option<&'a Step>,
    pub data: &'a BTreeMap<String, Value>,
    pub early: Option<Faster>,
    pub until: Option<Until>,
    pub from: usize,
    pub to: usize,
    pub after: &'a ExecutionState,
    pub messages: &'a [Message],
    world: &'a World<'a>,
    node: &'a Node,
}

impl Firing<'_> {
    pub fn dues(&self) -> Vec<(i64, Result<String, usize>)> {
        self.world.dues(self.node)
    }

    pub fn tells(&self, ty: &str, attribute: &str) -> bool {
        let attribute = (ty.to_owned(), attribute.to_owned());
        self.world.read.attrs.contains(&attribute)
    }
}

/// The id of an object in the checker's state, where all types share one space of ids.
pub(crate) fn object_id(ty: &str, name: &str) -> String {
    format!("{ty}/{name}")
}

pub fn object_name(id: &str) -> &str {
    id.split_once('/').map_or(id, |(_, name)| name)
}

fn names(ir: &Ir, ty: usize, count: usize) -> Vec<String> {
    let mut base = String::new();
    for c in ir.types[ty].name.chars() {
        if c.is_uppercase() && !base.is_empty() {
            base.push('_');
        }
        base.extend(c.to_lowercase());
    }
    (1..=count).map(|n| format!("{base}{n}")).collect()
}

#[derive(Clone, Debug)]
pub struct Message {
    pub channel: usize,
    pub fields: BTreeMap<String, String>,
    pub(crate) due: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Faster {
    pub step: usize,
    pub than: Than,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Than {
    Engine(usize),
    Turn(usize),
    Object(State),
    Message(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    No,
    Early(Faster),
    Yes,
}

impl End {
    fn betters(self, other: End) -> bool {
        match (self, other) {
            (End::Early(..), End::Early(..)) => false,
            _ => self > other,
        }
    }
}

struct Node {
    state: ExecutionState,
    messages: Vec<Message>,
    now: i64,
    /// The server receives a message and then takes a step of its own, in turns, and begins with a message when it had
    /// nothing to do. Whether it is the turn of its own step, and there is one.
    own_turn: bool,
    born: Vec<String>,
    changed: Vec<String>,
    parent: Option<usize>,
    step: Option<Step>,
    depth: usize,
    held: Vec<(String, State, End)>,
    back: Vec<(usize, Option<Faster>)>,
}

fn ends(nodes: &mut [Node], (from, early): (usize, Option<Faster>), to: usize, seen: &mut Seen) {
    let by = |early: Option<Faster>, end| match (early, end) {
        (Some(faster), End::Yes) => End::Early(faster),
        (_, end) => end,
    };
    let ended = nodes[to].held.iter().filter(|(_, _, end)| *end > End::No);
    let mut todo: Vec<(usize, String, End)> = ended
        .map(|(id, _, end)| (from, id.clone(), by(early, *end)))
        .collect();
    while let Some((n, id, end)) = todo.pop() {
        let node = &mut nodes[n];
        let Some(object) = node
            .held
            .iter_mut()
            .find(|(other, _, known)| *other == id && end.betters(*known))
        else {
            continue;
        };
        object.2 = end;
        match end {
            End::Early(faster) => {
                seen.early.entry(object.1).or_insert(faster);
            }
            _ => {
                seen.ways.insert(object.1);
            }
        }
        let back = node.back.iter();
        todo.extend(back.map(|&(from, early)| (from, id.clone(), by(early, end))));
    }
}

fn all_states(ir: &Ir) -> impl Iterator<Item = State> + '_ {
    let types = ir.types.iter().enumerate();
    types.flat_map(|(ty, t)| (0..t.states.len()).map(move |state| (ty, state)))
}

type Attempt = (Bindings, BTreeMap<String, Value>);

fn subsets(ids: &[String], min: usize, max: usize) -> Result<Vec<ObjectSet>, String> {
    if max <= 1 {
        let none = (min == 0).then(ObjectSet::default);
        let one = ids.iter().map(|id| [id.clone()].into_iter().collect());
        return Ok(none.into_iter().chain(one).collect());
    }
    if ids.len() > 16 {
        return Err(format!(
            "it can take any set of {} objects, which is too many to try; search with 16 objects or fewer",
            ids.len()
        ));
    }
    Ok((0u32..1 << ids.len())
        .filter(|m| (min..=max).contains(&(m.count_ones() as usize)))
        .map(|m| {
            let chosen = ids.iter().enumerate().filter(|(i, _)| m >> i & 1 == 1);
            chosen.map(|(_, id)| id.clone()).collect()
        })
        .collect())
}

/// The numbers tried for parameter `p` of `action`: 0, 1, 2 and those its guards name.
// shortcut: a rule that only another number breaks is left to the proof; add values around the
// constants of updates and invariants when that hides too many paths.
fn numbers(action: &ActionIr, p: &ParamIr) -> BTreeSet<i128> {
    let named = action
        .guards
        .iter()
        .flat_map(|g| g.left.terms.iter().chain(&g.right.terms));
    let named = named.filter_map(|t| match &t.operand {
        Operand::Const { value } => parse_decimal(value),
        _ => None,
    });
    [(0, 0), (1, 0), (2, 0)]
        .into_iter()
        .chain(named)
        .filter(|(n, scale)| *n >= 0 && *scale <= p.scale)
        .filter_map(|(n, scale)| n.checked_mul(10i128.pow(u32::from(p.scale - scale))))
        .collect()
}

/// The parameters and attributes that can make a difference to a run: what guards, invariants and
/// messages read, the deadlines at which the engine takes a step, and what the updates of those attributes
/// read. A run does not depend on the rest.
#[derive(Default)]
struct Read {
    attrs: BTreeSet<(String, String)>,
    params: BTreeSet<(usize, String)>,
    /// Values that steps give to attributes. Whether an object has them already decides whether such a step changes it.
    given: BTreeMap<(String, String), BTreeSet<(i128, u8)>>,
}

impl Read {
    fn of(ir: &Ir) -> Read {
        let mut read = Read::default();
        for (ty, _, e) in deadlines(ir) {
            read.expr(ir, None, ty, e);
        }
        for inv in &ir.invariants {
            read.expr(ir, None, inv.ty, &inv.left);
            read.expr(ir, None, inv.ty, &inv.right);
        }
        for inv in &ir.model_invariants {
            read.formula(ir, &inv.formula);
        }
        for (ty, a) in ir
            .types
            .iter()
            .flat_map(|t| t.attrs.iter().map(move |a| (t, a)))
        {
            if a.reference.is_some() {
                read.attrs.insert((ty.name.clone(), a.name.clone()));
            }
        }
        for (ai, a) in ir.actions.iter().enumerate() {
            for g in &a.guards {
                read.expr(ir, Some(ai), 0, &g.left);
                read.expr(ir, Some(ai), 0, &g.right);
            }
            for (_, e) in a.emits.iter().flat_map(|e| &e.set) {
                read.expr(ir, Some(ai), 0, e);
            }
            for r in &a.arc_variables {
                if let Some(f) = r.select.as_ref().and_then(|s| s.filter.as_ref()) {
                    read.expr(ir, Some(ai), 0, &f.value);
                }
            }
        }
        for a in &ir.actions {
            for u in &a.updates {
                let value = match &u.value.terms[..] {
                    [t] => match &t.operand {
                        Operand::Const { value } => plain(&json!(value)),
                        Operand::Param { .. } => Some((0, 0)),
                        _ => None,
                    },
                    _ => None,
                };
                let ty = &ir.types[a.arc_variables[u.arc_variable].ty].name;
                if let (UpdateOp::Set, Some(value)) = (u.op, value) {
                    let given = read.given.entry((ty.clone(), u.attribute.clone()));
                    given.or_default().insert(value);
                }
            }
        }
        loop {
            let before = (read.attrs.len(), read.params.len());
            for (ai, a) in ir.actions.iter().enumerate() {
                for u in a.updates.iter().chain(&a.time_updates) {
                    let ty = &ir.types[a.arc_variables[u.arc_variable].ty].name;
                    if read.attrs.contains(&(ty.clone(), u.attribute.clone())) {
                        read.expr(ir, Some(ai), 0, &u.value);
                    }
                }
            }
            if (read.attrs.len(), read.params.len()) == before {
                return read;
            }
        }
    }

    fn expr(&mut self, ir: &Ir, action: Option<usize>, own: usize, e: &Expr) {
        for t in &e.terms {
            let (ty, attribute) = match (&t.operand, action) {
                (Operand::Param { name }, Some(ai)) => {
                    self.params.insert((ai, name.clone()));
                    continue;
                }
                (
                    Operand::Attr {
                        arc_variable,
                        attribute,
                    },
                    Some(ai),
                ) => {
                    let mut arcs = ir.actions[ai].arc_variables.iter();
                    let arc = arcs.find(|v| &v.name == arc_variable);
                    (arc.expect("a checked model").ty, attribute)
                }
                (Operand::Own { attribute }, _) => (own, attribute),
                _ => continue,
            };
            let ty = ir.types[ty].name.clone();
            self.attrs.insert((ty, attribute.clone()));
        }
    }

    fn formula(&mut self, ir: &Ir, f: &Formula) {
        match f {
            Formula::Not(a) => self.formula(ir, a),
            Formula::And(a, b) | Formula::Or(a, b) | Formula::Implies(a, b) => {
                self.formula(ir, a);
                self.formula(ir, b);
            }
            Formula::Quant { body, .. } => self.formula(ir, body),
            Formula::InState { .. } => {}
            Formula::Cmp { left, right, .. } => {
                for t in left.iter().chain(right) {
                    if let FOperand::Attr { ty, attribute, .. } = &t.operand {
                        let ty = ir.types[*ty].name.clone();
                        self.attrs.insert((ty, attribute.clone()));
                    }
                }
            }
        }
    }
}

fn plain(value: &Value) -> Option<(i128, u8)> {
    let (mut n, mut scale) = match value {
        Value::Bool(yes) => (i128::from(*yes), 0),
        _ => parse_decimal(value.as_str()?)?,
    };
    while scale > 0 && n % 10 == 0 {
        (n, scale) = (n / 10, scale - 1);
    }
    Some((n, scale))
}

enum Choice<'a> {
    Objects(&'a ArcVariableIr, Vec<ObjectSet>),
    Value(&'a ParamIr, Vec<Value>),
}

enum For<'a> {
    Caller,
    Message(&'a ReceiverIr, &'a Message),
    Deadline(&'a str),
    Itself,
}

struct Taken {
    action: usize,
    attempt: Attempt,
    after: ExecutionState,
    accepted: bool,
    rule: Option<String>,
}

enum How {
    Wait(i64, Until),
    Step {
        by: By,
        message: Option<usize>,
        early: Option<Faster>,
        taken: Box<Taken>,
    },
}

struct World<'a> {
    ir: &'a Ir,
    read: Read,
    limits: &'a SearchLimits,
    checker: Checker<'a>,
    tried: Cell<usize>,
    clock: Clock,
    ranked: BTreeSet<usize>,
    chosen: BTreeSet<usize>,
}

impl<'a> World<'a> {
    fn new(ir: &'a Ir, limits: &'a SearchLimits, checker: Checker<'a>, clock: Clock) -> World<'a> {
        let timed = |ty: &usize| {
            ir.types[*ty]
                .states
                .iter()
                .any(|s| !s.on_leave_by.is_empty())
        };
        let chosen = ir.actions.iter().filter(|a| a.spontaneous);
        let chosen = chosen.flat_map(|a| a.arc_variables.iter().filter(|v| !v.created));
        let chosen: BTreeSet<usize> = chosen.map(|v| v.ty).collect();
        World {
            ir,
            read: Read::of(ir),
            limits,
            checker,
            tried: Cell::new(0),
            clock,
            ranked: (0..ir.types.len())
                .filter(timed)
                .chain(chosen.iter().copied())
                .collect(),
            chosen,
        }
    }

    /// What tells one state of the search from another. An attribute that no rule reads counts only as being there, or
    /// for an object that the engine chooses by its last change as having a value that a step gives it once more.
    fn key(&self, node: &Node) -> String {
        let st = &node.state;
        let mut text = format!("{} {}", node.now - START, node.own_turn);
        for (id, o) in &st.objects {
            text += &format!("{id:?}");
            let ty = self.ir.type_index(&o.object_type).expect("a type of it");
            for (name, value) in &o.attributes {
                let points = self.ir.types[ty].times.iter();
                let mut points = points.filter(|t| t.kind == TimeKind::Timestamp);
                let attribute = (o.object_type.clone(), name.clone());
                let given = || {
                    let given = self.read.given.get(&attribute)?;
                    plain(value).filter(|v| self.chosen.contains(&ty) && given.contains(v))
                };
                if points.any(|t| t.name == *name) || self.read.attrs.contains(&attribute) {
                    text += &format!(" {name}={value}");
                } else if let Some(given) = given() {
                    text += &format!(" {name}={given:?}");
                } else {
                    text += &format!(" {name}");
                }
            }
        }
        for m in &node.messages {
            text += &format!("{} {:?} {:?}", m.channel, m.fields, m.due);
        }
        if !node.born.is_empty() {
            let open = node.held.iter().filter(|(_, s, _)| !self.ended(*s));
            let open: BTreeSet<&String> = open.map(|h| &h.0).collect();
            for order in [&node.born, &node.changed] {
                let order: Vec<&String> = order.iter().filter(|id| open.contains(id)).collect();
                text += &format!("{order:?}");
            }
        }
        format!("{:?}{text}", st.marking)
    }

    fn ended(&self, (ty, state): State) -> bool {
        self.ir.types[ty].terminal.contains(&state)
    }

    fn spent(&self) -> bool {
        self.tried.get() >= self.limits.attempts
    }

    fn count(&self, st: &ExecutionState, ty: usize) -> usize {
        let name = &self.ir.types[ty].name;
        let objects = st.objects.values();
        objects.filter(|o| o.object_type == *name).count()
    }

    /// The names of the objects, and those in references and messages, whether there is such an object or not.
    fn known(&self, node: &Node) -> BTreeSet<String> {
        let texts = |o: &conform_core::contracts::ObjectRecord| {
            let texts = o.attributes.values().filter_map(|v| v.as_str());
            texts.map(str::to_owned).collect::<Vec<_>>()
        };
        let objects = node.state.objects.iter();
        let mut known: BTreeSet<String> = objects
            .flat_map(|(id, o)| [vec![object_name(id).to_owned()], texts(o)].concat())
            .collect();
        known.extend(
            node.messages
                .iter()
                .flat_map(|m| m.fields.values().cloned()),
        );
        known
    }

    fn fresh(&self, node: &Node, ty: usize) -> impl Iterator<Item = String> {
        let known = self.known(node);
        let most = known.len() + 2 * self.limits.objects + needs_of(self.ir);
        let names = names(self.ir, ty, most).into_iter();
        names.filter(move |name| !known.contains(name))
    }

    /// Every binding and set of values worth trying for action `ai`, one at a time: there can be far more than fit
    /// in memory. `None` stands for one that cannot be. Where the engine chooses, they come in its order.
    fn attempts(
        &self,
        ai: usize,
        node: &Node,
        by: &For,
    ) -> Result<impl Iterator<Item = Option<Attempt>> + 'a, String> {
        let (ir, st) = (self.ir, &node.state);
        let action = &ir.actions[ai];
        let taken = match by {
            For::Message(r, m) => Some((*r, *m)),
            _ => None,
        };
        let called = matches!(by, For::Caller);
        let mut choices: Vec<Choice> = vec![];
        let mut used: BTreeMap<usize, usize> = BTreeMap::new();
        for (i, arc) in action.arc_variables.iter().enumerate() {
            if arc.select.is_some() {
                continue;
            }
            let ty = &ir.types[arc.ty].name;
            let carried = taken.and_then(|(r, m)| {
                let (_, field) = r.arcs.iter().find(|(arc, _)| *arc == i)?;
                Some(m.fields.get(field))
            });
            let (min, max) = (arc.min as usize, arc.max as usize);
            // A token with several objects has them of other types too.
            let of_type = |id: &&String| st.objects.get(*id).is_some_and(|o| o.object_type == *ty);
            let held: BTreeSet<&String> = if !arc.created && arc.inputs.is_empty() {
                st.objects.keys().filter(of_type).collect()
            } else {
                let from = arc.inputs.iter().map(|&s| ir.place_id(arc.ty, s));
                let from = from.filter_map(|place| st.marking.get(&place));
                from.flatten().filter(of_type).collect()
            };
            let one = |id: &String| [id.clone()].into_iter().collect::<ObjectSet>();
            let sets = if arc.whole_place {
                vec![held.into_iter().cloned().collect()]
            } else if let Some(id) = carried {
                let id = id.map(|name| object_id(ty, name));
                let fits = id.filter(|id| st.objects.contains_key(id) != arc.created);
                fits.iter().map(one).collect()
            } else if arc.created && (arc.supplied_by.is_none() || matches!(by, For::Itself)) {
                // The engine makes the fewest, unless a caller says how many. It has no limit: what goes over that
                // of the search is left out when the step is chosen.
                let max = match called {
                    true => max.min(self.limits.objects.saturating_sub(self.count(st, arc.ty))),
                    false => min,
                };
                let used = used.entry(arc.ty).or_default();
                let new: Vec<String> = self.fresh(node, arc.ty).skip(*used).take(max).collect();
                *used += max;
                let new: Vec<String> = new.iter().map(|name| object_id(ty, name)).collect();
                (min..=max)
                    .map(|n| new[..n].iter().cloned().collect())
                    .collect()
            } else if arc.created && called {
                let all = names(ir, arc.ty, self.limits.objects).into_iter();
                let mut free: Vec<String> = all
                    .map(|name| object_id(ty, &name))
                    .filter(|id| !st.objects.contains_key(id))
                    .collect();
                let same = |v: &&ArcVariableIr| v.created && v.ty == arc.ty;
                let several = action.arc_variables.iter().filter(same).count() > 1;
                let known = self.known(node);
                let waited = |id: &String| known.contains(object_name(id));
                if several {
                    subsets(&free, min, max)?
                } else if free.iter().any(waited) {
                    // Something names an object that is not there yet: this one, or another.
                    let (mut named, other): (Vec<String>, _) = free.into_iter().partition(waited);
                    named.extend(other.into_iter().take(max));
                    subsets(&named, min, max)?
                } else {
                    // Names that nothing uses are alike, so taking the first ones loses no run.
                    free.truncate(max);
                    (min..=free.len())
                        .map(|n| free[..n].iter().cloned().collect())
                        .collect()
                }
            } else if called {
                let held: Vec<String> = held.into_iter().cloned().collect();
                subsets(&held, min, max).map_err(|e| format!("{}: {e}", action.name))?
            } else {
                match by {
                    For::Deadline(id) if of_type(&&(*id).to_owned()) => {
                        vec![one(&(*id).to_owned())]
                    }
                    // Another object of the token: only the one that is there fits.
                    For::Deadline(_) => held.into_iter().map(one).collect(),
                    For::Itself => {
                        let waits = node.changed.iter().filter(|id| held.contains(id));
                        waits.map(one).collect()
                    }
                    _ => (min == 0).then(ObjectSet::default).into_iter().collect(),
                }
            };
            choices.push(Choice::Objects(arc, sets));
        }
        let named_by = |p: &ParamIr| {
            let supplied = |a: &&ArcVariableIr| !a.created || a.supplied_by.is_some();
            let mut arcs = action.arc_variables.iter().filter(supplied);
            arcs.find(|a| a.field == p.name)
        };
        let ids: Vec<(&ParamIr, &ArcVariableIr)> = (action.params.iter())
            .filter_map(|p| Some((p, named_by(p)?)))
            .collect();
        for p in action.params.iter().filter(|p| named_by(p).is_none()) {
            let decimal = |n: i128| json!(format_decimal(n, p.scale));
            let values: Vec<Value> = if let Some((r, m)) = taken {
                let mapped = r.map.iter().find(|(name, _)| name == &p.name);
                match mapped {
                    Some((_, e)) if p.reference.is_some() => {
                        let field = e.terms.first().map(|t| &t.operand);
                        let id = match field {
                            Some(Operand::Param { name }) => m.fields.get(name),
                            _ => None,
                        };
                        id.map(|id| json!(id)).into_iter().collect()
                    }
                    Some((_, e)) => {
                        let fields = m.fields.iter().map(|(k, v)| (k.clone(), json!(v)));
                        let n = self.checker.eval_message(&fields.collect(), e);
                        let value = |n| match p.boolean {
                            true => json!(n != 0),
                            false => decimal(n),
                        };
                        n.ok().map(value).into_iter().collect()
                    }
                    // The engine reads a field the channel leaves out as protobuf does.
                    None if p.boolean => vec![json!(false)],
                    None if p.reference.is_some() => vec![],
                    None => vec![decimal(0)],
                }
            } else if let Some(ty) = p.reference {
                let names = names(ir, ty, self.limits.objects);
                names.iter().map(|id| json!(id)).collect()
            } else if p.boolean {
                vec![json!(false), json!(true)]
            } else {
                numbers(action, p).into_iter().map(decimal).collect()
            };
            // Every value of a field that no rule reads gives the same runs.
            let one = taken.is_none()
                && p.reference.is_none()
                && !self.read.params.contains(&(ai, p.name.clone()));
            let values = values.into_iter().take(if one { 1 } else { usize::MAX });
            choices.push(Choice::Value(p, values.collect()));
        }
        // The checker reads times as whole milliseconds (the engine converts `60s` and RFC 3339 text).
        // shortcut: one value for each time field; try more when that hides an order of deadlines.
        let times = action.time_params.iter().map(|p| {
            let ms = match p.kind {
                TimeKind::Duration => self.clock.duration,
                TimeKind::Timestamp => node.now + 1 + self.clock.duration,
            };
            (p.name.clone(), json!(ms.to_string()))
        });
        let times: BTreeMap<String, Value> = times.collect();
        let sizes = choices.iter().map(|c| match c {
            Choice::Objects(_, sets) => sets.len() as u128,
            Choice::Value(_, values) => values.len() as u128,
        });
        let all = sizes.fold(1, u128::saturating_mul);
        let has_select = action.arc_variables.iter().any(|a| a.select.is_some());
        let state_snap = has_select.then(|| st.clone());
        let attempt = move |mut n: u128| {
            let (mut bindings, mut data) = (Bindings::new(), times.clone());
            let mut digit = |size: usize| {
                let d = (n % size as u128) as usize;
                n /= size as u128;
                d
            };
            for choice in choices.iter().rev() {
                match choice {
                    Choice::Objects(arc, sets) => {
                        bindings.insert(arc.name.clone(), sets[digit(sets.len())].clone());
                    }
                    Choice::Value(p, values) => {
                        data.insert(p.name.clone(), values[digit(values.len())].clone());
                    }
                }
            }
            for (p, arc) in &ids {
                let id = bindings[&arc.name].iter().next()?;
                data.insert(p.name.clone(), json!(object_name(id)));
            }
            if let Some(st) = state_snap.as_ref() {
                for (ri, arc) in action.arc_variables.iter().enumerate() {
                    let Some(sel) = &arc.select else {
                        continue;
                    };
                    let ty = &ir.types[arc.ty].name;
                    let corr_inputs: Vec<_> = action
                        .vectors
                        .iter()
                        .filter(|v| v.input && ir.places[v.place].correlation)
                        .filter_map(|v| {
                            let pos = v.variables.iter().position(|&x| x == ri)?;
                            let keys: Vec<(usize, String)> = v
                                .variables
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| *i != pos)
                                .filter_map(|(i, &other)| {
                                    let id = bindings
                                        .get(&action.arc_variables[other].name)?
                                        .iter()
                                        .next()?
                                        .clone();
                                    Some((i, id))
                                })
                                .collect();
                            Some((ir.places[v.place].name.as_str(), pos, keys))
                        })
                        .collect();
                    let mut matched: BTreeSet<String> = if !arc.inputs.is_empty() {
                        arc.inputs
                            .iter()
                            .filter_map(|&s| st.marking.get(&ir.place_id(arc.ty, s)))
                            .flatten()
                            .filter(|id| st.objects.get(*id).is_some_and(|o| o.object_type == *ty))
                            .cloned()
                            .collect()
                    } else if let Some((place, pos, keys)) = corr_inputs.first() {
                        st.marking
                            .get(*place)
                            .into_iter()
                            .flat_map(conform_core::contracts::Tokens::tokens)
                            .filter(|tok| {
                                keys.iter()
                                    .all(|(i, key)| tok.get(*i).is_some_and(|x| x == key))
                            })
                            .filter_map(|tok| tok.get(*pos).cloned())
                            .collect()
                    } else {
                        BTreeSet::new()
                    };
                    for (place, pos, keys) in &corr_inputs {
                        let held = st.marking.get(*place);
                        matched.retain(|id| {
                            let mut tok = vec![String::new(); keys.len() + 1];
                            tok[*pos] = id.clone();
                            for (i, key) in keys {
                                tok[*i] = key.clone();
                            }
                            held.is_some_and(|h| h.has(&tok))
                        });
                    }
                    if let Some(filter) = &sel.filter {
                        let target = match filter.value.terms.first().map(|t| &t.operand) {
                            Some(Operand::Param { name }) => {
                                data.get(name).and_then(Value::as_str).map(str::to_owned)
                            }
                            Some(Operand::Id { arc_variable }) => bindings
                                .get(arc_variable)
                                .and_then(|s| s.iter().next())
                                .map(|id| object_name(id).to_owned()),
                            Some(Operand::Attr {
                                arc_variable,
                                attribute,
                            }) => bindings
                                .get(arc_variable)
                                .and_then(|s| s.iter().next())
                                .and_then(|id| st.objects.get(id))
                                .and_then(|rec| rec.attributes.get(attribute))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            _ => None,
                        };
                        match target {
                            Some(target) => matched.retain(|id| {
                                st.objects
                                    .get(id)
                                    .and_then(|rec| rec.attributes.get(&filter.attribute))
                                    .and_then(Value::as_str)
                                    == Some(target.as_str())
                            }),
                            None => matched.clear(),
                        }
                    }
                    bindings.insert(arc.name.clone(), matched.into_iter().collect());
                }
            }
            Some((bindings, data))
        };
        Ok((0..all).map(attempt))
    }

    fn fire(&self, node: &Node, action: usize, attempt: Attempt) -> Option<Taken> {
        let (bindings, data) = &attempt;
        let mut after = node.state.clone();
        let meta = EventMeta {
            time: Some(conform_core::time::format_timestamp(node.now + 1)),
            attributes: data.clone(),
            ..Default::default()
        };
        let name = &self.ir.actions[action].name;
        let rule = match self.checker.fire(&mut after, name, bindings, &meta) {
            Ok(_) => None,
            Err(v) if v.kind == "invariant_violated" => Some(v.message),
            Err(_) => return None,
        };
        let accepted = rule.is_none();
        after.events.clear();
        Some(Taken {
            action,
            attempt,
            after,
            accepted,
            rule,
        })
    }

    fn first(&self, action: usize, node: &Node, by: &For) -> Result<Option<Taken>, String> {
        for attempt in self.attempts(action, node, by)? {
            if self.spent() {
                break;
            }
            self.tried.set(self.tried.get() + 1);
            let taken = attempt.and_then(|attempt| self.fire(node, action, attempt));
            if taken.is_some() {
                return Ok(taken);
            }
        }
        Ok(None)
    }

    fn receive(&self, node: &Node) -> Result<Option<(usize, Taken)>, String> {
        for (i, m) in node.messages.iter().enumerate() {
            let is_due = m.due.is_some_and(|due| due <= node.now);
            let receivers = &self.ir.channels[m.channel].receivers;
            for r in in_turn(receivers, |r| r.late, is_due) {
                if let Some(taken) = self.first(r.to, node, &For::Message(r, m))? {
                    return Ok(Some((i, taken)));
                }
            }
        }
        Ok(None)
    }

    fn deadlines<'n>(&self, node: &'n Node) -> Vec<(i128, usize, &'n str, State)> {
        let timed = |s: &State| !self.ir.types[s.0].states[s.1].on_leave_by.is_empty();
        let held = node.held.iter().filter(|(_, s, _)| timed(s));
        let mut all: Vec<_> = held
            .filter_map(|(id, s, _)| {
                let due = self.checker.leave_by(&node.state, id).ok()??;
                let born = node.born.iter().position(|b| b == id)?;
                Some((due, born, id.as_str(), *s))
            })
            .collect();
        all.sort();
        all
    }

    fn tick(&self, node: &Node) -> Result<Option<Taken>, String> {
        let due = self.deadlines(node).into_iter();
        for (_, _, id, (ty, state)) in due.take_while(|d| d.0 <= i128::from(node.now)) {
            for &a in &self.ir.types[ty].states[state].on_leave_by {
                let taken = self.first(a, node, &For::Deadline(id))?;
                if taken.is_some() {
                    return Ok(taken);
                }
            }
        }
        for a in (0..self.ir.actions.len()).filter(|&a| self.ir.actions[a].spontaneous) {
            let taken = self.first(a, node, &For::Itself)?;
            if taken.is_some() {
                return Ok(taken);
            }
        }
        Ok(None)
    }

    fn dues(&self, node: &Node) -> Vec<(i64, Result<String, usize>)> {
        let objects = self.deadlines(node).into_iter();
        let objects = objects.filter_map(|d| Some((i64::try_from(d.0).ok()?, Ok(d.2.to_owned()))));
        let messages = node.messages.iter().enumerate();
        let messages =
            messages.filter_map(|(i, m)| Some((m.due.filter(|d| *d > node.now)?, Err(i))));
        let mut all: Vec<_> = objects.chain(messages).collect();
        all.sort_by_key(|d| d.0);
        all
    }

    /// A timestamp is one timestamp plus or minus durations. When just one side
    /// reads the firing time, evaluating it at the epoch gives its offset.
    /// Wait until immediately before equality and at equality to try both
    /// the boundary and the following millisecond on the next firing.
    fn guard_times(&self, node: &Node) -> BTreeMap<i64, Until> {
        let mut points = BTreeMap::new();
        let reads_clock = |e: &Expr| e.terms.iter().any(|t| t.operand == Operand::EventTime);
        for (ai, action) in self.ir.actions.iter().enumerate() {
            let bounds: Vec<_> = action
                .guards
                .iter()
                .filter_map(|g| match (reads_clock(&g.left), reads_clock(&g.right)) {
                    (true, false) => Some((&g.left, &g.right)),
                    (false, true) => Some((&g.right, &g.left)),
                    _ => None,
                })
                .collect();
            if bounds.is_empty() {
                continue;
            }
            let Ok(attempts) = self.attempts(ai, node, &For::Caller) else {
                continue;
            };
            for (bindings, data) in attempts.take(self.limits.attempts).flatten() {
                let eval = |expr| {
                    self.checker
                        .eval_at(
                            &node.state,
                            &action.name,
                            &bindings,
                            &data,
                            Some("1970-01-01T00:00:00Z"),
                            expr,
                        )
                        .ok()
                };
                for &(offset, end) in &bounds {
                    let (Some(end), Some(offset)) = (eval(end), eval(offset)) else {
                        continue;
                    };
                    let Some(at) = end.checked_sub(offset).and_then(|n| i64::try_from(n).ok())
                    else {
                        continue;
                    };
                    if at > node.now && at < i64::MAX {
                        let delay = (at - node.now) / self.clock.times;
                        if at - 1 > node.now {
                            points.insert(
                                at - 1,
                                Until::Guard {
                                    delay,
                                    at_equality: true,
                                },
                            );
                        }
                        points.entry(at).or_insert(Until::Guard {
                            delay,
                            at_equality: false,
                        });
                    }
                }
            }
        }
        points
    }

    fn close(&self, node: &Node, dues: &[(i64, Result<String, usize>)]) -> Option<usize> {
        let next = dues.iter().position(|d| d.0 > node.now)?;
        self.clock.close(node.now, dues[next].0).then_some(next)
    }

    /// The times until which nothing may happen. When the engine is `idle` that is the next deadline, and before it
    /// the times at which a new deadline would come a while before or after one that is there already. Else only a
    /// deadline that is close.
    // shortcut: a deadline that depends on two waits of callers can still have an order that no run shows; go on from
    // the differences of durations when a model needs it.
    fn waits(&self, node: &Node, idle: bool) -> BTreeMap<i64, Until> {
        let (clock, dues) = (&self.clock, self.dues(node));
        let mut out = BTreeMap::new();
        if let Some(next) = self.close(node, &dues) {
            for (point, boundary) in self.guard_times(node) {
                if point < dues[next].0 {
                    out.insert(point, boundary);
                }
            }
            out.insert(dues[next].0, Until::Due(next));
            return out;
        }
        if !idle {
            return out;
        }
        let ahead = dues.iter().enumerate().filter(|(_, d)| d.0 > node.now);
        let next_due = ahead.clone().map(|(_, d)| d.0).next();
        for (point, boundary) in self.guard_times(node) {
            if next_due.is_none_or(|due| point < due) {
                out.entry(point).or_insert(boundary);
            }
        }
        for (i, (due, _)) in ahead.clone() {
            for ms in &clock.ahead {
                let [before, after] = clock.around(due - ms);
                let ms = ms / clock.times;
                out.entry(before).or_insert(Until::Before(i, ms));
                out.entry(after).or_insert(Until::After(i, ms));
            }
        }
        let next = ahead.map(|(i, d)| (d.0, i)).next();
        out.retain(|time, _| *time > node.now && next.is_none_or(|next| *time < next.0));
        out.extend(next.map(|(due, i)| (due, Until::Due(i))));
        out
    }

    fn sent(&self, before: &Node, taken: &Taken) -> Vec<Message> {
        let (ir, action) = (self.ir, &self.ir.actions[taken.action]);
        let (bindings, data) = &taken.attempt;
        let mut out = vec![];
        let object = |arc: &usize| bindings[&action.arc_variables[*arc].name].iter().next();
        for emit in &action.emits {
            let id = |source: &IdSource| match source {
                IdSource::Arc(arc) => object(arc).map(|id| object_name(id).to_owned()),
                IdSource::Attr { arc, attribute } => {
                    let record = before.state.objects.get(object(arc)?)?;
                    Some(record.attributes.get(attribute)?.as_str()?.to_owned())
                }
                IdSource::Param(name) => Some(data.get(name)?.as_str()?.to_owned()),
            };
            let number = |e| {
                let n = (self.checker).eval(&before.state, &action.name, bindings, data, e);
                n.ok()
            };
            let ids = emit.ids.iter().map(|(f, s)| (f, id(s)));
            let numbers = emit
                .set
                .iter()
                .map(|(f, e)| (f, number(e).map(|n| n.to_string())));
            let fields: BTreeMap<&String, String> = ids
                .chain(numbers)
                .filter_map(|(f, v)| Some((f, v?)))
                .collect();
            for (channel, c) in ir.channels.iter().enumerate() {
                if c.message == emit.message {
                    let read = c.fields().into_iter().map(str::to_owned);
                    let fields = read
                        .filter_map(|f| fields.get(&f).cloned().map(|v| (f, v)))
                        .collect();
                    out.push(Message {
                        channel,
                        fields,
                        due: c.leave_after_ms.map(|ms| before.now + 1 + ms.max(0)),
                    });
                }
            }
        }
        out
    }
}

fn needs_of(ir: &Ir) -> usize {
    (0..ir.actions.len())
        .map(|a| needs(&ir.actions[a]))
        .max()
        .unwrap_or(0)
}

pub fn search(ir: &Ir, limits: &SearchLimits) -> Result<Search, String> {
    algebra::search(ir, limits)
}

pub fn search_each(
    ir: &Ir,
    limits: &SearchLimits,
    each: &mut dyn FnMut(&Firing),
) -> Result<Search, String> {
    run(ir, limits, Seen::default(), each)
}

struct Graph<'a> {
    world: &'a World<'a>,
    /// The state of an object of a type in a place.
    places: HashMap<(String, usize), State>,
    nodes: Vec<Node>,
    known: HashMap<String, usize>,
    first: VecDeque<usize>,
    seen: Seen,
    reached: BTreeSet<State>,
    broken: Option<Broken>,
}

impl Graph<'_> {
    fn held(&self, st: &ExecutionState) -> Vec<(String, State, End)> {
        let at = st.marking.iter();
        let at = at.flat_map(|(p, ids)| ids.iter().map(move |id| (p, id)));
        let end = |s: State| match self.world.ended(s) {
            true => End::Yes,
            false => End::No,
        };
        at.filter_map(|(p, id)| {
            let ty = self.world.ir.type_index(&st.objects.get(id)?.object_type)?;
            let s = *self.places.get(&(p.clone(), ty))?;
            Some((id.clone(), s, end(s)))
        })
        .collect()
    }

    fn state_of(&self, st: &ExecutionState, id: &str) -> Option<String> {
        let ty = &st.objects.get(id)?.object_type;
        self.world.ir.state_in(st, id, ty)
    }

    fn broken_by(&self, taken: &Taken) -> Option<String> {
        let ir = self.world.ir;
        if let Some((inv, id)) = broken_invariant(ir, &taken.after) {
            return Some(format!(
                "invariant {:?} fails for {} {:?}",
                inv.name,
                ir.types[inv.ty].name,
                object_name(&id)
            ));
        }
        None
    }

    fn step(&self, taken: &Taken, message: Option<&Message>) -> Step {
        let ir = self.world.ir;
        let action = &ir.actions[taken.action];
        let (bindings, data) = &taken.attempt;
        let objects: BTreeSet<&String> = bindings.values().flatten().collect();
        Step {
            action: action.name.clone(),
            objects: bindings
                .iter()
                .filter(|(_, set)| !set.is_empty())
                .map(|(arc, set)| {
                    let names = set.iter().map(|id| object_name(id).to_owned());
                    (arc.clone(), names.collect())
                })
                .collect(),
            values: action
                .params
                .iter()
                .filter(|p| action.arc_variables.iter().all(|a| a.field != p.name))
                .filter_map(|p| Some((p.name.clone(), data.get(&p.name)?.clone())))
                .collect(),
            message: message.map(|m| ir.channels[m.channel].message.clone()),
            states: objects
                .into_iter()
                .filter(|_| taken.accepted)
                .filter_map(|id| {
                    Some((object_name(id).to_owned(), self.state_of(&taken.after, id)?))
                })
                .collect(),
        }
    }

    fn orders(&self, before: &Node, taken: &Taken) -> (Vec<String>, Vec<String>) {
        let ir = self.world.ir;
        let (mut born, mut changed) = (before.born.clone(), before.changed.clone());
        let arcs = ir.actions[taken.action].arc_variables.iter();
        let arcs = arcs.filter(|v| self.world.ranked.contains(&v.ty));
        let mut now: Vec<&String> = vec![];
        for v in arcs {
            for id in &taken.attempt.0[&v.name] {
                if v.created {
                    born.push(id.clone());
                }
                let record = |st: &ExecutionState| {
                    let attributes = st.objects.get(id).map(|o| o.attributes.clone());
                    (attributes, self.state_of(st, id))
                };
                if self.world.chosen.contains(&v.ty)
                    && record(&before.state) != record(&taken.after)
                {
                    now.push(id);
                }
            }
        }
        now.sort_by_key(|id| born.iter().position(|b| b == *id));
        changed.retain(|id| !now.contains(&id));
        changed.extend(now.into_iter().cloned());
        (born, changed)
    }

    fn arrive(
        &mut self,
        at: usize,
        how: How,
        each: &mut dyn FnMut(&Firing),
    ) -> Result<bool, String> {
        let (world, ir) = (self.world, self.world.ir);
        let before = &self.nodes[at];
        let mut messages = before.messages.clone();
        let (mut born, mut changed) = (before.born.clone(), before.changed.clone());
        let (mut step, mut data) = (None, BTreeMap::new());
        let (mut by, mut early, mut until) = (By::Wait, None, None);
        let mut now = before.now + 1;
        let mut state = match how {
            How::Wait(time, what) => {
                (now, until) = (time, Some(what));
                before.state.clone()
            }
            How::Step {
                by: who,
                message,
                early: faster,
                taken,
            } => {
                (by, early) = (who, faster);
                if taken.accepted {
                    self.seen.taken.insert(taken.action);
                }
                let before = &self.nodes[at];
                let told = self.step(&taken, message.map(|m| &messages[m]));
                if let Some(rule) = (taken.rule.clone()).or_else(|| self.broken_by(&taken)) {
                    let mut steps = vec![told];
                    let mut from = Some(at);
                    while let Some(i) = from {
                        steps.extend(self.nodes[i].step.clone());
                        from = self.nodes[i].parent;
                    }
                    steps.reverse();
                    self.broken = Some(Broken {
                        rule,
                        steps,
                        shortest: true,
                    });
                    return Ok(false);
                }
                if let Some(m) = message {
                    messages.remove(m);
                }
                messages.extend(world.sent(before, &taken));
                let in_flight = |c: usize| messages.iter().filter(|m| m.channel == c).count();
                let over = |ty| world.count(&taken.after, ty) > world.limits.objects;
                let arcs = ir.actions[taken.action].arc_variables.iter();
                if (0..ir.channels.len()).any(|c| in_flight(c) > world.limits.messages)
                    || arcs.filter(|v| v.created).any(|v| over(v.ty))
                {
                    return Ok(true);
                }
                if !world.ranked.is_empty() {
                    (born, changed) = self.orders(before, &taken);
                }
                step = Some(told);
                data = taken.attempt.1;
                taken.after
            }
        };
        let held = self.held(&state);
        let objects = held.iter().map(|(id, s, _)| (id, *s));
        // Canonicalization preserves order but can stretch a single tick into two.
        // Normalize the prospective firing time itself when equality matters.
        let tick = i64::from(matches!(
            until,
            Some(Until::Guard {
                at_equality: true,
                ..
            })
        ));
        now += tick;
        world
            .clock
            .settle(&mut now, &mut state, objects, &mut messages);
        now -= tick;
        let mut node = Node {
            held,
            state,
            messages,
            now,
            own_turn: false,
            born,
            changed,
            parent: Some(at),
            step,
            depth: self.nodes[at].depth + 1,
            back: vec![],
        };
        if by == By::Receive || by != By::Tick && self.nodes[at].own_turn {
            node.own_turn = world.tick(&node)?.is_some();
            if world.spent() {
                return Ok(false);
            }
        }
        let step = node.step.clone();
        let to = match self.known.entry(world.key(&node)) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(_) if self.nodes.len() == world.limits.states => return Ok(false),
            Entry::Vacant(e) => {
                self.reached.extend(node.held.iter().map(|(_, s, _)| *s));
                self.seen
                    .reached
                    .extend(node.held.iter().map(|(_, s, _)| *s));
                let ended = node.held.iter().filter(|(_, _, end)| *end == End::Yes);
                self.seen.ways.extend(ended.map(|(_, s, _)| *s));
                self.first.push_back(self.nodes.len());
                self.nodes.push(node);
                *e.insert(self.nodes.len() - 1)
            }
        };
        each(&Firing {
            by,
            step: step.as_ref(),
            data: &data,
            early,
            until,
            from: at,
            to,
            after: &self.nodes[to].state,
            messages: &self.nodes[to].messages,
            world,
            node: &self.nodes[to],
        });
        if to != at && !self.nodes[to].back.contains(&(at, early)) {
            self.nodes[to].back.push((at, early));
            ends(&mut self.nodes, (at, early), to, &mut self.seen);
        }
        Ok(true)
    }

    fn steps(
        &mut self,
        at: usize,
        calls: &[usize],
        each: &mut dyn FnMut(&Firing),
    ) -> Result<bool, String> {
        let world = self.world;
        let received = world.receive(&self.nodes[at])?;
        let ticked = world.tick(&self.nodes[at])?;
        // It may not have come to the step that the engine would take.
        if world.spent() {
            return Ok(false);
        }
        let of_message = received.map(|(m, taken)| (By::Receive, Some(m), taken));
        let of_tick = ticked.map(|taken| (By::Tick, None, taken));
        let by_itself: Vec<_> = of_message.into_iter().chain(of_tick).collect();
        let first = by_itself.first().map(|(_, _, taken)| taken.action);
        let node = &self.nodes[at];
        let dues = world.dues(node);
        let close = world.close(node, &dues).map(|next| match &dues[next].1 {
            Ok(id) => {
                let object = node.held.iter().find(|(other, ..)| other == id);
                Than::Object(object.expect("it has a deadline").1)
            }
            Err(message) => Than::Message(node.messages[*message].channel),
        });
        for &a in calls {
            for attempt in world.attempts(a, &self.nodes[at], &For::Caller)? {
                if world.spent() {
                    return Ok(false);
                }
                world.tried.set(world.tried.get() + 1);
                let taken = attempt.and_then(|attempt| world.fire(&self.nodes[at], a, attempt));
                let Some(taken) = taken else { continue };
                let how = How::Step {
                    by: By::Call,
                    message: None,
                    early: (first.map(Than::Engine).or(close)).map(|than| Faster { step: a, than }),
                    taken: Box::new(taken),
                };
                if !self.arrive(at, how, each)? {
                    return Ok(false);
                }
            }
        }
        // With both, the one of them whose turn it is.
        let turn = by_itself.get(1).map(|own| match self.nodes[at].own_turn {
            true => (By::Tick, own.2.action),
            false => (By::Receive, by_itself[0].2.action),
        });
        for (by, message, taken) in by_itself {
            let step = taken.action;
            let other = turn.filter(|turn| turn.0 != by);
            let than = close.or(other.map(|turn| Than::Turn(turn.1)));
            let how = How::Step {
                by,
                message,
                early: than.map(|than| Faster { step, than }),
                taken: Box::new(taken),
            };
            if !self.arrive(at, how, each)? {
                return Ok(false);
            }
        }
        for (time, until) in world.waits(&self.nodes[at], first.is_none()) {
            if !self.arrive(at, How::Wait(time, until), each)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn run(
    ir: &Ir,
    limits: &SearchLimits,
    seen: Seen,
    each: &mut dyn FnMut(&Firing),
) -> Result<Search, String> {
    let (ir, times, unit) = &with_room(ir)?;
    let model = conform_proto::lower::lower(ir);
    let shown_id = |id: &str| object_name(id).to_owned();
    let checker = Checker::new(&model)
        .map_err(|e| e.to_string())?
        .with_names(&shown_id);
    let mut calls: BTreeSet<usize> = ir.roots().iter().flat_map(|&m| ir.exposed(m)).collect();
    if ir.modules.is_empty() {
        let called = |&a: &usize| ir.receiver(a).is_none() && !ir.is_internal(a);
        calls = (0..ir.actions.len()).filter(called).collect();
    }
    let calls: Vec<usize> = calls.into_iter().collect();
    let world = World::new(ir, limits, checker, Clock::of(ir, *times, *unit));
    let start = Node {
        state: world.checker.initial_state(),
        messages: vec![],
        now: START,
        own_turn: false,
        born: vec![],
        changed: vec![],
        parent: None,
        step: None,
        depth: 0,
        held: vec![],
        back: vec![],
    };
    let mut graph = Graph {
        world: &world,
        places: all_states(ir)
            .map(|(ty, s)| ((ir.place_id(ty, s), ty), (ty, s)))
            .collect(),
        known: HashMap::from([(world.key(&start), 0)]),
        nodes: vec![start],
        first: VecDeque::from([0]),
        seen,
        reached: BTreeSet::new(),
        broken: None,
    };
    let (mut complete, mut cut) = (true, None);
    let mut depth = 0;
    while let Some(at) = graph.first.pop_front() {
        depth = graph.nodes[at].depth;
        if !graph.steps(at, &calls, each)? {
            complete = false;
            cut = graph.broken.is_none().then_some(limits.objects);
            break;
        }
    }

    let Graph {
        nodes,
        seen,
        reached,
        broken,
        ..
    } = graph;
    let (mut never_taken, mut never_reached) = (vec![], vec![]);
    if complete {
        let never = (0..ir.actions.len()).filter(|a| !seen.taken.contains(a));
        never_taken = never.map(|a| ir.actions[a].name.clone()).collect();
        let never = all_states(ir).filter(|&(ty, state)| !reached.contains(&(ty, state)));
        never_reached = never.map(|s| label(ir, s)).collect();
    }
    let mut values: Vec<(i128, u8)> = vec![];
    for (ai, action) in ir.actions.iter().enumerate() {
        let free = |p: &&ParamIr| !p.boolean && p.reference.is_none() && !ir.is_mapped(ai, &p.name);
        let read = |p: &&ParamIr| world.read.params.contains(&(ai, p.name.clone()));
        for p in action.params.iter().filter(free).filter(read) {
            values.extend(numbers(action, p).into_iter().map(|n| (n, p.scale)));
        }
    }
    Ok(Search {
        complete,
        objects: limits.objects,
        messages: (!ir.channels.is_empty()).then_some(limits.messages),
        numbers: in_order(values),
        states: nodes.len(),
        tried: world.tried.get(),
        steps: depth,
        broken,
        never_taken,
        never_reached,
        objects_for_ways: limits.objects,
        cut,
        seen,
    })
}

fn in_order(numbers: Vec<(i128, u8)>) -> Vec<String> {
    let wide = numbers.iter().map(|n| n.1).max().unwrap_or(0);
    let at_wide = numbers
        .into_iter()
        .map(|(n, scale)| n * 10i128.pow(u32::from(wide - scale)));
    let sorted: BTreeSet<i128> = at_wide.collect();
    let text = sorted.into_iter().map(|n| format_decimal(n, wide));
    text.map(|t| match t.contains('.') {
        true => t.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => t,
    })
    .collect()
}
