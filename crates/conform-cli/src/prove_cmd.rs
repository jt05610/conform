//! `conform prove APP.proto`: check the model, search a small version of it, prove it, write `APP.conform`.

use crate::error::CliError;
use crate::project::{self, Compiled};
use crate::report::{bounds, checked, Report, Status, Unproved};
use clap::Args;
use conform_lean::{
    emit_whole, run_lean, run_lean_compositional, CompositionalReport, LeanDiagnostic, LeanReport,
    LeanRunnerConfig, LeanStatus, LeanTheoremKind, LeanTheoremResult, LeanTheoremStatus,
    WholeBundle,
};
use conform_proto::ir::{Ir, ModuleKind};
use conform_verify::compositional::{
    compositional_soundness, flux_report, ChannelFluxStatus, UncoveredKind,
};
use conform_verify::counts::{counts, Count};
use conform_verify::structural::NotDecided;
use conform_verify::{find_counterexample, search, Search, SearchLimits};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Args, Debug)]
pub struct ProveArgs {
    /// The model. If it has channels, the file that joins its parts.
    #[arg(value_name = "APP.proto")]
    pub model: PathBuf,
    /// How many objects of each type the search uses.
    #[arg(long, value_name = "N", default_value_t = SearchLimits::default().objects as u8, value_parser = clap::value_parser!(u8).range(1..))]
    pub objects: u8,
    #[command(flatten)]
    pub common: Common,
}

/// The options of every command.
#[derive(Args, Debug)]
pub struct Common {
    /// Look for imports in this folder too, as `protoc` does. May be repeated.
    #[arg(short = 'I', value_name = "DIR")]
    pub include: Vec<PathBuf>,
    /// Print one JSON report.
    #[arg(long)]
    pub json: bool,
}

pub fn run_prove(args: &ProveArgs, report: &mut Report) -> Result<(), CliError> {
    let folder = project::folder_of(&args.model)?;
    let model = project::compile(&args.model, &args.common.include)?;
    project::check_folder(&folder)?;
    let limits = SearchLimits {
        objects: args.objects.into(),
        ..Default::default()
    };
    if let Some(certificate) = prove(&model, &limits, report)? {
        write(&folder, &model, &certificate, None, report)?;
    }
    Ok(())
}

pub(crate) fn write(
    folder: &Path,
    model: &Compiled,
    certificate: &Value,
    migration: Option<&Value>,
    report: &mut Report,
) -> Result<(), CliError> {
    let text = |v: &Value| serde_json::to_string_pretty(v).expect("json") + "\n";
    let (certificate, migration) = (text(certificate), migration.map(text));
    let mut files = vec![
        (project::MODEL, &model.descriptor_set[..]),
        (project::CEL, &model.cel[..]),
        (project::CERTIFICATE, certificate.as_bytes()),
    ];
    files.extend(migration.iter().map(|m| (project::MIGRATION, m.as_bytes())));
    project::write_folder(folder, &files)?;
    report.wrote = Some(folder.display().to_string());
    report.status = Status::Proved;
    Ok(())
}

