//! Migrations as `conform.Migration` textprotos: the migrations of the engine, CLI and pantry fixtures resolve against
//! their models, and the textproto's own errors.

mod common;
use common::*;
use conform_proto::ir::Ir;
use conform_proto::migration::{MessageFields, ModelSide, Resolved};
use conform_proto::Descriptors;
use conform_proto::{front, Diagnostic, Severity};
use std::path::Path;

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn proto_model(path: &str) -> (Ir, MessageFields, Vec<u8>) {
    let path = format!("{CRATE}/../../{path}");
    let p = Path::new(&path);
    let file = p.file_name().unwrap().to_str().unwrap();
    let ds = descriptor_set(p.parent().unwrap(), file);
    let a = front::analyze(&ds, &celcheck(&ds, file, None));
    assert!(!a.has_errors(), "{file}: {:#?}", a.diagnostics);
    let messages = Descriptors::from_descriptor_set(&ds)
        .unwrap()
        .message_fields();
    (a.ir.unwrap(), messages, ds)
}

fn side<'a>(ir: &'a Ir, messages: &'a MessageFields, hash: &str) -> ModelSide<'a> {
    ModelSide {
        ir,
        hash: hash.to_string(),
        messages,
    }
}

fn proto_migration(old: &str, new: &str, txtpb: &str) -> Result<Resolved, Vec<Diagnostic>> {
    let (oi, om, ds) = proto_model(old);
    let (ni, nm, _) = proto_model(new);
    let path = format!("{CRATE}/../../{txtpb}");
    let cel = celcheck(&ds, "migration", Some(Path::new(&path)));
    front::check_migration(
        &read(&path),
        &ds,
        &cel,
        &side(&oi, &om, "from"),
        &side(&ni, &nm, "to"),
    )
}

fn codes(d: &[Diagnostic], severity: Severity) -> Vec<&'static str> {
    d.iter()
        .filter(|x| x.severity == severity)
        .map(|x| x.code)
        .collect()
}

const ENGINE: &str = "crates/conform-engine/tests/fixtures";
const CLI: &str = "crates/conform-cli/tests/fixtures";
const PANTRY: &str = "crates/conform-proto/tests/fixtures/pantry";

fn at(dir: &str, file: &str) -> String {
    format!("{dir}/{file}")
}

#[test]
fn engine_mig_v1_to_v2() {
    let r = proto_migration(
        &at(ENGINE, "mig_v1.proto"),
        &at(ENGINE, "mig_v2.proto"),
        &at(ENGINE, "mig_v1_to_v2.migration.txtpb"),
    )
    .unwrap();
    let item = r.ir.types.iter().find(|t| t.name == "Item").unwrap();
    let held = item.attributes.iter().find(|a| a.name == "held").unwrap();
    let term = &held.expr.terms[0];
    assert_eq!(term.coefficient, "2");
    assert_eq!(term.attribute.as_ref().unwrap().name, "reserved");
}

#[test]
fn engine_ledger_adopt() {
    let r = proto_migration(
        &at(ENGINE, "ledger_v0.proto"),
        &at(ENGINE, "ledger.proto"),
        &at(ENGINE, "ledger_adopt.migration.txtpb"),
    )
    .unwrap();
    // `old.amount` across decimal(0) -> decimal(6) keeps the stored integer.
    let entry = r.ir.types.iter().find(|t| t.name == "Entry").unwrap();
    assert_eq!(entry.attributes[0].expr.terms[0].coefficient, "0.000001");
}

#[test]
fn cli_migrate_good() {
    let d = at(CLI, "migrate");
    let (op, np) = (at(&d, "old.proto"), at(&d, "new.proto"));
    proto_migration(&op, &np, &at(&d, "good.migration.txtpb")).unwrap();
    let e = proto_migration(&op, &np, &at(&d, "bad.migration.txtpb")).unwrap_err();
    assert_eq!(codes(&e, Severity::Error), ["cel_type"]);
}

#[test]
fn cli_migrate_verify_lot() {
    let d = at(CLI, "migrate_verify");
    let lot = |txtpb: &str| proto_migration(LOT_OLD, LOT_NEW, &at(&d, txtpb));
    lot("lot.migration.txtpb").unwrap();
    // `old.qty * 10` is `qty * 0.00001`.
    let wrong = lot("lot_wrong.migration.txtpb").unwrap();
    let qty = &wrong.ir.types[0].attributes[1];
    assert_eq!(
        (qty.name.as_str(), qty.expr.terms[0].coefficient.as_str()),
        ("qty", "0.00001")
    );
    let e = lot("identity.migration.txtpb").unwrap_err();
    assert!(codes(&e, Severity::Error).contains(&"attribute_scale_changed"));
}

#[test]
fn pantry() {
    let model = |v: &str| at(PANTRY, &format!("{v}/pantry.proto"));
    let mig = |m: &str| at(PANTRY, &format!("migrations/{m}.migration.txtpb"));
    let r = proto_migration(&model("v1"), &model("v2"), &mig("v1_to_v2")).unwrap();
    assert_eq!(
        r.ir.types[1].attributes[0].expr.terms[0].coefficient,
        "0.001"
    );
    // Statically fine; verification refuses it.
    proto_migration(&model("v1"), &model("v2"), &mig("v1_to_v2_bad")).unwrap();
    proto_migration(&model("v2"), &model("v3"), &mig("v2_to_v3")).unwrap();
}

fn proto_errors(old: &str, new: &str, txt: &str) -> Vec<&'static str> {
    let (oi, om, ds) = proto_model(old);
    let (ni, nm, _) = proto_model(new);
    let cel = migration_cel(&ds, txt);
    let r = front::check_migration(
        txt,
        &ds,
        &cel,
        &side(&oi, &om, "from"),
        &side(&ni, &nm, "to"),
    );
    codes(&r.unwrap_err(), Severity::Error)
}

const LOT_OLD: &str = "crates/conform-cli/tests/fixtures/migrate_verify/lot_old.proto";
const LOT_NEW: &str = "crates/conform-cli/tests/fixtures/migrate_verify/lot_new.proto";

#[test]
fn txtpb_errors() {
    // A smaller scale would divide the stored integer.
    let e = proto_errors(
        LOT_NEW,
        LOT_OLD,
        r#"type { name: "Lot" field { name: "orig" value: "old.orig" } field { name: "qty" value: "old.qty" } field { name: "taken" value: "0" } }"#,
    );
    assert_eq!(e, ["scale_decreased", "scale_decreased"]);
    let e = proto_errors(
        LOT_OLD,
        LOT_NEW,
        r#"type { name: "Lot" field { name: "orig" value: "old.orig / 2" } }"#,
    );
    assert_eq!(e, ["cel_type"]);
    let (oi, om, ds) = proto_model(LOT_OLD);
    let s = side(&oi, &om, "from");
    let e = front::check_migration("type { nom: 1 }", &ds, b"{}", &s, &s).unwrap_err();
    assert_eq!(codes(&e, Severity::Error), ["syntax_error"]);
    let e = proto_errors(
        LOT_OLD,
        LOT_NEW,
        r#"type { name: "Nope" field { name: "x" value: "1" } }"#,
    );
    assert!(e.contains(&"unknown_type"), "{e:?}");
    let e = proto_errors(
        LOT_OLD,
        LOT_OLD,
        r#"type { name: "Lot" field { name: "qty" value: "old.qty" } } type { name: "Lot" field { name: "qty" value: "old.taken" } }"#,
    );
    assert!(e.contains(&"duplicate_type_block"), "{e:?}");
}
