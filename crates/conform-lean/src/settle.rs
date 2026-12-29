//! What the engine fires by itself comes to an end.
//!
//! Spontaneous actions and channel deliveries need nobody to call them, so a net in which some of
//! them could go round would keep the engine busy for ever. The proof is an energy: a number for
//! each lifecycle state, for each object that is or is not in a pair of a shared place, and for each
//! message in flight. If every such firing lowers the sum, no more of them can follow each other
//! than the sum has units. [`energies`] finds the numbers, or the actions that can repeat; Lean
//! checks them against the model's own `Step'<action>`, so the search is not trusted.

use crate::emitter::{single, ActionShape, LeanNames, SourceWriter};
use crate::{diag, LeanDiagnostic, LeanStepLemma, LeanTheoremKind, LeanTheoremSpec};
use conform_proto::ir::{ActionIr, Ir, OpKind};
use conform_verify::structural::{decreasing_weights_with, NotDecided};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    State(String, String),
    End(String, bool, bool),
    Message(String),
}

pub(crate) struct Energies {
    of: BTreeMap<Holder, i128>,
    automatic: BTreeMap<String, (i128, i128)>,
}

impl Energies {
    fn get(&self, h: &Holder) -> i128 {
        self.of.get(h).copied().unwrap_or(0)
    }
}

type Change = Vec<(Holder, i128)>;

fn changes(ir: &Ir, a: &ActionIr) -> Vec<Change> {
    let mut certain: Change = vec![];
    let mut choices: Vec<Vec<Change>> = vec![];
    let state = |ty: usize, s: usize| {
        let t = &ir.types[ty];
        Holder::State(t.name.clone(), t.states[s].name.clone())
    };
    let end = |ri: usize, source: bool, linked: bool| {
        Holder::End(ir.relations[ri].name.clone(), source, linked)
    };
    for r in &a.arc_variables {
        if r.select.is_some() {
            continue;
        }
        let to = r.output.map(|s| (state(r.ty, s), 1));
        if r.created {
            certain.extend(to);
            for ri in 0..ir.relations.len() {
                if ir.relations[ri].correlation {
                    continue;
                }
                for source in [true, false] {
                    let rel = &ir.relations[ri];
                    let ty = if source { rel.source } else { rel.target };
                    if ty == r.ty {
                        certain.push((end(ri, source, false), 1));
                    }
                }
            }
        } else if let Some(to) = to {
            certain.push(to);
            choices.push(
                r.inputs
                    .iter()
                    .map(|&s| vec![(state(r.ty, s), -1)])
                    .collect(),
            );
        }
    }
    let mut ends: BTreeMap<(usize, usize, bool), Vec<OpKind>> = BTreeMap::new();
    for op in &a.ops {
        if ir.relations[op.relation].correlation {
            continue;
        }
        for (arc, source) in [(op.from_arc_variable, true), (op.to_arc_variable, false)] {
            ends.entry((arc, op.relation, source))
                .or_default()
                .push(op.kind);
        }
    }
    for ((arc, ri, source), ops) in ends {
        let (empty, full) = (end(ri, source, false), end(ri, source, true));
        let fill = vec![(empty.clone(), -1), (full.clone(), 1)];
        match ops[..] {
            [OpKind::Unlink] => certain.extend([(full, -1), (empty, 1)]),
            [OpKind::Link] if a.arc_variables[arc].created => certain.extend(fill),
            [OpKind::Link] => choices.push(vec![fill, vec![]]),
            // Unlinked and linked again: filled before and after. Any other order Lean decides.
            _ => {}
        }
    }
    let mut all = vec![certain];
    for c in choices {
        all = (all.iter())
            .flat_map(|x| c.iter().map(move |y| [x.clone(), y.clone()].concat()))
            .collect();
    }
    all
}

pub(crate) fn energies(ir: &Ir) -> Result<Option<Energies>, LeanDiagnostic> {
    search(ir).map_err(|mut d| {
        if d.code == "never_settles" {
            let change = "Let one of them lead to a state that they do not come back from, or wait for something outside, such as a call or a deadline";
            d.message = format!("{}. {change}", d.message);
        }
        d
    })
}