pub(crate) fn prove(
    model: &Compiled,
    limits: &SearchLimits,
    report: &mut Report,
) -> Result<Option<Value>, CliError> {
    report.model_hash = Some(model.hash.clone());
    report.warnings.extend(model.warnings.iter().cloned());
    let ir = &whole(&model.model.ir)?;
    count(ir, report);
    let mut found = search(ir, limits).map_err(CliError::Usage)?;
    for a in &ir.actions {
        for arc in a.arc_variables.iter().filter(|r| r.created) {
            let steps = report.creates.entry(ir.types[arc.ty].name.clone());
            let steps = steps.or_default();
            if !steps.contains(&a.name) {
                steps.push(a.name.clone());
            }
        }
    }
    if let Some(broken) = &found.broken {
        if !broken.shortest {
            let targets: Vec<String> = broken
                .steps
                .last()
                .map(|s| vec![s.action.clone()])
                .unwrap_or_default();
            if let Ok(Some(short)) = find_counterexample(ir, limits, &targets) {
                found.broken = Some(short);
            }
        }
        report.search = Some(found);
        return Ok(None);
    }
    report.search = Some(found.clone());

    let (proved, maybe_cert, failing_actions) = match emit_whole(ir).map_err(unsupported)? {
        WholeBundle::One(bundle) => {
            let config = LeanRunnerConfig {
                model_hash: Some(model.hash.clone()),
                ..Default::default()
            };
            let proof = run_lean(&bundle, &config);
            let proved = judge(proof.status, [&proof], report)?;
            let actions = searched_failing_actions([&proof]);
            (proved, Some((Some(proof), None)), actions)
        }
        WholeBundle::Parts(bundle) => {
            let proof = run_lean_compositional(&bundle, &LeanRunnerConfig::default());
            let parts = proof.leaves.values().chain([&proof.composite]);
            let proved = judge(proof.status, parts.chain(&proof.rules), report)?;
            let parts = proof.leaves.values().chain([&proof.composite]);
            let actions = searched_failing_actions(parts.chain(&proof.rules));
            (proved, Some((None, Some(proof))), actions)
        }
    };

    if !proved {
        if !failing_actions.is_empty() {
            if let Ok(Some(broken)) = find_counterexample(ir, limits, &failing_actions) {
                found.broken = Some(broken);
                report.not_proved.clear();
            }
        }
        report.search = Some(found);
        return Ok(None);
    }

    let structure = structure(ir, &found)?;
    report.warnings.extend(structure.never.iter().cloned());
    if !structure.problems.is_empty() {
        report.search = Some(found);
        report.errors.extend(structure.problems);
        return Ok(None);
    }
    if !structure.undecided.is_empty() {
        report.search = Some(found);
        return Err(CliError::Usage(format!(
            "it is not decided whether every object can end.\n  {}",
            structure.undecided.join("\n  ")
        )));
    }
    report.checked = Some(checked(&found, &structure.uncovered));
    report.search = Some(found);

    Ok(match maybe_cert {
        Some((Some(proof), None)) => Some(certificate(&proof, &structure)),
        Some((None, Some(proof))) => {
            Some(compositional_certificate(&proof, &structure, &model.hash))
        }
        _ => None,
    })
}

/// Says which fields are counts. One that a step or two get wrong is a warning: the model may mean something else.
fn count(ir: &Ir, report: &mut Report) {
    let all = match counts(ir) {
        Ok(all) => all,
        Err(NotDecided(why)) => {
            let text = format!("it is not decided which fields are counts: {why}");
            return report.warnings.push(text);
        }
    };
    for c in all {
        let Count { owner, field, .. } = &c;
        let kinds = BTreeSet::from_iter(c.of.iter().map(|(ty, _)| ty));
        let of = kinds.into_iter().map(|ty| {
            let states = c.of.iter().filter(|(t, _)| t == ty);
            let states: Vec<&str> = states.map(|(_, s)| s.as_str()).collect();
            format!("its {ty} objects in {}", states.join(" or "))
        });
        let says = format!(
            "{owner}.{field} is the number of {}",
            of.collect::<Vec<_>>().join(" and of ")
        );
        if c.broken_by.is_empty() {
            report.counts.push(says);
        } else {
            report.warnings.push(format!(
                "{says}, except for {}. Such a transition changes only one of the two, or does not check that the objects belong together",
                c.broken_by.join(" and ")
            ));
        }
    }
}

fn searched_failing_actions<'a>(parts: impl IntoIterator<Item = &'a LeanReport>) -> Vec<String> {
    use LeanTheoremKind::*;
    let mut actions = vec![];
    for t in parts.into_iter().flat_map(|p| &p.theorems) {
        let searched = matches!(
            t.kind,
            SingleToken | RelEndpointsLive | Multiplicity | StateInvariant | ModelInvariant
        );
        if !searched {
            continue;
        }
        if let LeanTheoremStatus::Failed {
            failing_actions, ..
        } = &t.status
        {
            for a in failing_actions {
                if !actions.contains(a) {
                    actions.push(a.clone());
                }
            }
        }
    }
    actions
}

