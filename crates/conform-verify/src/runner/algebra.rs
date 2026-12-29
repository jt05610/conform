//! Algebraic net analysis with bounded `Checker` replay.
//!
//! Replaces whole-net breadth-first search with textbook Petri net primitives:
//! - Place invariants and complement places for guard-read `bool` fields (Reisig Ch. 6.1, Ch. 13).
//! - Unmarked-cotrap elimination (Reisig Ch. 10.2, Theorem 7).
//! - Exact natural-number marking equation with unmarked-cotrap cuts
//!   (Reisig Ch. 15.2, Theorems 21–22; Colom & Silva 1991; Esparza & Melzer 2000).
//! - Two-color projection for one tracked object's way to an end (Reisig Ch. 13).
//! - Bounded deterministic replay on `conform-core`'s `Checker`, enforcing deadlines, bursts,
//!   and turns without certifying fast or out-of-turn steps
//!   (Merlin & Farber 1976; Berthomieu & Diaz 1991).
//! - Marking-equation-guided A* for shortest counterexamples when Lean fails
//!   (Reisig Ch. 15.2, Theorem 21; Adriansyah, van Dongen & van der Aalst 2011).

use super::{
    all_states, needs_of, object_name, Broken, By, Faster, For, Graph, How, Node, Search,
    SearchLimits, Taken, Than, Until, World, MOST_OBJECTS, START,
};
use crate::clock::{with_room, Clock};
use crate::structural::{eliminate, Rat};
use crate::ways::{label, Seen, State};
use conform_core::checker::Checker;
use conform_core::contracts::{CmpOp, Expr, Operand, UpdateOp};
use conform_proto::ir::{ActionIr, Ir};
use serde_json::Value;
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque};

type Marks = BTreeMap<usize, i128>;
type Row = (BTreeMap<usize, i128>, i128);

const MAX_COLS_PER_ACTION: usize = 4096;
const MAX_BNB_NODES: usize = 64;
const MAX_ALT_SOLVES: usize = 6;
const MAX_SIMPLEX_PIVOTS: usize = 2000;
const REPLAY_BUDGET: usize = 3000;
const MAX_ATTEMPTS_PER_ACTION: usize = 50;
const MAX_SCAN_ATTEMPTS: usize = 5000;
const MAX_START_NODES: usize = 6;
const CEIL_OBJECTS: usize = 8;
const CEIL_MESSAGES: usize = 8;
const CEIL_STATES: usize = 200_000;
const MAX_COUNTEREXAMPLE_STATES: usize = 2_000;
const MAX_COUNTEREXAMPLE_ATTEMPTS: usize = 50_000;

/// Place layout for the plain-net incidence matrix.
///
/// Layout:
/// - `0..n_plain`: enum state places and boolean complement pairs `(ty, attr, false/true)`.
/// - `n_plain..2*n_plain`: second copy for the one tracked object (Reisig Ch. 13).
/// - `2*n_plain..2*n_plain+n_channels`: one place per channel.
#[derive(Clone, Debug)]
struct Places {
    state_off: Vec<usize>,
    bool_off: BTreeMap<(usize, String), usize>,
    bool_attrs: Vec<Vec<String>>,
    n_channels: usize,
    n_plain: usize,
}

