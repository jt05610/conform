//! Lean 4 subprocess runner and `#print axioms` soundness auditor.

use crate::{
    CompositionalBundle, CompositionalLeaf, CompositionalReport, LeanBundle, LeanDiagnostic,
    LeanReport, LeanRunnerConfig, LeanStatus, LeanTheoremKind, LeanTheoremResult,
    LeanTheoremStatus, MigrationLeanBundle, MigrationLeanReport,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn resolve_lean(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Some(p.to_path_buf());
        }
        return None;
    }
    if let Ok(env_p) = std::env::var("CONFORM_LEAN") {
        let p = PathBuf::from(env_p);
        if p.exists() {
            return Some(p);
        }
    }
    if let Some(candidate) = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .and_then(|p| p.parent().map(|dir| dir.join("../lean/bin/lean")))
    {
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        #[cfg(not(unix))]
        let executable = candidate.is_file();
        if executable {
            return Some(candidate);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("lean");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let cand = PathBuf::from(home).join(".elan/bin/lean");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn run_lean(bundle: &LeanBundle, cfg: &LeanRunnerConfig) -> LeanReport {
    let start = Instant::now();
    let Some(lean_bin) = resolve_lean(cfg.executable.as_deref()) else {
        return missing_tool(bundle, cfg, start);
    };
    let tool_version = lean_version(&lean_bin);
    let (work_dir, cleanup) = match work_dir(cfg) {
        Ok(x) => x,
        Err(m) => return exec_failure(bundle, cfg, tool_version, start, m),
    };
    let report = check_module(
        bundle,
        cfg,
        &lean_bin,
        tool_version,
        &work_dir,
        LeanMode::Single,
        start,
    );
    if cleanup {
        let _ = std::fs::remove_dir_all(&work_dir);
    }
    report
}

pub fn run_lean_compositional(
    bundle: &CompositionalBundle,
    cfg: &LeanRunnerConfig,
) -> CompositionalReport {
    let start = Instant::now();
    let leaf_hashes: BTreeMap<String, String> = bundle
        .leaves
        .iter()
        .map(|l| (l.package.clone(), l.bundle.model_identity.clone()))
        .collect();
    let finish =
        |leaves: BTreeMap<String, LeanReport>, composite: LeanReport, rules: Option<LeanReport>| {
            let all = || leaves.values().chain([&composite]).chain(&rules);
            let status = if all().all(|r| r.status == LeanStatus::Proved) {
                LeanStatus::Proved
            } else if all().any(|r| r.status == LeanStatus::Failed) {
                LeanStatus::Failed
            } else {
                all()
                    .map(|r| r.status)
                    .find(|s| *s != LeanStatus::Proved)
                    .unwrap_or(LeanStatus::ExecutionFailure)
            };
            CompositionalReport {
                status,
                leaves,
                composite,
                rules,
                leaf_hashes: leaf_hashes.clone(),
                duration_ms: start.elapsed().as_millis() as u64,
            }
        };
    let Some(lean_bin) = resolve_lean(cfg.executable.as_deref()) else {
        return finish(
            BTreeMap::new(),
            missing_tool(&bundle.composite, cfg, start),
            None,
        );
    };
    let tool_version = lean_version(&lean_bin);
    let (work_dir, cleanup) = match work_dir(cfg) {
        Ok(x) => x,
        Err(m) => {
            return finish(
                BTreeMap::new(),
                exec_failure(&bundle.composite, cfg, tool_version, start, m),
                None,
            )
        }
    };

    // The whole net needs nothing of the leaves: it is checked beside them.
    let whole = || {
        bundle.rules.as_ref().map(|b| {
            check_module(
                b,
                cfg,
                &lean_bin,
                tool_version.clone(),
                &work_dir,
                LeanMode::Single,
                Instant::now(),
            )
        })
    };
    let (leaves, mut composite, rules) = std::thread::scope(|scope| {
        let rules = scope.spawn(whole);
        let mut leaves = BTreeMap::new();
        for leaf in &bundle.leaves {
            let olean = work_dir.join(format!("{}.olean", leaf.bundle.module_name));
            // A stale `.olean` must never stand in for a leaf that no longer compiles.
            let _ = std::fs::remove_file(&olean);
            let mut report = check_module(
                &leaf.bundle,
                cfg,
                &lean_bin,
                tool_version.clone(),
                &work_dir,
                LeanMode::Leaf(&olean),
                Instant::now(),
            );
            if report.status == LeanStatus::Proved && !olean.is_file() {
                report.status = LeanStatus::ExecutionFailure;
                report.diagnostics.push(crate::diag(
                    "missing_olean",
                    "/runner",
                    format!("lean did not write {}", olean.display()),
                ));
            }
            leaves.insert(leaf.package.clone(), report);
        }

        let composite = match unproved(&leaves) {
            Some(status) => blocked(
                &bundle.composite,
                cfg,
                tool_version.clone(),
                &leaves,
                status,
            ),
            None => check_module(
                &bundle.composite,
                cfg,
                &lean_bin,
                tool_version.clone(),
                &work_dir,
                LeanMode::Composite,
                Instant::now(),
            ),
        };
        (
            leaves,
            composite,
            rules.join().expect("the whole net's check"),
        )
    });
    if cleanup {
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    if unproved(&leaves).is_some() {
        return finish(leaves, composite, rules);
    }
    let raw = composite.raw_output.clone().unwrap_or_default();
    let mut closure = Vec::new();
    for leaf in &bundle.leaves {
        let axioms = parse_axioms(&raw, &leaf.bundle.module_name);
        for thm in &leaf.bundle.theorems {
            let name = format!("{}.{}", leaf.bundle.module_name, thm.lean_name);
            match axioms.get(&thm.lean_name) {
                None => closure.push(crate::diag(
                    "import_closure_unaudited",
                    format!("/leaves/{}", leaf.package),
                    format!("{name} was not audited through the composite"),
                )),
                Some(a) if a.iter().any(|x| !is_standard_axiom(x)) => closure.push(crate::diag(
                    "import_closure_axiom",
                    format!("/leaves/{}", leaf.package),
                    format!("{name} depends on axioms [{}]", a.join(", ")),
                )),
                Some(_) => {}
            }
        }
    }
    if !closure.is_empty() {
        composite.diagnostics.extend(closure);
        if composite.status == LeanStatus::Proved {
            composite.status = LeanStatus::Failed;
        }
    }
    finish(leaves, composite, rules)
}

fn unproved(leaves: &BTreeMap<String, LeanReport>) -> Option<LeanStatus> {
    let not = || {
        leaves
            .values()
            .map(|r| r.status)
            .filter(|s| *s != LeanStatus::Proved)
    };
    not().find(|s| *s != LeanStatus::Failed).or(not().next())
}

/// The report of a module that was not checked, since it imports `leaves` that are not proved: Lean would
/// say only that it does not find them.
fn blocked(
    bundle: &LeanBundle,
    cfg: &LeanRunnerConfig,
    tool_version: Option<String>,
    leaves: &BTreeMap<String, LeanReport>,
    status: LeanStatus,
) -> LeanReport {
    let missing = leaves.values().filter(|r| r.status != LeanStatus::Proved);
    let deps: Vec<String> = missing.map(|r| r.module_name.clone()).collect();
    let result = |t: &crate::LeanTheoremSpec| LeanTheoremResult {
        name: t.lean_name.clone(),
        kind: t.kind,
        subject: t.subject.clone(),
        description: t.description.clone(),
        status: LeanTheoremStatus::BlockedByDependency { deps: deps.clone() },
        axioms: Vec::new(),
    };
    LeanReport {
        status,
        model_hash: cfg.model_hash.clone(),
        model_identity: bundle.model_identity.clone(),
        module_name: bundle.module_name.clone(),
        tool_version,
        theorems: bundle.theorems.iter().map(result).collect(),
        diagnostics: Vec::new(),
        raw_output: None,
        duration_ms: 0,
    }
}

pub fn run_lean_migration(
    bundle: &MigrationLeanBundle,
    cfg: &LeanRunnerConfig,
) -> MigrationLeanReport {
    let leaf = |package: &str, b: &LeanBundle| CompositionalLeaf {
        package: package.to_owned(),
        bundle: b.clone(),
    };
    let comp = CompositionalBundle {
        leaves: vec![
            leaf("from", &bundle.from_bundle),
            leaf("to", &bundle.to_bundle),
        ],
        composite: bundle.proof_bundle.clone(),
        rules: None,
    };
    let CompositionalReport {
        status,
        mut leaves,
        composite,
        duration_ms,
        ..
    } = run_lean_compositional(&comp, cfg);
    let mut side = |package: &str, b: &LeanBundle| {
        leaves.remove(package).unwrap_or_else(|| LeanReport {
            status: composite.status,
            model_hash: cfg.model_hash.clone(),
            model_identity: b.model_identity.clone(),
            module_name: b.module_name.clone(),
            tool_version: None,
            theorems: Vec::new(),
            diagnostics: Vec::new(),
            raw_output: None,
            duration_ms: 0,
        })
    };
    MigrationLeanReport {
        status,
        from_hash: bundle.from_hash.clone(),
        to_hash: bundle.to_hash.clone(),
        mapping_hash: bundle.mapping_hash.clone(),
        from_report: side("from", &bundle.from_bundle),
        to_report: side("to", &bundle.to_bundle),
        proof_report: composite,
        duration_ms,
    }
}

enum LeanMode<'a> {
    Single,
    Leaf(&'a Path),
    Composite,
}

fn lean_version(lean_bin: &Path) -> Option<String> {
    Command::new(lean_bin)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_owned())
            } else {
                None
            }
        })
}