/// The net to prove: everything, which has to hang together. A file that only imports a composite
/// next to another one is not a system.
fn whole(ir: &Ir) -> Result<Ir, CliError> {
    let composite = ir.modules.iter().any(|m| m.kind == ModuleKind::Composite);
    let roots = ir.roots();
    if composite && roots.len() > 1 {
        let names = roots.iter().map(|&m| ir.modules[m].package.as_str());
        return Err(CliError::Model(vec![format!(
            "the model has several parts that nothing joins: {}. Join them with a (conform.file).channel or a (conform.method).forward, or prove them one by one",
            names.collect::<Vec<_>>().join(", ")
        )]));
    }
    Ok(conform_lean::whole(ir))
}

pub(crate) fn unsupported(diagnostics: Vec<LeanDiagnostic>) -> CliError {
    let text = |d: LeanDiagnostic| match d.code.starts_with("unsupported") {
        true => format!("the proof cannot express this model yet: {}", d.message),
        false => d.message,
    };
    CliError::Model(diagnostics.into_iter().map(text).collect())
}

pub(crate) fn judge<'a>(
    status: LeanStatus,
    parts: impl IntoIterator<Item = &'a LeanReport>,
    report: &mut Report,
) -> Result<bool, CliError> {
    let parts: Vec<&LeanReport> = parts.into_iter().collect();
    let said = || {
        let messages = parts.iter().flat_map(|p| &p.diagnostics);
        let messages: Vec<&str> = messages.map(|d| d.message.as_str()).collect();
        messages.join("\n")
    };
    if status == LeanStatus::MissingTool {
        return Err(CliError::Usage(format!(
            "{}.\nConform proves models with Lean 4. The Conform installer brings it along: run it again. \
             Or install it from https://lean-lang.org/install, or set CONFORM_LEAN to a `lean` you have.",
            said()
        )));
    }
    let failed = |p: &&LeanReport| p.status == LeanStatus::ExecutionFailure;
    if status == LeanStatus::ExecutionFailure || parts.iter().any(failed) {
        return Err(CliError::Usage(said()));
    }
    for t in parts.iter().flat_map(|p| &p.theorems) {
        match unproved(t, report) {
            Some(u) => match report.not_proved.iter_mut().find(|v| v.rule == u.rule) {
                None => report.not_proved.push(u),
                Some(v) if v.at.is_empty() => *v = u,
                Some(v) => {
                    let new = u.at.into_iter().filter(|a| !v.at.contains(a));
                    v.at.extend(new.collect::<Vec<_>>());
                }
            },
            None if report.proved.contains(&t.description) => {}
            None => report.proved.push(t.description.clone()),
        }
    }
    let not_proved = &report.not_proved;
    (report.proved).retain(|rule| not_proved.iter().all(|u| u.rule != *rule));
    let proved = status == LeanStatus::Proved;
    if !proved && report.not_proved.is_empty() {
        return Err(CliError::Usage(format!("Lean failed. {}", said())));
    }
    Ok(proved)
}

fn unproved(t: &LeanTheoremResult, report: &Report) -> Option<Unproved> {
    use LeanTheoremKind::*;
    let searched = match t.kind {
        SingleToken | RelEndpointsLive | Multiplicity | StateInvariant | ModelInvariant => true,
        DeadlineEscape | Settles | Receivable | MigrationO1 | MigrationO2 | MigrationO3 => false,
    };
    let (at, note) = match &t.status {
        LeanTheoremStatus::Proved => return None,
        LeanTheoremStatus::Failed {
            failing_actions,
            reasons,
            ..
        } => {
            let note = match &report.search {
                _ if !reasons.is_empty() => reasons.join("\n    "),
                _ if t.kind == MigrationO1 => {
                    "The change can turn an object that the old rules allow into one that breaks the rules named here.".to_owned()
                }
                Some(_) if searched => {
                    "No counterexample was found within the search limit. Either a larger run breaks it, or the rule has to say more: Lean proves each rule by itself.".to_owned()
                }
                _ => "The search does not check this kind of rule.".to_owned(),
            };
            (failing_actions.clone(), note)
        }
        LeanTheoremStatus::BlockedByDependency { .. } => {
            (vec![], "It rests on a rule that is not proved.".to_owned())
        }
        LeanTheoremStatus::UnprovedAxiom { axioms } => (
            vec![],
            format!("Its proof takes for granted: {}.", axioms.join(", ")),
        ),
    };
    Some(Unproved {
        rule: t.description.clone(),
        at,
        note,
    })
}

