//! Structural analysis of the net underneath a model, after Reisig, *Understanding Petri Nets*
//! (2013). It never explores states: it reads the incidence matrix.
//!
//! The net is the skeleton of the model: guards and attributes are dropped and a place holds a
//! count of tokens. The skeleton allows at least what the model allows, so what it never does the
//! model never does either. That it can do something says nothing about the model.
//!
//! Reisig's "cotrap" is the usual siphon. Arithmetic is exact: integers (`i128`, checked) and
//! rationals. An overflow or a search past its cap is [`NotDecided`].
//!
//! The checks of a composed model leaf by leaf (channel flux balance, soundness across leaves)
//! are in [`crate::compositional`] and re-exported here.

pub use crate::compositional::{
    compositional_soundness, flux_report, ChannelFluxReport, ChannelFluxStatus, ChannelSoundness,
    CompositionalSoundness, FluxReport, LeafSoundness, TopologyKind, UncoveredAction,
    UncoveredKind,
};
pub const MAX_UNFOLDED_TRANSITIONS: usize = 4_096;
use conform_core::contracts::*;
use conform_proto::ir::Ir;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotDecided(pub &'static str);

pub(crate) const OVERFLOW: NotDecided = NotDecided("the numbers grew past 128 bits");
pub(crate) const FARKAS_ROWS: usize = 20_000;
const UNFOLD_CAP: NotDecided =
    NotDecided("unfolding multi-origin arcs exceeded the transition cap");

#[derive(Clone, Debug, Default)]
pub struct Net {
    pub places: Vec<String>,
    pub transitions: Vec<String>,
    /// Model action name for each skeleton transition, parallel to `transitions`.
    /// When an action unfolds into multiple skeleton transitions (e.g. `Orders.Cancel@new`,
    /// `Orders.Cancel@in_progress`), every unfolded transition records `"Orders.Cancel"` here.
    /// When empty (e.g. a manually built `Net`), [`Net::action_of`] falls back to `transitions[t]`.
    pub transition_actions: Vec<String>,
    pub pre: Vec<Vec<i64>>,
    pub post: Vec<Vec<i64>>,
    pub m0: Vec<i64>,
    /// Places of the model that [`Net::from_ir`] left out, because an arc moves a data-dependent
    /// number of tokens to or from them. Everything below holds for the net without them.
    pub left_out: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkingEq {
    /// The equation has a rational solution. This proves nothing: the marking may still be unreachable.
    Solvable,
    /// No solution, so `M'` is unreachable. `y` satisfies `yᵀN >= 0` and `y·(M' - M0) < 0`: along
    /// every run `y·M` never falls below `y·M0`, and `M'` is below it. When `yᵀN = 0` it is a place invariant.
    Unreachable { y: Vec<i128> },
}

impl Net {
    pub fn action_of(&self, t: usize) -> &str {
        self.transition_actions
            .get(t)
            .map(String::as_str)
            .unwrap_or(&self.transitions[t])
    }

    pub fn fold_to_actions(&self, counts: &[i128]) -> Vec<(&str, i128)> {
        let mut out: Vec<(&str, i128)> = vec![];
        for (t, &w) in counts.iter().enumerate() {
            if w == 0 {
                continue;
            }
            let act = self.action_of(t);
            if let Some((_, sum)) = out.iter_mut().find(|(name, _)| *name == act) {
                *sum += w;
            } else {
                out.push((act, w));
            }
        }
        out.retain(|&(_, sum)| sum != 0);
        out
    }

    /// The skeleton of `ir`, read off the model it lowers to.
    ///
    /// Places: each state of each object type, each channel, each untouched relation.
    /// Transitions: one per action, except that a fixed-count arc variable taken from several
    /// states unfolds into one transition per choice (`<action>@<state,...>`);
    /// [`Net::action_of`] and [`Net::fold_to_actions`] map them back. Exceeding
    /// [`MAX_UNFOLDED_TRANSITIONS`] fails with [`NotDecided`] rather than dropping places into
    /// `left_out`.
    ///
    /// A place is left out (see `left_out`) when a transition moves a data-dependent number of
    /// tokens to or from it: an arc variable with `min < max`. Limit: those places get no invariant, bound or
    /// siphon.
    pub fn from_ir(ir: &Ir) -> Result<Net, NotDecided> {
        Self::from_ir_with_cap(ir, MAX_UNFOLDED_TRANSITIONS)
    }

    pub fn from_ir_with_cap(ir: &Ir, max_transitions: usize) -> Result<Net, NotDecided> {
        let m = conform_proto::lower::lower(ir);
        let mut places: Vec<String> = m.places.iter().map(|p| p.id.clone()).collect();
        let states = places.len();
        places.extend(ir.channels.iter().map(|c| c.name(ir)));
        let at: BTreeMap<String, usize> = places.iter().cloned().zip(0..).collect();
        check_cap(&m, max_transitions)?;

        let mut columns: Vec<Column> = vec![];
        let mut varies = vec![false; places.len()];
        for t in &m.transitions {
            for split in splits(&m, t)? {
                let mut column = Column {
                    id: match split.labels.is_empty() {
                        true => t.id.clone(),
                        false => format!("{}@{}", t.id, split.labels.join(",")),
                    },
                    action: t.id.clone(),
                    pre: BTreeMap::new(),
                    post: BTreeMap::new(),
                };
                for arc in &t.arcs {
                    let Some(&p) = at.get(&arc.place) else {
                        continue;
                    };
                    // The variables of one arc with several of them stand for one object each: the arc moves one token.
                    let var = arc.variables[0].as_str();
                    let input = arc.direction == ArcDirection::Input;
                    let chosen = split.counts.get(var);
                    if input && chosen.is_some_and(|c| !c.contains_key(arc.place.as_str())) {
                        continue;
                    }
                    let Some(r) = t.arc_variable(var) else {
                        varies[p] = true;
                        continue;
                    };
                    let inputs: Vec<&str> = t
                        .input_places(var)
                        .map(String::as_str)
                        .filter(|q| chosen.is_none_or(|c| c.contains_key(q)))
                        .collect();
                    let total = (r.min == r.max).then(|| i64::from(r.min));
                    let many = !t.is_created(var) && inputs.len() > 1;
                    let from = |q: &str| match many {
                        true => chosen.and_then(|c| c.get(q).copied()),
                        false => total,
                    };
                    let weight = if input || r.preserve {
                        from(&arc.place)
                    } else if many {
                        inputs.iter().map(|q| from(q)).sum()
                    } else {
                        total
                    };
                    let Some(w) = weight else {
                        varies[p] = true;
                        continue;
                    };
                    let side = if input {
                        &mut column.pre
                    } else {
                        &mut column.post
                    };
                    *side.entry(p).or_insert(0) += w;
                    if input && r.preserve {
                        *column.post.entry(p).or_insert(0) += w;
                    }
                }
                columns.push(column);
            }
        }
        for (ci, c) in ir.channels.iter().enumerate() {
            let p = states + ci;
            for column in &mut columns {
                let action = ir.actions.iter().find(|a| a.name == column.action);
                let sends = action.map_or(0, |a| {
                    a.emits.iter().filter(|e| e.message == c.message).count()
                });
                let takes = c
                    .receivers
                    .iter()
                    .filter(|r| ir.actions[r.to].name == column.action)
                    .count();
                if sends > 0 {
                    *column.post.entry(p).or_insert(0) += sends as i64;
                }
                if takes > 0 {
                    *column.pre.entry(p).or_insert(0) += takes as i64;
                }
            }
        }

        let keep: Vec<usize> = (0..places.len()).filter(|&p| !varies[p]).collect();
        let row = |p: usize, pre: bool| -> Vec<i64> {
            columns
                .iter()
                .map(|c| {
                    let side = if pre { &c.pre } else { &c.post };
                    side.get(&p).copied().unwrap_or(0)
                })
                .collect()
        };
        let net = Net {
            places: keep.iter().map(|&p| places[p].clone()).collect(),
            transitions: columns.iter().map(|c| c.id.clone()).collect(),
            transition_actions: columns.iter().map(|c| c.action.clone()).collect(),
            pre: keep.iter().map(|&p| row(p, true)).collect(),
            post: keep.iter().map(|&p| row(p, false)).collect(),
            m0: vec![0; keep.len()],
            left_out: (0..places.len())
                .filter(|&p| varies[p])
                .map(|p| places[p].clone())
                .collect(),
        };
        Ok(net)
    }

    pub fn incidence(&self) -> Vec<Vec<i128>> {
        let row = |p: usize| {
            (0..self.transitions.len())
                .map(|t| i128::from(self.post[p][t] - self.pre[p][t]))
                .collect()
        };
        (0..self.places.len()).map(row).collect()
    }

    /// Generating set of the semipositive transition invariants `x`, `N·x = 0` (15.3, p.144): the
    /// counts of a firing sequence that returns to its marking are one.
    pub fn transition_invariants(&self) -> Result<Vec<Vec<i128>>, NotDecided> {
        let n = self.incidence();
        let t: Vec<Vec<i128>> = (0..self.transitions.len())
            .map(|j| n.iter().map(|row| row[j]).collect())
            .collect();
        farkas(&t)
    }

    /// The minimal siphons (Reisig's cotraps, 10.2, p.98) inside `within`: sets `Q` where each
    /// transition that puts a token into `Q` also takes one from it. `limit` caps the search steps.
    pub fn minimal_siphons(
        &self,
        within: &[usize],
        limit: usize,
    ) -> Result<Vec<Vec<usize>>, NotDecided> {
        let mut found: BTreeSet<Vec<usize>> = BTreeSet::new();
        let mut steps = 0;
        for &p in within {
            self.grow_siphon(vec![p], within, limit, &mut steps, &mut found)?;
        }
        let all: Vec<Vec<usize>> = found.into_iter().collect();
        Ok(all
            .iter()
            .filter(|s| {
                !all.iter()
                    .any(|o| o != *s && o.iter().all(|p| s.contains(p)))
            })
            .cloned()
            .collect())
    }

    fn grow_siphon(
        &self,
        q: Vec<usize>,
        within: &[usize],
        limit: usize,
        steps: &mut usize,
        found: &mut BTreeSet<Vec<usize>>,
    ) -> Result<(), NotDecided> {
        *steps += 1;
        if *steps > limit {
            return Err(NotDecided("more siphon candidates than the cap"));
        }
        let unfed = (0..self.transitions.len()).find(|&t| {
            q.iter().any(|&p| self.post[p][t] > 0) && q.iter().all(|&p| self.pre[p][t] == 0)
        });
        let Some(t) = unfed else {
            found.insert(q);
            return Ok(());
        };
        for &p in within.iter().filter(|&&p| self.pre[p][t] > 0) {
            let mut next = q.clone();
            next.push(p);
            next.sort();
            next.dedup();
            self.grow_siphon(next, within, limit, steps, found)?;
        }
        Ok(())
    }
}

struct Column {
    id: String,
    action: String,
    pre: BTreeMap<usize, i64>,
    post: BTreeMap<usize, i64>,
}

#[derive(Clone, Default)]
struct Split<'a> {
    labels: Vec<String>,
    counts: BTreeMap<&'a str, BTreeMap<&'a str, i64>>,
}

fn unfolds(t: &TransitionDecl, r: &ArcVariableDecl) -> bool {
    !t.is_created(&r.name)
        && r.min == r.max
        && r.max > 0
        && r.input == InputMode::Any
        && t.input_places(&r.name).count() > 1
}

fn check_cap(m: &NormalizedModel, max: usize) -> Result<(), NotDecided> {
    let mut total = 0usize;
    let mut unfolded = false;
    for t in &m.transitions {
        let mut factor = 1usize;
        for r in t.arc_variables.iter().filter(|r| unfolds(t, r)) {
            let states = t.input_places(&r.name).count();
            factor = compositions_count(r.max as usize, states)
                .and_then(|ways| factor.checked_mul(ways))
                .filter(|&f| f <= max)
                .ok_or(UNFOLD_CAP)?;
        }
        unfolded |= factor > 1;
        total = total.checked_add(factor).ok_or(UNFOLD_CAP)?;
        if unfolded && total > max {
            return Err(UNFOLD_CAP);
        }
    }
    Ok(())
}

fn compositions_count(k: usize, m: usize) -> Option<usize> {
    let n = k.checked_add(m - 1)? as u128;
    let r = (m - 1).min(k) as u128;
    let mut num: u128 = 1;
    for i in 1..=r {
        num = num.checked_mul(n - r + i)?;
        num /= i;
    }
    usize::try_from(num).ok()
}

fn compositions(k: usize, m: usize) -> Vec<Vec<usize>> {
    if m == 1 {
        return vec![vec![k]];
    }
    (0..=k)
        .rev()
        .flat_map(|first| {
            compositions(k - first, m - 1)
                .into_iter()
                .map(move |rest| std::iter::once(first).chain(rest).collect())
        })
        .collect()
}

fn splits<'a>(m: &NormalizedModel, t: &'a TransitionDecl) -> Result<Vec<Split<'a>>, NotDecided> {
    let mut out = vec![Split::default()];
    for r in &t.arc_variables {
        let non_corr_in = t
            .input_places(&r.name)
            .filter(|p| !m.place(p).is_some_and(|pl| pl.correlation))
            .count();
        if r.select.is_none() && r.input == InputMode::All && non_corr_in > 1 {
            return Err(NotDecided(
                "an arc variable needs a token in every one of several input states",
            ));
        }
        if !unfolds(t, r) {
            continue;
        }
        let arcs: Vec<&ArcDecl> = t
            .arcs
            .iter()
            .filter(|a| a.direction == ArcDirection::Input && a.has(&r.name))
            .collect();
        let prefix = format!("{}.{}.in.", t.id, r.name);
        let choices = compositions(r.max as usize, arcs.len());
        out = out
            .iter()
            .flat_map(|split| {
                choices.iter().map(|counts| {
                    let mut next = split.clone();
                    let mut taken = BTreeMap::new();
                    let mut parts = vec![];
                    for (arc, &count) in arcs.iter().zip(counts).filter(|(_, &c)| c > 0) {
                        taken.insert(arc.place.as_str(), count as i64);
                        let state = arc.id.strip_prefix(&prefix).unwrap_or(&arc.place);
                        parts.push(match count {
                            1 => state.to_string(),
                            _ => format!("{count}*{state}"),
                        });
                    }
                    next.labels.push(parts.join("+"));
                    next.counts.insert(r.name.as_str(), taken);
                    next
                })
            })
            .collect();
    }
    Ok(out)
}

