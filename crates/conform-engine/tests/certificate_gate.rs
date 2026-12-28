#![allow(clippy::result_large_err)]
//! The verification certificate gate of `Model::load_verified`: a clean Lean 4 `proved` certificate passes and is
//! stored with the model, a forged or unclean one (`sorryAx`, another axiom, a failed theorem, another model) is
//! refused; a `compositionally_proved` certificate must certify exactly the model's leaves; one that lacks a theorem
//! of the model, or a bounded check, is refused.
mod common;
use common::*;
use conform_engine::{Engine, EngineError, Model};
use serde_json::{json, Value};

const ORDERS: &str =
    include_str!("../../conform-proto/tests/fixtures/composition_refs/orders.proto");
const SHIPMENTS: &str =
    include_str!("../../conform-proto/tests/fixtures/composition_refs/shipments.proto");
const FULFILMENT: &str =
    include_str!("../../conform-proto/tests/fixtures/composition_refs/fulfilment.proto");
const ORDERS_LEAF: &str = "orders.v1";
const SHIPMENTS_LEAF: &str = "shipments.v1";

type Files = (Vec<u8>, Vec<u8>);
fn lean_report(files: &Files) -> Value {
    json!({
        "status": "proved",
        "model_hash": conform_proto::model_hash(&files.0, &files.1),
        "model_identity": "model",
        "module_name": "Design",
        "tool_version": "Lean (version 4.0.0)",
        "theorems": theorems(files),
        "duration_ms": 12,
    })
}

fn proved_certificate(files: &Files) -> Value {
    let mut c = lean_report(files);
    c["weakened"] = json!([]);
    c["structural"] = json!({ "ok": true, "flux_ok": true, "soundness_ok": true });
    c
}

fn composite_certificate(files: &Files, leaves: &[(&str, &str)]) -> Value {
    let mut c = proved_certificate(files);
    c["status"] = json!("compositionally_proved");
    c["leaf_certificates"] = leaves
        .iter()
        .map(|(l, h)| (l.to_string(), json!(h)))
        .collect::<serde_json::Map<_, _>>()
        .into();
    c
}

fn load(src: &str, cert: &Value) -> Result<Model, EngineError> {
    load_files(&files(src), cert)
}

fn load_files((ds, cel): &Files, cert: &Value) -> Result<Model, EngineError> {
    Model::load_verified(ds, cel, &cert.to_string())
}

fn refused(r: Result<Model, EngineError>) -> String {
    match r {
        Err(EngineError::Unverified(m)) => m,
        Err(e) => panic!("refused with {e:?}, not Unverified"),
        Ok(_) => panic!("accepted"),
    }
}

fn composite() -> Files {
    proto::compile_srcs(
        "certificate",
        &[
            ("orders.proto", ORDERS),
            ("shipments.proto", SHIPMENTS),
            ("fulfilment.proto", FULFILMENT),
        ],
    )
}

fn load_composite(cert: &Value) -> Result<Model, EngineError> {
    load_files(&composite(), cert)
}

#[test]
fn a_clean_lean_proof_is_accepted_with_and_without_its_structural_report() {
    let shop = files(SHOP);
    let raw = load(SHOP, &lean_report(&shop)).unwrap();
    assert!(raw.is_verified());
    load(SHOP, &proved_certificate(&shop)).unwrap();
    let mut c = lean_report(&shop);
    c["theorems"][0]["status"] = json!("proved");
    assert!(load(SHOP, &c).is_ok());
    let mut c = lean_report(&shop);
    c["diagnostics"] =
        json!([{ "code": "w", "location": "/", "message": "m", "severity": "warning" }]);
    assert!(load(SHOP, &c).is_ok());
}

#[test]
fn a_proved_certificate_is_stored_with_the_model_and_read_back() {
    let Some(dsn) = fresh_dsn() else { return };
    let shop = files(SHOP);
    let cert = proved_certificate(&shop);
    let mut e = Engine::connect(&dsn, load(SHOP, &cert).unwrap()).unwrap();
    e.migrate().unwrap();
    go(&mut e, "RegisterHousehold", NO);
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let rows = c
        .query("SELECT hash, verification FROM model", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, String>(0), hash_of(SHOP));
    assert_eq!(rows[0].get::<_, Option<Value>>(1), Some(cert));
    let stored = e.load_stored_model(&hash_of(SHOP)).unwrap();
    assert!(stored.is_verified());
}