fn compositional_certificate(
    report: &CompositionalReport,
    structure: &Structure,
    hash: &str,
) -> Value {
    let parts = report.leaves.values().chain([&report.composite]);
    let theorems = theorems(parts.chain(&report.rules));
    let leaf_certificates: serde_json::Map<String, Value> = report
        .leaves
        .keys()
        .map(|package| (package.clone(), hash.into()))
        .collect();
    json!({
        "status": "compositionally_proved",
        "model_hash": hash,
        "model_identity": report.composite.model_identity,
        "module_name": report.composite.module_name,
        "tool_version": report.composite.tool_version,
        "theorems": theorems,
        "leaf_certificates": leaf_certificates,
        "leaf_identities": report.leaf_hashes,
        "weakened": [],
        "structural": structure.json(),
    })
}

pub(crate) fn theorems<'a>(parts: impl Iterator<Item = &'a LeanReport>) -> Vec<Value> {
    let of_part = |r: &'a LeanReport| {
        r.theorems.iter().map(move |t| {
            let mut v = serde_json::to_value(t).expect("json");
            v["name"] = format!("{}.{}", r.module_name, t.name).into();
            v
        })
    };
    parts.flat_map(of_part).collect()
}

fn certificate(report: &LeanReport, structure: &Structure) -> Value {
    json!({
        "status": "proved",
        "model_hash": report.model_hash,
        "model_identity": report.model_identity,
        "module_name": report.module_name,
        "tool_version": report.tool_version,
        "theorems": report.theorems,
        "weakened": [],
        "structural": structure.json(),
    })
}

struct Structure {
    flux_ok: bool,
    soundness_ok: bool,
    problems: Vec<String>,
    undecided: Vec<String>,
    never: Vec<String>,
    uncovered: Vec<String>,
}

impl Structure {
    fn ok(&self) -> bool {
        self.flux_ok && self.soundness_ok
    }

    fn json(&self) -> Value {
        json!({
            "ok": self.ok(),
            "flux_ok": self.flux_ok,
            "soundness_ok": self.soundness_ok,
        })
    }
}

fn structure(ir: &Ir, found: &Search) -> Result<Structure, CliError> {
    let undecided = |NotDecided(why): NotDecided| {
        CliError::Usage(format!("the net is too large to analyze: {why}"))
    };
    let flux = flux_report(ir, found).map_err(undecided)?;
    let soundness = compositional_soundness(ir, found).map_err(undecided)?;
    let leaks = flux
        .uncovered_actions
        .iter()
        .filter(|u| u.classification == UncoveredKind::StructuralLeak)
        .map(|u| format!("{}: {}", u.action, u.detail));
    let channels = flux
        .channels
        .iter()
        .filter(|c| c.status != ChannelFluxStatus::Balanced)
        .map(|c| format!("channel {}: {}", c.channel, c.detail));
    let of_net: Vec<String> = leaks.chain(channels).collect();
    let (mut problems, mut undecided) = (soundness.issues, soundness.undecided);
    match soundness.unseen {
        None => problems.extend(of_net),
        Some(action) if undecided.is_empty() => undecided.extend(
            of_net
                .iter()
                .map(|p| format!("{p}. This may be wrong, since no run took {action}")),
        ),
        Some(_) => {}
    }
    let within = match found.complete {
        true => format!("with {}", bounds(found)),
        false => "in a search that stopped at its limit".to_owned(),
    };
    let mut never = vec![];
    for l in &soundness.leaves {
        for (a, why) in l.dead_actions.iter().zip(&l.dead_because) {
            let why = why.as_ref().map(|why| format!(": {why}"));
            never.push(format!(
                "{a} never happens, {within}{}",
                why.unwrap_or_default()
            ));
        }
    }
    let unreached = soundness.leaves.iter().flat_map(|l| &l.unreachable_states);
    never.extend(unreached.map(|s| format!("{s} is never reached, {within}")));
    Ok(Structure {
        flux_ok: flux.ok,
        soundness_ok: soundness.ok,
        problems,
        undecided,
        never,
        uncovered: soundness.uncovered,
    })
}