impl Places {
    fn of(ir: &Ir) -> Places {
        let mut multi_arc = vec![false; ir.types.len()];
        for a in &ir.actions {
            for v in &a.arc_variables {
                if v.max > 1 || v.min > 1 {
                    multi_arc[v.ty] = true;
                }
            }
        }
        let mut bool_sets: Vec<BTreeSet<String>> = vec![BTreeSet::new(); ir.types.len()];
        for a in &ir.actions {
            for g in &a.guards {
                for expr in [&g.left, &g.right] {
                    for term in &expr.terms {
                        if let Operand::Attr {
                            arc_variable,
                            attribute,
                        } = &term.operand
                        {
                            if let Some(v) =
                                a.arc_variables.iter().find(|v| v.name == *arc_variable)
                            {
                                if !multi_arc[v.ty]
                                    && ir.types[v.ty]
                                        .attrs
                                        .iter()
                                        .any(|at| at.boolean && at.name == *attribute)
                                {
                                    bool_sets[v.ty].insert(attribute.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut state_off = Vec::with_capacity(ir.types.len());
        let mut n_plain = 0;
        for t in &ir.types {
            state_off.push(n_plain);
            n_plain += t.states.len();
        }

        let mut bool_off = BTreeMap::new();
        let mut bool_attrs = Vec::with_capacity(ir.types.len());
        for (ty, set) in bool_sets.into_iter().enumerate() {
            let mut list = Vec::with_capacity(set.len());
            for name in set {
                bool_off.insert((ty, name.clone()), n_plain);
                n_plain += 2;
                list.push(name);
            }
            bool_attrs.push(list);
        }

        let n_channels = ir.channels.len();

        Places {
            state_off,
            bool_off,
            bool_attrs,
            n_channels,
            n_plain,
        }
    }

    fn state(&self, (ty, s): State) -> usize {
        self.state_off[ty] + s
    }

    fn bool_place(&self, ty: usize, attr: &str, value: bool) -> Option<usize> {
        self.bool_off
            .get(&(ty, attr.to_owned()))
            .map(|&base| base + usize::from(value))
    }

    fn channel(&self, ci: usize) -> usize {
        2 * self.n_plain + ci
    }
}

#[derive(Clone, Debug, Default)]
struct Col {
    a: usize,
    pre: Marks,
    post: Marks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetBool {
    Keep,
    Fixed(bool),
    Either,
}

fn single_const_bool(expr: &Expr) -> Option<bool> {
    if expr.terms.len() != 1 || expr.terms[0].negative {
        return None;
    }
    match &expr.terms[0].operand {
        Operand::Const { value } if value == "0" || value == "false" => Some(false),
        Operand::Const { value } if value == "1" || value == "true" => Some(true),
        _ => None,
    }
}

fn single_attr_of<'a>(expr: &'a Expr, arc_name: &str) -> Option<&'a str> {
    if expr.terms.len() != 1 || expr.terms[0].negative {
        return None;
    }
    match &expr.terms[0].operand {
        Operand::Attr {
            arc_variable,
            attribute,
        } if arc_variable == arc_name => Some(attribute.as_str()),
        _ => None,
    }
}

fn guard_bool_req(a: &ActionIr, arc_name: &str, attr: &str) -> Result<Option<bool>, ()> {
    let mut req: Option<bool> = None;
    let mut require = |v: bool| -> Result<(), ()> {
        match req {
            Some(prev) if prev != v => Err(()),
            _ => {
                req = Some(v);
                Ok(())
            }
        }
    };
    for g in &a.guards {
        let (c, flipped) = if single_attr_of(&g.left, arc_name) == Some(attr) {
            (single_const_bool(&g.right), false)
        } else if single_attr_of(&g.right, arc_name) == Some(attr) {
            (single_const_bool(&g.left), true)
        } else {
            (None, false)
        };
        let Some(c) = c else { continue };
        match (g.op, flipped) {
            (CmpOp::Eq, _) => require(c)?,
            (CmpOp::Ne, _) => require(!c)?,
            (CmpOp::Lt, false) | (CmpOp::Gt, true) if c => require(false)?,
            (CmpOp::Gt, false) | (CmpOp::Lt, true) if !c => require(true)?,
            _ => {}
        }
    }
    Ok(req)
}

fn update_bool_effect(a: &ActionIr, arc_idx: usize, attr: &str) -> SetBool {
    let mut eff = SetBool::Keep;
    for u in &a.updates {
        if u.arc_variable == arc_idx && u.attribute == attr && u.op == UpdateOp::Set {
            eff = match single_const_bool(&u.value) {
                Some(b) => SetBool::Fixed(b),
                None => SetBool::Either,
            };
        }
    }
    eff
}

fn compositions_capped(k: usize, m: usize, cap: usize) -> (Vec<Vec<usize>>, bool) {
    fn go(k: usize, m: usize, cap: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) -> bool {
        if out.len() >= cap {
            return true;
        }
        if m == 0 {
            if k == 0 {
                out.push(cur.clone());
            }
            return false;
        }
        if m == 1 {
            cur.push(k);
            out.push(cur.clone());
            cur.pop();
            return false;
        }
        for first in (0..=k).rev() {
            cur.push(first);
            let truncated = go(k - first, m - 1, cap, cur, out);
            cur.pop();
            if truncated {
                return true;
            }
        }
        false
    }
    let mut out = vec![];
    let mut cur = Vec::with_capacity(m);
    let truncated = go(k, m, cap, &mut cur, &mut out);
    (out, truncated)
}

fn apply_bool_attrs(
    pl: &Places,
    a: &ActionIr,
    v_idx: usize,
    is_created: bool,
    tracked_offset: usize,
    base: Vec<(Col, bool)>,
    truncated: &mut bool,
) -> Vec<(Col, bool)> {
    let v = &a.arc_variables[v_idx];
    if pl.bool_attrs[v.ty].is_empty() {
        return base;
    }
    let mut cur = base;
    for attr in &pl.bool_attrs[v.ty] {
        let Some(false_p) = pl.bool_place(v.ty, attr, false) else {
            continue;
        };
        let p_of = |b: bool| false_p + usize::from(b) + tracked_offset;
        let eff = update_bool_effect(a, v_idx, attr);
        let pairs: Vec<(Option<bool>, Option<bool>)> = if is_created {
            match eff {
                SetBool::Keep | SetBool::Fixed(false) => vec![(None, Some(false))],
                SetBool::Fixed(true) => vec![(None, Some(true))],
                SetBool::Either => vec![(None, Some(false)), (None, Some(true))],
            }
        } else {
            let Ok(req) = guard_bool_req(a, &v.name, attr) else {
                return vec![];
            };
            match (req, eff) {
                (Some(r), SetBool::Keep) => vec![(Some(r), Some(r))],
                (Some(r), SetBool::Fixed(w)) => vec![(Some(r), Some(w))],
                (Some(r), SetBool::Either) => vec![(Some(r), Some(false)), (Some(r), Some(true))],
                (None, SetBool::Keep) => continue,
                (None, SetBool::Fixed(w)) => vec![(Some(false), Some(w)), (Some(true), Some(w))],
                (None, SetBool::Either) => vec![
                    (Some(false), Some(false)),
                    (Some(false), Some(true)),
                    (Some(true), Some(false)),
                    (Some(true), Some(true)),
                ],
            }
        };
        if pairs.len() == 1 {
            let (pre_b, post_b) = pairs[0];
            for (c, _) in &mut cur {
                if let Some(r) = pre_b {
                    *c.pre.entry(p_of(r)).or_default() += 1;
                }
                if let Some(w) = post_b {
                    *c.post.entry(p_of(w)).or_default() += 1;
                }
            }
        } else {
            let mut next = Vec::with_capacity((cur.len() * pairs.len()).min(MAX_COLS_PER_ACTION));
            for (c, had) in cur {
                for &(pre_b, post_b) in &pairs {
                    if next.len() >= MAX_COLS_PER_ACTION {
                        *truncated = true;
                        break;
                    }
                    let mut c1 = c.clone();
                    if let Some(r) = pre_b {
                        *c1.pre.entry(p_of(r)).or_default() += 1;
                    }
                    if let Some(w) = post_b {
                        *c1.post.entry(p_of(w)).or_default() += 1;
                    }
                    next.push((c1, had));
                }
            }
            cur = next;
        }
    }
    cur
}

fn usable_actions(ir: &Ir) -> (Vec<usize>, BTreeSet<usize>) {
    let mut calls: BTreeSet<usize> = ir.roots().iter().flat_map(|&m| ir.exposed(m)).collect();
    if ir.modules.is_empty() {
        calls = (0..ir.actions.len())
            .filter(|&a| ir.receiver(a).is_none() && !ir.is_internal(a))
            .collect();
    }
    let usable: BTreeSet<usize> = (0..ir.actions.len())
        .filter(|&a| calls.contains(&a) || ir.receiver(a).is_some() || ir.is_internal(a))
        .collect();
    (calls.into_iter().collect(), usable)
}

fn columns(
    ir: &Ir,
    pl: &Places,
    tracked: Option<usize>,
    tracked_create: bool,
    usable: &BTreeSet<usize>,
) -> (Vec<Col>, bool) {
    let mut out = vec![];
    let mut truncated = false;
    for (ai, a) in ir.actions.iter().enumerate() {
        if !usable.contains(&ai) {
            continue;
        }
        let mut cols: Vec<(Col, bool, Vec<usize>)> = vec![(
            Col {
                a: ai,
                ..Default::default()
            },
            false,
            Vec::with_capacity(a.arc_variables.len()),
        )];
        for (v_idx, v) in a.arc_variables.iter().enumerate() {
            // Columns below sample only zero and one for a variable arc. A missing
            // solution cannot establish unreachability for larger bindings.
            truncated |= v.max > v.min.max(1);
            let ks: Vec<usize> = if v.min == 0 {
                vec![0, 1]
            } else {
                vec![v.min as usize]
            };
            let mut next: Vec<(Col, bool, Vec<usize>)> = vec![];
            for (c, had, counts) in &cols {
                for &k in &ks {
                    if next.len() >= MAX_COLS_PER_ACTION {
                        truncated = true;
                        break;
                    }
                    let mut c_counts = counts.clone();
                    c_counts.push(k);
                    if v.created {
                        let mut c0 = c.clone();
                        if k > 0 {
                            if let Some(o) = v.output {
                                *c0.post.entry(pl.state((v.ty, o))).or_default() += k as i128;
                                if tracked_create && tracked == Some(v.ty) && !had {
                                    let mut c1 = c.clone();
                                    *c1.post
                                        .entry(pl.state((v.ty, o)) + pl.n_plain)
                                        .or_default() += 1;
                                    if k > 1 {
                                        *c1.post.entry(pl.state((v.ty, o))).or_default() +=
                                            (k - 1) as i128;
                                    }
                                    let expanded = if k == 1 {
                                        apply_bool_attrs(
                                            pl,
                                            a,
                                            v_idx,
                                            true,
                                            pl.n_plain,
                                            vec![(c1, true)],
                                            &mut truncated,
                                        )
                                    } else {
                                        vec![(c1, true)]
                                    };
                                    for (ec, ehad) in expanded {
                                        next.push((ec, ehad, c_counts.clone()));
                                    }
                                }
                            }
                        }
                        let expanded = if k == 1 {
                            apply_bool_attrs(
                                pl,
                                a,
                                v_idx,
                                true,
                                0,
                                vec![(c0, *had)],
                                &mut truncated,
                            )
                        } else {
                            vec![(c0, *had)]
                        };
                        for (ec, ehad) in expanded {
                            next.push((ec, ehad, c_counts.clone()));
                        }
                        continue;
                    }
                    if v.inputs.is_empty() {
                        next.push((c.clone(), *had, c_counts));
                        continue;
                    }
                    let (comps, comp_trunc) =
                        compositions_capped(k, v.inputs.len(), MAX_COLS_PER_ACTION - next.len());
                    if comp_trunc {
                        truncated = true;
                    }
                    for comp in comps {
                        if next.len() >= MAX_COLS_PER_ACTION {
                            truncated = true;
                            break;
                        }
                        let mut c0 = c.clone();
                        for (i, &n) in comp.iter().enumerate().filter(|(_, n)| **n > 0) {
                            let from = pl.state((v.ty, v.inputs[i]));
                            let to = v.output.map_or(from, |o| pl.state((v.ty, o)));
                            *c0.pre.entry(from).or_default() += n as i128;
                            *c0.post.entry(to).or_default() += n as i128;
                        }
                        if tracked == Some(v.ty) && !had {
                            for (i, _) in comp.iter().enumerate().filter(|(_, n)| **n > 0) {
                                let from = pl.state((v.ty, v.inputs[i]));
                                let to = v.output.map_or(from, |o| pl.state((v.ty, o)));
                                let mut c1 = c0.clone();
                                if let Some(cnt) = c1.pre.get_mut(&from) {
                                    *cnt -= 1;
                                }
                                if let Some(cnt) = c1.post.get_mut(&to) {
                                    *cnt -= 1;
                                }
                                *c1.pre.entry(from + pl.n_plain).or_default() += 1;
                                *c1.post.entry(to + pl.n_plain).or_default() += 1;
                                let expanded = if k == 1 {
                                    apply_bool_attrs(
                                        pl,
                                        a,
                                        v_idx,
                                        false,
                                        pl.n_plain,
                                        vec![(c1, true)],
                                        &mut truncated,
                                    )
                                } else {
                                    vec![(c1, true)]
                                };
                                for (ec, ehad) in expanded {
                                    next.push((ec, ehad, c_counts.clone()));
                                }
                            }
                        }
                        let expanded = if k == 1 {
                            apply_bool_attrs(
                                pl,
                                a,
                                v_idx,
                                false,
                                0,
                                vec![(c0, *had)],
                                &mut truncated,
                            )
                        } else {
                            vec![(c0, *had)]
                        };
                        for (ec, ehad) in expanded {
                            next.push((ec, ehad, c_counts.clone()));
                        }
                    }
                }
            }
            cols = next;
            if cols.len() > MAX_COLS_PER_ACTION {
                cols.truncate(MAX_COLS_PER_ACTION);
                truncated = true;
            }
            if cols.is_empty() {
                break;
            }
        }
        for (mut c, ..) in cols {
            {
                for (ci, ch) in ir.channels.iter().enumerate() {
                    let sends = a.emits.iter().filter(|e| e.message == ch.message).count();
                    if sends > 0 {
                        *c.post.entry(pl.channel(ci)).or_default() += sends as i128;
                    }
                    if ch.receivers.iter().any(|r| r.to == ai) {
                        *c.pre.entry(pl.channel(ci)).or_default() += 1;
                    }
                }
                c.pre.retain(|_, n| *n > 0);
                c.post.retain(|_, n| *n > 0);
                out.push(c);
            }
        }
    }
    (out, truncated)
}

/// Exact-rational dual simplex: `min sum x`, subject to `rows · x >= b`, `x >= 0`.
/// Returns `Err(())` on arithmetic overflow, `Ok(None)` if infeasible.
fn least(rows: &[Row], n: usize) -> Result<Option<(Vec<Rat>, Rat)>, ()> {
    let m = rows.len();
    let z = Rat::ZERO;
    let mut t: Vec<Vec<Rat>> = rows
        .iter()
        .enumerate()
        .map(|(i, (r, b))| {
            let mut v = vec![z; n + m + 1];
            for (&j, &c) in r {
                v[j] = Rat::int(-c);
            }
            v[n + i] = Rat::ONE;
            v[n + m] = Rat::int(-b);
            v
        })
        .collect();
    let mut cost = vec![z; n + m + 1];
    for c in cost.iter_mut().take(n) {
        *c = Rat::ONE;
    }
    let mut basis: Vec<usize> = (n..n + m).collect();
    let mut pivots = 0usize;
    loop {
        pivots += 1;
        if pivots > MAX_SIMPLEX_PIVOTS {
            return Err(());
        }
        let Some(r) = (0..m)
            .filter(|&i| t[i][n + m].sign() < 0)
            .min_by_key(|&i| basis[i])
        else {
            let mut x = vec![z; n];
            let mut obj = z;
            for i in 0..m {
                if basis[i] < n {
                    let val = t[i][n + m];
                    x[basis[i]] = val;
                    obj = obj.add(val).ok_or(())?;
                }
            }
            return Ok(Some((x, obj)));
        };
        let mut best: Option<(usize, Rat)> = None;
        for j in 0..n + m {
            if t[r][j].sign() < 0 {
                let ratio = cost[j].div(t[r][j].neg()).ok_or(())?;
                if best.map_or(Ok(true), |(_, b)| ratio.less(b).ok_or(()))? {
                    best = Some((j, ratio));
                }
            }
        }
        let Some((c, _)) = best else {
            return Ok(None);
        };
        let piv = t[r][c];
        for x in t[r].iter_mut() {
            if x.sign() != 0 {
                *x = x.div(piv).ok_or(())?;
            }
        }
        let row = t[r].clone();
        for (i, ti) in t.iter_mut().enumerate() {
            if i != r {
                let f = ti[c];
                if f.sign() != 0 {
                    eliminate(ti, f, &row).ok_or(())?;
                }
            }
        }
        let f = cost[c];
        eliminate(&mut cost, f, &row).ok_or(())?;
        basis[r] = c;
    }
}

/// Forward closure of fireable columns from `m` (complement of the largest unmarked cotrap;
/// Reisig Ch. 10.2, Theorem 7). Returns `(fireable_flags, marked_places)`.
fn cotrap_closure(
    cols: &[Col],
    m: &Marks,
    active: Option<&[usize]>,
) -> (Vec<bool>, BTreeSet<usize>) {
    let mut marked: BTreeSet<usize> = m.iter().filter(|(_, &n)| n > 0).map(|(&p, _)| p).collect();
    let mut live = vec![false; cols.len()];
    loop {
        let mut grew = false;
        for (j, c) in cols.iter().enumerate() {
            let allowed = active.is_none_or(|x| x[j] > 0);
            if allowed && !live[j] && c.pre.keys().all(|p| marked.contains(p)) {
                live[j] = true;
                grew = true;
                marked.extend(c.post.keys().copied());
            }
        }
        if !grew {
            break;
        }
    }
    (live, marked)
}

/// Exact unmarked cotrap `Q` explaining why `dead_col` cannot fire in the active subnet
/// `{ j : x[j] > 0 }`: every active column with an output in `Q` also has an input in `Q`.
fn unmarked_cotrap(
    cols: &[Col],
    x: &[usize],
    marked: &BTreeSet<usize>,
    dead_col: usize,
) -> BTreeSet<usize> {
    let mut q = BTreeSet::new();
    if let Some(&p) = cols[dead_col].pre.keys().find(|p| !marked.contains(p)) {
        q.insert(p);
    }
    loop {
        let before = q.len();
        for (j, c) in cols.iter().enumerate() {
            if x[j] == 0 {
                continue;
            }
            if c.post.keys().any(|p| q.contains(p)) && !c.pre.keys().any(|p| q.contains(p)) {
                if let Some(&p) = c.pre.keys().find(|p| !marked.contains(p)) {
                    q.insert(p);
                }
            }
        }
        if q.len() == before {
            return q;
        }
    }
}

fn rat_floor(r: Rat) -> i128 {
    r.n.div_euclid(r.d)
}

fn rat_ceil(r: Rat) -> i128 {
    (r.n + r.d - 1).div_euclid(r.d)
}

#[derive(Clone)]
struct OrdRat(Rat);

impl PartialEq for OrdRat {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl Eq for OrdRat {}
impl PartialOrd for OrdRat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OrdRat {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.0 == other.0 {
            Ordering::Equal
        } else if let Some(lt) = self.0.less(other.0) {
            if lt {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        } else {
            ((self.0.n as f64) / (self.0.d as f64))
                .total_cmp(&((other.0.n as f64) / (other.0.d as f64)))
        }
    }
}

struct BnbNode {
    obj: OrdRat,
    id: usize,
    extra: Vec<Row>,
    x: Vec<Rat>,
}

impl PartialEq for BnbNode {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for BnbNode {}
impl PartialOrd for BnbNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for BnbNode {
    fn cmp(&self, other: &Self) -> Ordering {
        (other.obj.cmp(&self.obj)).then_with(|| other.id.cmp(&self.id))
    }
}

enum Solved {
    No,
    Yes { by_action: Vec<usize> },
    Unknown,
}

/// Solves `N · x >= -m`, `sum_{j in goal} x_j >= 1`, optionally `sum_{j in also} x_j >= 1`,
/// optionally `sum_{j in once} x_j == 1`, `x in N^l`, minimizing `sum x_j`, with best-first
/// branch-and-bound on integrality and unmarked-cotrap cuts.
#[allow(clippy::too_many_arguments)]
fn solve_ilp(
    ir: &Ir,
    pl: &Places,
    cols: &[Col],
    truncated: bool,
    m: &Marks,
    goal: &[usize],
    idle: bool,
    also: Option<&[usize]>,
    once: Option<&[usize]>,
    extra_cuts: &[Row],
) -> Solved {
    let no = || {
        if truncated {
            Solved::Unknown
        } else {
            Solved::No
        }
    };
    if goal.is_empty() {
        return no();
    }
    // Fast cotrap pre-check (Reisig Ch. 10.2, Theorem 7).
    let (live, _) = cotrap_closure(cols, m, None);
    let survive: Vec<usize> = goal.iter().copied().filter(|&j| live[j]).collect();
    if survive.is_empty() {
        return no();
    }
    let survive2: Option<Vec<usize>> =
        also.map(|g| g.iter().copied().filter(|&j| live[j]).collect());
    if survive2.as_ref().is_some_and(Vec::is_empty) {
        return no();
    }

    let incidence = build_incidence(cols);
    let has = |p: usize| m.get(&p).copied().unwrap_or(0);
    let mut base_rows: Vec<Row> = vec![];
    for (p, r) in incidence {
        let is_channel = p >= 2 * pl.n_plain && p < 2 * pl.n_plain + pl.n_channels;
        if idle && is_channel {
            base_rows.push((r.iter().map(|(&j, &n)| (j, -n)).collect(), has(p)));
        }
        base_rows.push((r, -has(p)));
    }
    // Dead columns cannot participate in any valid run.
    for (j, &is_live) in live.iter().enumerate() {
        if !is_live {
            base_rows.push((BTreeMap::from([(j, -1)]), 0));
        }
    }
    base_rows.push((survive.iter().map(|&j| (j, 1)).collect(), 1));
    if let Some(ref s2) = survive2 {
        base_rows.push((s2.iter().map(|&j| (j, 1)).collect(), 1));
    }
    if let Some(one) = once {
        let live_one: Vec<usize> = one.iter().copied().filter(|&j| live[j]).collect();
        if live_one.is_empty() {
            return no();
        }
        base_rows.push((live_one.iter().map(|&j| (j, 1)).collect(), 1));
        base_rows.push((live_one.iter().map(|&j| (j, -1)).collect(), -1));
    }

    base_rows.extend(extra_cuts.iter().cloned());

    let mut next_id = 0usize;
    let mut heap: BinaryHeap<BnbNode> = BinaryHeap::new();

    match least(&base_rows, cols.len()) {
        Err(()) => return Solved::Unknown,
        Ok(None) => return no(),
        Ok(Some((x, obj))) => {
            heap.push(BnbNode {
                obj: OrdRat(obj),
                id: next_id,
                extra: vec![],
                x,
            });
            next_id += 1;
        }
    }

    let mut expanded = 0usize;
    while let Some(BnbNode {
        extra, x: x_rat, ..
    }) = heap.pop()
    {
        // Branch on the first fractional component to stay in N^l (Reisig Ch. 15.2).
        if let Some(j) = x_rat.iter().position(|r| r.d != 1) {
            expanded += 1;
            if expanded > MAX_BNB_NODES {
                return Solved::Unknown;
            }
            let fl = rat_floor(x_rat[j]);
            let cl = rat_ceil(x_rat[j]);
            for cut in [
                (BTreeMap::from([(j, -1)]), -fl),
                (BTreeMap::from([(j, 1)]), cl),
            ] {
                let mut child_extra = extra.clone();
                child_extra.push(cut);
                let mut rows = base_rows.clone();
                rows.extend(child_extra.iter().cloned());
                match least(&rows, cols.len()) {
                    Err(()) => return Solved::Unknown,
                    Ok(None) => {}
                    Ok(Some((cx, cobj))) => {
                        heap.push(BnbNode {
                            obj: OrdRat(cobj),
                            id: next_id,
                            extra: child_extra,
                            x: cx,
                        });
                        next_id += 1;
                    }
                }
            }
            continue;
        }

        let Ok(x): Result<Vec<usize>, _> = x_rat.iter().map(|r| usize::try_from(r.n)).collect()
        else {
            return Solved::Unknown;
        };
        let (active_live, active_marked) = cotrap_closure(cols, m, Some(&x));
        let Some(dead_col) = (0..cols.len()).find(|&j| x[j] > 0 && !active_live[j]) else {
            let mut by_action = vec![0; ir.actions.len()];
            for (j, &n) in x.iter().enumerate() {
                by_action[cols[j].a] += n;
            }
            return Solved::Yes { by_action };
        };

        expanded += 1;
        if expanded > MAX_BNB_NODES {
            return Solved::Unknown;
        }
        let q = unmarked_cotrap(cols, &x, &active_marked, dead_col);
        // Branch 1: exclude dead_col (unless it is the sole goal column).
        let sole_goal = (survive.len() == 1 && survive[0] == dead_col)
            || survive2
                .as_ref()
                .is_some_and(|s2| s2.len() == 1 && s2[0] == dead_col);
        if !sole_goal {
            let mut child_extra = extra.clone();
            child_extra.push((BTreeMap::from([(dead_col, -1)]), 0));
            let mut rows = base_rows.clone();
            rows.extend(child_extra.iter().cloned());
            match least(&rows, cols.len()) {
                Err(()) => return Solved::Unknown,
                Ok(None) => {}
                Ok(Some((cx, cobj))) => {
                    heap.push(BnbNode {
                        obj: OrdRat(cobj),
                        id: next_id,
                        extra: child_extra,
                        x: cx,
                    });
                    next_id += 1;
                }
            }
        }
        // Branch 2: require at least one outside filler of the unmarked cotrap Q.
        let fillers: BTreeMap<usize, i128> = cols
            .iter()
            .enumerate()
            .filter(|(j, c)| {
                live[*j]
                    && c.post.keys().any(|p| q.contains(p))
                    && !c.pre.keys().any(|p| q.contains(p))
            })
            .map(|(j, _)| (j, 1))
            .collect();
        if !fillers.is_empty() {
            let mut child_extra = extra;
            child_extra.push((fillers, 1));
            let mut rows = base_rows.clone();
            rows.extend(child_extra.iter().cloned());
            match least(&rows, cols.len()) {
                Err(()) => return Solved::Unknown,
                Ok(None) => {}
                Ok(Some((cx, cobj))) => {
                    heap.push(BnbNode {
                        obj: OrdRat(cobj),
                        id: next_id,
                        extra: child_extra,
                        x: cx,
                    });
                    next_id += 1;
                }
            }
        }
    }
    no()
}

enum AltOutcome {
    No,
    Done,
    Unresolved,
}

#[allow(clippy::too_many_arguments)]
fn solve_alts(
    ir: &Ir,
    pl: &Places,
    cols: &[Col],
    truncated: bool,
    m: &Marks,
    goal: &[usize],
    idle: bool,
    also: Option<&[usize]>,
    once: Option<&[usize]>,
    mut try_replay: impl FnMut(&[usize]) -> Result<bool, String>,
) -> Result<AltOutcome, String> {
    let mut cuts: Vec<Row> = vec![];
    for attempt in 0..MAX_ALT_SOLVES {
        match solve_ilp(ir, pl, cols, truncated, m, goal, idle, also, once, &cuts) {
            Solved::No => {
                return Ok(if attempt == 0 {
                    AltOutcome::No
                } else {
                    AltOutcome::Unresolved
                });
            }
            Solved::Unknown => return Ok(AltOutcome::Unresolved),
            Solved::Yes { by_action, .. } => {
                if try_replay(&by_action)? {
                    return Ok(AltOutcome::Done);
                }
                let cut: BTreeMap<usize, i128> = cols
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| by_action[c.a] == 0)
                    .map(|(j, _)| (j, 1))
                    .collect();
                if cut.is_empty() {
                    return Ok(AltOutcome::Unresolved);
                }
                cuts.push((cut, 1));
            }
        }
    }
    Ok(AltOutcome::Unresolved)
}

fn node_marks(pl: &Places, node: &Node, tracked: Option<&str>) -> Marks {
    let mut m = Marks::new();
    for (id, s, _) in &node.held {
        let off = if tracked == Some(id.as_str()) {
            pl.n_plain
        } else {
            0
        };
        *m.entry(pl.state(*s) + off).or_default() += 1;
        if let Some(rec) = node.state.objects.get(id) {
            for attr in &pl.bool_attrs[s.0] {
                if let Some(false_p) = pl.bool_place(s.0, attr, false) {
                    let b = match rec.attributes.get(attr) {
                        Some(Value::Bool(v)) => *v,
                        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
                        _ => false,
                    };
                    *m.entry(false_p + usize::from(b) + off).or_default() += 1;
                }
            }
        }
    }
    for msg in &node.messages {
        *m.entry(pl.channel(msg.channel)).or_default() += 1;
    }
    m
}

fn close_than(world: &World, node: &Node) -> Option<Than> {
    let dues = world.dues(node);
    world.close(node, &dues).map(|next| match &dues[next].1 {
        Ok(id) => {
            let object = node.held.iter().find(|(other, ..)| other == id);
            Than::Object(object.expect("it has a deadline").1)
        }
        Err(message) => Than::Message(node.messages[*message].channel),
    })
}

#[derive(Clone)]
enum Goal {
    Take(usize),
    Reach(State),
    End(String),
    WayFrom(State),
}

struct Replay<'g, 'a> {
    g: &'g mut Graph<'a>,
    calls: &'g [usize],
    goal: Goal,
    strict: bool,
    budget: usize,
    memo: BTreeSet<(usize, Vec<usize>)>,
}

impl Replay<'_, '_> {
    fn done(&self, action: Option<usize>, to: usize) -> bool {
        match &self.goal {
            Goal::Take(a) => action == Some(*a),
            Goal::Reach(s) => self.g.nodes[to].held.iter().any(|h| h.1 == *s),
            Goal::End(id) => self.g.nodes[to]
                .held
                .iter()
                .any(|h| h.0 == *id && self.g.world.ended(h.1)),
            Goal::WayFrom(s) => {
                self.g.seen.ways.contains(s) || (!self.strict && self.g.seen.early.contains_key(s))
            }
        }
    }

    fn step(
        &mut self,
        at: usize,
        how: How,
        action: Option<usize>,
        rem: &[usize],
    ) -> Result<bool, String> {
        if self.budget == 0 {
            return Ok(false);
        }
        self.budget -= 1;
        let mut to = None;
        let on = self.g.arrive(at, how, &mut |f| to = Some(f.to))?;
        if !on {
            return Ok(self.g.broken.is_some());
        }
        let Some(to) = to else {
            return Ok(false);
        };
        if self.done(action, to) {
            return Ok(true);
        }
        let mut rem = rem.to_vec();
        if let Some(a) = action {
            rem[a] = rem[a].saturating_sub(1);
        }
        self.go(to, rem)
    }

    fn go(&mut self, at: usize, rem: Vec<usize>) -> Result<bool, String> {
        if self.budget == 0 || !self.memo.insert((at, rem.clone())) {
            return Ok(false);
        }
        let world = self.g.world;
        let received = world.receive(&self.g.nodes[at])?;
        let ticked = world.tick(&self.g.nodes[at])?;
        if world.spent() {
            return Ok(false);
        }
        let of_message = received.map(|(m, taken)| (By::Receive, Some(m), taken));
        let of_tick = ticked.map(|taken| (By::Tick, None, taken));
        let by_itself: Vec<_> = of_message.into_iter().chain(of_tick).collect();
        let first = by_itself.first().map(|(_, _, taken)| taken.action);
        let close = close_than(world, &self.g.nodes[at]);
        let turn = by_itself.get(1).map(|own| match self.g.nodes[at].own_turn {
            true => (By::Tick, own.2.action),
            false => (By::Receive, by_itself[0].2.action),
        });
        let call_than = first.map(Than::Engine).or(close);

        for (by, message, taken) in by_itself {
            let a = taken.action;
            let other = turn.filter(|t| t.0 != by);
            let than = close.or(other.map(|t| Than::Turn(t.1)));
            if self.strict && than.is_some() {
                continue;
            }
            let early = than.map(|than| Faster { step: a, than });
            if self.step(
                at,
                How::Step {
                    by,
                    message,
                    early,
                    taken: Box::new(taken),
                },
                Some(a),
                &rem,
            )? {
                return Ok(true);
            }
        }

        if !self.strict || call_than.is_none() {
            for &a in self.calls {
                if rem[a] == 0 {
                    continue;
                }
                let mut attempts: Vec<Taken> = vec![];
                for attempt in world
                    .attempts(a, &self.g.nodes[at], &For::Caller)?
                    .take(MAX_SCAN_ATTEMPTS)
                {
                    if world.spent() {
                        return Ok(false);
                    }
                    world.tried.set(world.tried.get() + 1);
                    if let Some(t) = attempt.and_then(|x| world.fire(&self.g.nodes[at], a, x)) {
                        attempts.push(t);
                        if attempts.len() >= MAX_ATTEMPTS_PER_ACTION {
                            break;
                        }
                    }
                }
                if let Goal::End(id) = &self.goal {
                    attempts.sort_by_key(|t| !t.attempt.0.values().flatten().any(|x| x == id));
                }
                for taken in attempts {
                    let early = call_than.map(|than| Faster { step: a, than });
                    if self.step(
                        at,
                        How::Step {
                            by: By::Call,
                            message: None,
                            early,
                            taken: Box::new(taken),
                        },
                        Some(a),
                        &rem,
                    )? {
                        return Ok(true);
                    }
                }
            }
        }

        let mut waits: Vec<_> = world
            .waits(&self.g.nodes[at], first.is_none())
            .into_iter()
            .collect();
        waits.sort_by_key(|w| !matches!(w.1, Until::Due(_)));
        for (time, until) in waits {
            if self.step(at, How::Wait(time, until), None, &rem)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn run_replay(
    graph: &mut Graph,
    calls: &[usize],
    at: usize,
    goal: Goal,
    rem: Vec<usize>,
    strict: bool,
) -> Result<bool, String> {
    let mut r = Replay {
        g: graph,
        calls,
        goal,
        strict,
        budget: REPLAY_BUDGET,
        memo: BTreeSet::new(),
    };
    r.go(at, rem)
}

fn max_usage(ir: &Ir, graph: &Graph) -> (usize, usize) {
    let mut max_obj = 0usize;
    let mut max_msg = 0usize;
    for node in &graph.nodes {
        for ty in 0..ir.types.len() {
            let cnt = node.held.iter().filter(|h| h.1 .0 == ty).count();
            max_obj = max_obj.max(cnt);
        }
        for c in 0..ir.channels.len() {
            let cnt = node.messages.iter().filter(|m| m.channel == c).count();
            max_msg = max_msg.max(cnt);
        }
    }
    (max_obj, max_msg)
}

fn search_summary(
    ir: &Ir,
    graph: Graph,
    world: &World,
    complete: bool,
    numbers: Vec<String>,
) -> Search {
    let (max_obj, max_msg) = max_usage(ir, &graph);
    let objects = max_obj.max(1).min(world.limits.objects);
    let objects_for_ways = objects;
    let depth = graph.nodes.iter().map(|n| n.depth).max().unwrap_or(0);
    let (never_taken, never_reached) = if complete {
        let nt = (0..ir.actions.len())
            .filter(|a| !graph.seen.taken.contains(a))
            .map(|a| ir.actions[a].name.clone())
            .collect();
        let nr = all_states(ir)
            .filter(|s| !graph.seen.reached.contains(s))
            .map(|s| label(ir, s))
            .collect();
        (nt, nr)
    } else {
        (vec![], vec![])
    };
    Search {
        complete,
        objects,
        messages: (!ir.channels.is_empty()).then_some(max_msg.max(1)),
        numbers,
        states: graph.nodes.len(),
        tried: world.tried.get(),
        steps: depth,
        broken: graph.broken,
        never_taken,
        never_reached,
        objects_for_ways,
        cut: (!complete).then_some(objects_for_ways),
        seen: graph.seen,
    }
}

fn numbers_used(ir: &Ir, world: &World) -> Vec<String> {
    let mut values: Vec<(i128, u8)> = vec![];
    for (ai, action) in ir.actions.iter().enumerate() {
        for p in &action.params {
            let free = !p.boolean && p.reference.is_none() && !ir.is_mapped(ai, &p.name);
            let read = world.read.params.contains(&(ai, p.name.clone()));
            if free && read {
                values.extend(super::numbers(action, p).into_iter().map(|n| (n, p.scale)));
            }
        }
    }
    super::in_order(values)
}

pub fn search(ir: &Ir, limits: &SearchLimits) -> Result<Search, String> {
    let (ir, times, unit) = &with_room(ir)?;
    let model = conform_proto::lower::lower(ir);
    let shown_id = |id: &str| object_name(id).to_owned();
    let checker = Checker::new(&model)
        .map_err(|e| e.to_string())?
        .with_names(&shown_id);
    let (calls, usable) = usable_actions(ir);
    let pl = Places::of(ir);
    let (cols, cols_trunc) = columns(ir, &pl, None, false, &usable);

    let default_states = SearchLimits::default().states;
    let state_cap = if limits.states < default_states {
        limits.states
    } else {
        limits.states.max(CEIL_STATES)
    };
    let run_limits = SearchLimits {
        objects: limits.objects.max(needs_of(ir)).max(CEIL_OBJECTS),
        messages: limits.messages.max(CEIL_MESSAGES),
        states: state_cap,
        attempts: limits.attempts,
    };
    let world = World::new(ir, &run_limits, checker, Clock::of(ir, *times, *unit));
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
        first: VecDeque::new(),
        seen: Seen::default(),
        reached: BTreeSet::new(),
        broken: None,
    };

    let mut complete = true;

    let mut goals: Vec<Goal> = (0..ir.actions.len()).map(Goal::Take).collect();
    goals.extend(all_states(ir).map(Goal::Reach));
    let mut retry_from_reached: Vec<Goal> = vec![];
    for goal in goals {
        let want: Vec<usize> = match &goal {
            Goal::Take(a) => {
                if graph.seen.taken.contains(a) {
                    continue;
                }
                (0..cols.len()).filter(|&j| cols[j].a == *a).collect()
            }
            Goal::Reach(s) => {
                if graph.seen.reached.contains(s) {
                    continue;
                }
                let p = pl.state(*s);
                (0..cols.len())
                    .filter(|&j| cols[j].post.contains_key(&p) && !cols[j].pre.contains_key(&p))
                    .collect()
            }
            Goal::End(_) | Goal::WayFrom(_) => unreachable!(),
        };
        let mut replay_goal = |by_action: &[usize]| -> Result<bool, String> {
            for (times, strict) in [(1, true), (2, true), (1, false), (2, false)] {
                let rem: Vec<usize> = by_action.iter().map(|n| n * times).collect();
                let ok = run_replay(&mut graph, &calls, 0, goal.clone(), rem, strict)?;
                if let Some(ref mut b) = graph.broken {
                    b.shortest = false;
                    return Ok(true);
                }
                if ok {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let mut outcome = solve_alts(
            ir,
            &pl,
            &cols,
            cols_trunc,
            &Marks::new(),
            &want,
            true,
            None,
            None,
            &mut replay_goal,
        )?;
        if !matches!(outcome, AltOutcome::Done) && !ir.channels.is_empty() {
            outcome = solve_alts(
                ir,
                &pl,
                &cols,
                cols_trunc,
                &Marks::new(),
                &want,
                false,
                None,
                None,
                &mut replay_goal,
            )?;
        }
        if graph.broken.is_some() {
            let numbers = numbers_used(ir, &world);
            return Ok(search_summary(ir, graph, &world, false, numbers));
        }
        if matches!(outcome, AltOutcome::Unresolved) {
            retry_from_reached.push(goal);
        }
    }

    for goal in retry_from_reached {
        let (want, starts): (Vec<usize>, Vec<usize>) = match &goal {
            Goal::Take(a) => {
                if graph.seen.taken.contains(a) {
                    continue;
                }
                let want: Vec<usize> = (0..cols.len()).filter(|&j| cols[j].a == *a).collect();
                let starts: Vec<usize> = (0..graph.nodes.len())
                    .filter(|&i| !graph.nodes[i].held.is_empty())
                    .take(MAX_START_NODES)
                    .collect();
                (want, starts)
            }
            Goal::Reach(s) => {
                if graph.seen.reached.contains(s) {
                    continue;
                }
                let p = pl.state(*s);
                let want: Vec<usize> = (0..cols.len())
                    .filter(|&j| cols[j].post.contains_key(&p) && !cols[j].pre.contains_key(&p))
                    .collect();
                let starts: Vec<usize> = (0..graph.nodes.len())
                    .filter(|&i| graph.nodes[i].held.iter().any(|h| h.1 .0 == s.0))
                    .take(MAX_START_NODES)
                    .collect();
                (want, starts)
            }
            Goal::End(_) | Goal::WayFrom(_) => unreachable!(),
        };
        let mut done = false;
        for i in starts {
            let m = node_marks(&pl, &graph.nodes[i], None);
            let outcome = solve_alts(
                ir,
                &pl,
                &cols,
                cols_trunc,
                &m,
                &want,
                false,
                None,
                None,
                |by_action| {
                    for (times, strict) in [(1, true), (2, true), (1, false)] {
                        let rem: Vec<usize> = by_action.iter().map(|n| n * times).collect();
                        let ok = run_replay(&mut graph, &calls, i, goal.clone(), rem, strict)?;
                        if let Some(ref mut b) = graph.broken {
                            b.shortest = false;
                            return Ok(true);
                        }
                        if ok {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                },
            )?;
            if graph.broken.is_some() {
                let numbers = numbers_used(ir, &world);
                return Ok(search_summary(ir, graph, &world, false, numbers));
            }
            if matches!(outcome, AltOutcome::Done) {
                done = true;
                break;
            }
        }
        if !done {
            complete = false;
        }
    }

    let trackeds: Vec<(Vec<Col>, bool)> = (0..ir.types.len())
        .map(|ty| columns(ir, &pl, Some(ty), false, &usable))
        .collect();
    let trackeds_from_empty: Vec<(Vec<Col>, bool)> = (0..ir.types.len())
        .map(|ty| columns(ir, &pl, Some(ty), true, &usable))
        .collect();
    for s in all_states(ir) {
        if !graph.seen.reached.contains(&s) || graph.seen.ways.contains(&s) {
            continue;
        }
        let (tcols, ttrunc) = &trackeds[s.0];
        let ends: BTreeSet<usize> = ir.types[s.0]
            .terminal
            .iter()
            .map(|&t| pl.state((s.0, t)) + pl.n_plain)
            .collect();
        let want: Vec<usize> = (0..tcols.len())
            .filter(|&j| tcols[j].post.keys().any(|p| ends.contains(p)))
            .collect();
        let starts: Vec<(usize, String)> = graph
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| Some((i, n.held.iter().find(|h| h.1 == s)?.0.clone())))
            .take(MAX_START_NODES)
            .collect();
        let mut unresolved = false;
        for (i, id) in starts {
            let m = node_marks(&pl, &graph.nodes[i], Some(&id));
            let mut first_vec: Option<Vec<usize>> = None;
            let outcome = solve_alts(
                ir,
                &pl,
                tcols,
                *ttrunc,
                &m,
                &want,
                false,
                None,
                None,
                |by_action| {
                    if first_vec.is_none() {
                        first_vec = Some(by_action.to_vec());
                    }
                    for times in [1, 2] {
                        let rem: Vec<usize> = by_action.iter().map(|n| n * times).collect();
                        let ok =
                            run_replay(&mut graph, &calls, i, Goal::End(id.clone()), rem, true)?;
                        if let Some(ref mut b) = graph.broken {
                            b.shortest = false;
                            return Ok(true);
                        }
                        if ok {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                },
            )?;
            if graph.broken.is_some() {
                let numbers = numbers_used(ir, &world);
                return Ok(search_summary(ir, graph, &world, false, numbers));
            }
            if matches!(outcome, AltOutcome::Unresolved) {
                unresolved = true;
            }
            if !matches!(outcome, AltOutcome::Done) {
                if let Some(by_action) = first_vec {
                    // Also try non-strict so `seen.early` records fast/out-of-turn ways
                    // without certifying them.
                    let _ = run_replay(&mut graph, &calls, i, Goal::End(id), by_action, false)?;
                    if let Some(ref mut b) = graph.broken {
                        b.shortest = false;
                        let numbers = numbers_used(ir, &world);
                        return Ok(search_summary(ir, graph, &world, false, numbers));
                    }
                }
            }
            if graph.seen.ways.contains(&s) {
                break;
            }
        }
        // Fallback: the object may need to be linked or prepared *before* entering state `s`.
        if !graph.seen.ways.contains(&s) {
            let (tcols, ttrunc) = &trackeds_from_empty[s.0];
            let want: Vec<usize> = (0..tcols.len())
                .filter(|&j| tcols[j].post.keys().any(|p| ends.contains(p)))
                .collect();
            let tp = pl.state(s) + pl.n_plain;
            let enter: Vec<usize> = (0..tcols.len())
                .filter(|&j| tcols[j].post.contains_key(&tp) && !tcols[j].pre.contains_key(&tp))
                .collect();
            // Exactly one tracked object is created (singleton color, Reisig Ch. 13).
            let created_tracked: Vec<usize> = (0..tcols.len())
                .filter(|&j| {
                    tcols[j]
                        .pre
                        .keys()
                        .all(|&p| p < pl.n_plain || p >= 2 * pl.n_plain)
                        && tcols[j]
                            .post
                            .keys()
                            .any(|&p| p >= pl.n_plain && p < 2 * pl.n_plain)
                })
                .collect();
            let mut first_vec: Option<Vec<usize>> = None;
            let outcome = solve_alts(
                ir,
                &pl,
                tcols,
                *ttrunc,
                &Marks::new(),
                &want,
                false,
                Some(&enter),
                Some(&created_tracked),
                |by_action| {
                    if first_vec.is_none() {
                        first_vec = Some(by_action.to_vec());
                    }
                    for times in [1, 2] {
                        let rem: Vec<usize> = by_action.iter().map(|n| n * times).collect();
                        let ok = run_replay(&mut graph, &calls, 0, Goal::WayFrom(s), rem, true)?;
                        if let Some(ref mut b) = graph.broken {
                            b.shortest = false;
                            return Ok(true);
                        }
                        if ok {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                },
            )?;
            if graph.broken.is_some() {
                let numbers = numbers_used(ir, &world);
                return Ok(search_summary(ir, graph, &world, false, numbers));
            }
            if matches!(outcome, AltOutcome::Unresolved) {
                unresolved = true;
            }
            if !matches!(outcome, AltOutcome::Done) {
                if let Some(by_action) = first_vec {
                    let _ = run_replay(&mut graph, &calls, 0, Goal::WayFrom(s), by_action, false)?;
                    if let Some(ref mut b) = graph.broken {
                        b.shortest = false;
                        let numbers = numbers_used(ir, &world);
                        return Ok(search_summary(ir, graph, &world, false, numbers));
                    }
                }
            }
        }
        if !graph.seen.ways.contains(&s) && unresolved {
            complete = false;
        }
    }

    let numbers = numbers_used(ir, &world);
    Ok(search_summary(ir, graph, &world, complete, numbers))
}

fn build_incidence(cols: &[Col]) -> BTreeMap<usize, BTreeMap<usize, i128>> {
    let mut incidence: BTreeMap<usize, BTreeMap<usize, i128>> = BTreeMap::new();
    for (j, c) in cols.iter().enumerate() {
        for (&p, &n) in &c.post {
            *incidence.entry(p).or_default().entry(j).or_default() += n;
        }
        for (&p, &n) in &c.pre {
            *incidence.entry(p).or_default().entry(j).or_default() -= n;
        }
    }
    incidence
}

/// Admissible lower bound on steps remaining from marking `m` to fire any column in `targets`
/// (Reisig Ch. 15.2, Theorem 21; Adriansyah, van Dongen & van der Aalst 2011).
/// Returns `None` on simplex overflow or pivot limit so callers can disable the heuristic cleanly.
fn heuristic(
    cols: &[Col],
    incidence: &BTreeMap<usize, BTreeMap<usize, i128>>,
    targets: &[usize],
    m: &Marks,
    cache: &mut HashMap<Marks, usize>,
) -> Option<usize> {
    if targets.is_empty() {
        return Some(0);
    }
    if let Some(&h) = cache.get(m) {
        return Some(h);
    }
    let mut best = usize::MAX;
    for &t in targets {
        if cols[t]
            .pre
            .iter()
            .all(|(p, &need)| m.get(p).copied().unwrap_or(0) >= need)
        {
            best = 1;
            break;
        }
        let mut rows: Vec<Row> = Vec::with_capacity(incidence.len());
        for (&p, r) in incidence {
            let need = cols[t].pre.get(&p).copied().unwrap_or(0);
            let have = m.get(&p).copied().unwrap_or(0);
            rows.push((r.clone(), need - have));
        }
        match least(&rows, cols.len()) {
            Ok(Some((_, obj))) => {
                let steps = 1usize.saturating_add(rat_ceil(obj).max(0) as usize);
                best = best.min(steps);
            }
            Ok(None) => {}
            Err(()) => return None,
        }
    }
    cache.insert(m.clone(), best);
    Some(best)
}

pub fn find_counterexample(
    ir: &Ir,
    limits: &SearchLimits,
    failing_actions: &[String],
) -> Result<Option<Broken>, String> {
    let (ir, times, unit) = &with_room(ir)?;
    let model = conform_proto::lower::lower(ir);
    let shown_id = |id: &str| object_name(id).to_owned();
    let (calls, all_usable) = usable_actions(ir);
    let pl = Places::of(ir);
    let has_var_batch = ir
        .actions
        .iter()
        .any(|a| a.arc_variables.iter().any(|v| v.max > v.min.max(1)));
    let (cols, cols_truncated) = columns(ir, &pl, None, false, &all_usable);
    let incidence = build_incidence(&cols);
    let target_actions: BTreeSet<usize> = failing_actions
        .iter()
        .filter_map(|name| ir.actions.iter().position(|a| a.name == *name))
        .collect();
    let targets: Vec<usize> = (0..cols.len())
        .filter(|&j| target_actions.contains(&cols[j].a))
        .collect();
    let mut use_heuristic = !cols_truncated && !has_var_batch && !targets.is_empty();
    let mut h_cache: HashMap<Marks, usize> = HashMap::new();

    let base = limits.objects.max(needs_of(ir)).min(MOST_OBJECTS);
    let ce_limits = SearchLimits {
        states: limits.states.min(MAX_COUNTEREXAMPLE_STATES),
        attempts: limits.attempts.min(MAX_COUNTEREXAMPLE_ATTEMPTS),
        ..*limits
    };
    for objects in base..=base.max(MOST_OBJECTS) {
        let obj_limits = SearchLimits {
            objects,
            ..ce_limits
        };
        let checker = Checker::new(&model)
            .map_err(|e| e.to_string())?
            .with_names(&shown_id);
        let world = World::new(ir, &obj_limits, checker, Clock::of(ir, *times, *unit));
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
            first: VecDeque::new(),
            seen: Seen::default(),
            reached: BTreeSet::new(),
            broken: None,
        };
        let mut node_steps: Vec<usize> = vec![0];
        let mut hit_limit = false;
        let h0 = if use_heuristic {
            match heuristic(&cols, &incidence, &targets, &Marks::new(), &mut h_cache) {
                Some(h) => h,
                None => {
                    use_heuristic = false;
                    hit_limit = true;
                    0
                }
            }
        } else {
            0
        };
        let mut heap: BinaryHeap<Reverse<(usize, usize, usize)>> = BinaryHeap::new();
        if h0 < usize::MAX {
            heap.push(Reverse((h0, 0, 0)));
        }
        let mut best_broken: Option<Broken> = None;
        let mut best_in_target = false;
        while let Some(Reverse((f, g, at))) = heap.pop() {
            if let Some(ref b) = best_broken {
                if f >= b.steps.len() && (!use_heuristic || best_in_target) {
                    let mut b = best_broken.expect("checked above");
                    b.shortest = objects == base && !hit_limit;
                    return Ok(Some(b));
                }
            }
            if g != node_steps[at] {
                continue;
            }
            let received = world.receive(&graph.nodes[at])?;
            let ticked = world.tick(&graph.nodes[at])?;
            if world.spent() {
                hit_limit = true;
                break;
            }
            let of_message = received.map(|(m, taken)| (By::Receive, Some(m), taken));
            let of_tick = ticked.map(|taken| (By::Tick, None, taken));
            let by_itself: Vec<_> = of_message.into_iter().chain(of_tick).collect();
            let first = by_itself.first().map(|(_, _, taken)| taken.action);
            let close = close_than(&world, &graph.nodes[at]);
            let turn = by_itself.get(1).map(|own| match graph.nodes[at].own_turn {
                true => (By::Tick, own.2.action),
                false => (By::Receive, by_itself[0].2.action),
            });
            let call_than = first.map(Than::Engine).or(close);

            let mut children: Vec<usize> = vec![];
            let mut keep_going = true;
            {
                let mut try_how =
                    |graph: &mut Graph, how: How, step_cost: usize| -> Result<bool, String> {
                        let was_len = graph.nodes.len();
                        let mut to = None;
                        let ok = graph.arrive(at, how, &mut |firing| to = Some(firing.to))?;
                        if !ok {
                            if let Some(b) = graph.broken.take() {
                                let better = best_broken
                                    .as_ref()
                                    .is_none_or(|prev| b.steps.len() < prev.steps.len());
                                if better {
                                    best_in_target = targets.is_empty()
                                        || b.steps.last().is_some_and(|s| {
                                            target_actions
                                                .iter()
                                                .any(|&a| ir.actions[a].name == s.action)
                                        });
                                    best_broken = Some(b);
                                }
                                return Ok(true);
                            }
                            return Ok(false);
                        }
                        if let Some(to) = to {
                            let new_g = g + step_cost;
                            if graph.nodes.len() > was_len {
                                node_steps.push(new_g);
                                children.push(to);
                            } else if new_g < node_steps[to] {
                                node_steps[to] = new_g;
                                children.push(to);
                            }
                        }
                        Ok(true)
                    };

                for &a in &calls {
                    if !keep_going {
                        break;
                    }
                    for attempt in world.attempts(a, &graph.nodes[at], &For::Caller)? {
                        if world.spent() {
                            keep_going = false;
                            break;
                        }
                        world.tried.set(world.tried.get() + 1);
                        let Some(taken) = attempt.and_then(|x| world.fire(&graph.nodes[at], a, x))
                        else {
                            continue;
                        };
                        let early = call_than.map(|than| Faster { step: a, than });
                        if !try_how(
                            &mut graph,
                            How::Step {
                                by: By::Call,
                                message: None,
                                early,
                                taken: Box::new(taken),
                            },
                            1,
                        )? {
                            keep_going = false;
                            break;
                        }
                    }
                }
                for (by, message, taken) in by_itself {
                    if !keep_going {
                        break;
                    }
                    let step = taken.action;
                    let other = turn.filter(|t| t.0 != by);
                    let than = close.or(other.map(|t| Than::Turn(t.1)));
                    let early = than.map(|than| Faster { step, than });
                    if !try_how(
                        &mut graph,
                        How::Step {
                            by,
                            message,
                            early,
                            taken: Box::new(taken),
                        },
                        1,
                    )? {
                        keep_going = false;
                        break;
                    }
                }
                for (time, until) in world.waits(&graph.nodes[at], first.is_none()) {
                    if !keep_going {
                        break;
                    }
                    if !try_how(&mut graph, How::Wait(time, until), 0)? {
                        keep_going = false;
                        break;
                    }
                }
            }
            if !keep_going {
                hit_limit = true;
                break;
            }
            children.sort_unstable();
            children.dedup();
            for to in children {
                let ng = node_steps[to];
                let h = if use_heuristic {
                    let m = node_marks(&pl, &graph.nodes[to], None);
                    match heuristic(&cols, &incidence, &targets, &m, &mut h_cache) {
                        Some(h) => h,
                        None => {
                            use_heuristic = false;
                            hit_limit = true;
                            0
                        }
                    }
                } else {
                    0
                };
                if h < usize::MAX {
                    heap.push(Reverse((ng.saturating_add(h), ng, to)));
                }
            }
        }
        if let Some(mut b) = best_broken {
            b.shortest = objects == base && !hit_limit && (!use_heuristic || best_in_target);
            return Ok(Some(b));
        }
        if hit_limit || world.spent() || graph.nodes.len() >= obj_limits.states {
            break;
        }
    }
    Ok(None)
}