fn search(ir: &Ir) -> Result<Option<Energies>, LeanDiagnostic> {
    if !ir.actions.iter().any(|a| a.spontaneous) {
        return Ok(None);
    }
    let sent = |a: &ActionIr| -> Vec<Holder> {
        (a.emits.iter())
            .filter(|e| ir.channels.iter().any(|c| c.message == e.message))
            .map(|e| Holder::Message(e.message.clone()))
            .collect()
    };
    // Time has to pass before a deadline: its receivers are started from outside, like a state's timeouts.
    let got = |ai: usize| {
        ir.receiver(ai)
            .filter(|(_, r)| !r.late)
            .map(|(c, _)| Holder::Message(c.message.clone()))
    };
    let automatic: Vec<usize> = (0..ir.actions.len())
        .filter(|&ai| ir.actions[ai].spontaneous || got(ai).is_some())
        .collect();
    let mut rows: Vec<(usize, Change)> = vec![];
    let mut noninc: Vec<Change> = vec![];
    for &ai in &automatic {
        let a = &ir.actions[ai];
        if a.arc_variables
            .iter()
            .any(|r| !single(r) && r.select.is_none())
        {
            return Err(diag(
                "unsupported_settling",
                format!("/ir/actions/{ai}"),
                format!("`{}` binds a set of objects; a model with spontaneous actions needs scalar or `select` arcs in every automatic transition", a.name),
            ));
        }
        for r in a.arc_variables.iter().filter(|r| r.select.is_some()) {
            if let Some(out) = r.output {
                let t = &ir.types[r.ty];
                for &in_s in r.inputs.iter().filter(|&&s| s != out) {
                    noninc.push(vec![
                        (Holder::State(t.name.clone(), t.states[out].name.clone()), 1),
                        (
                            Holder::State(t.name.clone(), t.states[in_s].name.clone()),
                            -1,
                        ),
                    ]);
                }
            }
        }
        for mut c in changes(ir, a) {
            c.extend(sent(a).into_iter().map(|m| (m, 1)));
            c.extend(got(ai).map(|m| (m, -1)));
            rows.push((ai, c));
        }
    }
    let holders: BTreeSet<Holder> = rows
        .iter()
        .flat_map(|(_, c)| c)
        .chain(noninc.iter().flatten())
        .map(|(h, _)| h.clone())
        .collect();
    let mut holders: Vec<Holder> = holders.into_iter().collect();
    let solve = |rows: &[(usize, Change)], holders: &[Holder]| {
        let dense_row = |c: &Change| -> Vec<i128> {
            holders
                .iter()
                .map(|h| c.iter().filter(|(x, _)| x == h).map(|(_, n)| n).sum())
                .collect()
        };
        let dense: Vec<Vec<i128>> = rows.iter().map(|(_, c)| dense_row(c)).collect();
        let dense_noninc: Vec<Vec<i128>> = noninc.iter().map(dense_row).collect();
        decreasing_weights_with(&dense, &dense_noninc)
            .map_err(|NotDecided(why)| diag("settling_not_decided", "/ir/actions", why))
    };
    let Some(mut weights) = solve(&rows, &holders)? else {
        // Leave out what the repetition does not need, so the message names only its actions.
        let mut i = 0;
        while i < rows.len() {
            let mut less = rows.clone();
            less.remove(i);
            if !less.is_empty() && solve(&less, &holders)?.is_none() {
                rows = less;
            } else {
                i += 1;
            }
        }
        let names: BTreeSet<&str> = (rows.iter())
            .map(|(ai, _)| ir.actions[*ai].name.as_str())
            .collect();
        return Err(diag(
            "never_settles",
            "/ir/actions",
            format!(
                "nothing was found that stops the engine from firing these for ever by itself: {}. Counters and guards do not count",
                names.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    };
    // Fewer numbers make a shorter proof: drop each one the others can do without, ends first.
    let ends_first = |h: &Holder| !matches!(h, Holder::End(..));
    holders.sort_by_key(ends_first);
    weights = solve(&rows, &holders)?.unwrap_or(weights);
    let mut i = 0;
    while i < holders.len() {
        let mut fewer = holders.clone();
        fewer.remove(i);
        match solve(&rows, &fewer)? {
            Some(w) => (holders, weights) = (fewer, w),
            None => i += 1,
        }
    }
    let mut e = Energies {
        of: holders.into_iter().zip(weights).collect(),
        automatic: BTreeMap::new(),
    };
    for ai in automatic {
        let a = &ir.actions[ai];
        let sum = |hs: Vec<Holder>| hs.iter().map(|h| e.get(h)).sum();
        let of = (sum(sent(a)), sum(got(ai).into_iter().collect()));
        e.automatic.insert(a.activity.clone(), of);
    }
    Ok(Some(e))
}

const LEMMAS: &str = r"theorem sum_frame {α : Type} [DecidableEq α] (f g : α → Nat) : ∀ (L T : List α), L.Nodup → T.Nodup → (∀ x ∈ T, x ∈ L) →
    (∀ x, x ∉ T → g x = f x) → (L.map g).sum + (T.map f).sum = (L.map f).sum + (T.map g).sum
  | L, [], _, _, _, h => by
      have : L.map g = L.map f := List.map_congr_left (fun x _ => h x (by simp))
      simp [this]
  | L, t :: T, hL, hT, hs, h => by
      have ht : t ∈ L := hs t (by simp)
      have hp := List.perm_cons_erase ht
      have hT' := List.nodup_cons.mp hT
      have ih := sum_frame (fun x => if x = t then g t else f x) g (L.erase t) T (hL.erase t) hT'.2
        (fun x hx => (hL.mem_erase_iff).mpr ⟨fun e => hT'.1 (e ▸ hx), hs x (by simp [hx])⟩)
        (fun x hx => by by_cases e : x = t <;> simp [e]; exact h x (by simp [e, hx]))
      have a1 : (L.map g).sum = g t + ((L.erase t).map g).sum := by simpa using (hp.map g).sum_nat
      have a2 : (L.map f).sum = f t + ((L.erase t).map f).sum := by simpa using (hp.map f).sum_nat
      have b1 : (L.erase t).map (fun x => if x = t then g t else f x) = (L.erase t).map f :=
        List.map_congr_left (fun x hx => by simp [((hL.mem_erase_iff).mp hx).1])
      have b2 : T.map (fun x => if x = t then g t else f x) = T.map f :=
        List.map_congr_left (fun x hx => by have : x ≠ t := fun e => hT'.1 (e ▸ hx); simp [this])
      rw [b1, b2] at ih
      simp only [List.map_cons, List.sum_cons]
      omega

def Covers {α β : Type} (s : α → Option β) (L : List α) : Prop := L.Nodup ∧ ∀ x, s x ≠ none → x ∈ L

theorem extend {α : Type} [DecidableEq α] (f : α → Nat) (n : α) (L : List α) (hL : L.Nodup) (h : f n = 0) :
    ∃ M : List α, M.Nodup ∧ n ∈ M ∧ (∀ x ∈ L, x ∈ M) ∧ (M.map f).sum = (L.map f).sum := by
  by_cases hn : n ∈ L
  · exact ⟨L, hL, hn, fun _ h => h, rfl⟩
  · exact ⟨n :: L, List.nodup_cons.mpr ⟨hn, hL⟩, by simp, fun x hx => by simp [hx], by simp [h]⟩

theorem sum_le {α : Type} (f g : α → Nat) : ∀ L : List α, (∀ x ∈ L, g x ≤ f x) → (L.map g).sum ≤ (L.map f).sum
  | [], _ => Nat.le_refl 0
  | a :: L, h => by
      have ha := h a (by simp)
      have ih := sum_le f g L (fun x hx => h x (by simp [hx]))
      simp only [List.map_cons, List.sum_cons]
      omega

open Classical in
noncomputable def slot (p : Prop) (a b : Nat) : Nat := if p then a else b
";

/// One leaf's part: its energy, the relation `Auto st st' sent got` of the firings the engine does by
/// itself, and `thm_lowers`: each of them lowers the energy by more than what its messages add.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_lowers(
    w: &mut SourceWriter,
    ir: &Ir,
    names: &LeanNames,
    shapes: &[ActionShape],
    e: &Energies,
    theorems: &mut Vec<LeanTheoremSpec>,
    step_lemmas: &mut Vec<LeanStepLemma>,
    theorem_lines: &mut BTreeMap<String, (usize, usize)>,
) -> Result<(), Vec<LeanDiagnostic>> {
    let types: Vec<usize> = (0..ir.types.len()).collect();
    let over = |sep: &str, f: &dyn Fn(usize) -> String| -> String {
        types.iter().map(|&t| f(t)).collect::<Vec<_>>().join(sep)
    };
    let short = |t: usize| names.ty_short[t].as_str();
    let field = |t: usize| names.state_field(t);

    for l in LEMMAS.lines() {
        w.line(l);
    }
    let mut uses: Vec<String> = vec![];
    for &t in &types {
        let arms: String = (ir.types[t].states.iter().enumerate())
            .map(|(si, s)| {
                let h = Holder::State(ir.types[t].name.clone(), s.name.clone());
                format!(" | some .{} => {}", names.states[t][si], e.get(&h))
            })
            .collect();
        w.line(&format!(
            "noncomputable def energy_{} (st : State) (x : {}) : Nat :=",
            short(t),
            names.ty_id[t]
        ));
        let sf = field(t);
        w.line(&format!("  (match st.{sf} x with | none => 0{arms})"));
        for (ri, rel) in ir.relations.iter().enumerate() {
            if rel.correlation {
                continue;
            }
            for source in [true, false] {
                let owner = if source { rel.source } else { rel.target };
                let of = |linked| e.get(&Holder::End(rel.name.clone(), source, linked));
                let (empty, full) = (of(false), of(true));
                if owner != t || (empty, full) == (0, 0) {
                    continue;
                }
                let ends = if source { "x y" } else { "y x" };
                let linked = format!("(∃ y q, st.{} {ends} q)", names.rel_field(ri));
                for (without, n) in [(linked.clone(), empty), (format!("¬{linked}"), full)] {
                    if n != 0 {
                        w.line(&format!("  + slot (st.{sf} x = none ∨ {without}) 0 {n}"));
                    }
                }
                let side = if source { "per_source" } else { "per_target" };
                uses.push(format!("thm_mult_{}_{side}", names.rels[ri]));
            }
        }
        w.blank();
    }
    let total = |st: &str, l: &dyn Fn(usize) -> String| {
        over(" + ", &|t| {
            format!("({}.map (energy_{} {st})).sum", l(t), short(t))
        })
    };
    let lists = over(" ", &|t| format!("L_{}", short(t)));
    let covers = over(" ∧ ", &|t| {
        format!("Covers st.{} L_{}", field(t), short(t))
    });
    w.line("/-- `n` is the energy of `st`, summed over lists that hold every live object once. -/");
    w.line("def HasEnergy (st : State) (n : Nat) : Prop :=");
    let sum = total("st", &|t| format!("L_{}", short(t)));
    w.line(&format!("  ∃ {lists}, {covers} ∧ n = {sum}"));
    w.blank();
    w.line("def Lowers (st st' : State) (sent got : Nat) : Prop :=");
    w.line("  ∀ n, HasEnergy st n → ∃ m, HasEnergy st' m ∧ m + sent + 1 ≤ n + got");
    w.blank();

    let thm = "thm_lowers";
    let mut autos = vec![];
    for (ai, a) in ir.actions.iter().enumerate() {
        let Some(&(sent, got)) = e.automatic.get(&a.activity) else {
            continue;
        };
        autos.push((ai, sent, got));
        let shape = &shapes[ai];
        let binders: Vec<&str> = (shape.fields.iter())
            .filter_map(|f| f.trim_start_matches('(').split(" :").next())
            .collect();
        let lemma = format!("{thm}'step_{}", names.action_short[ai]);
        let start = w.cur_line();
        w.line(&format!(
            "private theorem {lemma} {{st st' : State}} (hr : Reachable st) (h : {} st st') : Lowers st st' {sent} {got} := by",
            names.actions[ai]
        ));
        for u in &uses {
            w.line(&format!("  have i_{u} := {u}_inv st hr"));
        }
        let cs = over(", ", &|t| format!("c_{}", short(t)));
        let ls = lists.replace(' ', ", ");
        w.line(&format!("  rintro n ⟨{ls}, {cs}, rfl⟩"));
        w.line(&format!("  rcases h with ⟨{}⟩", binders.join(", ")));
        let mut list = vec![String::new(); types.len()];
        let mut touched = vec![String::new(); types.len()];
        for &t in &types {
            let (s, sf, id) = (short(t), field(t), &names.ty_id[t]);
            let arcs: Vec<(&str, bool, bool)> = (a.arc_variables.iter().zip(&shape.arc_binders))
                .filter(|(r, _)| r.ty == t)
                .map(|(r, b)| (b.as_str(), r.created, r.select.is_some()))
                .collect();
            let has_sel = arcs.iter().any(|(_, _, sel)| *sel);
            let mut l = format!("L_{s}");
            let mut nodup = format!("c_{s}.1");
            let mut lifts: Vec<String> = vec![];
            let mut member: BTreeMap<&str, (String, usize)> = BTreeMap::new();
            for &(b, _, _) in arcs.iter().filter(|(_, created, _)| *created) {
                w.line(&format!("  obtain ⟨M_{b}, nd_{b}, mem_{b}, sup_{b}, sum_{b}⟩ := extend (energy_{s} st) {b} {l} ({nodup}) (by simp [energy_{s}, slot, h_fresh_{b}])"));
                l = format!("M_{b}");
                nodup = format!("nd_{b}");
                lifts.push(format!("sup_{b}"));
                member.insert(b, (format!("mem_{b}"), lifts.len()));
            }
            let lift = |term: String, from: usize| {
                (lifts[from..].iter()).fold(term, |x, f| format!("{f} _ ({x})"))
            };
            let live = lift(format!("c_{s}.2 x hx"), 0);
            w.line(&format!(
                "  have sub_{s} : ∀ x, st.{sf} x ≠ none → x ∈ {l} := fun x hx => {live}"
            ));
            let bs: Vec<&str> = arcs
                .iter()
                .filter(|(_, _, sel)| !*sel)
                .map(|(b, _, _)| *b)
                .collect();
            let tl = format!("([{}] : List {id})", bs.join(", "));
            let unfold = "simp only [List.mem_cons, List.not_mem_nil, or_false, not_or] at hx";
            w.line(&format!("  have in_{s} : ∀ x ∈ {tl}, x ∈ {l} := by"));
            if bs.is_empty() {
                w.line("    simp");
            } else {
                w.line(&format!(
                    "    intro x hx; {}",
                    unfold.replace(", not_or", "")
                ));
                w.line(&format!(
                    "    rcases hx with {}",
                    vec!["rfl"; bs.len()].join(" | ")
                ));
                for b in &bs {
                    let term = match member.get(b) {
                        Some((term, from)) => lift(term.clone(), *from),
                        None => format!("sub_{s} _ (by grind)"),
                    };
                    w.line(&format!("    · exact {term}"));
                }
            }
            w.line(&format!("  have nt_{s} : {tl}.Nodup := by simp; try grind"));
            if !has_sel {
                w.line(&format!("  have fr_{s} : ∀ x, x ∉ {tl} → st'.{sf} x = st.{sf} x ∧ energy_{s} st' x = energy_{s} st x := by"));
                w.line(&format!(
                    "    intro x hx; subst h_next; {} simp [energy_{s}, hx]",
                    if bs.is_empty() {
                        String::new()
                    } else {
                        format!("{unfold};")
                    }
                ));
                w.line(&format!("  have s_{s} := sum_frame (energy_{s} st) (energy_{s} st') {l} {tl} ({nodup}) nt_{s} in_{s} (fun x hx => (fr_{s} x hx).2)"));
                w.line(&format!(
                    "  have cov_{s} : Covers st'.{sf} {l} := ⟨{nodup}, fun x hx => by"
                ));
                w.line(&format!("    by_cases e : x ∈ {tl}"));
                w.line(&format!("    · exact in_{s} x e"));
                w.line(&format!("    · exact sub_{s} x ((fr_{s} x e).1 ▸ hx)⟩"));
            } else {
                w.line(&format!("  let mid_{s} : {id} → Nat := fun x => if x ∈ {tl} then energy_{s} st' x else energy_{s} st x"));
                w.line(&format!("  have s_{s} := sum_frame (energy_{s} st) mid_{s} {l} {tl} ({nodup}) nt_{s} in_{s} (fun x hx => by grind)"));
                w.line(&format!("  have sm_{s} : {tl}.map mid_{s} = {tl}.map (energy_{s} st') := List.map_congr_left (fun x hx => by grind)"));
                w.line(&format!("  rw [sm_{s}] at s_{s}"));
                w.line(&format!("  have le_{s} := sum_le mid_{s} (energy_{s} st') {l} (fun x _ => by subst h_next; simp only [mid_{s}, energy_{s}, slot, List.mem_cons, List.not_mem_nil, or_false]; grind)"));
                w.line(&format!(
                    "  have cov_{s} : Covers st'.{sf} {l} := ⟨{nodup}, fun x hx => by"
                ));
                w.line(&format!("    by_cases e : x ∈ {tl}"));
                w.line(&format!("    · exact in_{s} x e"));
                w.line(&format!("    · exact sub_{s} x (by subst h_next; grind)⟩"));
            }
            list[t] = l;
            touched[t] = tl;
        }
        let of = |st: &str| total(st, &|t| touched[t].clone());
        w.line(&format!(
            "  have v : {} + {sent} + 1 ≤ {} + {got} := by",
            of("st'"),
            of("st")
        ));
        w.line("    subst h_next");
        w.line(&format!(
            "    simp only [List.map_cons, List.map_nil, List.sum_cons, List.sum_nil, {}, slot]",
            over(", ", &|t| format!("energy_{}", short(t)))
        ));
        let hints: Vec<String> = (uses.iter())
            .flat_map(|u| [format!("Inv_{u}"), format!("Prop_{u}")])
            .collect();
        w.line(&if hints.is_empty() {
            "    grind".to_owned()
        } else {
            format!("    grind [{}]", hints.join(", "))
        });
        let covs = over(", ", &|t| format!("cov_{}", short(t)));
        w.line(&format!(
            "  exact ⟨_, ⟨{}, {covs}, rfl⟩, by omega⟩",
            list.join(", ")
        ));
        step_lemmas.push(LeanStepLemma {
            lemma_name: lemma,
            theorem_name: thm.to_owned(),
            action_name: a.name.clone(),
            start_line: start,
            end_line: w.cur_line() - 1,
        });
        w.blank();
    }

    w.line("/-- A firing the engine does by itself, the energy of the messages it sends and consumes. -/");
    w.line("inductive Auto (st st' : State) : Nat → Nat → Prop where");
    for (ai, sent, got) in &autos {
        w.line(&format!(
            "  | {} : {} st st' → Auto st st' {sent} {got}",
            names.action_short[*ai], names.actions[*ai]
        ));
    }
    w.blank();
    w.line("theorem Auto.toStep {st st' : State} {s g : Nat} (h : Auto st st' s g) : Step st st' := by");
    w.line("  cases h");
    for (ai, _, _) in &autos {
        w.line(&format!("  · exact .{} ‹_›", names.action_short[*ai]));
    }
    w.blank();
    let start = w.cur_line();
    w.line(&format!(
        "theorem {thm} : ∀ st st' s g, Reachable st → Auto st st' s g → Lowers st st' s g := by"
    ));
    w.line("  intro st st' s g hr h");
    w.line("  cases h");
    for (ai, _, _) in &autos {
        w.line(&format!(
            "  · exact {thm}'step_{} hr ‹_›",
            names.action_short[*ai]
        ));
    }
    theorem_lines.insert(thm.to_owned(), (start, w.cur_line() - 1));
    w.blank();
    theorems.push(LeanTheoremSpec {
        lean_name: thm.to_owned(),
        kind: LeanTheoremKind::Settles,
        subject: "net".to_owned(),
        description: "every firing the engine does by itself lowers the energy".to_owned(),
        dependencies: Vec::new(),
    });
    Ok(())
}

pub(crate) fn emit_settles(
    w: &mut SourceWriter,
    spaces: &[String],
    theorems: &mut Vec<LeanTheoremSpec>,
    theorem_lines: &mut BTreeMap<String, (usize, usize)>,
) {
    let each = |sep: &str, f: &dyn Fn(usize, &str) -> String| -> String {
        let all: Vec<String> = spaces.iter().enumerate().map(|(i, s)| f(i, s)).collect();
        all.join(sep)
    };
    let states = each(" ", &|i, _| format!("s{i}"));
    let binders = each(" ", &|i, s| format!("(s{i} : {s}State)"));
    w.line("/-- `k` automatic firings, one after the other; `w` is the energy of the messages in flight. -/");
    w.line(&format!(
        "inductive Run : Nat → {}Nat → Prop where",
        each("", &|_, s| format!("{s}State → "))
    ));
    w.line(&format!("  | stop {binders} (w : Nat) : Run 0 {states} w"));
    for (i, s) in spaces.iter().enumerate() {
        let after = each(" ", &|j, _| {
            format!("s{j}{}", if i == j { "'" } else { "" })
        });
        w.line(&format!("  | fire{i} {{k w sent got : Nat}} {{{states} s{i}'}} : {s}Auto s{i} s{i}' sent got → got ≤ w → Run k {after} (w - got + sent) → Run (k + 1) {states} w"));
    }
    w.blank();
    let start = w.cur_line();
    let reach = each("", &|i, s| format!("{s}Reachable s{i} → "));
    let ns = each(" ", &|i, _| format!("n{i}"));
    let energy = each("", &|i, s| format!("{s}HasEnergy s{i} n{i} → "));
    let sum = each(" + ", &|i, _| format!("n{i}"));
    w.line(&format!(
        "theorem thm_settles : ∀ k {states} w, Run k {states} w → {reach}∀ {ns}, {energy}k ≤ {sum} + w := by"
    ));
    w.line(&format!("  intro k {states} w h"));
    w.line("  induction h with");
    w.line("  | stop => intros; omega");
    let rs = each(" ", &|i, _| format!("r{i}"));
    let es = each(" ", &|i, _| format!("e{i}"));
    for (i, s) in spaces.iter().enumerate() {
        w.line(&format!("  | fire{i} ha hle _ ih =>"));
        w.line(&format!("    intro {rs} {ns} {es}"));
        w.line(&format!(
            "    obtain ⟨m, em, hm⟩ := {s}thm_lowers _ _ _ _ r{i} ha n{i} e{i}"
        ));
        let pick = |a: &str, b: String| {
            each(" ", &|j, _| {
                if i == j {
                    b.clone()
                } else {
                    format!("{a}{j}")
                }
            })
        };
        w.line(&format!(
            "    have := ih {} {} {}",
            pick("r", format!("({s}Reachable.step r{i} ha.toStep)")),
            pick("n", "m".to_owned()),
            pick("e", "em".to_owned())
        ));
        w.line("    omega");
    }
    theorem_lines.insert("thm_settles".to_owned(), (start, w.cur_line() - 1));
    w.blank();
    theorems.push(LeanTheoremSpec {
        lean_name: "thm_settles".to_owned(),
        kind: LeanTheoremKind::Settles,
        subject: "net".to_owned(),
        description: "what the engine fires by itself always comes to an end".to_owned(),
        dependencies: (spaces.iter())
            .filter(|s| s.is_empty())
            .map(|_| "thm_lowers".to_owned())
            .collect(),
    });
}
