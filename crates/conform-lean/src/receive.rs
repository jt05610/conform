//! Every message in flight can still be received: `thm_receivable_<message>_<receivers>`.
//!
//! For each channel the theorem says that from every reachable state in which a message is in flight there
//! are steps of the net after which a receiver takes exactly that message. Waiting is allowed; being stuck
//! is not. Rust searches and Lean checks, so nothing found here is trusted:
//!
//! - *Invariants.* For one id `k`, the objects of the types that share it, the messages that carry it and
//!   the objects that refer to it are counted with small whole weights, such that no action lowers the
//!   sum. So the sum is never negative, which excludes states in which a receiver could not take `k`.
//! - *Ways.* A node is the state of each object the receivers name by a field of the message. Each node
//!   gets one lemma: take now, or one step to a node nearer to a receiver.

use super::*;

/// shortcut: a model where one object takes more than this many messages of one kind before it ends is
/// refused though it may be good; raise it when a real model needs it.
const MOST_WEIGHT: i64 = 4;

#[derive(Clone, Debug, PartialEq)]
enum Count {
    State(usize, usize),
    Message(usize, usize),
    Refers(usize, String, usize),
}

struct Invariant {
    root: usize,
    counts: Vec<Count>,
    y: Vec<i64>,
    found: Vec<i64>,
    name: String,
}

type Terms = Vec<(usize, i64)>;

type Row = (Terms, i64);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Tracked {
    ty: usize,
    of: &'static str,
    field: String,
}

impl Tracked {
    fn term(&self) -> String {
        format!("{}.{}", self.of, message_field(&self.field))
    }
}

type Node = Vec<Option<usize>>;

struct Firing {
    action: usize,
    arcs: Vec<String>,
    params: Vec<String>,
    before: Vec<String>,
    next: Node,
}

enum Move {
    Take(Vec<Firing>),
    Step(Firing, bool),
}

pub(super) struct Facts<'a> {
    pub(super) shapes: &'a [ActionShape],
    pub(super) chan_fields: &'a [Vec<(String, LeanFieldType)>],
    pub(super) mult: &'a BTreeMap<(usize, bool), String>,
}

struct Search<'a> {
    ir: &'a Ir,
    names: &'a LeanNames,
    f: &'a Facts<'a>,
    invariants: Vec<Invariant>,
    payloads: BTreeMap<usize, bool>,
    theorems: Namer,
}

pub(super) fn binder(field: &str) -> &str {
    field[1..].split(" : ").next().unwrap_or_default().trim()
}

fn weight(y: i64, term: &str) -> String {
    match y {
        1 => format!(" + {term}"),
        -1 => format!(" - {term}"),
        _ => format!(" + ({y}) * {term}"),
    }
}