pub(crate) fn gcd(a: i128, b: i128) -> i128 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Semipositive `y` with `yᵀC = 0`, as a generating set of minimal support (Farkas, Martinez and
/// Silva): start from `[C | I]`, zero each column by pairing rows of opposite sign, divide each
/// row by its gcd, and drop rows whose support holds another's.
pub(crate) fn farkas(c: &[Vec<i128>]) -> Result<Vec<Vec<i128>>, NotDecided> {
    let rows = c.len();
    let cols = c.first().map_or(0, Vec::len);
    let mut d: Vec<Vec<i128>> = (0..rows)
        .map(|i| {
            let mut r = c[i].clone();
            r.extend((0..rows).map(|k| i128::from(k == i)));
            r
        })
        .collect();
    for j in 0..cols {
        let mut next: Vec<Vec<i128>> = d.iter().filter(|r| r[j] == 0).cloned().collect();
        for p in d.iter().filter(|r| r[j] > 0) {
            for q in d.iter().filter(|r| r[j] < 0) {
                let g = gcd(p[j], q[j]);
                let (a, b) = (-q[j] / g, p[j] / g);
                let mut row = vec![];
                for (x, y) in p.iter().zip(q) {
                    let v = x
                        .checked_mul(a)
                        .zip(y.checked_mul(b))
                        .and_then(|(x, y)| x.checked_add(y));
                    row.push(v.ok_or(OVERFLOW)?);
                }
                let g = row.iter().fold(0, |g, &x| gcd(g, x));
                row.iter_mut().for_each(|x| *x /= g);
                next.push(row);
            }
            if next.len() > FARKAS_ROWS {
                return Err(NotDecided("more Farkas rows than the cap"));
            }
        }
        d = minimal_support(next, cols);
    }
    Ok(d.into_iter().map(|r| r[cols..].to_vec()).collect())
}

pub(crate) fn minimal_support(rows: Vec<Vec<i128>>, cols: usize) -> Vec<Vec<i128>> {
    let sups: Vec<BTreeSet<usize>> = rows
        .iter()
        .map(|r| (cols..r.len()).filter(|&i| r[i] != 0).collect())
        .collect();
    let mut keep: Vec<Vec<i128>> = vec![];
    for (i, r) in rows.iter().enumerate() {
        let dominated = sups.iter().enumerate().any(|(k, s)| {
            k != i && s.is_subset(&sups[i]) && (s.len() < sups[i].len() || rows[k] == *r && k < i)
        });
        if !dominated {
            keep.push(r.clone());
        }
    }
    keep
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rat {
    pub(crate) n: i128,
    pub(crate) d: i128,
}

impl Rat {
    pub(crate) const ZERO: Rat = Rat { n: 0, d: 1 };
    pub(crate) const ONE: Rat = Rat { n: 1, d: 1 };

    pub(crate) fn int(n: i128) -> Rat {
        Rat { n, d: 1 }
    }
    pub(crate) fn new(n: i128, d: i128) -> Option<Rat> {
        let g = gcd(n, d).max(1) * d.signum();
        Some(Rat { n: n / g, d: d / g })
    }
    pub(crate) fn add(self, o: Rat) -> Option<Rat> {
        Rat::new(
            self.n
                .checked_mul(o.d)?
                .checked_add(o.n.checked_mul(self.d)?)?,
            self.d.checked_mul(o.d)?,
        )
    }
    pub(crate) fn neg(self) -> Rat {
        Rat {
            n: -self.n,
            d: self.d,
        }
    }
    pub(crate) fn mul(self, o: Rat) -> Option<Rat> {
        Rat::new(self.n.checked_mul(o.n)?, self.d.checked_mul(o.d)?)
    }
    pub(crate) fn div(self, o: Rat) -> Option<Rat> {
        Rat::new(self.n.checked_mul(o.d)?, self.d.checked_mul(o.n)?)
    }
    pub(crate) fn sign(self) -> i128 {
        self.n.signum()
    }
    pub(crate) fn less(self, o: Rat) -> Option<bool> {
        Some(self.n.checked_mul(o.d)? < o.n.checked_mul(self.d)?)
    }
}

pub(crate) fn eliminate(row: &mut [Rat], f: Rat, pivot: &[Rat]) -> Option<()> {
    for (x, &p) in row.iter_mut().zip(pivot) {
        *x = x.add(f.mul(p)?.neg())?;
    }
    Some(())
}

/// Solves `A·x = b`, `x >= 0` or finds the Farkas certificate. Phase one of the simplex method
/// on `[A' | I]` (rows negated so `b' >= 0`, one artificial variable per row), Bland's rule so it
/// ends. `None` on overflow.
pub(crate) fn simplex(a: &[Vec<i128>], b: &[i128]) -> Option<MarkingEq> {
    let (m, n) = (a.len(), a.first().map_or(0, Vec::len));
    let flip: Vec<i128> = b.iter().map(|&x| if x < 0 { -1 } else { 1 }).collect();
    // Rows: A' | I | b'. `cost` is the reduced cost of the sum of the artificials.
    let mut t: Vec<Vec<Rat>> = (0..m)
        .map(|i| {
            let mut r: Vec<Rat> = (0..n).map(|j| Rat::int(a[i][j] * flip[i])).collect();
            r.extend((0..m).map(|k| if k == i { Rat::ONE } else { Rat::ZERO }));
            r.push(Rat::int(b[i] * flip[i]));
            r
        })
        .collect();
    let mut cost = vec![Rat::ZERO; n + m + 1];
    for r in &t {
        for j in (0..n).chain([n + m]) {
            cost[j] = cost[j].add(r[j].neg())?;
        }
    }
    let mut basis: Vec<usize> = (n..n + m).collect();
    while let Some(col) = (0..n).find(|&j| cost[j].sign() < 0) {
        let mut row: Option<usize> = None;
        for i in (0..m).filter(|&i| t[i][col].sign() > 0) {
            let ratio = t[i][n + m].div(t[i][col])?;
            let better = match row {
                None => true,
                Some(k) => {
                    let best = t[k][n + m].div(t[k][col])?;
                    ratio.less(best)? || ratio == best && basis[i] < basis[k]
                }
            };
            if better {
                row = Some(i);
            }
        }
        // A negative cost with no row to pivot on would make the sum of artificials unbounded
        // below, and it is at least 0, so a row exists.
        let r = row?;
        let piv = t[r][col];
        for x in t[r].iter_mut() {
            *x = x.div(piv)?;
        }
        let pivot_row = t[r].clone();
        for i in (0..m).filter(|&i| i != r) {
            let f = t[i][col];
            eliminate(&mut t[i], f, &pivot_row)?;
        }
        let f = cost[col];
        eliminate(&mut cost, f, &pivot_row)?;
        basis[r] = col;
    }
    if cost[n + m].sign() == 0 {
        return Some(MarkingEq::Solvable);
    }
    // The dual of row i is 1 - cost[artificial i]; the certificate is its negation, unflipped.
    let ys: Vec<Rat> = (0..m)
        .map(|i| Rat::ONE.add(cost[n + i].neg())?.mul(Rat::int(-flip[i])))
        .collect::<Option<_>>()?;
    let lcm = ys
        .iter()
        .try_fold(1i128, |l, y| (l / gcd(l, y.d)).checked_mul(y.d))?;
    let y = ys
        .iter()
        .map(|y| y.n.checked_mul(lcm / y.d))
        .collect::<Option<Vec<_>>>()?;
    Some(MarkingEq::Unreachable { y })
}

/// Integers `y >= 0` with `y·c < 0` for every vector `c` of `change`, or `None` when some of the
/// vectors, repeated, add up to one with no negative entry (Farkas). Each `c` has the same length.
pub fn decreasing_weights(change: &[Vec<i128>]) -> Result<Option<Vec<i128>>, NotDecided> {
    decreasing_weights_with(change, &[])
}

/// Nonnegative `w` with `c · w <= -1` for every `c` in `strict` and `d · w <= 0` for every `d` in
/// `nonincreasing`.
pub fn decreasing_weights_with(
    strict: &[Vec<i128>],
    nonincreasing: &[Vec<i128>],
) -> Result<Option<Vec<i128>>, NotDecided> {
    let (ns, nn) = (strict.len(), nonincreasing.len());
    let np = strict
        .first()
        .or_else(|| nonincreasing.first())
        .map_or(0, Vec::len);
    // Rows: `Σ x_t·c_t[p] + Σ z_k·d_k[p] - s_p = 0` for each entry, and `Σ x_t = 1`, over `x, z, s >= 0`.
    let mut a: Vec<Vec<i128>> = (0..np)
        .map(|p| {
            let slack = (0..np).map(|k| -i128::from(k == p));
            strict
                .iter()
                .map(|c| c[p])
                .chain(nonincreasing.iter().map(|d| d[p]))
                .chain(slack)
                .collect()
        })
        .collect();
    a.push((0..ns + nn + np).map(|j| i128::from(j < ns)).collect());
    let b: Vec<i128> = (0..=np).map(|i| i128::from(i == np)).collect();
    match simplex(&a, &b).ok_or(OVERFLOW)? {
        MarkingEq::Solvable => Ok(None),
        MarkingEq::Unreachable { y } => Ok(Some(y[..np].iter().map(|v| -v).collect())),
    }
}
