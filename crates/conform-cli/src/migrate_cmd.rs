//! `conform migrate OLD.conform NEW.proto CHANGE.txtpb`: prove the new model and the change of the stored objects from
//! the old one, and write `NEW.conform` with the change in it.

use crate::error::CliError;
use crate::project::{self, Compiled};
use crate::prove_cmd::{judge, prove, theorems, unsupported, write, Common};
use crate::report::Report;
use clap::Args;
use conform_lean::{
    emit_migration, run_lean_migration, LeanRunnerConfig, LeanStatus, LeanTheoremKind,
};
use conform_proto::ir::Ir;
use conform_proto::{MessageFields, ModelSide};
use conform_verify::SearchLimits;
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Args, Debug)]
pub struct MigrateArgs {
    /// The folder of the model that the stored objects have now.
    #[arg(value_name = "OLD.conform")]
    pub old: PathBuf,
    /// The model they are to have.
    #[arg(value_name = "NEW.proto")]
    pub new: PathBuf,
    /// Where the old states and fields go: a `conform.Migration` in protobuf text format.
    #[arg(value_name = "CHANGE.txtpb")]
    pub change: PathBuf,
    #[command(flatten)]
    pub common: Common,
}

fn message_fields(model: &Compiled) -> Result<MessageFields, CliError> {
    conform_proto::Descriptors::from_descriptor_set(&model.descriptor_set)
        .map(|d| d.message_fields())
        .map_err(|e| CliError::Usage(e.to_string()))
}

pub fn run_migrate(args: &MigrateArgs, report: &mut Report) -> Result<(), CliError> {
    let folder = project::folder_of(&args.new)?;
    if !args.old.is_dir() {
        return Err(CliError::Usage(format!(
            "{} is not a folder written by `conform prove`",
            args.old.display()
        )));
    }
    let same = |a: &Path, b: &Path| matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if same(&args.old, &folder) {
        return Err(CliError::Usage(format!(
            "{0} is the old model and would be replaced by the new one: rename it first",
            folder.display()
        )));
    }
    let old = project::compile(&args.old, &[])?;
    let new = project::compile(&args.new, &args.common.include)?;
    project::check_folder(&folder)?;

    let bytes = project::read(&args.change)?;
    let text = String::from_utf8(bytes).map_err(|e| CliError::io(&args.change, e))?;
    let cel = project::celcheck(&old.descriptor_set, Some(&args.change))?;
    let file = [args.change.display().to_string()];
    let (old_fields, new_fields) = (message_fields(&old)?, message_fields(&new)?);
    let resolved = conform_proto::front::check_migration(
        &text,
        &old.descriptor_set,
        &cel,
        &ModelSide {
            ir: &old.model.ir,
            hash: old.hash.clone(),
            messages: &old_fields,
        },
        &ModelSide {
            ir: &new.model.ir,
            hash: new.hash.clone(),
            messages: &new_fields,
        },
    )
    .map_err(|d| CliError::Model(project::messages(&d, &file)))?;
    let warnings = project::messages(&resolved.warnings, &file);
    report.warnings.extend(warnings);
    let change = resolved.ir;

    let Some(certificate) = prove(&new, &SearchLimits::default(), report)? else {
        return Ok(());
    };
    let bundle = emit_migration(&old.model.ir, &new.model.ir, &change).map_err(unsupported)?;
    let proof = run_lean_migration(&bundle, &LeanRunnerConfig::default());
    let mut parts = vec![&proof.proof_report];
    let models = [&proof.from_report, &proof.to_report].into_iter();
    parts.extend(models.filter(|r| r.status != LeanStatus::Proved));
    if !judge(proof.status, parts, report)? {
        let mut theorems = proof.proof_report.theorems.iter();
        if let Some(o3) = theorems.find(|t| t.kind == LeanTheoremKind::MigrationO3) {
            for u in &mut report.not_proved {
                if u.rule == o3.description {
                    u.note = stuck(&new.model.ir, &change).join("\n    ");
                }
            }
        }
        return Ok(());
    }
    let migration = json!({
        "kind": "migration",
        "status": "proved",
        "from_hash": change.from_hash,
        "to_hash": change.to_hash,
        "mapping_hash": change.mapping_hash,
        "migration": change,
        "tool_version": proof.proof_report.tool_version,
        "theorems": theorems([&proof.from_report, &proof.to_report, &proof.proof_report].into_iter()),
        "weakened": [],
        "change": text,
        "change_cel": serde_json::from_slice::<serde_json::Value>(&cel)
            .map_err(|e| CliError::Usage(format!("celcheck wrote no JSON: {e}")))?,
    });
    write(&folder, &new, &certificate, Some(&migration), report)
}

fn stuck(new: &Ir, change: &conform_core::migration::MigrationIr) -> Vec<String> {
    let mut out = vec![];
    for t in &change.types {
        let Some(ty) = new.type_index(&t.name) else {
            continue;
        };
        for s in &t.states {
            let mut arcs = new.actions.iter().flat_map(|a| &a.arc_variables);
            let leaves = arcs.any(|a| !a.created && a.ty == ty && a.inputs.contains(&s.to_index));
            if !leaves && !new.types[ty].terminal.contains(&s.to_index) {
                out.push(format!(
                    "A {0} that is {1} now would be {2} for ever: {2} is not a terminal state, and no transition of the new model takes a {0} out of it.",
                    t.name, s.from, s.to
                ));
            }
        }
    }
    out
}
