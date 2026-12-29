//! Resolved intermediate representation.

use crate::diag::Span;
use conform_core::contracts::ExecutionState;
pub use conform_core::contracts::{CmpOp, Expr, Operand, Term, TimeKind, UpdateOp};

#[derive(Clone, Debug)]
pub struct Ir {
    pub domain: String,
    pub span: Span,
    pub types: Vec<TypeIr>,
    /// None as read from a model: conform-lean writes the pairs of a shared place as relations.
    pub relations: Vec<RelationIr>,
    pub actions: Vec<ActionIr>,
    pub invariants: Vec<InvariantIr>,
    /// The invariants that are proved, over states and attributes. They refuse nothing at run time (docs/model.md).
    pub model_invariants: Vec<ModelInvariantIr>,
    pub modules: Vec<ModuleIr>,
    pub channels: Vec<ChannelIr>,
    /// The places whose tokens are vectors of ids. An object in such a token has the place as its state
    /// ([`StateIr::place`]); which objects are in it together, only the arcs of [`ActionIr::vectors`] say.
    pub places: Vec<PlaceIr>,
}

#[derive(Clone, Debug)]
pub struct PlaceIr {
    pub name: String,
    /// The composite it belongs to.
    pub package: String,
    /// The place type: the object types of the ids, in their order.
    pub types: Vec<usize>,
    pub variables: Vec<String>,
    /// Correlation place: tokens are pairs of ids that do not replace their objects' own states.
    pub correlation: bool,
    pub span: Span,
}