#[test]
fn an_unclean_or_foreign_lean_proof_is_refused() {
    let shop = files(SHOP);
    let with = |f: &dyn Fn(&mut Value)| {
        let mut c = proved_certificate(&shop);
        f(&mut c);
        c
    };
    for axiom in [
        "sorryAx",
        "Lean.ofReduceBool",
        "Lean.trustCompiler",
        "Design.myAxiom",
    ] {
        let m = refused(load(
            SHOP,
            &with(&|c| c["theorems"][0]["axioms"] = json!(["propext", axiom])),
        ));
        assert!(m.contains("thm_single_token") && m.contains(axiom), "{m}");
    }
    let m = refused(load(
        SHOP,
        &with(&|c| {
            c["theorems"][0]["status"] =
                json!({ "kind": "failed", "failing_actions": ["AddNewLine"], "message": "no" })
        }),
    ));
    assert!(m.contains("thm_single_token"), "{m}");
    for status in [
        json!({ "kind": "unproved_axiom", "axioms": ["sorryAx"] }),
        json!({ "kind": "blocked_by_dependency", "deps": ["thm_single_token"] }),
        json!("failed"),
        Value::Null,
    ] {
        refused(load(
            SHOP,
            &with(&|c| c["theorems"][0]["status"] = status.clone()),
        ));
    }
    let m = refused(load(SHOP, &with(&|c| c["theorems"] = json!([]))));
    assert!(m.contains("no theorems"), "{m}");
    refused(load(
        SHOP,
        &with(&|c| {
            c.as_object_mut().unwrap().remove("theorems");
        }),
    ));
    refused(load(
        SHOP,
        &with(&|c| {
            c["theorems"][0].as_object_mut().unwrap().remove("axioms");
        }),
    ));
    let m = refused(load(SHOP, &with(&|c| c["weakened"] = json!(["deadlock"]))));
    assert!(m.contains("deadlock"), "{m}");
    refused(load(SHOP, &with(&|c| c["weakened"] = json!("none"))));
    refused(load(
        SHOP,
        &with(&|c| c["structural"] = json!({ "ok": false, "flux_ok": false })),
    ));
    refused(load(SHOP, &with(&|c| c["structural"] = json!({}))));
    refused(load(
        SHOP,
        &with(&|c| c["diagnostics"] = json!([{ "code": "e", "location": "/", "message": "m" }])),
    ));
    let other = hash_of(&variant(SHOP, "Other"));
    let m = refused(load(SHOP, &with(&|c| c["model_hash"] = json!(other))));
    assert!(m.contains(&other), "{m}");
    refused(load(
        SHOP,
        &with(&|c| {
            c.as_object_mut().unwrap().remove("model_hash");
        }),
    ));
    for status in [json!("failed"), json!("missing_tool"), json!(1)] {
        refused(load(SHOP, &with(&|c| c["status"] = status.clone())));
    }
    refused(load(
        SHOP,
        &with(&|c| {
            c.as_object_mut().unwrap().remove("status");
        }),
    ));
    let (ds, cel) = files(SHOP);
    assert!(matches!(
        Model::load_verified(&ds, &cel, "not json"),
        Err(EngineError::Unverified(_))
    ));
}

#[test]
fn a_composite_certificate_must_certify_exactly_the_models_leaves() {
    let files = composite();
    let leaves = [
        (ORDERS_LEAF, "a".repeat(64)),
        (SHIPMENTS_LEAF, "b".repeat(64)),
    ];
    let leaves: Vec<(&str, &str)> = leaves.iter().map(|(l, h)| (*l, h.as_str())).collect();
    let clean = composite_certificate(&files, &leaves);
    load_composite(&clean).unwrap();

    let m = refused(load_composite(&composite_certificate(&files, &leaves[..1])));
    assert!(m.contains(SHIPMENTS_LEAF), "{m}");
    let mut extra = leaves.clone();
    extra.push(("billing.v1", "c"));
    let m = refused(load_composite(&composite_certificate(&files, &extra)));
    assert!(m.contains("billing.v1"), "{m}");
    refused(load_composite(&composite_certificate(&files, &[])));
    refused(load_composite(&composite_certificate(
        &files,
        &[(ORDERS_LEAF, ""), leaves[1]],
    )));
    let with = |f: &dyn Fn(&mut Value)| {
        let mut c = clean.clone();
        f(&mut c);
        c
    };
    let sorry = with(&|c| c["theorems"][0]["axioms"] = json!(["sorryAx"]));
    let m = refused(load_composite(&sorry));
    assert!(m.contains("sorryAx"), "{m}");
    refused(load_composite(&with(&|c| {
        c.as_object_mut().unwrap().remove("structural");
    })));
    refused(load_composite(&with(&|c| {
        c["structural"]["ok"] = json!(false)
    })));
    refused(load_composite(&with(&|c| c["weakened"] = json!(["bound"]))));
    refused(load_composite(&with(&|c| {
        c["leaf_certificates"] = json!([])
    })));
    refused(load_composite(&with(&|c| {
        c["model_hash"] = json!("0".repeat(64))
    })));
    let mut leaf = with(&|c| c["status"] = json!("compositionally_proved"));
    leaf.as_object_mut().unwrap().remove("leaf_certificates");
    refused(load_composite(&leaf));
}

