use crate::EngineError;
use conform_core::contracts::NormalizedModel;
use conform_proto::ir::{Ir, ModuleKind};
use conform_proto::wiring::Wiring;
use conform_proto::Descriptors;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The axioms a Lean 4 proof may depend on: the standard kernel axioms. Anything else
/// (`sorryAx`, `Lean.ofReduceBool`, `Lean.trustCompiler`, a user `axiom`) is not a proof.
pub const PERMITTED_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];

fn bad(m: String) -> EngineError {
    EngineError::Unverified(m)
}

/// `report.weakened`: when present an empty array of strings, so a run with a check switched off never
/// passes as a full verification.
fn check_weakened(report: &Value) -> Result<(), EngineError> {
    match report.get("weakened") {
        None => Ok(()),
        Some(Value::Array(w)) if w.iter().all(Value::is_string) => {
            if w.is_empty() {
                Ok(())
            } else {
                let names: Vec<_> = w.iter().filter_map(Value::as_str).collect();
                Err(bad(format!(
                    "verification ran with weakened checks: {}",
                    names.join(", ")
                )))
            }
        }
        _ => Err(bad(
            "`weakened` in the verification report is not an array of strings".into(),
        )),
    }
}

fn check_theorems(report: &Value) -> Result<(), EngineError> {
    let theorems = match report.get("theorems") {
        Some(Value::Array(t)) if !t.is_empty() => t,
        Some(Value::Array(_)) => return Err(bad("certificate proves no theorems".into())),
        _ => return Err(bad("certificate has no `theorems` array".into())),
    };
    for (i, t) in theorems.iter().enumerate() {
        let name = t
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| format!("theorems[{i}]"), |n| format!("`{n}`"));
        let status = t.get("status");
        let kind = status
            .and_then(Value::as_str)
            .or_else(|| status.and_then(|s| s.get("kind")).and_then(Value::as_str));
        if kind != Some("proved") {
            return Err(bad(format!(
                "theorem {name} is not proved (status {})",
                status.map_or("missing".to_string(), Value::to_string)
            )));
        }
        let axioms = match t.get("axioms") {
            Some(Value::Array(a)) => a,
            _ => {
                return Err(bad(format!(
                    "theorem {name} has no `axioms` array of strings"
                )))
            }
        };
        for a in axioms {
            let Some(a) = a.as_str() else {
                return Err(bad(format!(
                    "theorem {name} has an axiom that is not a string: {a}"
                )));
            };
            if !PERMITTED_AXIOMS.contains(&a) {
                return Err(bad(format!(
                    "theorem {name} depends on axiom `{a}`, which is not one of {}",
                    PERMITTED_AXIOMS.join(", ")
                )));
            }
        }
    }
    Ok(())
}

/// No error diagnostic: a diagnostic without a `severity` counts as an error.
fn check_diagnostics(report: &Value) -> Result<(), EngineError> {
    match report.get("diagnostics") {
        None => Ok(()),
        Some(Value::Array(d)) => {
            for x in d {
                let severity = x.get("severity").and_then(Value::as_str);
                if !matches!(severity, Some("warning" | "info" | "note")) {
                    return Err(bad(format!("certificate has an error diagnostic: {x}")));
                }
            }
            Ok(())
        }
        Some(_) => Err(bad("certificate `diagnostics` is not an array".into())),
    }
}

fn check_structural(report: &Value, required: bool) -> Result<(), EngineError> {
    match report.get("structural") {
        None if !required => Ok(()),
        None => Err(bad("certificate has no `structural` report".into())),
        Some(s) if s.get("ok") == Some(&Value::Bool(true)) => Ok(()),
        Some(s) => Err(bad(format!(
            "certificate's structural analysis is not ok: {s}"
        ))),
    }
}

