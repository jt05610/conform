//! Structural checks of a composed model, leaf by leaf.
//!
//! Each leaf is an open net: its own places (the states of the types it owns and its untouched
//! relations), the channel places its actions send to or take from (its boundary), and its own
//! transitions. Leaves touch each other only through channel places. Two checks build on that:
//!
//! - [`flux_report`]: which actions lie on a transition invariant, and whether every channel can
//!   be fed and drained (balanced) or fills up, starves, or is never used.
//! - [`compositional_soundness`]: the leaf graph (DAG or cyclic), each leaf's lifecycle (every
//!   state that is reached can still end; states never reached and actions that never fire are
//!   named, and are no fault), and each channel's contract.
//!
//! Which actions fire, which states objects get to and from which they can end is what the search
//! saw ([`Search::seen`]). The net is that of [`crate::structural`], which drops guards and values.

use crate::runner::{Search, Than};
use crate::structural::{simplex, MarkingEq, Net, NotDecided, OVERFLOW};
use crate::ways::{into, label, lacked, moves, way, within_reach, State};
use conform_proto::ir::{ChannelIr, IdSource, Ir, ModuleKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const SIPHON_STEPS: usize = 100_000;
const NO_CHANNEL_PLACE: NotDecided = NotDecided("a channel has no place in the net");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UncoveredKind {
    LifecycleBoundary,
    StructuralLeak,
    NeverFires,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncoveredAction {
    pub action: String,
    pub classification: UncoveredKind,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelFluxStatus {
    Balanced,
    Accumulating,
    Unreachable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelFluxReport {
    pub channel: String,
    pub message: String,
    pub source_leaves: Vec<String>,
    pub target_leaf: String,
    pub producers: Vec<String>,
    pub consumers: Vec<String>,
    pub status: ChannelFluxStatus,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FluxReport {
    pub ok: bool,
    pub covered_actions: Vec<String>,
    pub uncovered_actions: Vec<UncoveredAction>,
    pub channels: Vec<ChannelFluxReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyKind {
    AcyclicDag { order: Vec<String> },
    Cyclic { cycles: Vec<Vec<String>> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafSoundness {
    pub leaf: String,
    pub ok: bool,
    pub unreachable_states: Vec<String>,
    pub stuck_states: Vec<String>,
    pub dead_actions: Vec<String>,
    pub dead_because: Vec<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSoundness {
    pub channel: String,
    pub message: String,
    pub source_leaves: Vec<String>,
    pub target_leaf: String,
    pub ok: bool,
    pub producer_reachable: bool,
    pub consumer_reachable: bool,
    pub references: Vec<String>,
    pub unmarked_siphon: Vec<String>,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositionalSoundness {
    pub ok: bool,
    pub topology: TopologyKind,
    pub leaves: Vec<LeafSoundness>,
    pub channels: Vec<ChannelSoundness>,
    pub issues: Vec<String>,
    pub undecided: Vec<String>,
    pub uncovered: Vec<String>,
    /// An action that no run took, when there is one: then the flux of the channels rests on too few actions, and what
    /// it finds wrong is no fault for sure.
    pub unseen: Option<String>,
}

pub fn flux_report(ir: &Ir, search: &Search) -> Result<FluxReport, NotDecided> {
    Net::from_ir(ir)?.flux_report(ir, search)
}

impl Net {
    pub fn flux_report(&self, ir: &Ir, search: &Search) -> Result<FluxReport, NotDecided> {
        let net = self;
        let owners = Owners::of(ir);
        let (np, nt) = (net.places.len(), net.transitions.len());
        let happens = search.seen.taken.clone();
        let (placed, fired) = on_net(ir, net, search, &happens);
        let mut covered: BTreeSet<String> = BTreeSet::new();
        for x in net.transition_invariants()? {
            for (a, _) in net.fold_to_actions(&x) {
                covered.insert(a.to_owned());
            }
        }

        let mut channels = vec![];
        for c in &ir.channels {
            let name = c.name(ir);
            let cp = net
                .places
                .iter()
                .position(|p| *p == name)
                .ok_or(NO_CHANNEL_PLACE)?;
            let prods = producers(ir, &c.message);
            let takers = consumers(c);
            let prod = (0..nt).any(|t| net.post[cp][t] > 0 && fired[t]);
            let takes: Vec<usize> = (0..nt).filter(|&t| net.pre[cp][t] > 0).collect();
            let ready = takers.iter().any(|a| happens.contains(a));
            let (status, detail) = match (prod, ready) {
                (false, _) => (
                    ChannelFluxStatus::Unreachable,
                    match prods.is_empty() {
                        true => "no action sends the message".to_owned(),
                        false => format!(
                            "no run sends the message ({})",
                            names(ir, &prods).join(", ")
                        ),
                    },
                ),
                (true, false) => {
                    let blocked: BTreeSet<&str> = takes
                        .iter()
                        .flat_map(|&t| (0..np).filter(move |&p| p != cp && net.pre[p][t] > 0))
                        .filter(|&p| !placed[p])
                        .map(|p| net.places[p].as_str())
                        .collect();
                    (
                        ChannelFluxStatus::Accumulating,
                        match blocked.is_empty() {
                            true => "messages are sent but no run takes one".to_owned(),
                            false => format!(
                                "messages are sent but no run takes one: each receiver needs a place that never holds a token ({})",
                                blocked.into_iter().collect::<Vec<_>>().join(", ")
                            ),
                        },
                    )
                }
                (true, true) if drains(net, cp, &fired)? => (
                    ChannelFluxStatus::Balanced,
                    "a run sends messages, takes them and leaves the channel empty".to_owned(),
                ),
                (true, true) => (
                    ChannelFluxStatus::Accumulating,
                    "no run that takes a message can leave the channel empty without tokens from nowhere"
                        .to_owned(),
                ),
            };
            channels.push(ChannelFluxReport {
                channel: name,
                message: c.message.clone(),
                source_leaves: owners.leaf_names(&prods),
                target_leaf: owners.target_leaf(c),
                producers: names(ir, &prods),
                consumers: names(ir, &takers),
                status,
                detail,
            });
        }

        let mut covered_actions = vec![];
        let mut uncovered_actions = vec![];
        for (ai, a) in ir.actions.iter().enumerate() {
            if covered.contains(&a.name) {
                covered_actions.push(a.name.clone());
                continue;
            }
            let ts: Vec<usize> = (0..nt).filter(|&t| net.action_of(t) == a.name).collect();
            let unbalanced: Vec<&ChannelFluxReport> = channels
                .iter()
                .filter(|c| c.status != ChannelFluxStatus::Balanced)
                .filter(|c| a.emits.iter().any(|e| e.message == c.message))
                .collect();
            let (classification, detail) = if ts.is_empty() {
                (
                    UncoveredKind::LifecycleBoundary,
                    "has no transition in the net".to_owned(),
                )
            } else if !ts.iter().any(|&t| fired[t]) {
                let never: BTreeSet<&str> = ts
                    .iter()
                    .flat_map(|&t| (0..np).filter(move |&p| net.pre[p][t] > 0))
                    .filter(|&p| !placed[p])
                    .map(|p| net.places[p].as_str())
                    .collect();
                (
                    UncoveredKind::NeverFires,
                    match never.is_empty() {
                        true => "never fires: no run takes it".to_owned(),
                        false => format!(
                            "never fires: it takes from places that never hold a token ({})",
                            never.into_iter().collect::<Vec<_>>().join(", ")
                        ),
                    },
                )
            } else if !unbalanced.is_empty() {
                let what: Vec<String> = unbalanced
                    .iter()
                    .map(|c| format!("{} ({})", c.channel, status_word(c.status)))
                    .collect();
                (
                    UncoveredKind::StructuralLeak,
                    format!(
                        "sends onto a channel that is not balanced: {}",
                        what.join(", ")
                    ),
                )
            } else {
                (UncoveredKind::LifecycleBoundary, boundary_detail(ir, ai))
            };
            uncovered_actions.push(UncoveredAction {
                action: a.name.clone(),
                classification,
                detail,
            });
        }
        let ok = uncovered_actions
            .iter()
            .all(|u| u.classification != UncoveredKind::StructuralLeak)
            && channels
                .iter()
                .all(|c| c.status == ChannelFluxStatus::Balanced);
        Ok(FluxReport {
            ok,
            covered_actions,
            uncovered_actions,
            channels,
        })
    }
}

fn status_word(s: ChannelFluxStatus) -> &'static str {
    match s {
        ChannelFluxStatus::Balanced => "balanced",
        ChannelFluxStatus::Accumulating => "accumulating",
        ChannelFluxStatus::Unreachable => "unreachable",
    }
}

fn boundary_detail(ir: &Ir, ai: usize) -> String {
    let a = &ir.actions[ai];
    let mut why: Vec<String> = vec![];
    for v in &a.arc_variables {
        let ty = &ir.types[v.ty];
        if v.created {
            why.push(format!("creates {}", ty.name));
        } else if let Some(o) = v.output.filter(|o| ty.terminal.contains(o)) {
            why.push(format!("ends {} in {}", ty.name, ty.states[o].name));
        }
    }
    if let Some((c, _)) = ir.receiver(ai) {
        why.push(format!("takes from {}", c.name(ir)));
    }
    for e in &a.emits {
        why.push(format!("sends {}", e.message));
    }
    if why.is_empty() {
        "a transition of a lifecycle that does not loop".to_owned()
    } else {
        why.join("; ")
    }
}

/// Whether some firing vector `x >= 0` of the transitions that can fire takes at least one
/// message from channel place `c`, changes `c` by zero, and leaves every other place at
/// `N·x >= 0` (from the empty marking it takes no token from nowhere). Exact rational simplex.
fn drains(net: &Net, c: usize, fired: &[bool]) -> Result<bool, NotDecided> {
    let inc = net.incidence();
    let ts: Vec<usize> = (0..net.transitions.len()).filter(|&t| fired[t]).collect();
    let rows: Vec<usize> = (0..net.places.len())
        .filter(|&p| p != c && ts.iter().any(|&t| inc[p][t] != 0))
        .collect();
    let nv = ts.len() + rows.len() + 1;
    let row = |f: &dyn Fn(usize) -> i128| -> Vec<i128> {
        let mut r = vec![0i128; nv];
        for (j, &t) in ts.iter().enumerate() {
            r[j] = f(t);
        }
        r
    };
    let (mut a, mut b) = (vec![], vec![]);
    for (k, &p) in rows.iter().enumerate() {
        let mut r = row(&|t| inc[p][t]);
        r[ts.len() + k] = -1;
        a.push(r);
        b.push(0);
    }
    a.push(row(&|t| inc[c][t]));
    b.push(0);
    let mut r = row(&|t| i128::from(net.pre[c][t]));
    r[nv - 1] = -1;
    a.push(r);
    b.push(1);
    match simplex(&a, &b).ok_or(OVERFLOW)? {
        MarkingEq::Solvable => Ok(true),
        MarkingEq::Unreachable { .. } => Ok(false),
    }
}

fn on_net(
    ir: &Ir,
    net: &Net,
    search: &Search,
    happens: &BTreeSet<usize>,
) -> (Vec<bool>, Vec<bool>) {
    let sent = |c: &&ChannelIr| {
        producers(ir, &c.message)
            .iter()
            .any(|a| happens.contains(a))
    };
    let states = search.seen.reached.iter();
    let mut held: BTreeSet<String> = states.map(|&(ty, s)| ir.place_id(ty, s)).collect();
    held.extend(ir.channels.iter().filter(sent).map(|c| c.name(ir)));
    let placed: Vec<bool> = net.places.iter().map(|p| held.contains(p)).collect();
    let (taken, happens): (BTreeSet<&str>, BTreeSet<&str>) = {
        let names =
            |of: &BTreeSet<usize>| of.iter().map(|&a| ir.actions[a].name.as_str()).collect();
        (names(&search.seen.taken), names(happens))
    };
    let fires = |t: usize| {
        let a = net.action_of(t);
        // One action has a transition for each state that it can take an object from.
        happens.contains(a)
            && (!taken.contains(a)
                || (0..net.places.len()).all(|p| net.pre[p][t] == 0 || placed[p]))
    };
    let fired = (0..net.transitions.len()).map(fires).collect();
    (placed, fired)
}

fn extent(search: &Search) -> String {
    let count = |n: usize| match n {
        1 => "1 object".to_owned(),
        _ => format!("{n} objects"),
    };
    let most = count(search.objects_for_ways);
    let cut = match search.cut {
        Some(n) if n == search.objects_for_ways => " and stopped at its limit".to_owned(),
        Some(n) => format!(" and stopped at its limit from {} on", count(n)),
        None => String::new(),
    };
    format!("The search had up to {most} of each type{cut}")
}

#[derive(Default)]
struct Ends {
    stuck: BTreeMap<State, String>,
    no_run: BTreeMap<State, String>,
    unseen: Vec<String>,
    uncovered: Vec<String>,
}

/// Which states have no way to an end. When all of `stuck`, `no_run` and `unseen` are empty, this holds of every state
/// that a run brings an object to: some run brings one and the same object from there to an end.
///
/// That is one object, in runs with a few objects. Another one in the same state can differ from it, so it can
/// still be stuck: by its values and guards, how many others there are, or which object a message
/// names. It says nothing of whether anybody takes the steps.
fn ends(ir: &Ir, search: &Search) -> Ends {
    let (seen, moves, extent) = (&search.seen, moves(ir), extent(search));
    let within_reach = within_reach(ir);
    let mut out = Ends::default();
    let states = |ty: usize| (0..ir.types[ty].states.len()).map(move |s| (ty, s));
    for at in (0..ir.types.len()).flat_map(states) {
        let (name, way) = (label(ir, at), way(ir, &moves, at));
        let ends = ir.types[at.0].terminal.contains(&at.1) || !way.is_empty();
        if !seen.reached.contains(&at) {
            let into: Vec<usize> = into(ir, at).into_iter().collect();
            match ends {
                _ if !within_reach.contains(&at) => {}
                true => out.uncovered.push(name),
                false => out.unseen.push(format!(
                    "no transitions lead from state {name} to a terminal state, and no object was seen to get there: it takes {}. {extent}",
                    names(ir, &into).join(" or ")
                )),
            }
        } else if !ends {
            out.stuck.insert(at, format!("from state {name} no object gets to an end: no transitions lead from there to a terminal state"));
        } else if let (Some(faster), false) = (seen.early.get(&at), seen.ways.contains(&at)) {
            let step = &ir.actions[faster.step].name;
            let deadline = |of: String| {
                (
                    "a transition was faster than a deadline",
                    format!("before {of}, which comes a moment later"),
                )
            };
            let (who, when) = match faster.than {
                Than::Engine(first) => {
                    let first = &ir.actions[first].name;
                    (
                        "a caller was faster than Conform",
                        format!("at a moment when Conform takes {first} by itself"),
                    )
                }
                Than::Turn(other) => {
                    let other = &ir.actions[other].name;
                    (
                        "messages and the transitions that Conform takes by itself did not take turns",
                        format!("at a moment when it is the turn of {other}"),
                    )
                }
                Than::Object(state) => deadline(format!("the deadline of {}", label(ir, state))),
                Than::Message(c) => deadline(format!(
                    "the deadline of a message in {}",
                    ir.channels[c].name(ir)
                )),
            };
            out.no_run.insert(at, format!(
                "from state {name} an object was seen to get to an end only when {who}: it needs {step} {when}. {extent}"
            ));
        } else if !seen.ways.contains(&at) {
            let never: Vec<usize> = way.difference(&seen.taken).copied().collect();
            let (steps, missing) = match never.is_empty() {
                true => (way.into_iter().collect(), "only other objects take"),
                false => (never, "no run takes"),
            };
            out.no_run.insert(at, format!(
                "from state {name} no object was seen to get to an end: it needs {}, which {missing}. {extent}",
                names(ir, &steps).join(" or ")
            ));
        }
    }
    out
}

fn producers(ir: &Ir, message: &str) -> Vec<usize> {
    (0..ir.actions.len())
        .filter(|&a| ir.actions[a].emits.iter().any(|e| e.message == message))
        .collect()
}

fn consumers(c: &ChannelIr) -> Vec<usize> {
    let mut out: Vec<usize> = vec![];
    for r in &c.receivers {
        if !out.contains(&r.to) {
            out.push(r.to);
        }
    }
    out
}

fn names(ir: &Ir, actions: &[usize]) -> Vec<String> {
    actions
        .iter()
        .map(|&a| ir.actions[a].name.clone())
        .collect()
}

struct Owners {
    names: Vec<String>,
    modules: Vec<Option<usize>>,
    of_type: Vec<Option<usize>>,
    of_action: Vec<Option<usize>>,
}

impl Owners {
    fn of(ir: &Ir) -> Owners {
        let mut o = Owners {
            names: vec![],
            modules: vec![],
            of_type: vec![None; ir.types.len()],
            of_action: vec![None; ir.actions.len()],
        };
        for (mi, m) in ir.modules.iter().enumerate() {
            if m.kind != ModuleKind::Leaf {
                continue;
            }
            let l = o.names.len();
            o.names.push(m.package.clone());
            o.modules.push(Some(mi));
            for &t in &m.types {
                o.of_type[t] = Some(l);
            }
            for &a in &m.actions {
                o.of_action[a] = Some(l);
            }
        }
        if o.names.is_empty() {
            o.names.push(ir.domain.clone());
            o.modules.push(None);
            o.of_type = vec![Some(0); ir.types.len()];
            o.of_action = vec![Some(0); ir.actions.len()];
        }
        o
    }

    fn leaves(&self, actions: &[usize]) -> Vec<usize> {
        let set: BTreeSet<usize> = actions.iter().filter_map(|&a| self.of_action[a]).collect();
        set.into_iter().collect()
    }

    fn leaf_names(&self, actions: &[usize]) -> Vec<String> {
        self.leaves(actions)
            .into_iter()
            .map(|l| self.names[l].clone())
            .collect()
    }

    fn target(&self, c: &ChannelIr) -> Option<usize> {
        c.receivers.first().and_then(|r| self.of_action[r.to])
    }

    fn target_leaf(&self, c: &ChannelIr) -> String {
        self.target(c)
            .map(|l| self.names[l].clone())
            .unwrap_or_default()
    }
}

pub fn compositional_soundness(
    ir: &Ir,
    search: &Search,
) -> Result<CompositionalSoundness, NotDecided> {
    let net = Net::from_ir(ir)?;
    let owners = Owners::of(ir);
    let (np, nt) = (net.places.len(), net.transitions.len());
    let nl = owners.names.len();
    let mut issues: Vec<String> = vec![];

    let mut path = vec![vec![false; nl]; nl];
    for c in &ir.channels {
        let from = owners.leaves(&producers(ir, &c.message));
        let to = owners.leaves(&consumers(c));
        for &u in &from {
            for &v in &to {
                path[u][v] = true;
            }
        }
    }
    for k in 0..nl {
        for u in 0..nl {
            if path[u][k] {
                let via = path[k].clone();
                for (x, y) in path[u].iter_mut().zip(via) {
                    *x |= y;
                }
            }
        }
    }
    let on_cycle: Vec<usize> = (0..nl).filter(|&u| path[u][u]).collect();
    let topology = if on_cycle.is_empty() {
        let mut order = vec![];
        let mut done = vec![false; nl];
        while order.len() < nl {
            let next = (0..nl)
                .find(|&v| !done[v] && (0..nl).all(|u| done[u] || u == v || !path[u][v]))
                .expect("a graph without cycles has a leaf with no unplaced predecessor");
            done[next] = true;
            order.push(owners.names[next].clone());
        }
        TopologyKind::AcyclicDag { order }
    } else {
        let mut cycles: Vec<Vec<String>> = vec![];
        let mut seen = vec![false; nl];
        for &u in &on_cycle {
            if seen[u] {
                continue;
            }
            let part: Vec<usize> = on_cycle
                .iter()
                .copied()
                .filter(|&v| v == u || path[u][v] && path[v][u])
                .collect();
            for &v in &part {
                seen[v] = true;
            }
            cycles.push(part.iter().map(|&v| owners.names[v].clone()).collect());
        }
        TopologyKind::Cyclic { cycles }
    };
    let cyclic = matches!(topology, TopologyKind::Cyclic { .. });

    let state_place: BTreeMap<String, usize> = net
        .places
        .iter()
        .enumerate()
        .map(|(i, p)| (p.clone(), i))
        .collect();
    let seen = &search.seen;
    let ends = ends(ir, search);
    issues.extend(ends.stuck.values().cloned());
    let mut undecided = [ends.no_run.values().cloned().collect(), ends.unseen].concat();
    let mut leaves = vec![];
    for (l, leaf) in owners.names.iter().enumerate() {
        let (mut unreachable_states, mut stuck_states) = (vec![], vec![]);
        for ty in (0..ir.types.len()).filter(|&t| owners.of_type[t] == Some(l)) {
            for s in 0..ir.types[ty].states.len() {
                if ends.stuck.contains_key(&(ty, s)) || ends.no_run.contains_key(&(ty, s)) {
                    stuck_states.push(label(ir, (ty, s)));
                } else if !seen.reached.contains(&(ty, s)) {
                    unreachable_states.push(label(ir, (ty, s)));
                }
            }
        }
        let dead = (0..ir.actions.len())
            .filter(|a| owners.of_action[*a] == Some(l) && !seen.taken.contains(a));
        let (dead_actions, dead_because) = dead
            .map(|a| &ir.actions[a])
            .map(|a| (a.name.clone(), lacked(ir, seen, a)))
            .unzip();
        leaves.push(LeafSoundness {
            leaf: leaf.clone(),
            ok: stuck_states.is_empty(),
            unreachable_states,
            stuck_states,
            dead_actions,
            dead_because,
        });
    }

    let happens = search.seen.taken.clone();
    let (_, fired) = on_net(ir, &net, search, &happens);
    let mut channels = vec![];
    for c in &ir.channels {
        let name = c.name(ir);
        let cp = *state_place.get(&name).ok_or(NO_CHANNEL_PLACE)?;
        let prods = producers(ir, &c.message);
        let target = owners.target(c);
        let producer_reachable = (0..nt).any(|t| net.post[cp][t] > 0 && fired[t]);
        let takers: Vec<usize> = (0..nt).filter(|&t| net.pre[cp][t] > 0).collect();
        let consumer_reachable = consumers(c).iter().any(|a| happens.contains(a));
        let mut own: Vec<String> = vec![];
        for (happens, actions, text) in [
            (producer_reachable, &prods, "no run sends the message"),
            (consumer_reachable, &consumers(c), "no run takes a message"),
        ] {
            if !happens {
                undecided.push(format!(
                    "channel {name}: {text}, which takes {}. {}",
                    names(ir, actions).join(" or "),
                    extent(search)
                ));
            }
        }
        // Ids it carries: their types must be owned upstream of (or by) the receiving leaf; in a
        // cyclic graph, by a leaf of the composite that declares the channel.
        let refs = carried_types(ir, c, &prods);
        let allowed: BTreeSet<usize> = if cyclic {
            ir.subtree_modules(c.module)
                .into_iter()
                .filter_map(|m| owners.modules.iter().position(|&x| x == Some(m)))
                .collect()
        } else {
            match target {
                Some(v) => (0..nl).filter(|&u| u == v || path[u][v]).collect(),
                None => BTreeSet::new(),
            }
        };
        for &ty in &refs {
            match owners.of_type[ty] {
                Some(o) if allowed.contains(&o) => {}
                Some(o) => own.push(format!(
                    "carries an id of {}, owned by leaf {}, which is not upstream of leaf {}",
                    ir.types[ty].name,
                    owners.names[o],
                    owners.target_leaf(c)
                )),
                None => own.push(format!(
                    "carries an id of {}, which no leaf owns",
                    ir.types[ty].name
                )),
            }
        }
        // An empty siphon among the channel and its receivers' inputs: never marked again. A channel through which
        // nothing is meant to go may have one.
        let mut within: BTreeSet<usize> = BTreeSet::from([cp]);
        for &t in &takers {
            within.extend((0..np).filter(|&p| net.pre[p][t] > 0));
        }
        let within: Vec<usize> = within.into_iter().collect();
        let in_use = !prods.is_empty();
        let siphons: Vec<Vec<usize>> = net
            .minimal_siphons(&within, SIPHON_STEPS)?
            .into_iter()
            .filter(|s| in_use && s.iter().all(|&p| net.m0[p] == 0))
            .collect();
        let mut bad: BTreeSet<usize> = BTreeSet::new();
        for s in siphons.iter().filter(|s| s.contains(&cp)) {
            bad.extend(s);
        }
        let blocks = |t: usize| -> Option<&Vec<usize>> {
            siphons
                .iter()
                .find(|s| s.iter().any(|&p| net.pre[p][t] > 0))
        };
        if !takers.is_empty() && takers.iter().all(|&t| blocks(t).is_some()) {
            for &t in &takers {
                bad.extend(blocks(t).into_iter().flatten());
            }
        }
        let unmarked_siphon: Vec<String> = bad.iter().map(|&p| net.places[p].clone()).collect();
        if !unmarked_siphon.is_empty() {
            own.push(format!(
                "an empty siphon {{{}}} holds the channel or blocks every receiver: those places never get a token",
                unmarked_siphon.join(", ")
            ));
        }
        for i in &own {
            issues.push(format!("channel {name}: {i}"));
        }
        let mut references: Vec<String> = refs.iter().map(|&t| ir.types[t].name.clone()).collect();
        references.sort();
        channels.push(ChannelSoundness {
            channel: name,
            message: c.message.clone(),
            source_leaves: owners.leaf_names(&prods),
            target_leaf: owners.target_leaf(c),
            ok: own.is_empty(),
            producer_reachable,
            consumer_reachable,
            references,
            unmarked_siphon,
            issues: own,
        });
    }

    let mut not_taken = (0..ir.actions.len()).filter(|a| !seen.taken.contains(a));
    let unseen = not_taken.next().map(|a| ir.actions[a].name.clone());
    Ok(CompositionalSoundness {
        ok: issues.is_empty() && undecided.is_empty(),
        topology,
        leaves,
        channels,
        issues,
        undecided,
        uncovered: ends.uncovered,
        unseen,
    })
}

fn carried_types(ir: &Ir, c: &ChannelIr, prods: &[usize]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for &a in prods {
        let act = &ir.actions[a];
        for e in act.emits.iter().filter(|e| e.message == c.message) {
            for (_, src) in &e.ids {
                let ty = match src {
                    IdSource::Arc(i) => act.arc_variables.get(*i).map(|v| v.ty),
                    IdSource::Attr { arc, attribute } => {
                        act.arc_variables.get(*arc).and_then(|v| {
                            ir.types[v.ty]
                                .attrs
                                .iter()
                                .find(|x| x.name == *attribute)
                                .and_then(|x| x.reference)
                        })
                    }
                    IdSource::Param(name) => act
                        .params
                        .iter()
                        .find(|p| p.name == *name)
                        .and_then(|p| p.reference),
                };
                out.extend(ty);
            }
        }
    }
    for r in &c.receivers {
        let act = &ir.actions[r.to];
        for (arc, _) in &r.arcs {
            out.extend(act.arc_variables.get(*arc).map(|v| v.ty));
        }
        for (param, _) in &r.map {
            out.extend(
                act.params
                    .iter()
                    .find(|p| p.name == *param)
                    .and_then(|p| p.reference),
            );
        }
    }
    out
}