/// An arc between an action and a place of [`Ir::places`].
#[derive(Clone, Debug)]
pub struct VectorArcIr {
    pub input: bool,
    pub place: usize,
    pub variables: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleKind {
    Leaf,
    Composite,
}

#[derive(Clone, Debug)]
pub struct ModuleIr {
    pub package: String,
    pub kind: ModuleKind,
    pub children: Vec<usize>,
    pub types: Vec<usize>,
    pub actions: Vec<usize>,
    /// Composite: its public commands, declared by `forward` or implicit (a child's command
    /// that no channel of the composite delivers to). Empty for a leaf.
    pub commands: Vec<CommandIr>,
    pub outputs: Vec<OutputIr>,
}

/// A public command of a module: the same call as the leaf action it ends at. No transition of its
/// own.
#[derive(Clone, Debug)]
pub struct CommandIr {
    pub id: String,
    pub rpc: String,
    pub request: String,
    pub response: String,
    pub action: usize,
}

impl CommandIr {
    pub fn name(&self) -> &str {
        self.rpc.rsplit('.').next().unwrap_or(&self.rpc)
    }
}

#[derive(Clone, Debug)]
pub struct OutputIr {
    pub message: String,
    pub from: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EmitIr {
    pub message: String,
    pub set: Vec<(String, Expr)>,
    pub ids: Vec<(String, IdSource)>,
    pub plain: Vec<(String, Plain)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdSource {
    Arc(usize),
    Attr { arc: usize, attribute: String },
    Param(String),
}

#[derive(Clone, Debug)]
pub enum Plain {
    Request(String),
    Text(String),
    Attr { arc: String, attribute: String },
}

/// A channel of a composite: messages of `message` (sent by the actions whose `emits` name it)
/// delivered to any one of its receivers. It holds the messages in flight, one place in the net per
/// channel, however many receivers. Republished outputs are followed to the leaf message that is emitted.
#[derive(Clone, Debug)]
pub struct ChannelIr {
    pub module: usize,
    pub message: String,
    pub receivers: Vec<ReceiverIr>,
    /// The deadline, in milliseconds after the time of the firing that sent the message: from then on the
    /// `late` receivers may take it too. Set exactly when there are some.
    pub leave_after_ms: Option<i64>,
}

impl ChannelIr {
    pub fn last_resort(&self) -> impl Iterator<Item = &ReceiverIr> {
        let late = self.leave_after_ms.is_some();
        self.receivers.iter().filter(move |r| r.late == late)
    }

    pub fn fields(&self) -> Vec<&str> {
        let mut fields: Vec<&str> = self
            .receivers
            .iter()
            .flat_map(|r| {
                let mapped =
                    r.map
                        .iter()
                        .flat_map(|(_, e)| &e.terms)
                        .filter_map(|t| match &t.operand {
                            Operand::Param { name } => Some(name.as_str()),
                            _ => None,
                        });
                mapped.chain(r.arcs.iter().map(|(_, f)| f.as_str()))
            })
            .collect();
        fields.sort();
        fields.dedup();
        fields
    }

    /// `<package of the declaring composite>/<message>-><receiving actions, comma-separated>`: unique,
    /// because an rpc is wired by one channel. Names the
    /// channel in the `incoming` and `received` tables.
    pub fn name(&self, ir: &Ir) -> String {
        let to: Vec<&str> = self
            .receivers
            .iter()
            .map(|r| ir.actions[r.to].name.as_str())
            .collect();
        let short = self.message.rsplit('.').next().unwrap_or(&self.message);
        format!(
            "{}/{short}->{}",
            ir.modules[self.module].package,
            to.join(",")
        )
    }
}

#[derive(Clone, Debug)]
pub struct ReceiverIr {
    pub to: usize,
    pub map: Vec<(String, Expr)>,
    pub arcs: Vec<(usize, String)>,
    pub late: bool,
}

/// `invariant name on Type: <formula>` that is not a plain comparison of the object's own
/// attributes. Variable 0 is the object under test (`self`); each quantifier binds the next.
#[derive(Clone, Debug)]
pub struct ModelInvariantIr {
    pub name: String,
    pub module: Option<usize>,
    pub ty: usize,
    pub formula: Formula,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Formula {
    Not(Box<Formula>),
    And(Box<Formula>, Box<Formula>),
    Or(Box<Formula>, Box<Formula>),
    Implies(Box<Formula>, Box<Formula>),
    /// Over the objects in a pair with another one: only conform-lean writes it, as for [`Ir::relations`].
    Quant {
        all: bool,
        var: usize,
        source: PathIr,
        body: Box<Formula>,
    },
    InState {
        var: usize,
        ty: usize,
        state: usize,
    },
    Cmp {
        left: Vec<FTerm>,
        op: CmpOp,
        right: Vec<FTerm>,
    },
}

#[derive(Clone, Debug)]
pub struct PathIr {
    pub var: usize,
    pub steps: Vec<PathStep>,
    pub end_ty: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathStep {
    Relation { relation: usize, inverse: bool },
}

#[derive(Clone, Debug)]
pub struct FTerm {
    pub negative: bool,
    pub operand: FOperand,
}

#[derive(Clone, Debug)]
pub enum FOperand {
    Const(String),
    Attr {
        var: usize,
        ty: usize,
        attribute: String,
    },
}

#[derive(Clone, Debug)]
pub struct AttrIr {
    pub name: String,
    pub scale: u8,
    pub boolean: bool,
    pub reference: Option<usize>,
    pub span: Span,
}

/// A `google.protobuf.Timestamp` or `Duration` field, an attribute of an object or a parameter of an
/// action. Guards and deadlines use whole milliseconds.
#[derive(Clone, Debug)]
pub struct TimeIr {
    pub name: String,
    pub kind: TimeKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ParamIr {
    pub name: String,
    pub scale: u8,
    pub boolean: bool,
    pub reference: Option<usize>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct GuardIr {
    pub left: Expr,
    pub op: CmpOp,
    pub right: Expr,
    /// Only time comparisons have duration constants scaled by the search clock.
    pub time: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct UpdateIr {
    pub arc_variable: usize,
    pub attribute: String,
    pub op: UpdateOp,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct InvariantIr {
    pub name: String,
    pub ty: usize,
    pub left: Expr,
    pub op: CmpOp,
    pub right: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StateIr {
    pub name: String,
    pub span: Span,
    pub leave_by: Option<Expr>,
    pub on_leave_by: Vec<usize>,
    /// Index in [`Ir::places`], when the object is in a token with others. Such states are the last of their type.
    pub place: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct TypeIr {
    pub name: String,
    pub span: Span,
    pub states: Vec<StateIr>,
    pub terminal: Vec<usize>,
    pub attrs: Vec<AttrIr>,
    pub times: Vec<TimeIr>,
    pub message: Option<String>,
    pub terminal_spans: Vec<Span>,
}

impl TypeIr {
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|a| a.name == name) || self.times.iter().any(|a| a.name == name)
    }

    pub fn attr_names(&self) -> impl Iterator<Item = &str> {
        let times = self.times.iter().map(|a| a.name.as_str());
        self.attrs.iter().map(|a| a.name.as_str()).chain(times)
    }
}

/// Pairs of objects in a shared place. An object is in one at most unless `correlation` is true.
#[derive(Clone, Debug)]
pub struct RelationIr {
    pub name: String,
    pub source: usize,
    pub target: usize,
    pub correlation: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectFilterIr {
    pub attribute: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectIr {
    pub filter: Option<SelectFilterIr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ArcVariableIr {
    pub whole_place: bool,
    pub select: Option<SelectIr>,
    pub name: String,
    pub field: String,
    pub ty: usize,
    pub min: u32,
    pub max: u32,
    pub created: bool,
    pub supplied_by: Option<String>,
    /// The other object of a pair, for a step that the clock takes: only conform-lean writes it.
    pub bind: Option<BindIr>,
    pub inputs: Vec<usize>,
    /// Produced state. `None` on an existing-object arc: the arc preserves each object's own state
    /// (see [`ArcVariableIr::preserves`]).
    pub output: Option<usize>,
    pub span: Span,
    pub output_span: Option<Span>,
}

impl ArcVariableIr {
    /// True for a state-preserving arc: each bound object is put back into the input state it was
    /// taken from. Its `inputs` are alternatives, never states produced together.
    pub fn preserves(&self) -> bool {
        !self.created && self.output.is_none() && !self.inputs.is_empty()
    }

    /// True if the arc takes an object of type `ty` out of the terminal state `from`.
    pub fn leaves_terminal(&self, ty: &TypeIr, from: usize) -> bool {
        ty.terminal.contains(&from) && self.output.is_some_and(|to| to != from)
    }

    /// True if the arc makes an object of type `ty` in a terminal state, though the type has others.
    pub fn created_at_an_end(&self, ty: &TypeIr) -> bool {
        self.created
            && self.output.is_some_and(|to| ty.terminal.contains(&to))
            && ty.terminal.len() != ty.states.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindIr {
    pub from: usize,
    pub relation: usize,
    pub inverse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Link,
    Unlink,
}

#[derive(Clone, Debug)]
pub struct RelOpIr {
    pub kind: OpKind,
    pub relation: usize,
    pub from_arc_variable: usize,
    pub to_arc_variable: usize,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct RequireIr {
    pub relation: usize,
    pub owner_arc_variable: usize,
    pub member_arc_variable: usize,
    pub span: Span,
}

#[derive(Clone)]
pub struct ActionIr {
    pub name: String,
    pub activity: String,
    pub span: Span,
    pub arc_variables: Vec<ArcVariableIr>,
    /// These two only conform-lean writes, as for [`Ir::relations`].
    pub ops: Vec<RelOpIr>,
    pub requires: Vec<RequireIr>,
    pub params: Vec<ParamIr>,
    pub time_params: Vec<TimeIr>,
    pub request: Option<String>,
    pub result: Option<String>,
    pub guards: Vec<GuardIr>,
    pub updates: Vec<UpdateIr>,
    pub time_updates: Vec<UpdateIr>,
    pub emits: Vec<EmitIr>,
    pub spontaneous: bool,
    pub vectors: Vec<VectorArcIr>,
}

// As for `TypeIr`: an action that is not spontaneous prints what it did before the option existed.
impl std::fmt::Debug for ActionIr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut d = f.debug_struct("ActionIr");
        d.field("name", &self.name)
            .field("activity", &self.activity)
            .field("span", &self.span)
            .field("arc_variables", &self.arc_variables)
            .field("ops", &self.ops)
            .field("requires", &self.requires)
            .field("params", &self.params)
            .field("time_params", &self.time_params)
            .field("request", &self.request)
            .field("result", &self.result)
            .field("guards", &self.guards)
            .field("updates", &self.updates)
            .field("time_updates", &self.time_updates)
            .field("emits", &self.emits);
        if self.spontaneous {
            d.field("spontaneous", &self.spontaneous);
        }
        if !self.vectors.is_empty() {
            d.field("vectors", &self.vectors);
        }
        d.finish()
    }
}

impl Ir {
    /// The state of the object `id` of the type `ty`.
    pub fn state_in(&self, st: &ExecutionState, id: &str, ty: &str) -> Option<String> {
        let t = self.type_index(ty)?;
        let states = &self.types[t].states;
        let held = |s: &usize| {
            let place = st.marking.get(&self.place_id(t, *s));
            place.is_some_and(|m| m.contains(id))
        };
        Some(states[(0..states.len()).find(held)?].name.clone())
    }

    pub(crate) fn action_leaf(&self, action: usize) -> &str {
        &self
            .modules
            .iter()
            .find(|m| m.actions.contains(&action))
            .expect("every action belongs to a leaf")
            .package
    }

    pub fn roots(&self) -> Vec<usize> {
        (0..self.modules.len())
            .filter(|i| self.modules.iter().all(|m| !m.children.contains(i)))
            .collect()
    }

    pub fn subtree_modules(&self, module: usize) -> Vec<usize> {
        let mut out = vec![module];
        let mut i = 0;
        while i < out.len() {
            for &c in &self.modules[out[i]].children {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
            i += 1;
        }
        out
    }

    /// The net of the subtree at `module`, as a model of its own (verifying `module` alone). It has
    /// the subtree's types and relations, the actions its clients call (`exposed`) and those a
    /// channel declared inside the subtree delivers to, and those channels. Channels from outside
    /// do not exist, so a wired rpc of the subtree fires from the environment only if it is exposed.
    pub fn subtree(&self, module: usize) -> Ir {
        let mods = self.subtree_modules(module);
        let exposed = self.exposed(module);
        let channels: Vec<&ChannelIr> = self
            .channels
            .iter()
            .filter(|c| mods.contains(&c.module))
            .collect();
        let owned: Vec<bool> = (0..self.types.len())
            .map(|t| mods.iter().any(|&m| self.modules[m].types.contains(&t)))
            .collect();
        // A type that a kept reference or request points at stays as only a pool of ids: nothing in the run
        // creates it (its other attributes are dropped below).
        let mut keep_ty = owned.clone();
        for t in (0..self.types.len()).filter(|&t| owned[t]) {
            for r in self.types[t].attrs.iter().filter_map(|a| a.reference) {
                keep_ty[r] = true;
            }
        }
        let inside = |p: &PlaceIr| mods.iter().any(|&m| self.modules[m].package == p.package);
        let keep_place: Vec<bool> = self.places.iter().map(inside).collect();
        for (p, &keep) in self.places.iter().zip(&keep_place) {
            if keep {
                for &t in &p.types {
                    keep_ty[t] = true;
                }
            }
        }
        let keep_act: Vec<bool> = (0..self.actions.len())
            .map(|a| {
                exposed.contains(&a)
                    || self.actions[a].spontaneous
                        && mods.iter().any(|&m| self.modules[m].actions.contains(&a))
                    || channels
                        .iter()
                        .any(|c| c.receivers.iter().any(|r| r.to == a))
                    || (0..self.types.len()).any(|t| {
                        owned[t]
                            && self.types[t]
                                .states
                                .iter()
                                .filter(|s| s.place.is_none_or(|p| keep_place[p]))
                                .any(|s| s.on_leave_by.contains(&a))
                    })
            })
            .collect();
        for p in (0..self.actions.len())
            .filter(|&a| keep_act[a])
            .flat_map(|a| &self.actions[a].params)
        {
            if let Some(r) = p.reference {
                keep_ty[r] = true;
            }
        }
        let keep_rel: Vec<bool> = self.relations.iter().map(|r| owned[r.source]).collect();
        // What is left out gets no index, so that nothing else can stand for it.
        let remap = |keep: &[bool]| -> Vec<usize> {
            let mut kept = 0..;
            keep.iter()
                .map(|&k| if k { kept.next() } else { None }.unwrap_or(usize::MAX))
                .collect()
        };
        let (ty, act, rel) = (remap(&keep_ty), remap(&keep_act), remap(&keep_rel));
        let pick = |v: &[usize]| -> Vec<usize> {
            v.iter()
                .filter(|&&i| keep_act[i])
                .map(|&i| act[i])
                .collect()
        };
        let mi = |m: usize| mods.iter().position(|&x| x == m).expect("in subtree");
        let mut out = self.clone();
        out.types = filtered(&self.types, &keep_ty);
        for (t, ty_old) in out
            .types
            .iter_mut()
            .zip((0..self.types.len()).filter(|&t| keep_ty[t]))
        {
            if !owned[ty_old] {
                t.attrs.clear();
                for s in &mut t.states {
                    s.on_leave_by.clear();
                }
            } else {
                for s in &mut t.states {
                    s.on_leave_by = pick(&s.on_leave_by);
                }
            }
            for a in &mut t.attrs {
                a.reference = a.reference.map(|r| ty[r]);
            }
        }
        out.relations = filtered(&self.relations, &keep_rel);
        for r in &mut out.relations {
            (r.source, r.target) = (ty[r.source], ty[r.target]);
        }
        // A place belongs to a composite. Below it, no step reaches the state that stands for it.
        let new_place = remap(&keep_place);
        out.places = filtered(&self.places, &keep_place);
        for t in out.places.iter_mut().flat_map(|p| &mut p.types) {
            *t = ty[*t];
        }
        for t in &mut out.types {
            t.states.retain(|s| s.place.is_none_or(|p| keep_place[p]));
            for p in t.states.iter_mut().filter_map(|s| s.place.as_mut()) {
                *p = new_place[*p];
            }
        }
        out.actions = filtered(&self.actions, &keep_act);
        for v in out.actions.iter_mut().flat_map(|a| &mut a.vectors) {
            v.place = new_place[v.place];
        }
        for a in &mut out.actions {
            a.map_indices(&ty, &rel);
        }
        out.invariants = self
            .invariants
            .iter()
            .filter(|i| owned[i.ty])
            .cloned()
            .map(|mut i| {
                i.ty = ty[i.ty];
                i
            })
            .collect();
        // A property of a composite is part of the run when the composite is in the subtree; a
        // composite above it, or beside it, is not verified here.
        out.model_invariants = self
            .model_invariants
            .iter()
            .filter(|i| i.module.map_or(owned[i.ty], |m| mods.contains(&m)))
            .cloned()
            .map(|mut i| {
                i.module = i.module.map(mi);
                i.ty = ty[i.ty];
                i.formula.map_indices(&ty, &rel);
                i
            })
            .collect();
        out.modules = mods
            .iter()
            .map(|&m| {
                let mut m = self.modules[m].clone();
                m.children = m.children.iter().map(|&c| mi(c)).collect();
                m.types = m.types.iter().map(|&t| ty[t]).collect();
                m.actions = pick(&m.actions);
                m.commands.retain(|c| keep_act[c.action]);
                for c in &mut m.commands {
                    c.action = act[c.action];
                }
                m
            })
            .collect();
        out.channels = channels
            .into_iter()
            .cloned()
            .map(|mut c| {
                c.module = mi(c.module);
                for r in &mut c.receivers {
                    r.to = act[r.to];
                }
                c
            })
            .collect();
        out
    }

    pub fn is_mapped(&self, action: usize, name: &str) -> bool {
        self.receiver(action)
            .is_some_and(|(_, r)| r.map.iter().any(|(p, _)| p == name))
    }

    pub fn receiver(&self, action: usize) -> Option<(&ChannelIr, &ReceiverIr)> {
        self.channels
            .iter()
            .find_map(|c| c.receivers.iter().find(|r| r.to == action).map(|r| (c, r)))
    }

    pub fn is_timeout(&self, action: usize) -> bool {
        self.due_variable(action).is_some()
    }

    /// The object of a step of the clock whose deadline it is.
    pub fn due_variable(&self, action: usize) -> Option<usize> {
        let due = |r: &ArcVariableIr| {
            let mut states = r.inputs.iter().map(|&s| &self.types[r.ty].states[s]);
            r.bind.is_none() && states.any(|s| s.on_leave_by.contains(&action))
        };
        self.actions[action].arc_variables.iter().position(due)
    }

    pub fn is_internal(&self, action: usize) -> bool {
        self.actions[action].spontaneous || self.is_timeout(action)
    }

    pub fn exposed(&self, module: usize) -> Vec<usize> {
        let m = &self.modules[module];
        match m.kind {
            ModuleKind::Leaf => m
                .actions
                .iter()
                .copied()
                .filter(|&a| !self.is_internal(a))
                .collect(),
            ModuleKind::Composite => m.commands.iter().map(|c| c.action).collect(),
        }
    }
    pub fn uses_quantities(&self) -> bool {
        !self.invariants.is_empty()
            || self.types.iter().any(|t| !t.attrs.is_empty())
            || self
                .actions
                .iter()
                .any(|a| !a.params.is_empty() || !a.guards.is_empty() || !a.updates.is_empty())
    }
    pub fn place_id(&self, ty: usize, state: usize) -> String {
        if let Some(p) = self.types[ty].states[state].place {
            return self.places[p].name.clone();
        }
        place_id(&self.types[ty].name, &self.types[ty].states[state].name)
    }
    /// Why a part of Conform that looks at one object at a time cannot take this model.
    // shortcut: a migration cannot carry such tokens over; needed before a live model has them.
    pub fn no_vectors(&self, part: &str) -> Result<(), String> {
        match self.places.first() {
            Some(p) => Err(format!(
                "{part} cannot take a place whose tokens hold several objects yet, such as {}",
                p.name
            )),
            None => Ok(()),
        }
    }
    pub fn type_index(&self, name: &str) -> Option<usize> {
        self.types.iter().position(|t| t.name == name)
    }
}

pub fn place_id(ty: &str, state: &str) -> String {
    let mut s = ty.to_string();
    for seg in state.split('_').filter(|x| !x.is_empty()) {
        let mut cs = seg.chars();
        if let Some(f) = cs.next() {
            s.extend(f.to_uppercase());
            s.push_str(cs.as_str());
        }
    }
    s
}

fn filtered<T: Clone>(v: &[T], keep: &[bool]) -> Vec<T> {
    v.iter()
        .zip(keep)
        .filter(|(_, &k)| k)
        .map(|(x, _)| x.clone())
        .collect()
}

impl ActionIr {
    pub fn param_names(&self) -> impl Iterator<Item = &str> {
        let times = self.time_params.iter().map(|p| p.name.as_str());
        self.params.iter().map(|p| p.name.as_str()).chain(times)
    }

    fn map_indices(&mut self, ty: &[usize], rel: &[usize]) {
        for r in &mut self.arc_variables {
            r.ty = ty[r.ty];
            if let Some(b) = &mut r.bind {
                b.relation = rel[b.relation];
            }
        }
        for o in &mut self.ops {
            o.relation = rel[o.relation];
        }
        for r in &mut self.requires {
            r.relation = rel[r.relation];
        }
        for p in &mut self.params {
            p.reference = p.reference.map(|r| ty[r]);
        }
    }
}

impl Formula {
    fn map_indices(&mut self, ty: &[usize], rel: &[usize]) {
        let path = |p: &mut PathIr| {
            p.end_ty = ty[p.end_ty];
            for s in &mut p.steps {
                match s {
                    PathStep::Relation { relation, .. } => *relation = rel[*relation],
                }
            }
        };
        match self {
            Formula::Not(a) => a.map_indices(ty, rel),
            Formula::And(a, b) | Formula::Or(a, b) | Formula::Implies(a, b) => {
                a.map_indices(ty, rel);
                b.map_indices(ty, rel);
            }
            Formula::Quant { source, body, .. } => {
                path(source);
                body.map_indices(ty, rel);
            }
            Formula::InState { ty: t, .. } => *t = ty[*t],
            Formula::Cmp { left, right, .. } => {
                for term in left.iter_mut().chain(right) {
                    if let FOperand::Attr { ty: end, .. } = &mut term.operand {
                        *end = ty[*end];
                    }
                }
            }
        }
    }
}