fn leaf_certificates(report: &Value) -> Result<BTreeMap<String, String>, EngineError> {
    let Some(Value::Object(leaves)) = report.get("leaf_certificates") else {
        return Err(bad("certificate has no `leaf_certificates` object".into()));
    };
    if leaves.is_empty() {
        return Err(bad("certificate's `leaf_certificates` is empty".into()));
    }
    leaves
        .iter()
        .map(|(leaf, hash)| match hash.as_str() {
            Some(h) if !leaf.is_empty() && !h.is_empty() => Ok((leaf.clone(), h.to_string())),
            _ => Err(bad(format!(
                "leaf certificate for `{leaf}` is not a non-empty hash"
            ))),
        })
        .collect()
}

fn check_proved(report: &Value) -> Result<(), EngineError> {
    check_theorems(report)?;
    check_diagnostics(report)?;
    check_weakened(report)?;
    check_structural(report, false)
}

fn check_composite(report: &Value) -> Result<BTreeMap<String, String>, EngineError> {
    check_theorems(report)?;
    check_diagnostics(report)?;
    check_weakened(report)?;
    check_structural(report, true)?;
    leaf_certificates(report)
}

pub(crate) fn check_leaf_coverage<'a>(
    leaves: impl IntoIterator<Item = &'a str>,
    certified: &BTreeMap<String, String>,
) -> Result<(), EngineError> {
    let leaves: BTreeSet<&str> = leaves.into_iter().collect();
    if let Some(missing) = leaves.iter().find(|l| !certified.contains_key(**l)) {
        return Err(bad(format!(
            "composite certificate has no leaf certificate for leaf `{missing}`"
        )));
    }
    if let Some(extra) = certified.keys().find(|l| !leaves.contains(l.as_str())) {
        return Err(bad(format!(
            "composite certificate names unknown leaf `{extra}`"
        )));
    }
    Ok(())
}

fn check_complete(ir: &Ir, report: &Value) -> Result<(), EngineError> {
    let expected = conform_lean::expected_theorems(ir).map_err(|diagnostics| {
        let why: Vec<String> = diagnostics.into_iter().map(|d| d.message).collect();
        bad(format!("this model cannot be proved: {}", why.join("; ")))
    })?;
    let theorems = report["theorems"].as_array().into_iter().flatten();
    let proved: BTreeSet<&str> = theorems.filter_map(|t| t["name"].as_str()).collect();
    match expected
        .iter()
        .find(|t| !proved.contains(t.lean_name.as_str()))
    {
        Some(t) => Err(bad(format!(
            "the certificate does not prove that {} (`{}`): run `conform prove` again",
            t.description, t.lean_name
        ))),
        None => Ok(()),
    }
}

fn parse(report_json: &str) -> Result<Value, EngineError> {
    serde_json::from_str(report_json)
        .map_err(|e| bad(format!("verification report is not valid JSON: {e}")))
}

