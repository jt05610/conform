//! Unbounded Lean 4 backend and kernel-checked theorem prover for Conform IR.

pub mod emitter;
pub mod runner;
mod settle;
mod vectors;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanDiagnostic {
    pub code: String,
    pub location: String,
    pub message: String,
}

pub(crate) fn diag(
    code: &str,
    location: impl Into<String>,
    message: impl Into<String>,
) -> LeanDiagnostic {
    LeanDiagnostic {
        code: code.into(),
        location: location.into(),
        message: message.into(),
    }
}
use conform_proto::ir::{Ir, ModuleKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub use emitter::{emit, emit_compositional, emit_migration};
pub use runner::{resolve_lean, run_lean, run_lean_compositional, run_lean_migration};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanConfig {
    pub module_name: String,
}

impl Default for LeanConfig {
    fn default() -> Self {
        LeanConfig {
            module_name: "Design".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeanTheoremKind {
    SingleToken,
    RelEndpointsLive,
    Multiplicity,
    StateInvariant,
    ModelInvariant,
    DeadlineEscape,
    Settles,
    Receivable,
    /// Migration O1: every state the mapping produces from an old state satisfying the old
    /// model's `Inv` satisfies the new model's `Inv`.
    MigrationO1,
    /// Migration O2: every state reachable in the new model from a migrated state satisfies `Inv`.
    MigrationO2,
    /// Migration O3: no live object is mapped into a non-terminal state that no action leaves.
    MigrationO3,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanTheoremSpec {
    pub lean_name: String,
    pub kind: LeanTheoremKind,
    pub subject: String,
    pub description: String,
    #[serde(default)]
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanStepLemma {
    pub lemma_name: String,
    pub theorem_name: String,
    pub action_name: String,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanBundle {
    pub source: String,
    pub module_name: String,
    pub model_identity: String,
    pub theorems: Vec<LeanTheoremSpec>,
    pub step_lemmas: Vec<LeanStepLemma>,
    pub theorem_lines: BTreeMap<String, (usize, usize)>,
    pub name_map: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositionalLeaf {
    pub package: String,
    pub bundle: LeanBundle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositionalBundle {
    pub leaves: Vec<CompositionalLeaf>,
    pub composite: LeanBundle,
    /// The whole net, when there are channels, whose messages must stay receivable, or when a composite
    /// declares a `(conform.property)`, which no leaf can prove.
    pub rules: Option<LeanBundle>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositionalReport {
    pub status: LeanStatus,
    pub leaves: BTreeMap<String, LeanReport>,
    pub composite: LeanReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<LeanReport>,
    pub leaf_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationLeanBundle {
    pub from_bundle: LeanBundle,
    pub to_bundle: LeanBundle,
    pub proof_bundle: LeanBundle,
    pub from_hash: String,
    pub to_hash: String,
    pub mapping_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationLeanReport {
    pub status: LeanStatus,
    pub from_hash: String,
    pub to_hash: String,
    pub mapping_hash: String,
    pub from_report: LeanReport,
    pub to_report: LeanReport,
    pub proof_report: LeanReport,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeanRunnerConfig {
    /// Explicit path to the `lean` executable. When empty, [`resolve_lean`] searches
    /// `CONFORM_LEAN`, `PATH`, and `$HOME/.elan/bin/lean`.
    pub executable: Option<PathBuf>,
    pub artifacts_dir: Option<PathBuf>,
    pub model_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LeanTheoremStatus {
    Proved,
    Failed {
        failing_actions: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasons: Vec<String>,
        message: String,
    },
    UnprovedAxiom {
        axioms: Vec<String>,
    },
    BlockedByDependency {
        deps: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanTheoremResult {
    pub name: String,
    pub kind: LeanTheoremKind,
    pub subject: String,
    pub description: String,
    pub status: LeanTheoremStatus,
    pub axioms: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeanStatus {
    Proved,
    Failed,
    MissingTool,
    UnsupportedInput,
    ExecutionFailure,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanReport {
    pub status: LeanStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_hash: Option<String>,
    pub model_identity: String,
    pub module_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_version: Option<String>,
    pub theorems: Vec<LeanTheoremResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<LeanDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
}

pub fn whole(ir: &Ir) -> Ir {
    match ir.roots()[..] {
        [root] => ir.subtree(root),
        _ => ir.clone(),
    }
}

fn steps_above(ir: &Ir) -> bool {
    let mut composites = ir
        .modules
        .iter()
        .filter(|m| m.kind == ModuleKind::Composite);
    composites.any(|m| !m.actions.is_empty())
}

pub enum WholeBundle {
    One(Box<LeanBundle>),
    Parts(Box<CompositionalBundle>),
}

pub fn emit_whole(ir: &Ir) -> Result<WholeBundle, Vec<LeanDiagnostic>> {
    let leaves = ir.modules.iter().filter(|m| m.kind == ModuleKind::Leaf);
    // shortcut: a composite with steps of its own is proved in one piece; prove its leaves apart, each with any
    // surroundings that keep to its interface, when a model is too large for that.
    if leaves.count() < 2 || !ir.places.is_empty() || steps_above(ir) {
        let one = emit(ir, &LeanConfig::default())?;
        return Ok(WholeBundle::One(Box::new(one)));
    }
    let config = LeanConfig {
        module_name: "Composite".to_owned(),
    };
    let parts = emit_compositional(ir, &config)?;
    Ok(WholeBundle::Parts(Box::new(parts)))
}

/// The theorems that a certificate of the model `ir` holds, under the names that it gives them. They are
/// taken from the proof that [`emit_whole`] writes, so what is asked of a certificate is what is proved.
pub fn expected_theorems(ir: &Ir) -> Result<Vec<LeanTheoremSpec>, Vec<LeanDiagnostic>> {
    let whole = match emit_whole(&whole(ir))? {
        WholeBundle::One(one) => return Ok(one.theorems),
        WholeBundle::Parts(parts) => parts,
    };
    let parts = whole.leaves.into_iter().map(|l| l.bundle);
    let named = |b: LeanBundle| {
        let module = b.module_name;
        b.theorems.into_iter().map(move |t| LeanTheoremSpec {
            lean_name: format!("{module}.{}", t.lean_name),
            ..t
        })
    };
    Ok(parts
        .chain([whole.composite])
        .chain(whole.rules)
        .flat_map(named)
        .collect())
}

pub fn validate_lean_config(ir: &Ir, config: &LeanConfig) -> Vec<LeanDiagnostic> {
    let mut diagnostics = Vec::new();
    if !is_module_name(&config.module_name) {
        diagnostics.push(diag(
            "unsafe_module_name",
            "/module_name",
            "the module name must start with a capital and hold only ASCII letters, digits and `_`",
        ));
    }
    if ir.types.is_empty() {
        diagnostics.push(diag(
            "unsupported_empty_model",
            "/ir/types",
            "verification requires at least one object type",
        ));
    }
    if ir.actions.is_empty() {
        diagnostics.push(diag(
            "unsupported_empty_actions",
            "/ir/actions",
            "verification requires at least one action",
        ));
    }
    for (ai, action) in ir.actions.iter().enumerate() {
        if action.arc_variables.is_empty() {
            diagnostics.push(diag(
                "unsupported_empty_action",
                format!("/ir/actions/{ai}"),
                "actions without arc variables are not supported",
            ));
        }
        for (ri, arc) in action.arc_variables.iter().enumerate() {
            let in_corr = action
                .vectors
                .iter()
                .any(|v| ir.places[v.place].correlation && v.variables.contains(&ri))
                || action.ops.iter().any(|op| {
                    ir.relations[op.relation].correlation
                        && (op.from_arc_variable == ri || op.to_arc_variable == ri)
                })
                || action.requires.iter().any(|req| {
                    ir.relations[req.relation].correlation
                        && (req.owner_arc_variable == ri || req.member_arc_variable == ri)
                });
            if arc.output.is_none() && !arc.preserves() && !in_corr {
                diagnostics.push(diag(
                    "unsupported_missing_output",
                    format!("/ir/actions/{ai}/arc_variables/{ri}/output"),
                    "each arc variable must produce an output state",
                ));
            }
            if !arc.created && arc.inputs.is_empty() && !in_corr {
                diagnostics.push(diag(
                    "unsupported_missing_input",
                    format!("/ir/actions/{ai}/arc_variables/{ri}/input"),
                    "an arc variable must either create its objects or consume an input state",
                ));
            }
            if arc.created && !arc.inputs.is_empty() {
                diagnostics.push(diag(
                    "unsupported_created_input",
                    format!("/ir/actions/{ai}/arc_variables/{ri}"),
                    "created arc variables cannot consume an input state",
                ));
            }
        }
    }
    diagnostics
}

/// The caller chooses the module name, never the model.
pub(crate) fn is_module_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_uppercase())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