fn work_dir(cfg: &LeanRunnerConfig) -> Result<(PathBuf, bool), String> {
    match &cfg.artifacts_dir {
        Some(dir) => std::fs::create_dir_all(dir)
            .map(|()| (dir.clone(), false))
            .map_err(|e| format!("cannot create artifacts dir {}: {e}", dir.display())),
        None => {
            let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("conform-lean-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&dir)
                .map(|()| (dir.clone(), true))
                .map_err(|e| format!("cannot create temp dir {}: {e}", dir.display()))
        }
    }
}

fn missing_tool(bundle: &LeanBundle, cfg: &LeanRunnerConfig, start: Instant) -> LeanReport {
    LeanReport {
        status: LeanStatus::MissingTool,
        model_hash: cfg.model_hash.clone(),
        model_identity: bundle.model_identity.clone(),
        module_name: bundle.module_name.clone(),
        tool_version: None,
        theorems: Vec::new(),
        diagnostics: vec![LeanDiagnostic {
            code: "missing_lean".to_owned(),
            location: "/tool/lean".to_owned(),
            message:
                "Lean was not found (looked at CONFORM_LEAN, ../lean/bin beside this program, PATH and ~/.elan/bin)"
                    .to_owned(),
        }],
        raw_output: None,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

fn check_module(
    bundle: &LeanBundle,
    cfg: &LeanRunnerConfig,
    lean_bin: &Path,
    tool_version: Option<String>,
    work_dir: &Path,
    mode: LeanMode,
    start: Instant,
) -> LeanReport {
    let lean_file = work_dir.join(format!("{}.lean", bundle.module_name));
    if let Err(e) = std::fs::write(&lean_file, &bundle.source) {
        return exec_failure(
            bundle,
            cfg,
            tool_version,
            start,
            format!("cannot write {}: {e}", lean_file.display()),
        );
    }
    let mut cmd = Command::new(lean_bin);
    match mode {
        LeanMode::Single => {}
        LeanMode::Leaf(olean) => {
            cmd.arg("-R").arg(work_dir).arg("-o").arg(olean);
        }
        LeanMode::Composite => {
            let mut paths = vec![work_dir.to_path_buf()];
            if let Some(existing) = std::env::var_os("LEAN_PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            match std::env::join_paths(paths) {
                Ok(p) => {
                    cmd.env("LEAN_PATH", p);
                }
                Err(e) => {
                    return exec_failure(
                        bundle,
                        cfg,
                        tool_version,
                        start,
                        format!("cannot set LEAN_PATH: {e}"),
                    )
                }
            }
        }
    }
    let out = match cmd.arg(&lean_file).output() {
        Ok(o) => o,
        Err(e) => {
            return exec_failure(
                bundle,
                cfg,
                tool_version,
                start,
                format!("failed to execute {}: {e}", lean_bin.display()),
            );
        }
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = if stderr.is_empty() {
        stdout.to_string()
    } else if stdout.is_empty() {
        stderr.to_string()
    } else {
        format!("{stdout}\n{stderr}")
    };

    let axioms_map = parse_axioms(&combined, &bundle.module_name);
    let line_errors = parse_line_errors(&combined);

    // A verdict on the model is an error at a theorem, or a theorem and its axioms. Lean exits with 0 or 1.
    let ranges = bundle.theorem_lines.values().copied();
    let ranges = ranges.chain(
        bundle
            .step_lemmas
            .iter()
            .map(|l| (l.start_line, l.end_line)),
    );
    let ranges: Vec<(usize, usize)> = ranges.collect();
    let at_theorem = |line: usize| {
        ranges
            .iter()
            .any(|(from, to)| (*from..=*to).contains(&line))
    };
    // Lean leaves out a declaration that hits a limit, and what comes after it does not find the name.
    let limit = (line_errors.iter().filter(|(_, msg)| is_limit(msg))).map(|(line, _)| *line);
    let limit = limit.min().unwrap_or(usize::MAX);
    let open = |(line, msg): &(usize, String)| {
        at_theorem(*line) && is_open(bundle, msg) || *line > limit && is_unknown_name(msg)
    };
    if let Some((line, msg)) = line_errors.iter().find(|e| !open(e)) {
        let within = |(from, to): (usize, usize)| (from..=to).contains(line);
        let lemma = (bundle.step_lemmas.iter()).find(|l| within((l.start_line, l.end_line)));
        let rule = bundle.theorems.iter().find(|t| {
            lemma.is_some_and(|l| l.theorem_name == t.lean_name)
                || (bundle.theorem_lines.get(&t.lean_name)).is_some_and(|&lines| within(lines))
        });
        let of = rule.map_or_else(String::new, |t| format!(" of \"{}\"", t.description));
        let message = format!(
            "The proof{of} that Conform wrote is wrong. This is a fault in Conform, not in the model. Lean says at {}.lean, line {line}:\n{}",
            bundle.module_name,
            msg.lines().take(5).collect::<Vec<_>>().join("\n")
        );
        let mut report = exec_failure(bundle, cfg, tool_version, start, message);
        report.raw_output = Some(combined);
        return report;
    }
    let has_error = |t: &crate::LeanTheoremSpec| {
        let lines = bundle.theorem_lines.get(&t.lean_name);
        let within = |(from, to): &(usize, usize)| {
            (line_errors.iter()).any(|(line, _)| (from..=to).contains(&line))
        };
        lines.is_some_and(within)
    };
    let judged = |t: &crate::LeanTheoremSpec| axioms_map.contains_key(&t.lean_name) || has_error(t);
    let ended = match out.status.code() {
        Some(0) => true,
        Some(1) => !line_errors.is_empty(),
        _ => false,
    };
    if !ended || !bundle.theorems.iter().all(judged) {
        let said: Vec<&str> = combined.lines().filter(|l| !l.trim().is_empty()).collect();
        let said = match said.is_empty() {
            true => "It said nothing.".to_owned(),
            false => format!("It said:\n{}", said[..said.len().min(5)].join("\n")),
        };
        let mut report = exec_failure(
            bundle,
            cfg,
            tool_version,
            start,
            format!(
                "Lean itself failed, so nothing is known about the proof. {} ended with {}. {said}",
                lean_bin.display(),
                out.status
            ),
        );
        report.raw_output = Some(combined);
        return report;
    }

    let mut results = Vec::with_capacity(bundle.theorems.len());
    let mut proved_set = BTreeSet::new();

    for spec in &bundle.theorems {
        let mut failing_actions = BTreeSet::new();
        let mut error_msgs = Vec::new();
        let mut failures: Vec<&str> = Vec::new();

        let per_rule = spec.kind == LeanTheoremKind::MigrationO1;
        let lemmas = || {
            bundle
                .step_lemmas
                .iter()
                .filter(|s| s.theorem_name == spec.lean_name)
        };
        for sl in lemmas().filter(|_| !per_rule) {
            for (line, msg) in &line_errors {
                if *line >= sl.start_line && *line <= sl.end_line {
                    failing_actions.insert(sl.action_name.clone());
                    failures.push(msg);
                    error_msgs.push(format!(
                        "line {line} ({}): {}",
                        sl.action_name,
                        first_line(msg)
                    ));
                }
            }
        }
        if let Some(&(ts, te)) = bundle.theorem_lines.get(&spec.lean_name) {
            for (line, msg) in &line_errors {
                if *line >= ts && *line <= te {
                    failures.push(msg);
                    let rule =
                        lemmas().find(|l| per_rule && (l.start_line..=l.end_line).contains(line));
                    failing_actions.extend(rule.map(|l| l.action_name.clone()));
                    error_msgs.push(match rule {
                        Some(l) => format!("line {line} ({}): {}", l.action_name, first_line(msg)),
                        None => format!("line {line}: {}", first_line(msg)),
                    });
                }
            }
        }

        let axioms = axioms_map.get(&spec.lean_name).cloned().unwrap_or_default();
        let has_unproved_axiom = axioms.iter().any(|a| !is_standard_axiom(a));

        let blocked_deps: Vec<String> = spec
            .dependencies
            .iter()
            .filter(|d| !proved_set.contains(d.as_str()))
            .cloned()
            .collect();

        let status = if !error_msgs.is_empty() {
            let mut reasons: Vec<String> = Vec::new();
            for m in failures {
                let reason = match () {
                    _ if is_planted(bundle, m) => first_line(m),
                    _ if is_limit(m) || is_unknown_name(m) => {
                        "The proof was not found within Lean's limits of time and recursion. That says nothing about the rule."
                    }
                    _ => continue,
                };
                if !reasons.iter().any(|r| r == reason) {
                    reasons.push(reason.to_owned());
                }
            }
            LeanTheoremStatus::Failed {
                reasons,
                failing_actions: failing_actions.into_iter().collect(),
                message: error_msgs.join("; "),
            }
        } else if !blocked_deps.is_empty() {
            LeanTheoremStatus::BlockedByDependency { deps: blocked_deps }
        } else if has_unproved_axiom {
            LeanTheoremStatus::UnprovedAxiom {
                axioms: axioms.clone(),
            }
        } else {
            proved_set.insert(spec.lean_name.clone());
            LeanTheoremStatus::Proved
        };

        results.push(LeanTheoremResult {
            name: spec.lean_name.clone(),
            kind: spec.kind,
            subject: spec.subject.clone(),
            description: spec.description.clone(),
            status,
            axioms,
        });
    }

    let all_proved = out.status.success()
        && results
            .iter()
            .all(|r| matches!(r.status, LeanTheoremStatus::Proved));
    let any_failed = results
        .iter()
        .any(|r| !matches!(r.status, LeanTheoremStatus::Proved));

    let status = if all_proved {
        LeanStatus::Proved
    } else if any_failed {
        LeanStatus::Failed
    } else {
        LeanStatus::ExecutionFailure
    };

    LeanReport {
        status,
        model_hash: cfg.model_hash.clone(),
        model_identity: bundle.model_identity.clone(),
        module_name: bundle.module_name.clone(),
        tool_version,
        theorems: results,
        diagnostics: Vec::new(),
        raw_output: Some(combined),
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

fn exec_failure(
    bundle: &LeanBundle,
    cfg: &LeanRunnerConfig,
    tool_version: Option<String>,
    start: Instant,
    message: String,
) -> LeanReport {
    LeanReport {
        status: LeanStatus::ExecutionFailure,
        model_hash: cfg.model_hash.clone(),
        model_identity: bundle.model_identity.clone(),
        module_name: bundle.module_name.clone(),
        tool_version,
        theorems: Vec::new(),
        diagnostics: vec![LeanDiagnostic {
            code: "lean_execution_failure".to_owned(),
            location: "/runner".to_owned(),
            message,
        }],
        raw_output: None,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

pub(crate) fn is_standard_axiom(ax: &str) -> bool {
    matches!(ax, "propext" | "Classical.choice" | "Quot.sound")
}

/// Whether an error is one with which a proof ends when no rule of the model carries it. Any other error is
/// about how the proof is written.
fn is_open(bundle: &LeanBundle, msg: &str) -> bool {
    let ends = [
        "`grind` has failed",
        "unsolved goals",
        "`simp` made no progress",
        "omega could not prove the goal",
    ];
    ends.iter().any(|e| msg.starts_with(e)) || is_planted(bundle, msg) || is_limit(msg)
}

fn is_planted(bundle: &LeanBundle, msg: &str) -> bool {
    let planted = format!(
        "fail \"{}\"",
        crate::emitter::escape_lean_str(first_line(msg))
    );
    bundle.source.contains(&planted)
}

/// Whether Lean stopped at one of its limits. `simp` puts a line of its own before it.
fn is_limit(msg: &str) -> bool {
    let limits = [
        "(deterministic) timeout",
        "maximum recursion depth has been reached",
        "(kernel) deterministic timeout",
        "(kernel) deep recursion detected",
    ];
    (msg.lines().take(2)).any(|l| limits.iter().any(|e| l.starts_with(e)))
}

fn is_unknown_name(msg: &str) -> bool {
    msg.starts_with("lean.unknownIdentifier")
}

fn first_line(msg: &str) -> &str {
    msg.lines().next().unwrap_or_default()
}

/// Parse `#print axioms` output from Lean 4, which wraps long axiom lists over several lines.
/// A theorem whose list has no closing `]` is left out.
pub(crate) fn parse_axioms(output: &str, module_name: &str) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    let prefix = format!("'{module_name}.");
    let mut lines = output.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        let Some((thm_name, tail)) = rest.split_once('\'') else {
            continue;
        };
        if tail.contains("does not depend on any axioms") {
            map.insert(thm_name.to_owned(), Vec::new());
        } else if let Some((_, bracketed)) = tail.split_once("depends on axioms: [") {
            let mut list = bracketed.to_owned();
            // A line starting with `'` is the next entry: no Lean identifier starts with one.
            while !list.contains(']') {
                let Some(next) = lines.next_if(|l| !l.trim_start().starts_with('\'')) else {
                    break;
                };
                list.push_str(next);
            }
            if let Some((inner, _)) = list.split_once(']') {
                let axs: Vec<String> = inner
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                map.insert(thm_name.to_owned(), axs);
            }
        }
    }
    map
}

pub(crate) fn parse_line_errors(output: &str) -> Vec<(usize, String)> {
    let place = |prefix: &str| {
        let mut parts = prefix.rsplitn(3, ':');
        let _col = parts.next()?.parse::<usize>().ok()?;
        parts.next()?.parse::<usize>().ok()
    };
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut in_error = false;
    for line in output.lines() {
        let error = (line.split_once(": error: ")).or_else(|| line.split_once(": error("));
        let warning = line.split_once(": warning");
        if let Some((n, msg)) = error.and_then(|(p, msg)| Some((place(p)?, msg))) {
            out.push((n, msg.trim().to_owned()));
            in_error = true;
        } else if line.starts_with('\'') || warning.is_some_and(|(p, _)| place(p).is_some()) {
            in_error = false;
        } else if let Some((_, msg)) = out.last_mut().filter(|_| in_error) {
            msg.push('\n');
            msg.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::parse_axioms;

    #[test]
    fn reads_a_one_line_list() {
        let out = "'Design.thm_a' depends on axioms: [propext, Quot.sound]\n";
        let map = parse_axioms(out, "Design");
        assert_eq!(map["thm_a"], ["propext", "Quot.sound"]);
    }

    #[test]
    fn reads_a_wrapped_list() {
        let out = "'Design.thm_long_name' depends on axioms: [propext,\n sorryAx,\n \
                   Classical.choice,\n Quot.sound]\n";
        let map = parse_axioms(out, "Design");
        assert_eq!(
            map["thm_long_name"],
            ["propext", "sorryAx", "Classical.choice", "Quot.sound"]
        );
    }

    #[test]
    fn reads_an_axiom_free_theorem() {
        let out = "'Design.thm_a' does not depend on any axioms\n";
        let map = parse_axioms(out, "Design");
        assert_eq!(map["thm_a"], Vec::<String>::new());
    }

    #[test]
    fn leaves_out_an_unterminated_list() {
        let out = "'Design.thm_a' depends on axioms: [propext,\n\
                   'Design.thm_b' depends on axioms: [Quot.sound]\n\
                   'Design.thm_c' depends on axioms: [propext,\n";
        let map = parse_axioms(out, "Design");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["thm_b"]);
        assert_eq!(map["thm_b"], ["Quot.sound"]);
    }

    #[test]
    fn ignores_another_modules_theorem() {
        let out = "'Other.thm_a' depends on axioms: [propext,\n sorryAx]\n\
                   'Design.thm_b' does not depend on any axioms\n";
        let map = parse_axioms(out, "Design");
        assert_eq!(map.keys().collect::<Vec<_>>(), ["thm_b"]);
    }
}