fn model_hash_of(report: &Value) -> Result<&str, EngineError> {
    report
        .get("model_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("verification report has no `model_hash`".into()))
}

#[derive(Clone)]
pub struct Model {
    pub(crate) ir: Ir,
    pub(crate) normalized: NormalizedModel,
    pub(crate) descriptors: Descriptors,
    pub(crate) descriptor_set: Vec<u8>,
    pub(crate) cel_json: Vec<u8>,
    pub(crate) wiring: Wiring,
    hash: String,
    pub(crate) verification: Option<serde_json::Value>,
}

impl Model {
    /// Loads a model and checks `report_json`, a verification certificate, proves this exact model.
    ///
    /// The certificate's `status` picks its profile:
    /// - `proved`: a `conform prove` report: a non-empty `theorems`, each proved on the
    ///   [`PERMITTED_AXIOMS`] only; no error `diagnostics`; `weakened` and `structural.ok`, when
    ///   present, empty and `true`.
    /// - `compositionally_proved`: the same theorem checks, `structural.ok == true`, and
    ///   `leaf_certificates` naming exactly the leaf modules of this model.
    ///
    /// Either has every theorem that `conform prove` proves of this model.
    ///
    /// Trust boundary: this catches running a changed or unverified model by mistake. The report
    /// is not signed, so it does not stop someone forging a report on purpose.
    pub fn load_verified(
        descriptor_set: &[u8],
        cel_json: &[u8],
        report_json: &str,
    ) -> Result<Model, EngineError> {
        let report = parse(report_json)?;
        let reported = model_hash_of(&report)?;
        let mut model = Model::load_unverified(descriptor_set, cel_json)?;
        if reported != model.hash {
            return Err(bad(format!(
                "model hash {} differs from the hash {reported} in the verification report",
                model.hash
            )));
        }
        let status = report.get("status").and_then(Value::as_str);
        match status {
            Some("proved") => check_proved(&report)?,
            Some("compositionally_proved") => {
                let certified = check_composite(&report)?;
                let leaves = model
                    .ir
                    .modules
                    .iter()
                    .filter(|m| m.kind == ModuleKind::Leaf)
                    .map(|m| m.package.as_str());
                check_leaf_coverage(leaves, &certified)?;
            }
            _ => {
                return Err(bad(format!(
                    "verification report status is {}, not `proved` or `compositionally_proved`",
                    status.map_or("missing".to_string(), |s| format!("`{s}`"))
                )))
            }
        }
        check_complete(&model.ir, &report)?;
        model.verification = Some(report);
        Ok(model)
    }

    /// The model version stored under `hash` (see `Engine` firing, which stores the sources), compiled
    /// exactly as from the original files; it carries the verification report stored with it, if any.
    pub fn from_stored(
        c: &mut impl postgres::GenericClient,
        hash: &str,
    ) -> Result<Model, EngineError> {
        let row = c.query_opt(
            "SELECT descriptor_set, cel_json, verification FROM model
             WHERE hash = $1 ORDER BY (verification IS NOT NULL) DESC LIMIT 1",
            &[&hash],
        )?;
        let Some(row) = row else {
            return Err(EngineError::Model(vec![format!(
                "no model {hash} is stored"
            )]));
        };
        let (set, cel): (Vec<u8>, Vec<u8>) = (row.get(0), row.get(1));
        let mut model = Model::load_unverified(&set, &cel)?;
        if model.hash != hash {
            return Err(EngineError::Model(vec![format!(
                "stored sources of model {hash} hash to {}",
                model.hash
            )]));
        }
        model.verification = row.get(2);
        Ok(model)
    }

    /// The part of an object's canonical JSON that the engine stores on it: the attributes that a rule
    /// names. Everything else a request said stays in its event.
    pub(crate) fn attributes_of(
        &self,
        ty: &conform_proto::ir::TypeIr,
        json: &serde_json::Value,
    ) -> serde_json::Map<String, serde_json::Value> {
        ty.attr_names()
            .filter_map(|n| json.get(n).map(|v| (n.to_string(), v.clone())))
            .collect()
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn is_verified(&self) -> bool {
        self.verification.is_some()
    }

    /// Loads without verification evidence. For tests and experiments only.
    pub fn load_unverified(descriptor_set: &[u8], cel_json: &[u8]) -> Result<Model, EngineError> {
        let descriptors = Descriptors::from_descriptor_set(descriptor_set)?;
        let compiled = conform_proto::front::compile(descriptor_set, cel_json).map_err(|a| {
            let errors = a
                .diagnostics
                .iter()
                .filter(|d| d.severity == conform_proto::Severity::Error);
            EngineError::Model(errors.map(|d| d.render_files(&a.files)).collect())
        })?;
        let ir = compiled.ir;
        Ok(Model {
            wiring: Wiring::from_ir(&ir),
            ir,
            normalized: compiled.model,
            descriptors,
            descriptor_set: descriptor_set.to_vec(),
            cel_json: cel_json.to_vec(),
            hash: conform_proto::model_hash(descriptor_set, cel_json),
            verification: None,
        })
    }
}