fn fixtures() -> Vec<(String, Files)> {
    let crates = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let mut all = vec![];
    for dir in [
        "conform-engine/tests/fixtures",
        "conform-proto/tests/fixtures/examples",
    ] {
        for entry in std::fs::read_dir(format!("{crates}/{dir}")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|x| x == "proto") {
                all.push((path.display().to_string(), proto::compile_file(&path)));
            }
        }
    }
    for (dir, names) in [
        (
            "conform-engine/tests/fixtures/receive",
            &["sales", "stock", "shop"][..],
        ),
        (
            "conform-engine/tests/fixtures/many_services",
            &["orders", "shipments"],
        ),
        (
            "conform-proto/tests/fixtures/composition",
            &["orders", "shipments", "billing", "fulfilment", "shop"],
        ),
        (
            "conform-cli/tests/fixtures/todo",
            &["todo", "notify", "app"],
        ),
    ] {
        let read = |n: &&str| {
            let text = std::fs::read_to_string(format!("{crates}/{dir}/{n}.proto")).unwrap();
            (format!("{n}.proto"), text)
        };
        let files: Vec<(String, String)> = names.iter().map(read).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (&**n, &**t)).collect();
        all.push((dir.to_owned(), proto::compile_srcs("model", &files)));
    }
    all.push(("a composite".to_owned(), composite()));
    all
}

#[test]
fn a_certificate_without_one_of_the_theorems_is_refused() {
    let mut kinds = std::collections::BTreeSet::new();
    for (name, files) in fixtures() {
        let ir = conform_proto::front::compile(&files.0, &files.1)
            .unwrap_or_else(|a| panic!("{name}: {:#?}", a.diagnostics))
            .ir;
        let leaf = |m: &&conform_proto::ir::ModuleIr| m.kind == conform_proto::ir::ModuleKind::Leaf;
        let leaves: Vec<(&str, &str)> = (ir.modules.iter().filter(leaf))
            .map(|m| (m.package.as_str(), "a leaf"))
            .collect();
        let full = match leaves.len() {
            0 | 1 => proved_certificate(&files),
            _ => composite_certificate(&files, &leaves),
        };
        load_files(&files, &full).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (i, theorem) in full["theorems"].as_array().unwrap().iter().enumerate() {
            let mut without = full.clone();
            without["theorems"].as_array_mut().unwrap().remove(i);
            let m = refused(load_files(&files, &without));
            let says = |field: &str| m.contains(theorem[field].as_str().unwrap());
            assert!(
                (says("name") && says("description")) || m.contains("no theorems"),
                "{name}: {theorem}: {m}"
            );
            kinds.insert(theorem["kind"].as_str().unwrap().to_owned());
        }
    }
    let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
    assert_eq!(
        kinds,
        [
            "deadline_escape",
            "model_invariant",
            "receivable",
            "settles",
            "single_token",
            "state_invariant",
        ],
        "every kind of theorem that a model can have"
    );
}

#[test]
fn a_bounded_or_failed_check_is_not_a_proof() {
    let bounded = report_json(SHOP, "bounded_model_checked");
    let m = refused(load(SHOP, &serde_json::from_str(&bounded).unwrap()));
    assert!(m.contains("bounded_model_checked"), "{m}");
    let r: Value = serde_json::from_str(&report_json(SHOP, "counterexample")).unwrap();
    refused(load(SHOP, &r));
}