/// Values in the given ranges that meet every row `sum >= bound`, or `None`. Bounded, so a missing answer
/// only means that none was found.
fn solve(
    rows: &[Row],
    range: Vec<(i64, i64)>,
    low_first: &[bool],
    fuel: &mut u32,
) -> Option<Vec<i64>> {
    let mut r = range;
    if *fuel == 0 {
        return None;
    }
    *fuel -= 1;
    loop {
        let mut changed = false;
        for (terms, bound) in rows {
            let most: i64 = terms
                .iter()
                .map(|&(v, a)| (a * r[v].0).max(a * r[v].1))
                .sum();
            if most < *bound {
                return None;
            }
            for &(v, a) in terms {
                let slack = most - bound;
                let (lo, hi) = r[v];
                let new = if a > 0 {
                    (lo.max(hi - slack / a), hi)
                } else {
                    (lo, hi.min(lo + slack / -a))
                };
                if new != r[v] {
                    r[v] = new;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let Some(v) = (0..r.len()).find(|&v| r[v].0 != r[v].1) else {
        return Some(r.iter().map(|x| x.0).collect());
    };
    let mut order: Vec<i64> = (r[v].0..=r[v].1).collect();
    order.sort_by_key(|&x| (!(low_first[v] && x == -1), x.abs(), x));
    for x in order {
        let mut next = r.clone();
        next[v] = (x, x);
        if let Some(y) = solve(rows, next, low_first, fuel) {
            return Some(y);
        }
    }
    None
}

impl<'a> Search<'a> {
    fn new(ir: &'a Ir, names: &'a LeanNames, f: &'a Facts<'a>) -> Self {
        Search {
            ir,
            names,
            f,
            invariants: Vec::new(),
            payloads: BTreeMap::new(),
            theorems: Namer::default(),
        }
    }

    fn receiving(&self, ai: usize) -> Option<(usize, &ReceiverIr)> {
        (self.ir.channels.iter().enumerate())
            .find_map(|(ci, c)| c.receivers.iter().find(|r| r.to == ai).map(|r| (ci, r)))
    }

    fn state(&self, ty: usize, s: Option<usize>) -> String {
        s.map_or("none".to_owned(), |s| {
            format!("some .{}", self.names.states[ty][s])
        })
    }

    fn counts(&self, root: usize) -> Vec<Count> {
        let ir = self.ir;
        let mut out = Vec::new();
        for (ti, ty) in ir.types.iter().enumerate() {
            if ti == root {
                out.extend((0..ty.states.len()).map(|s| Count::State(ti, s)));
            }
        }
        for (ci, fields) in self.f.chan_fields.iter().enumerate() {
            for (fi, (_, t)) in fields.iter().enumerate() {
                if matches!(t, LeanFieldType::Ref(t) if *t == root) {
                    out.push(Count::Message(ci, fi));
                }
            }
        }
        for (ti, ty) in ir.types.iter().enumerate() {
            // Counting them step by step needs at most one such object per action.
            let one = ir.actions.iter().all(|a| {
                let mut arcs = a.arc_variables.iter().filter(|r| r.ty == ti);
                arcs.next().is_none_or(single) && arcs.next().is_none()
            });
            for a in ty.attrs.iter().filter(|_| one) {
                if a.reference.is_some_and(|t| t == root) {
                    let each = 0..ty.states.len();
                    out.extend(each.map(|s| Count::Refers(ti, a.name.clone(), s)));
                }
            }
        }
        out
    }

    /// One row per action, per id it touches and per choice of input states: the change of the sum.
    /// Ids that may be equal need no case of their own, since their changes add up.
    fn changes(&self, counts: &[Count]) -> Vec<Row> {
        let ir = self.ir;
        let at = |c: &Count| counts.iter().position(|x| x == c);
        let mut rows: Vec<Row> = Vec::new();
        for (ai, a) in ir.actions.iter().enumerate() {
            let rx = self.receiving(ai);
            let arc_id = |i: usize| {
                rx.and_then(|(_, r)| r.arcs.iter().find(|(x, _)| *x == i))
                    .map_or(format!("arc {i}"), |(_, f)| format!("rx {f}"))
            };
            let param_id = |p: &str| {
                rx.and_then(|(_, r)| r.map.iter().find(|(x, _)| x == p))
                    .and_then(|(_, e)| match &e.terms[..] {
                        [t] => match &t.operand {
                            Operand::Param { name } => Some(format!("rx {name}")),
                            _ => None,
                        },
                        _ => None,
                    })
                    .unwrap_or(format!("param {p}"))
            };
            let mut by_id: BTreeMap<String, Vec<Vec<Terms>>> = BTreeMap::new();
            if let Some((ci, _)) = rx {
                for (fi, (f, _)) in self.f.chan_fields[ci].iter().enumerate() {
                    if let Some(v) = at(&Count::Message(ci, fi)) {
                        by_id
                            .entry(format!("rx {f}"))
                            .or_default()
                            .push(vec![vec![(v, -1)]]);
                    }
                }
            }
            for e in &a.emits {
                for (ci, _) in
                    (ir.channels.iter().enumerate()).filter(|(_, c)| c.message == e.message)
                {
                    for (fi, (f, _)) in self.f.chan_fields[ci].iter().enumerate() {
                        let Some(v) = at(&Count::Message(ci, fi)) else {
                            continue;
                        };
                        let id = match e.ids.iter().find(|(n, _)| n == f) {
                            Some((_, IdSource::Arc(i))) => arc_id(*i),
                            Some((_, IdSource::Param(p))) => param_id(p),
                            Some((_, IdSource::Attr { arc, attribute })) => {
                                format!("arc {arc}.{attribute}")
                            }
                            None => "unset".to_owned(),
                        };
                        by_id.entry(id).or_default().push(vec![vec![(v, 1)]]);
                    }
                }
            }
            for (i, r) in a.arc_variables.iter().enumerate() {
                let inputs: Vec<Option<usize>> = if r.created {
                    vec![None]
                } else {
                    r.inputs.iter().map(|&s| Some(s)).collect()
                };
                let output = |s: Option<usize>| r.output.or(s);
                let moves: Vec<Terms> = (inputs.iter())
                    .map(|&s| {
                        let out = output(s)
                            .and_then(|s| at(&Count::State(r.ty, s)))
                            .map(|v| (v, 1));
                        let inp = s.and_then(|s| at(&Count::State(r.ty, s))).map(|v| (v, -1));
                        inp.into_iter().chain(out).collect()
                    })
                    .collect();
                by_id.entry(arc_id(i)).or_default().push(moves);
                for attr in &ir.types[r.ty].attrs {
                    let refers = |s: Option<usize>| {
                        s.and_then(|s| at(&Count::Refers(r.ty, attr.name.clone(), s)))
                    };
                    let old = format!("arc {i}.{}", attr.name);
                    let set = (a.updates.iter())
                        .find(|u| u.arc_variable == i && u.attribute == attr.name);
                    let new = match set.map(|u| &u.value.terms[..]) {
                        None => old.clone(),
                        Some([t]) => match &t.operand {
                            Operand::Param { name } => param_id(name),
                            _ => format!("arc {i}.{} set", attr.name),
                        },
                        Some(_) => format!("arc {i}.{} set", attr.name),
                    };
                    let leaves = inputs.iter().map(|&s| refers(s).map(|v| (v, -1)));
                    let enters = inputs.iter().map(|&s| refers(output(s)).map(|v| (v, 1)));
                    if new == old {
                        let both = leaves
                            .zip(enters)
                            .map(|(l, e)| l.into_iter().chain(e).collect());
                        by_id.entry(old).or_default().push(both.collect());
                    } else {
                        let l = leaves.map(|x| x.into_iter().collect()).collect();
                        by_id.entry(old).or_default().push(l);
                        let e = enters.map(|x| x.into_iter().collect()).collect();
                        by_id.entry(new).or_default().push(e);
                    }
                }
            }
            for parts in by_id.into_values() {
                let mut sums: Vec<BTreeMap<usize, i64>> = vec![BTreeMap::new()];
                for alternatives in parts {
                    sums = (sums.iter())
                        .flat_map(|s| {
                            alternatives.iter().map(move |alt| {
                                let mut s = s.clone();
                                for &(v, d) in alt {
                                    *s.entry(v).or_default() += d;
                                }
                                s
                            })
                        })
                        .collect();
                }
                for s in sums {
                    let row: Row = (s.into_iter().filter(|x| x.1 != 0).collect(), 0);
                    if !row.0.is_empty() && !rows.contains(&row) {
                        rows.push(row);
                    }
                }
            }
        }
        rows
    }

    fn exclude(
        &mut self,
        ci: usize,
        t: &Tracked,
        bad: &[Option<usize>],
        helper: Option<(usize, usize)>,
    ) -> Option<usize> {
        let root = t.ty;
        let fi = self.f.chan_fields[ci]
            .iter()
            .position(|(f, _)| *f == t.field)?;
        let counts = self.counts(root);
        let own = counts.iter().position(|c| *c == Count::Message(ci, fi))?;
        let mut rows = self.changes(&counts);
        let mut most: BTreeMap<usize, usize> = BTreeMap::new();
        for (v, c) in counts.iter().enumerate() {
            if let Count::State(ty, _) = c {
                if *ty != t.ty {
                    let next = counts.len() + most.len();
                    let m = *most.entry(*ty).or_insert(next);
                    rows.push((vec![(m, 1), (v, -1)], 0));
                }
            }
        }
        for s in bad {
            let known = s.and_then(|s| counts.iter().position(|c| *c == Count::State(t.ty, s)));
            let all = [own].into_iter().chain(known).chain(most.values().copied());
            rows.push((all.map(|v| (v, -1)).collect(), 1));
        }
        // Weights up to `w`: as many as one object can send or take of one message.
        let range = |w: i64| -> Vec<(i64, i64)> {
            (counts.iter())
                .map(|c| match c {
                    Count::State(..) => (-w, w),
                    Count::Message(c, f) if Some((*c, *f)) == helper => (-w, w),
                    _ => (-w, 0),
                })
                .chain(most.iter().map(|_| (0, w)))
                .collect()
        };
        let widest = range(MOST_WEIGHT);
        let fits = |y: &[i64]| {
            y.len() == widest.len()
                && y.iter().zip(&widest).all(|(y, r)| (r.0..=r.1).contains(y))
                && (rows.iter()).all(|(ts, b)| ts.iter().map(|&(v, a)| a * y[v]).sum::<i64>() >= *b)
        };
        if let Some(i) = (self.invariants.iter()).position(|i| i.root == root && fits(&i.found)) {
            return Some(i);
        }
        let low: Vec<bool> = (0..widest.len())
            .map(|v| matches!(counts.get(v), Some(Count::Message(..))))
            .collect();
        let found = (1..=MOST_WEIGHT).find_map(|w| solve(&rows, range(w), &low, &mut 20_000))?;
        self.invariants.push(Invariant {
            root,
            y: found[..counts.len()].to_vec(),
            counts,
            found,
            name: format!("Flight_{}", self.invariants.len()),
        });
        Some(self.invariants.len() - 1)
    }

    fn choose(&self, a: &ActionIr, set: &BTreeMap<usize, String>) -> Option<Vec<String>> {
        let value = |e: &Expr, vals: &BTreeMap<&str, f64>| -> Option<f64> {
            e.terms.iter().try_fold(0.0, |sum, t| {
                let v = match &t.operand {
                    Operand::Const { value } => value.parse::<f64>().ok()?,
                    Operand::Param { name } => *vals.get(name.as_str())?,
                    _ => return None,
                };
                Some(if t.negative { sum - v } else { sum + v })
            })
        };
        let holds = |g: &GuardIr, vals: &BTreeMap<&str, f64>| -> Option<bool> {
            let (l, r) = (value(&g.left, vals)?, value(&g.right, vals)?);
            let c = compare_lean_op(g.op, l, r);
            Some(c)
        };
        let mut tries = vec![1.0, 0.0];
        for t in a
            .guards
            .iter()
            .flat_map(|g| g.left.terms.iter().chain(&g.right.terms))
        {
            if let Operand::Const { value } = &t.operand {
                if let Ok(v) = value.parse::<f64>() {
                    tries.extend([v, v + 1.0, v - 1.0, -v]);
                }
            }
        }
        let mut vals: BTreeMap<&str, f64> = BTreeMap::new();
        for (pi, p) in a.params.iter().enumerate() {
            if set.contains_key(&pi) || p.boolean || p.reference.is_some() {
                continue;
            }
            let fit = tries.iter().find(|&&v| {
                let mut with = vals.clone();
                with.insert(&p.name, v);
                a.guards.iter().all(|g| holds(g, &with) != Some(false))
            })?;
            vals.insert(&p.name, *fit);
        }
        let text = |(pi, p): (usize, &conform_proto::ir::ParamIr)| {
            set.get(&pi).cloned().unwrap_or_else(|| {
                if p.boolean {
                    "false".to_owned()
                } else if p.reference.is_some() {
                    "⟨0⟩".to_owned()
                } else {
                    let v = vals.get(p.name.as_str()).copied().unwrap_or(0.0);
                    format!(
                        "({} : Int)",
                        (v * 10f64.powi(p.scale.into())).round() as i64
                    )
                }
            })
        };
        Some(a.params.iter().enumerate().map(text).collect())
    }

    fn firings(
        &self,
        ai: usize,
        tracked: &[Tracked],
        node: &Node,
        taken: Option<&'static str>,
        helper: Option<&Helper>,
    ) -> Vec<Firing> {
        let a = &self.ir.actions[ai];
        if !a
            .arc_variables
            .iter()
            .all(|r| single(r) || r.select.is_some())
            || (a.requires.iter()).any(|q| {
                a.arc_variables[q.member_arc_variable].bind.is_none()
                    && a.arc_variables[q.owner_arc_variable].select.is_none()
                    && a.arc_variables[q.member_arc_variable].select.is_none()
            })
        {
            return Vec::new();
        }
        // In an intermediate step before `Take`, skip actions whose `select` arc could move a tracked object.
        if taken.is_none()
            && a.arc_variables
                .iter()
                .any(|r| r.select.is_some() && tracked.iter().any(|t| t.ty == r.ty))
        {
            return Vec::new();
        }
        let rx = taken.and_then(|m| self.receiving(ai).map(|(_, r)| (m, r)));
        let set = rx.map_or(BTreeMap::new(), |(m, r)| sent(a, r, m));
        let Some(params) = self.choose(a, &set) else {
            return Vec::new();
        };
        let mut out = vec![Firing {
            action: ai,
            arcs: vec![String::new(); a.arc_variables.len()],
            params,
            before: Vec::new(),
            next: node.clone(),
        }];
        for (i, r) in a.arc_variables.iter().enumerate() {
            if r.select.is_some() {
                continue;
            }
            let sent = rx.and_then(|(m, rec)| {
                let (_, f) = rec.arcs.iter().find(|(x, _)| *x == i)?;
                Some((m, f))
            });
            let mut grown = Vec::new();
            for f in out {
                let fits = |s: Option<usize>| match s {
                    None => r.created,
                    Some(s) => !r.created && (r.inputs.is_empty() || r.inputs.contains(&s)),
                };
                let with = |arc: String, before: Vec<String>, at: Option<usize>| {
                    let mut next = f.next.clone();
                    if let (Some(t), Some(o)) = (at, r.output) {
                        next[t] = Some(o);
                    }
                    let mut arcs = f.arcs.clone();
                    arcs[i] = arc;
                    Firing {
                        action: ai,
                        arcs,
                        params: f.params.clone(),
                        before: f.before.iter().cloned().chain(before).collect(),
                        next,
                    }
                };
                if let Some((m, field)) = sent {
                    let same = |h: &Helper, t: &Tracked| {
                        m == "m2" && t.of == "m" && *field == h.key && t.field == h.own
                    };
                    let is = |t: &Tracked| {
                        t.ty == r.ty
                            && ((t.of == m && t.field == *field)
                                || helper.is_some_and(|h| same(h, t)))
                    };
                    if let Some(t) = tracked.iter().position(is) {
                        if fits(node[t]) {
                            grown.push(with(
                                format!("{m}.{}", message_field(field)),
                                Vec::new(),
                                Some(t),
                            ));
                        }
                    }
                    continue;
                }
                if r.bind.is_some() {
                    let Some(req) = a.requires.iter().find(|q| q.member_arc_variable == i) else {
                        continue;
                    };
                    let owner = req.owner_arc_variable;
                    if f.arcs[owner].is_empty() {
                        continue;
                    }
                    let oty = a.arc_variables[owner].ty;
                    let mut facts = Vec::new();
                    for (ii, inv) in self.ir.model_invariants.iter().enumerate() {
                        let (mut rs, mut ts) = (BTreeSet::new(), BTreeSet::new());
                        formula_relations_and_types(self.ir, &inv.formula, &mut rs, &mut ts);
                        if inv.ty == oty && rs.contains(&req.relation) {
                            facts.push(format!("thm_model_inv_{ii}_{}", ident_part(&inv.name)));
                        }
                    }
                    if facts.is_empty() {
                        continue;
                    }
                    let o = &f.arcs[owner];
                    let rf = self.names.rel_field(req.relation);
                    let rel = format!("st.{rf} ({o}) u q");
                    let sf = self.names.state_field(r.ty);
                    let states: Vec<String> = (r.inputs.iter())
                        .map(|&s| format!("st.{sf} u = {}", self.state(r.ty, Some(s))))
                        .collect();
                    let mut before = Vec::new();
                    for (n, fact) in facts.iter().enumerate() {
                        before.push(format!("have hI{i}_{n} := {fact} st hr"));
                        before.push(format!("unfold Prop_{fact} at hI{i}_{n}"));
                        before.push(format!("have hI{i}_{n} := hI{i}_{n} ({o}) (by simp_all)"));
                    }
                    let named: Vec<&str> = (r.inputs.iter())
                        .map(|&s| self.ir.types[r.ty].states[s].name.as_str())
                        .collect();
                    let what = format!(
                        "no rule of the model was found to make the {} of {} be {}",
                        r.name,
                        a.name,
                        named.join(" or ")
                    );
                    before.push(format!(
                        "obtain ⟨u{i}, ⟨q{i}, hu{i}⟩, hus{i}⟩ : ∃ u, (∃ q, {rel}) ∧ ({}) := by first | grind | (simp_all; done) | fail \"{}\"",
                        states.join(" ∨ "),
                        escape_lean_str(&what)
                    ));
                    if let Some(m) = self.f.mult.get(&(req.relation, true)) {
                        before.push(format!("have hM{i} := {m} st hr"));
                        before.push(format!("unfold Prop_{m} at hM{i}"));
                    }
                    before.push(format!(
                        "have hQ{i} := thm_no_qualifier_{} st hr _ _ _ hu{i}",
                        req.relation
                    ));
                    before.push(format!("subst hQ{i}"));
                    grown.push(with(format!("u{i}"), before, None));
                    continue;
                }
                for (t, tr) in tracked.iter().enumerate() {
                    let arc = tr.term();
                    let twice = (f.arcs.iter().zip(&a.arc_variables))
                        .any(|(x, v)| !x.is_empty() && v.ty == r.ty && *x == arc);
                    if tr.ty == r.ty && fits(node[t]) && taken.is_none() && !twice {
                        grown.push(with(arc, Vec::new(), Some(t)));
                    }
                }
                if r.created {
                    let seen: String = f
                        .arcs
                        .iter()
                        .zip(&a.arc_variables)
                        .filter(|(x, v)| !x.is_empty() && v.ty == r.ty)
                        .map(|(x, _)| format!("{x} :: "))
                        .collect();
                    // Not the id of a tracked object either, so that its node stays what it is.
                    let tracked: String = (tracked.iter())
                        .filter(|t| t.ty == r.ty)
                        .map(|t| format!("{} :: ", t.term()))
                        .collect();
                    let before = vec![
                        format!("obtain ⟨L{i}, hL{i}⟩ := thm_finite_{} st hr", r.ty),
                        format!(
                            "obtain ⟨n{i}, hn{i}⟩ := fresh_id_{} ({seen}{tracked}L{i})",
                            r.ty
                        ),
                        format!(
                            "have hf{i} : st.{} n{i} = none := by grind",
                            self.names.state_field(r.ty)
                        ),
                    ];
                    grown.push(with(format!("n{i}"), before, None));
                }
            }
            out = grown;
        }
        for (i, r) in a.arc_variables.iter().enumerate() {
            let Some(sel) = &r.select else {
                continue;
            };
            let sf = self.names.state_field(r.ty);
            let disj: Vec<String> = r
                .inputs
                .iter()
                .map(|&si| format!("st.{sf} x = some .{}", self.names.states[r.ty][si]))
                .collect();
            let mut grown = Vec::new();
            for mut f in out {
                let mut clauses = Vec::new();
                if !disj.is_empty() {
                    clauses.push(format!("({})", disj.join(" ∨ ")));
                }
                let mut ok = true;
                for req in &a.requires {
                    let rf = self.names.rel_field(req.relation);
                    if req.owner_arc_variable == i {
                        let tb = &f.arcs[req.member_arc_variable];
                        if tb.is_empty() {
                            ok = false;
                            break;
                        }
                        clauses.push(format!("st.{rf} x ({tb}) none"));
                    } else if req.member_arc_variable == i {
                        let fb = &f.arcs[req.owner_arc_variable];
                        if fb.is_empty() {
                            ok = false;
                            break;
                        }
                        clauses.push(format!("st.{rf} ({fb}) x none"));
                    }
                }
                if !ok {
                    continue;
                }
                if let Some(filter) = &sel.filter {
                    let Ok(af) = self.names.attr_field(r.ty, &filter.attribute) else {
                        continue;
                    };
                    let Ok(rhs) = translate_action_expr(
                        self.ir,
                        self.names,
                        ai,
                        &filter.value,
                        "st",
                        &f.arcs,
                        &f.params,
                        None,
                    ) else {
                        continue;
                    };
                    clauses.push(format!("st.{af} x = ({})", rhs.text));
                }
                let pred = if clauses.is_empty() {
                    "False".to_owned()
                } else {
                    clauses.join(" ∧ ")
                };
                f.before
                    .push(format!("obtain ⟨L{i}, hL{i}⟩ := thm_finite_{} st hr", r.ty));
                f.before.push(format!(
                    "obtain ⟨b{i}, hnd{i}, hmem{i}⟩ := filter_finite (fun x => {pred}) L{i}"
                ));
                f.arcs[i] = format!("b{i}");
                grown.push(f);
            }
            out = grown;
        }
        out
    }

    fn guards(&self, f: &Firing) -> Result<(Vec<String>, Vec<String>), String> {
        let a = &self.ir.actions[f.action];
        let (mut payload, mut rest) = (Vec::new(), Vec::new());
        for g in &a.guards {
            let side = |e: &Expr| {
                translate_action_expr(
                    self.ir, self.names, f.action, e, "st", &f.arcs, &f.params, None,
                )
            };
            let c = compare_lean_nums(side(&g.left)?, g.op, side(&g.right)?)?;
            let plain = (g.left.terms.iter().chain(&g.right.terms))
                .all(|t| matches!(t.operand, Operand::Const { .. } | Operand::Param { .. }));
            if plain { &mut payload } else { &mut rest }.push(format!("({c})"));
        }
        Ok((payload, rest))
    }

    fn known(&self, tracked: &[Tracked]) -> Vec<String> {
        let ir = self.ir;
        let of = |ty: usize| tracked.iter().any(|t| t.ty == ty);
        let attr = (ir.invariants.iter().enumerate())
            .filter(|(_, i)| of(i.ty))
            .map(|(n, i)| format!("thm_attr_inv_{n}_{}", ident_part(&i.name)));
        let model = (ir.model_invariants.iter().enumerate())
            .filter(|(_, i)| of(i.ty))
            .map(|(n, i)| format!("thm_model_inv_{n}_{}", ident_part(&i.name)));
        (attr.chain(model).enumerate())
            .flat_map(|(n, name)| {
                [
                    format!("have hk{n} := {name} st hr"),
                    format!("unfold Prop_{name} at hk{n}"),
                ]
            })
            .collect()
    }

    fn arguments(&self, f: &Firing, taken: Option<&str>, message: bool) -> String {
        let shape = &self.f.shapes[f.action];
        let fields = shape.fields.iter().map(|field| binder(field));
        let args = fields.filter(|b| message || *b != "rx_msg").map(|b| {
            if let Some(i) = shape.arc_binders.iter().position(|x| x == b) {
                return format!("({})", f.arcs[i]);
            }
            if let Some(i) = shape.param_binders.iter().position(|x| x == b) {
                return format!("({})", f.params[i]);
            }
            let own = |s: &str| taken.map_or(s.to_owned(), |m| format!("{s}_{m}"));
            match b {
                "event_time" => "st.clock".to_owned(),
                "h_clock_mono" => "(Int.le_refl _)".to_owned(),
                "rx_prefix" => own("pre"),
                "rx_msg" => taken.unwrap_or("m").to_owned(),
                "rx_suffix" => own("post"),
                "h_rx" => own("hsplit"),
                "h_next" => "rfl".to_owned(),
                // Any time will do: Lean checks the guards with it.
                _ if b.starts_with("t_") => "0".to_owned(),
                _ if b.starts_with("h_rx_") => "rfl".to_owned(),
                _ => "(by way_side)".to_owned(),
            }
        });
        args.collect::<Vec<_>>().join(" ")
    }

    fn emit_common(&mut self, w: &mut SourceWriter) {
        let ir = self.ir;
        w.line("/-- Exactly `n` things have the property. -/");
        w.line("def Exactly {α : Type} (P : α → Prop) (n : Nat) : Prop :=");
        w.line("  ∃ L : List α, L.Nodup ∧ L.length = n ∧ ∀ x, x ∈ L ↔ P x");
        w.line(
            "theorem exactly_step {α : Type} [DecidableEq α] {P Q : α → Prop} {n : Nat} (a : α)",
        );
        w.line("    (h : Exactly P n) (same : ∀ x, x ≠ a → (Q x ↔ P x)) : ∃ n', Exactly Q n' ∧");
        w.line("      (P a → Q a → n' = n) ∧ (P a → ¬ Q a → n' + 1 = n) ∧ (¬ P a → Q a → n' = n + 1) ∧");
        w.line("      (¬ P a → ¬ Q a → n' = n) := by");
        w.line("  obtain ⟨L, hn, hl, hm⟩ := h");
        w.line("  by_cases hp : P a <;> by_cases hq : Q a");
        w.line("  · exact ⟨n, ⟨L, hn, hl, by grind⟩, by simp_all⟩");
        w.line("  · have ha : a ∈ L := (hm a).2 hp");
        w.line("    have hle := List.length_erase_of_mem ha");
        w.line("    have hpos := List.length_pos_of_mem ha");
        w.line("    refine ⟨n - 1, ⟨L.erase a, hn.erase a, by omega, fun x => ?_⟩, by grind⟩");
        w.line("    rw [hn.mem_erase_iff]");
        w.line("    grind");
        w.line("  · refine ⟨n + 1, ⟨a :: L, List.nodup_cons.2 ⟨by grind, hn⟩, by simp [hl], fun x => ?_⟩, by simp_all⟩");
        w.line("    grind");
        w.line("  · exact ⟨n, ⟨L, hn, hl, by grind⟩, by simp_all⟩");
        w.blank();
        for ti in 0..ir.types.len() {
            let id = &self.names.ty_id[ti];
            w.line(&format!(
                "theorem fresh_id_{ti} (L : List {id}) : ∃ x, x ∉ L := by"
            ));
            w.line(&format!(
                "  have h : ∃ n, ∀ x : {id}, x ∈ L → x.val < n := by"
            ));
            w.line("    induction L with");
            w.line("    | nil => exact ⟨0, by simp⟩");
            w.line("    | cons a L ih =>");
            w.line("      obtain ⟨n, hn⟩ := ih");
            w.line("      refine ⟨n + a.val + 1, fun x hx => ?_⟩");
            w.line("      rcases List.mem_cons.1 hx with h | h");
            w.line("      · subst h; omega");
            w.line("      · have := hn x h; omega");
            w.line("  obtain ⟨n, hn⟩ := h");
            w.line("  exact ⟨⟨n⟩, fun hx => Nat.lt_irrefl n (hn _ hx)⟩");
            w.blank();
        }
        w.line("theorem filter_finite {α : Type} [DecidableEq α] (P : α → Prop) :");
        w.line("    ∀ L : List α, ∃ B : List α, B.Nodup ∧ ∀ x, x ∈ B ↔ x ∈ L ∧ P x");
        w.line("  | [] => ⟨[], List.nodup_nil, by simp⟩");
        w.line("  | a :: L => by");
        w.line("      obtain ⟨B, hnd, hmem⟩ := filter_finite P L");
        w.line("      by_cases hp : P a");
        w.line("      · by_cases ha : a ∈ B");
        w.line("        · exact ⟨B, hnd, fun x => by grind⟩");
        w.line("        · exact ⟨a :: B, List.nodup_cons.mpr ⟨ha, hnd⟩, fun x => by grind⟩");
        w.line("      · exact ⟨B, hnd, fun x => by grind⟩");
        w.blank();
        let mut made: BTreeSet<usize> = BTreeSet::new();
        for a in &ir.actions {
            made.extend(
                a.arc_variables
                    .iter()
                    .filter(|r| r.created || r.select.is_some())
                    .map(|r| r.ty),
            );
        }
        for ti in made {
            let sf = self.names.state_field(ti);
            let body = format!(
                "∃ L : List {}, ∀ x, st.{sf} x ≠ none → x ∈ L",
                self.names.ty_id[ti]
            );
            self.induction(
                w,
                &format!("finite_{ti}"),
                &body,
                "⟨[], by simp [Init]⟩",
                |ai, shape| {
                    let arcs: Vec<(String, bool)> =
                        (ir.actions[ai].arc_variables.iter().enumerate())
                            .filter(|(_, r)| r.ty == ti && r.output.is_some())
                            .map(|(i, r)| (shape.arc_binders[i].clone(), single(r)))
                            .collect();
                    if arcs.is_empty() {
                        return None;
                    }
                    let list = arcs.iter().fold("L".to_owned(), |l, (b, one)| {
                        if *one {
                            format!("({b} :: {l})")
                        } else {
                            format!("({b} ++ {l})")
                        }
                    });
                    Some(vec![
                        "obtain ⟨L, hL⟩ := ih".to_owned(),
                        format!("exact ⟨{list}, by intro x hx; have := hL x; grind⟩"),
                    ])
                },
            );
        }
        for ri in 0..ir.relations.len() {
            let body = format!("∀ a b q, st.{} a b q → q = none", self.names.rel_field(ri));
            self.induction(
                w,
                &format!("no_qualifier_{ri}"),
                &body,
                "by simp [Init]",
                |ai, _| {
                    (ir.actions[ai].ops.iter().any(|o| o.relation == ri))
                        .then(|| vec!["intro a b q hq; have := ih a b q; grind".to_owned()])
                },
            );
        }
    }

    fn induction(
        &self,
        w: &mut SourceWriter,
        name: &str,
        body: &str,
        init: &str,
        touched: impl Fn(usize, &ActionShape) -> Option<Vec<String>>,
    ) {
        w.line(&format!(
            "theorem thm_{name} : ∀ st, Reachable st → {body} := by"
        ));
        w.line("  intro st hr");
        w.line("  induction hr with");
        w.line(&format!("  | init => exact {init}"));
        w.line("  | @step st st' hr hs ih =>");
        w.line("    cases hs with");
        for (ai, shape) in self.f.shapes.iter().enumerate() {
            let binders: Vec<&str> = shape.fields.iter().map(|f| binder(f)).collect();
            w.line(&format!("    | {} h =>", self.names.action_short[ai]));
            w.line(&format!("      obtain ⟨{}⟩ := h", binders.join(", ")));
            w.line("      subst h_next");
            match touched(ai, shape) {
                Some(lines) => lines.iter().for_each(|l| w.line(&format!("      {l}"))),
                None => w.line("      exact ih"),
            }
        }
        w.blank();
    }

    fn sum(&self, inv: &Invariant, k: &str) -> String {
        let mut s = "0".to_owned();
        let mut types = BTreeSet::new();
        for (v, c) in inv
            .counts
            .iter()
            .enumerate()
            .filter(|(v, _)| inv.y[*v] != 0)
        {
            match c {
                Count::State(t, _) => {
                    if types.insert(*t) {
                        s += &format!(
                            " + {}_w{t} (st.{} ({k}))",
                            inv.name,
                            self.names.state_field(*t)
                        );
                    }
                }
                Count::Message(..) => {
                    s += &weight(inv.y[v], &format!("({} : Int)", self.carrying(c, k)))
                }
                Count::Refers(..) => s += &weight(inv.y[v], &format!("(c{v} : Int)")),
            }
        }
        s
    }

    fn carrying(&self, c: &Count, k: &str) -> String {
        let Count::Message(ci, fi) = c else {
            unreachable!("a message")
        };
        let f = message_field(&self.f.chan_fields[*ci][*fi].0);
        format!("st.chan_{ci}.countP (fun x => decide (x.{f} = {k}))")
    }

    fn emit_invariant(&self, w: &mut SourceWriter, inv: &Invariant) {
        let ir = self.ir;
        let name = &inv.name;
        let mut weights = Vec::new();
        for (ti, ty) in ir.types.iter().enumerate() {
            let of = |s: usize| {
                let v = inv.counts.iter().position(|c| *c == Count::State(ti, s));
                v.map_or(0, |v| inv.y[v])
            };
            let ys: Vec<i64> = (0..ty.states.len()).map(of).collect();
            if ys.iter().all(|&y| y == 0) {
                continue;
            }
            let fun = format!("{name}_w{ti}");
            w.line(&format!(
                "def {fun} : Option {} → Int",
                self.names.ty_state[ti]
            ));
            w.line("  | none => 0");
            for (s, y) in ys.iter().enumerate() {
                w.line(&format!("  | some .{} => {y}", self.names.states[ti][s]));
            }
            let most = ys.iter().copied().max().unwrap_or(0).max(0);
            w.line(&format!("theorem {fun}_le : ∀ o, {fun} o ≤ {most} := by"));
            w.line("  intro o; cases o with");
            w.line("  | none => decide");
            w.line("  | some s => cases s <;> decide");
            weights.push(fun);
        }
        let refers: Vec<usize> = (0..inv.y.len())
            .filter(|&v| inv.y[v] != 0 && matches!(inv.counts[v], Count::Refers(..)))
            .collect();
        let property = |v: usize| match &inv.counts[v] {
            Count::Refers(t, a, s) => format!(
                "(fun x => st.{} x = {} ∧ st.{} x = k)",
                self.names.state_field(*t),
                self.state(*t, Some(*s)),
                self.names.attrs[*t][a]
            ),
            _ => unreachable!("an object that refers"),
        };
        let mut body = format!("∀ k : {}, ", self.names.ty_id[inv.root]);
        if !refers.is_empty() {
            let vars: Vec<String> = refers.iter().map(|v| format!("c{v}")).collect();
            body += &format!("∃ {} : Nat, ", vars.join(" "));
            for &v in &refers {
                body += &format!("Exactly {} c{v} ∧ ", property(v));
            }
        }
        body += &format!("0 ≤ {}", self.sum(inv, "k"));
        let fold: String = weights.iter().map(|f| format!(", {f}")).collect();
        let zero = "0, ".repeat(refers.len()) + &"⟨[], by simp [Init]⟩, ".repeat(refers.len());
        let init = if refers.is_empty() {
            format!("by intro k; simp [Init{fold}]")
        } else {
            format!("by intro k; exact ⟨{zero}by simp [Init{fold}]⟩")
        };
        let used = |c: &Count| {
            inv.counts
                .iter()
                .zip(&inv.y)
                .any(|(x, y)| x == c && *y != 0)
        };
        self.induction(w, name, &body, &init, |ai, shape| {
            let a = &ir.actions[ai];
            let arcs = || a.arc_variables.iter().filter(|r| r.output.is_some());
            let chans = ir.channels.iter().enumerate().any(|(ci, c)| {
                let moves = a.emits.iter().any(|e| e.message == c.message)
                    || self.receiving(ai).is_some_and(|(r, _)| r == ci);
                moves && (0..self.f.chan_fields[ci].len()).any(|f| used(&Count::Message(ci, f)))
            });
            let states = arcs().any(|r| (0..ir.types[r.ty].states.len()).any(|s| used(&Count::State(r.ty, s))));
            let refs = |t: usize| {
                (inv.counts.iter().zip(&inv.y))
                    .any(|(c, y)| *y != 0 && matches!(c, Count::Refers(x, ..) if *x == t))
            };
            if !chans && !states && !a.arc_variables.iter().any(|r| refs(r.ty)) {
                return None;
            }
            let mut l = vec!["intro k".to_owned()];
            if refers.is_empty() {
                l.push("have hk := ih k".to_owned());
            } else {
                let names: String = refers.iter().map(|v| format!("c{v}, ")).collect();
                let hyps: String = refers.iter().map(|v| format!("hc{v}, ")).collect();
                l.push(format!("obtain ⟨{names}{hyps}hk⟩ := ih k"));
                let mut wit = Vec::new();
                let mut proofs = Vec::new();
                for &v in &refers {
                    let Count::Refers(t, ..) = &inv.counts[v] else { continue };
                    match a.arc_variables.iter().position(|r| r.ty == *t) {
                        Some(i) => {
                            let b = &shape.arc_binders[i];
                            let next = self.next_property(ai, shape, &inv.counts[v]);
                            l.push(format!("obtain ⟨d{v}, hd{v}, ha{v}, hb{v}, hx{v}, hy{v}⟩ := exactly_step (Q := {next}) {b} hc{v} (by intro x hx; simp [hx])"));
                            wit.push(format!("d{v}"));
                            proofs.push(format!("hd{v}"));
                        }
                        None => {
                            wit.push(format!("c{v}"));
                            proofs.push(format!("hc{v}"));
                        }
                    }
                }
                l.push(format!("refine ⟨{}, {}, ?_⟩", wit.join(", "), proofs.join(", ")));
            }
            let rx = if self.receiving(ai).is_some() { "h_rx, " } else { "" };
            l.push(format!("try simp only [{rx}List.countP_append, List.countP_cons, List.countP_nil] at hk ⊢"));
            let grind = format!("grind [{}]", weights.join(", "));
            l.push(format!("first | {grind} | (simp_all <;> {grind}) | {grind}"));
            Some(l)
        });
    }

    fn next_property(&self, ai: usize, shape: &ActionShape, c: &Count) -> String {
        let Count::Refers(t, attr, s) = c else {
            unreachable!("an object that refers")
        };
        let a = &self.ir.actions[ai];
        let i = a
            .arc_variables
            .iter()
            .position(|r| r.ty == *t)
            .expect("its arc");
        let b = &shape.arc_binders[i];
        let (sf, af) = (self.names.state_field(*t), &self.names.attrs[*t][attr]);
        let state = match a.arc_variables[i].output {
            Some(o) => format!(
                "(if x = {b} then {} else st.{sf} x)",
                self.state(*t, Some(o))
            ),
            None => format!("st.{sf} x"),
        };
        let set = a
            .updates
            .iter()
            .find(|u| u.arc_variable == i && u.attribute == *attr);
        let value = set.and_then(|u| {
            translate_action_expr(
                self.ir,
                self.names,
                ai,
                &u.value,
                "st",
                &shape.arc_binders,
                &shape.param_binders,
                None,
            )
            .ok()
        });
        let value = match value {
            Some(v) => format!("(if x = {b} then {} else st.{af} x)", v.text),
            None => format!("st.{af} x"),
        };
        format!(
            "fun x => {state} = {} ∧ {value} = k",
            self.state(*t, Some(*s))
        )
    }

    fn contradiction(
        &self,
        inv: &Invariant,
        ci: usize,
        t: &Tracked,
        hyp: &str,
        helper: Option<(usize, usize)>,
    ) -> Vec<String> {
        let field = message_field(&t.field);
        let id = format!("m.{field}");
        let fi = self.f.chan_fields[ci]
            .iter()
            .position(|(f, _)| *f == t.field)
            .unwrap_or(0);
        let mut l = vec!["exfalso".to_owned()];
        let refers: Vec<usize> = (0..inv.y.len())
            .filter(|&v| inv.y[v] != 0 && matches!(inv.counts[v], Count::Refers(..)))
            .collect();
        if refers.is_empty() {
            l.push(format!("have hy := thm_{} st hr ({id})", inv.name));
        } else {
            let skip: String = refers
                .iter()
                .map(|v| format!("c{v}, "))
                .chain(refers.iter().map(|_| "_, ".to_owned()))
                .collect();
            l.push(format!(
                "obtain ⟨{skip}hy⟩ := thm_{} st hr ({id})",
                inv.name
            ));
        }
        l.push(format!(
            "have hc : 0 < {} := List.countP_pos_iff.2 ⟨m, hm, by simp⟩",
            self.carrying(&Count::Message(ci, fi), &id)
        ));
        if let Some((c, f)) = helper {
            l.push(format!(
                "have hz : {} = 0 := List.countP_eq_zero.2 (fun x hx he => hno ⟨x, hx, by simpa using he⟩)",
                self.carrying(&Count::Message(c, f), &id)
            ));
        }
        let mut types = BTreeSet::new();
        for (c, y) in inv.counts.iter().zip(&inv.y) {
            if let Count::State(ty, _) = c {
                if *y != 0 && types.insert(*ty) {
                    let sf = self.names.state_field(*ty);
                    if *ty == t.ty {
                        l.push(format!("simp only [{hyp}, {}_w{ty}] at hy", inv.name));
                    } else {
                        l.push(format!(
                            "have hw{ty} := {}_w{ty}_le (st.{sf} ({id}))",
                            inv.name
                        ));
                    }
                }
            }
        }
        l.push("omega".to_owned());
        l
    }
}

fn compare_lean_op(op: CmpOp, l: f64, r: f64) -> bool {
    match lean_cmp_op(op) {
        "=" => l == r,
        "≠" => l != r,
        "<" => l < r,
        "≤" => l <= r,
        ">" => l > r,
        _ => l >= r,
    }
}

fn combinations(ir: &Ir, tracked: &[Tracked]) -> Vec<Node> {
    tracked.iter().fold(vec![Vec::new()], |nodes, t| {
        let states = || std::iter::once(None).chain((0..ir.types[t.ty].states.len()).map(Some));
        (nodes.iter())
            .flat_map(|n| states().map(move |s| n.iter().copied().chain([s]).collect()))
            .collect()
    })
}

fn tracked_by(ir: &Ir, ci: usize, of: &'static str) -> Vec<Tracked> {
    let mut out = BTreeSet::new();
    for r in ir.channels[ci].last_resort() {
        for (arc, field) in &r.arcs {
            let ty = ir.actions[r.to].arc_variables[*arc].ty;
            out.insert(Tracked {
                ty,
                of,
                field: field.clone(),
            });
        }
    }
    out.into_iter().collect()
}

fn node_name(n: &Node) -> String {
    let each: Vec<String> = n
        .iter()
        .map(|s| s.map_or("n".to_owned(), |s| s.to_string()))
        .collect();
    each.join("_")
}

fn situation(ir: &Ir, tracked: &[Tracked], node: &Node) -> String {
    let each: Vec<String> = (tracked.iter().zip(node))
        .map(|(t, x)| {
            let state = x.map_or("absent", |x| &ir.types[t.ty].states[x].name);
            format!("the {} of {} is {state}", ir.types[t.ty].name, t.field)
        })
        .collect();
    each.join(" and ")
}

pub(super) fn emit_receivable(
    w: &mut SourceWriter,
    ir: &Ir,
    names: &LeanNames,
    f: &Facts,
    theorems: &mut Vec<LeanTheoremSpec>,
    theorem_lines: &mut BTreeMap<String, (usize, usize)>,
) -> Result<(), Vec<LeanDiagnostic>> {
    let mut s = Search::new(ir, names, f);
    let mut start = w.cur_line();
    s.emit_common(w);
    for ci in 0..ir.channels.len() {
        let name = emit_channel(w, &mut s, ci)?;
        let ch = &ir.channels[ci];
        theorem_lines.insert(name.clone(), (start, w.cur_line() - 1));
        w.blank();
        start = w.cur_line();
        let to: Vec<&str> = ch
            .last_resort()
            .map(|r| ir.actions[r.to].name.as_str())
            .collect();
        theorems.push(LeanTheoremSpec {
            lean_name: name,
            kind: LeanTheoremKind::Receivable,
            subject: ch.name(ir),
            description: format!(
                "every {} in flight can still be taken by {}",
                ch.message,
                to.join(" or ")
            ),
            dependencies: Vec::new(),
        });
    }
    Ok(())
}

fn emit_channel(
    w: &mut SourceWriter,
    s: &mut Search,
    ci: usize,
) -> Result<String, Vec<LeanDiagnostic>> {
    let (ir, names) = (s.ir, s.names);
    let ch = &ir.channels[ci];
    let fail = |m: String| vec![diag("unsupported_receivable", ch.name(ir), m)];
    let to: Vec<&str> = ch
        .last_resort()
        .map(|r| ir.actions[r.to].name.as_str())
        .collect();
    let thm = s.theorems.alloc(format!(
        "thm_receivable_{}_{}",
        message_part(ir, &ch.message),
        ident_part(&to.join("_"))
    ));

    w.line(&format!(
        "inductive Takes_{ci} (rx_msg : ChanMsg_{ci}) (st st' : State) : Prop where"
    ));
    for r in ch.last_resort() {
        w.line(&format!(
            "  | {} (h_step : Step st st')",
            names.action_short[r.to]
        ));
        for field in s.f.shapes[r.to]
            .fields
            .iter()
            .filter(|x| binder(x) != "rx_msg")
        {
            w.line(&format!("    {field}"));
        }
        w.line(&format!("    : Takes_{ci} rx_msg st st'"));
    }
    w.line(&format!(
        "inductive Way_{ci} (m : ChanMsg_{ci}) : State → Prop where"
    ));
    w.line(&format!(
        "  | take {{st st'}} : Takes_{ci} m st st' → Way_{ci} m st"
    ));
    w.line(&format!(
        "  | step {{st st'}} : Step st st' → Way_{ci} m st' → Way_{ci} m st"
    ));
    w.blank();

    emit_payload(w, s, ci).map_err(fail)?;
    let own = tracked_by(ir, ci, "m");
    let all = combinations(ir, &own);
    if all.len() > 4096 {
        return Err(fail("its receivers name too many objects".to_owned()));
    }
    let plan = ways(s, ci, &own, &all, None, &BTreeMap::new());
    let mut proofs: BTreeMap<Node, Vec<String>> = BTreeMap::new();
    let mut open: Vec<Node> = all
        .iter()
        .filter(|n| !plan.contains_key(*n))
        .cloned()
        .collect();
    let unsupported = |r: &&ReceiverIr| {
        let a = &ir.actions[r.to];
        !a.arc_variables
            .iter()
            .all(|x| single(x) || x.select.is_some())
            || (a.requires.iter()).any(|q| {
                a.arc_variables[q.member_arc_variable].bind.is_none()
                    && a.arc_variables[q.owner_arc_variable].select.is_none()
                    && a.arc_variables[q.member_arc_variable].select.is_none()
            })
            || (a.arc_variables.iter().enumerate()).any(|(i, x)| {
                !x.created
                    && x.select.is_none()
                    && x.bind.is_none()
                    && !r.arcs.iter().any(|(j, _)| *j == i)
            })
    };

    for (t, tr) in own.iter().enumerate() {
        let states: Vec<Option<usize>> = combinations(ir, &own[t..=t])
            .into_iter()
            .map(|n| n[0])
            .collect();
        let bad: Vec<Option<usize>> = (states.into_iter())
            .filter(|x| open.iter().any(|n| n[t] == *x) && !plan.keys().any(|n| n[t] == *x))
            .collect();
        let mut groups = vec![bad.clone()];
        groups.extend(bad.iter().map(|&x| vec![x]));
        for g in groups {
            if g.is_empty() || !open.iter().any(|n| g.contains(&n[t])) {
                continue;
            }
            let before = s.invariants.len();
            if let Some(i) = s.exclude(ci, tr, &g, None) {
                if s.invariants.len() > before {
                    s.emit_invariant(w, &s.invariants[i]);
                }
                for n in open.iter().filter(|n| g.contains(&n[t])) {
                    proofs.insert(
                        n.clone(),
                        s.contradiction(&s.invariants[i], ci, tr, &format!("h{t}"), None),
                    );
                }
                open.retain(|n| !g.contains(&n[t]));
            }
        }
    }
    emit_ways(w, s, ci, &own, &plan, None);

    // States that only another message with the same id can end: that message is taken first.
    for (t, tr) in own.iter().enumerate() {
        let root = tr.ty;
        for (cj, fields) in
            s.f.chan_fields
                .iter()
                .enumerate()
                .filter(|(cj, _)| *cj != ci)
        {
            for (fj, (key, _)) in (fields.iter().enumerate())
                .filter(|(_, (_, t))| matches!(t, LeanFieldType::Ref(t) if *t == root))
            {
                let bad: BTreeSet<Option<usize>> = open.iter().map(|n| n[t]).collect();
                if bad.is_empty() {
                    continue;
                }
                let mut tracked = own.clone();
                let extra: Vec<Tracked> = (tracked_by(ir, cj, "m2").into_iter())
                    .filter(|e| {
                        !(e.field == *key
                            && own.iter().any(|o| o.ty == e.ty && o.field == tr.field))
                    })
                    .collect();
                tracked.extend(extra.iter().cloned());
                let nodes = combinations(ir, &tracked);
                if nodes.len() > 4096 {
                    continue;
                }
                let link = Helper {
                    channel: cj,
                    key,
                    own: &tr.field,
                    lemmas: format!("way_{ci}_t{t}_c{cj}_f{fj}"),
                };
                let with = ways(s, ci, &tracked, &nodes, Some(&link), &plan);
                let mut written = false;
                for x in bad {
                    let here: Vec<Node> = open.iter().filter(|n| n[t] == x).cloned().collect();
                    let rest = combinations(ir, &extra);
                    let full = |n: &Node, r: &Node| n.iter().chain(r).copied().collect::<Node>();
                    if !here
                        .iter()
                        .all(|n| rest.iter().all(|r| with.contains_key(&full(n, r))))
                    {
                        continue;
                    }
                    let before = s.invariants.len();
                    let Some(i) = s.exclude(ci, tr, &[x], Some((cj, fj))) else {
                        continue;
                    };
                    if s.invariants.len() > before {
                        s.emit_invariant(w, &s.invariants[i]);
                    }
                    emit_payload(w, s, cj).map_err(fail)?;
                    if !written {
                        emit_ways(w, s, ci, &tracked, &with, Some(&link));
                        written = true;
                    }
                    let (g, h) = (message_field(key), message_field(&tr.field));
                    for n in here {
                        let mut l = vec![
                            format!("by_cases hno : ∃ x ∈ st.chan_{cj}, x.{g} = m.{h}"),
                            "· obtain ⟨m2, hm2, hkey⟩ := hno".to_owned(),
                        ];
                        let hyps: String = (0..own.len()).map(|i| format!(" h{i}")).collect();
                        cases(
                            ir,
                            names,
                            &extra,
                            own.len(),
                            &mut Vec::new(),
                            2,
                            &mut l,
                            &|r| {
                                let more: String = (own.len()..tracked.len())
                                    .map(|i| format!(" h{i}"))
                                    .collect();
                                vec![format!(
                                    "exact {}_{} st m hr hm m2 hm2 hkey{hyps}{more}",
                                    link.lemmas,
                                    node_name(&full(&n, r))
                                )]
                            },
                        );
                        let no = s.contradiction(
                            &s.invariants[i],
                            ci,
                            tr,
                            &format!("h{t}"),
                            Some((cj, fj)),
                        );
                        l.extend(
                            no.iter()
                                .enumerate()
                                .map(|(i, x)| format!("{}{x}", if i == 0 { "· " } else { "  " })),
                        );
                        proofs.insert(n, l);
                    }
                    open.retain(|n| n[t] != x);
                }
            }
        }
    }
    // A receiver outside what the search reads could be the way that is missing: say so, do not call it stuck.
    if !open.is_empty() {
        if let Some(r) = ch.last_resort().find(unsupported) {
            return Err(fail(format!(
                "{}: a receiver with several objects in one arc, or an object the message does not name is not supported",
                ir.actions[r.to].name
            )));
        }
    }

    w.line(&format!(
        "theorem {thm} : ∀ st m, Reachable st → m ∈ st.chan_{ci} → Way_{ci} m st := by"
    ));
    w.line("  intro st m hr hm");
    let hyps: String = (0..own.len()).map(|i| format!(" h{i}")).collect();
    let mut l = Vec::new();
    cases(ir, names, &own, 0, &mut Vec::new(), 0, &mut l, &|n| {
        if plan.contains_key(n) {
            vec![format!("exact way_{ci}_{} st m hr hm{hyps}", node_name(n))]
        } else if let Some(p) = proofs.get(n) {
            p.clone()
        } else {
            let what = format!(
                "no way found for {} to a receiver while {}",
                ch.message,
                situation(ir, &own, n)
            );
            vec![format!("fail \"{}\"", escape_lean_str(&what))]
        }
    });
    l.iter().for_each(|x| w.line(&format!("  {x}")));
    Ok(thm)
}

struct Helper<'a> {
    channel: usize,
    key: &'a str,
    own: &'a str,
    /// What the names of its lemmas begin with. The letters keep them apart from `way_<channel>_<node>`.
    lemmas: String,
}

#[allow(clippy::too_many_arguments)]
fn cases(
    ir: &Ir,
    names: &LeanNames,
    tracked: &[Tracked],
    first: usize,
    node: &mut Node,
    indent: usize,
    out: &mut Vec<String>,
    leaf: &dyn Fn(&Node) -> Vec<String>,
) {
    let pad = " ".repeat(indent);
    let Some(t) = tracked.get(node.len()) else {
        out.extend(leaf(node).iter().map(|l| format!("{pad}{l}")));
        return;
    };
    let h = first + node.len();
    out.push(format!(
        "{pad}rcases h{h} : st.{} {}.{} with _ | s{h}",
        names.state_field(t.ty),
        t.of,
        message_field(&t.field)
    ));
    let mut each = |x: Option<usize>, pad: usize, out: &mut Vec<String>| {
        node.push(x);
        let mut sub = Vec::new();
        cases(ir, names, tracked, first, node, 0, &mut sub, leaf);
        node.pop();
        for (i, l) in sub.iter().enumerate() {
            out.push(format!(
                "{}{}{l}",
                " ".repeat(pad),
                if i == 0 { "· " } else { "  " }
            ));
        }
    };
    each(None, indent, out);
    out.push(format!("{pad}· cases s{h}"));
    for x in 0..ir.types[t.ty].states.len() {
        each(Some(x), indent + 2, out);
    }
}

fn ways(
    s: &Search,
    ci: usize,
    tracked: &[Tracked],
    nodes: &[Node],
    helper: Option<&Helper>,
    without: &BTreeMap<Node, (usize, Move)>,
) -> BTreeMap<Node, (usize, Move)> {
    let ir = s.ir;
    let mut found: BTreeMap<Node, (usize, Move)> = BTreeMap::new();
    let mut maybe: BTreeMap<Node, Vec<Firing>> = BTreeMap::new();
    let taking = |n: &Node, channel: usize, m: &'static str| -> Vec<Firing> {
        (ir.channels[channel].last_resort())
            .flat_map(|r| s.firings(r.to, tracked, n, Some(m), helper))
            .collect()
    };
    let certain = |f: &Firing| s.guards(f).is_ok_and(|(_, rest)| rest.is_empty());
    for n in nodes {
        let takes = taking(n, ci, "m");
        if takes.iter().any(certain) {
            let takes = takes.into_iter().filter(certain).collect();
            found.insert(n.clone(), (found.len(), Move::Take(takes)));
        } else if !takes.is_empty() {
            maybe.insert(n.clone(), takes);
        }
    }
    let own = helper.map_or(tracked.len(), |_| without.keys().next().map_or(0, Vec::len));
    loop {
        let mut more = Vec::new();
        for n in nodes.iter().filter(|n| !found.contains_key(*n)) {
            let free = (0..ir.actions.len()).filter(|&ai| s.receiving(ai).is_none());
            let mut step = free
                .flat_map(|ai| s.firings(ai, tracked, n, None, helper))
                .filter(certain)
                .find(|f| found.contains_key(&f.next))
                .map(|f| Move::Step(f, helper.is_some()));
            if let (None, Some(h)) = (&step, helper) {
                step = (taking(n, h.channel, "m2").into_iter())
                    .filter(certain)
                    .find(|f| without.contains_key(&f.next[..own]))
                    .map(|f| Move::Step(f, false));
            }
            if let Some(m) = step {
                more.push((n.clone(), m));
            }
        }
        if more.is_empty() {
            // Only guards over objects are left: they may cover every case together. Lean decides.
            let Some((n, takes)) = maybe.pop_first() else {
                return found;
            };
            if !found.contains_key(&n) {
                found.insert(n, (found.len(), Move::Take(takes)));
            }
            continue;
        }
        for (n, m) in more {
            found.insert(n, (found.len(), m));
        }
    }
}

fn emit_ways(
    w: &mut SourceWriter,
    s: &Search,
    ci: usize,
    tracked: &[Tracked],
    plan: &BTreeMap<Node, (usize, Move)>,
    helper: Option<&Helper>,
) {
    let (ir, names) = (s.ir, s.names);
    let prefix = |with: bool| match helper {
        Some(h) if with => h.lemmas.clone(),
        _ => format!("way_{ci}"),
    };
    let mut order: Vec<_> = plan.iter().collect();
    order.sort_by_key(|(_, (at, _))| *at);
    for (n, (_, mv)) in order {
        let mut binders =
            format!("(st : State) (m : ChanMsg_{ci}) (hr : Reachable st) (hm : m ∈ st.chan_{ci})");
        if let Some(h) = helper {
            binders += &format!(
                " (m2 : ChanMsg_{0}) (hm2 : m2 ∈ st.chan_{0}) (hkey : m2.{1} = m.{2})",
                h.channel,
                message_field(h.key),
                message_field(h.own)
            );
        }
        for (i, (t, x)) in tracked.iter().zip(n).enumerate() {
            binders += &format!(
                " (h{i} : st.{} {}.{} = {})",
                names.state_field(t.ty),
                t.of,
                message_field(&t.field),
                s.state(t.ty, *x)
            );
        }
        w.line(&format!(
            "theorem {}_{} {binders} : Way_{ci} m st := by",
            prefix(true),
            node_name(n)
        ));
        w.line("  obtain ⟨pre_m, post_m, hsplit_m⟩ := List.append_of_mem hm");
        if helper.is_some() {
            w.line("  obtain ⟨pre_m2, post_m2, hsplit_m2⟩ := List.append_of_mem hm2");
        }
        for (c, m) in [(ci, "m")]
            .into_iter()
            .chain(helper.map(|h| (h.channel, "m2")))
        {
            if s.payloads.get(&c) == Some(&true) {
                w.line(&format!("  have hp_{m} := thm_payload_{c} st hr {m} h{m}"));
            }
        }
        if !ir.relations.is_empty() {
            w.line("  have hlive := thm_rel_endpoints_live st hr");
            w.line("  unfold Prop_RelEndpointsLive at hlive");
        }
        match mv {
            Move::Step(f, with) => {
                f.before.iter().for_each(|l| w.line(&format!("  {l}")));
                let taken = (s.receiving(f.action).is_some()).then_some("m2");
                w.line(&format!(
                    "  have hs := Step.{} ({}.mk (st := st) {})",
                    names.action_short[f.action],
                    names.actions[f.action],
                    s.arguments(f, taken, true)
                ));
                let own = if *with || helper.is_none() {
                    n.len()
                } else {
                    tracked.iter().filter(|t| t.of == "m").count()
                };
                let next: Node = f.next[..own].to_vec();
                let more = if *with { " m2 (by way_side) hkey" } else { "" };
                let sides = " (by way_side)".repeat(own);
                w.line(&format!(
                    "  exact Way_{ci}.step hs ({}_{} _ m (Reachable.step hr hs) (by way_side){more}{sides})",
                    prefix(*with),
                    node_name(&next)
                ));
            }
            Move::Take(takes) => {
                let mut open = true;
                for (i, f) in takes.iter().enumerate() {
                    let guards = (s.guards(f)).map_or(Vec::new(), |(a, b)| [a, b].concat());
                    open = !guards.is_empty();
                    if open {
                        w.line(&format!("  by_cases hg{i} : {}", guards.join(" ∧ ")));
                    }
                    let short = &names.action_short[f.action];
                    let lines = f.before.iter().cloned().chain([
                        format!(
                            "have hs := Step.{short} ({}.mk (st := st) {})",
                            names.actions[f.action],
                            s.arguments(f, Some("m"), true)
                        ),
                        format!(
                            "exact Way_{ci}.take (Takes_{ci}.{short} hs {})",
                            s.arguments(f, Some("m"), false)
                        ),
                    ]);
                    for (j, l) in lines.enumerate() {
                        let bullet = match (open, j) {
                            (false, _) => "",
                            (true, 0) => "· ",
                            (true, _) => "  ",
                        };
                        w.line(&format!("  {bullet}{l}"));
                    }
                    if !open {
                        break;
                    }
                }
                if open {
                    w.line("  exfalso");
                    (s.known(tracked).iter()).for_each(|l| w.line(&format!("  {l}")));
                    let who: BTreeSet<&str> = (takes.iter())
                        .map(|f| ir.actions[f.action].name.as_str())
                        .collect();
                    let what = format!(
                        "no rule of the model was found to rule out that {} stays refused by its guard while {}",
                        who.into_iter().collect::<Vec<_>>().join(" or "),
                        situation(ir, tracked, n)
                    );
                    w.line(&format!(
                        "  first | grind | fail \"{}\"",
                        escape_lean_str(&what)
                    ));
                }
            }
        }
        w.blank();
    }
}

fn emit_payload(w: &mut SourceWriter, s: &mut Search, ci: usize) -> Result<(), String> {
    if s.payloads.contains_key(&ci) {
        return Ok(());
    }
    let ir = s.ir;
    let mut any = Vec::new();
    for r in ir.channels[ci].last_resort() {
        let a = &ir.actions[r.to];
        let Some(params) = s.choose(a, &sent(a, r, "m")) else {
            continue;
        };
        let f = Firing {
            action: r.to,
            arcs: vec!["m".to_owned(); a.arc_variables.len()],
            params,
            before: Vec::new(),
            next: Vec::new(),
        };
        any.push(s.guards(&f)?.0);
    }
    let needed = !any.is_empty() && !any.iter().any(Vec::is_empty);
    s.payloads.insert(ci, needed);
    if !needed {
        return Ok(());
    }
    let each: Vec<String> = any.iter().map(|g| format!("({})", g.join(" ∧ "))).collect();
    let body = format!("∀ m ∈ st.chan_{ci}, {}", each.join(" ∨ "));
    let what = format!(
        "no rule of the model was found to make a receiver accept what {} carries. Add a receiver that takes the message in every other case",
        ir.channels[ci].message
    );
    s.induction(
        w,
        &format!("payload_{ci}"),
        &body,
        "by simp [Init]",
        |ai, _| {
            let sends = (ir.actions[ai].emits.iter()).any(|e| e.message == ir.channels[ci].message);
            let takes = s.receiving(ai).is_some_and(|(c, _)| c == ci);
            (sends || takes).then(|| {
                vec![
                    "intro m hm".to_owned(),
                    "have := ih m".to_owned(),
                    "simp only [List.mem_append, List.mem_cons, List.not_mem_nil, or_false] at hm"
                        .to_owned(),
                    format!("first | grind | fail \"{}\"", escape_lean_str(&what)),
                ]
            })
        },
    );
    Ok(())
}

fn sent(a: &ActionIr, r: &ReceiverIr, m: &str) -> BTreeMap<usize, String> {
    let mut set = BTreeMap::new();
    for (p, e) in &r.map {
        if let Some(pi) = a.params.iter().position(|x| x.name == *p) {
            if let Some(t) = translate_message_map_expr(e, &a.params[pi]) {
                set.insert(pi, t.replace("rx_msg.", &format!("{m}.")));
            }
        }
    }
    set
}
