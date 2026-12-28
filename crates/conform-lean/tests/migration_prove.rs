//! Unbounded Lean 4 migration proofs: the old and the new model compile separately to `FromModel.olean` and
//! `ToModel.olean`, and `MigrationProof.lean` imports both and proves O1 (the mapping lands in the new model's
//! invariants), O2 (so does every later run) and O3 (no live object is mapped into a state nothing leaves).

mod common;
#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_core::migration::MigrationIr;
use conform_lean::{
    emit_migration, resolve_lean, run_lean_migration, LeanConfig, LeanReport, LeanRunnerConfig,
    LeanStatus, LeanTheoremKind, LeanTheoremStatus, MigrationLeanBundle, MigrationLeanReport,
};
use conform_proto::ir::Ir;
use std::path::PathBuf;

const FROM: &str = r#"
syntax = "proto3";

package mv;

import "buf/validate/validate.proto";
import "conform/options.proto";

message Order {
  option (conform.message).invariant = "!(this.state == mv.Order.State.OPEN) || this.packed";
  option (buf.validate.message).cel = { id: "qty_nonneg" expression: "this.qty >= 0" };
  enum State {
    UNSPECIFIED = 0;
    NEW = 1;
    OPEN = 2;
    DONE = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 qty = 2;
  bool packed = 4;
  string box_id = 5 [(conform.field).reference = "Box"];
}

message Box {
  enum State {
    UNSPECIFIED = 0;
    FREE = 1 [(conform.state).terminal = true];
  }
  State state = 1;
}

service Shop {
  rpc MakeBox(MakeBoxRequest) returns (MakeBoxResponse) {
    option (conform.method).action = {
      output: "Box.FREE"
    };
  }
  rpc MakeOrder(MakeOrderRequest) returns (MakeOrderResponse) {
    option (conform.method).action = {
      input: "Box.FREE"
      output: ["Box.FREE", "Order.NEW"]
      guard: "request.qty >= 0"
      set: { field: "order.box_id" to: "box.id" }
      set: { field: "order.packed" to: "false" }
      set: { field: "order.qty" to: "request.qty" }
    };
  }
  rpc Pack(PackRequest) returns (PackResponse) {
    option (conform.method).action = {
      input: "Order.NEW"
      output: "Order.OPEN"
      set: { field: "order.packed" to: "true" }
    };
  }
  rpc Ship(ShipRequest) returns (ShipResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.DONE"
    };
  }
}

message MakeBoxRequest {}

message MakeBoxResponse {
  string box_id = 1;
}

message MakeOrderRequest {
  string box_id = 1;
  int64 qty = 2;
}

message MakeOrderResponse {
  string order_id = 1;
}

message PackRequest {
  string order_id = 1;
}

message PackResponse {}

message ShipRequest {
  string order_id = 1;
}

message ShipResponse {}
"#;

const TO: &str = r#"
syntax = "proto3";

package mv;

import "buf/validate/validate.proto";
import "conform/options.proto";

message Order {
  option (conform.message).invariant = "!(this.state == mv.Order.State.OPEN) || this.packed";
  option (buf.validate.message).cel = { id: "qty_nonneg" expression: "this.qty >= 0" };
  option (buf.validate.message).cel = { id: "total_nonneg" expression: "this.total >= 0" };
  enum State {
    UNSPECIFIED = 0;
    NEW = 1;
    OPEN = 2;
    HELD = 3;
    DONE = 4 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 qty = 2;
  int64 total = 3;
  bool packed = 4;
  string box_id = 5 [(conform.field).reference = "Box"];
}

message Box {
  enum State {
    UNSPECIFIED = 0;
    FREE = 1 [(conform.state).terminal = true];
  }
  State state = 1;
}

message Crate {
  enum State {
    UNSPECIFIED = 0;
    READY = 1 [(conform.state).terminal = true];
  }
  State state = 1;
}

service Shop {
  rpc MakeBox(MakeBoxRequest) returns (MakeBoxResponse) {
    option (conform.method).action = {
      output: "Box.FREE"
    };
  }
  rpc MakeCrate(MakeCrateRequest) returns (MakeCrateResponse) {
    option (conform.method).action = {
      output: "Crate.READY"
    };
  }
  rpc MakeOrder(MakeOrderRequest) returns (MakeOrderResponse) {
    option (conform.method).action = {
      input: "Box.FREE"
      output: ["Box.FREE", "Order.NEW"]
      guard: "request.qty >= 0"
      set: { field: "order.box_id" to: "box.id" }
      set: { field: "order.packed" to: "false" }
      set: { field: "order.qty" to: "request.qty" }
      set: { field: "order.total" to: "request.qty" }
    };
  }
  rpc Pack(PackRequest) returns (PackResponse) {
    option (conform.method).action = {
      input: "Order.NEW"
      output: "Order.OPEN"
      set: { field: "order.packed" to: "true" }
    };
  }
  rpc Hold(HoldRequest) returns (HoldResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.HELD"
    };
  }
  rpc Release(ReleaseRequest) returns (ReleaseResponse) {
    option (conform.method).action = {
      input: "Order.HELD"
      output: "Order.DONE"
    };
  }
  rpc Ship(ShipRequest) returns (ShipResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.DONE"
    };
  }
}

message MakeBoxRequest {}

message MakeBoxResponse {
  string box_id = 1;
}

message MakeCrateRequest {}

message MakeCrateResponse {
  string crate_id = 1;
}

message MakeOrderRequest {
  string box_id = 1;
  int64 qty = 2;
}

message MakeOrderResponse {
  string order_id = 1;
}

message PackRequest {
  string order_id = 1;
}

message PackResponse {}

message HoldRequest {
  string order_id = 1;
}

message HoldResponse {}

message ReleaseRequest {
  string order_id = 1;
}

message ReleaseResponse {}

message ShipRequest {
  string order_id = 1;
}

message ShipResponse {}
"#;

const CLEAN: &str = r#"
type {
  name: "Order"
  field { name: "total" value: "old.qty * 100 + 5" }
}
"#;

fn resolve(from: &str, to: &str, txtpb: &str) -> (Ir, Ir, MigrationIr) {
    let compile = |src: &str| {
        let (ds, cel) = proto::compile_src("model", src);
        let ir = conform_proto::front::compile(&ds, &cel)
            .unwrap_or_else(|e| panic!("{:?}", e.diagnostics))
            .ir;
        let fields = conform_proto::Descriptors::from_descriptor_set(&ds)
            .unwrap()
            .message_fields();
        (ir, conform_proto::model_hash(&ds, &cel), fields, ds)
    };
    let (fir, fh, ff, fds) = compile(from);
    let (tir, th, tf, _) = compile(to);
    let mig = conform_proto::front::check_migration(
        txtpb,
        &fds,
        &proto::migration_cel(&fds, txtpb),
        &conform_proto::ModelSide {
            ir: &fir,
            hash: fh,
            messages: &ff,
        },
        &conform_proto::ModelSide {
            ir: &tir,
            hash: th,
            messages: &tf,
        },
    )
    .unwrap_or_else(|d| panic!("{d:?}"))
    .ir;
    (fir, tir, mig)
}

fn bundle(from: &str, to: &str, txtpb: &str) -> MigrationLeanBundle {
    let (fir, tir, mig) = resolve(from, to, txtpb);
    let all = emit_migration(&fir, &tir, &mig).expect("emit_migration");
    for b in [&all.from_bundle, &all.to_bundle, &all.proof_bundle] {
        let twice = common::declared_twice(&b.source);
        assert!(twice.is_empty(), "{}: {twice:?}", b.module_name);
    }
    all
}

fn work_dir(tag: &str) -> PathBuf {
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("conform-migration-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn prove(b: &MigrationLeanBundle, tag: &str) -> Option<MigrationLeanReport> {
    let bin = match resolve_lean(None) {
        Some(p) => p,
        None if std::env::var_os("CONFORM_REQUIRE_LEAN").is_some() => {
            panic!("CONFORM_REQUIRE_LEAN is set but lean is unavailable")
        }
        None => {
            eprintln!("BLOCKED: lean unavailable; nothing was checked");
            return None;
        }
    };
    Some(run_lean_migration(
        b,
        &LeanRunnerConfig {
            executable: Some(bin),
            artifacts_dir: Some(work_dir(tag)),
            model_hash: None,
        },
    ))
}

fn status(r: &LeanReport, kind: LeanTheoremKind) -> &LeanTheoremStatus {
    &r.theorems
        .iter()
        .find(|t| t.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} in {:?}", r.theorems))
        .status
}

fn raw(r: &MigrationLeanReport) -> String {
    r.proof_report.raw_output.clone().unwrap_or_default()
}

#[test]
fn hermetic_migration_modules_import_both_models_and_audit_the_closure() {
    let b = bundle(FROM, TO, CLEAN);
    assert_eq!(b.from_bundle.module_name, "FromModel");
    assert_eq!(b.to_bundle.module_name, "ToModel");
    assert_eq!(b.proof_bundle.module_name, "MigrationProof");
    let (fir, tir, mig) = resolve(FROM, TO, CLEAN);
    assert_eq!(
        (&b.from_hash, &b.to_hash, &b.mapping_hash),
        (&mig.from_hash, &mig.to_hash, &mig.mapping_hash)
    );
    for m in [&b.from_bundle, &b.to_bundle] {
        assert!(m.source.contains("def Inv (st : State)"), "{}", m.source);
        assert!(m.source.contains("theorem thm_inv_steps"));
        assert!(m.source.contains("def NoStuckNonTerminal"));
    }
    let p = &b.proof_bundle.source;
    assert!(p.starts_with("import FromModel\nimport ToModel\n"), "{p}");
    assert!(!p.contains("structure State") && !p.contains("inductive Step"));
    assert!(p.contains("def migrateState (s : FromModel.State) : ToModel.State"));
    assert!(p.contains("(100 : Int) * (s.attr_Order_qty (cvTo_Order x)) + (5 : Int)"));
    assert!(p.contains("state_Crate := fun _ => none"));
    assert!(!p.contains("sorry"));
    let kinds: Vec<_> = b.proof_bundle.theorems.iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        [
            LeanTheoremKind::MigrationO1,
            LeanTheoremKind::MigrationO2,
            LeanTheoremKind::MigrationO3
        ]
    );
    for m in [&b.from_bundle, &b.to_bundle] {
        for t in &m.theorems {
            assert!(
                p.contains(&format!("#print axioms {}.{}", m.module_name, t.lean_name)),
                "{} unaudited",
                t.lean_name
            );
        }
    }
    let plain = conform_lean::emit(&tir, &LeanConfig::default()).unwrap();
    assert!(!plain.source.contains("def Inv (st : State)"));

    let mut finer = mig;
    finer.types[0]
        .attributes
        .iter_mut()
        .flat_map(|a| a.expr.terms.iter_mut())
        .for_each(|t| {
            t.coefficient = "0.5".into();
            t.coefficient_scale = 1;
        });
    let err = emit_migration(&fir, &tir, &finer).unwrap_err();
    assert_eq!(err[0].code, "unsupported_migration_proof", "{err:?}");
}

#[test]
fn lean_proves_a_clean_migration_o1_o2_o3_without_sorry() {
    let Some(r) = prove(&bundle(FROM, TO, CLEAN), "clean") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Proved, "{}", raw(&r));
    assert_eq!(r.from_report.status, LeanStatus::Proved);
    assert_eq!(r.to_report.status, LeanStatus::Proved);
    for k in [
        LeanTheoremKind::MigrationO1,
        LeanTheoremKind::MigrationO2,
        LeanTheoremKind::MigrationO3,
    ] {
        assert_eq!(status(&r.proof_report, k), &LeanTheoremStatus::Proved);
    }
    for rep in [&r.from_report, &r.to_report, &r.proof_report] {
        for t in &rep.theorems {
            assert!(
                t.axioms
                    .iter()
                    .all(|a| ["propext", "Classical.choice", "Quot.sound"].contains(&a.as_str())),
                "{}.{}: {:?}",
                rep.module_name,
                t.name,
                t.axioms
            );
        }
    }
    assert!(!raw(&r).contains("sorryAx"));
}

/// Falsification: the mapping can produce `total = -1`, which `total >= 0` forbids.
#[test]
fn lean_rejects_an_attribute_mapping_that_breaks_a_new_invariant() {
    let broken = CLEAN.replace("old.qty * 100 + 5", "old.qty - 1");
    let Some(r) = prove(&bundle(FROM, TO, &broken), "attr") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Failed);
    assert_eq!(
        r.to_report.status,
        LeanStatus::Proved,
        "the models still prove"
    );
    let message = o1_failure(&r);
    assert!(
        message.contains("(attribute invariant total_nonneg of Order)")
            && !message.contains("qty_nonneg")
            && !message.contains("model invariant"),
        "{message}"
    );
    assert!(!matches!(
        status(&r.proof_report, LeanTheoremKind::MigrationO2),
        LeanTheoremStatus::Proved
    ));
}

/// Falsification: a new order is mapped to `open` that was not packed, which its invariant forbids.
#[test]
fn lean_rejects_a_state_mapping_that_breaks_a_model_invariant() {
    let broken = CLEAN.replace("  field", "  state { from: \"new\" to: \"open\" }\n  field");
    let Some(r) = prove(&bundle(FROM, TO, &broken), "state") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Failed);
    let message = o1_failure(&r);
    assert!(
        message.contains("(model invariant Order of Order)") && !message.contains("total_nonneg"),
        "{message}"
    );
}

/// Falsification: without `Release`, `held` is a non-terminal state nothing leaves; mapping new
/// orders there strands them.
#[test]
fn lean_rejects_a_mapping_into_a_stuck_state() {
    let (head, tail) = TO.split_once("  rpc Release").unwrap();
    let to_stuck = format!(
        "{head}  rpc Ship{}",
        tail.split_once("  rpc Ship").unwrap().1
    );
    let broken = CLEAN.replace("  field", "  state { from: \"new\" to: \"held\" }\n  field");
    let Some(r) = prove(&bundle(FROM, &to_stuck, &broken), "stuck") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Failed);
    assert_eq!(
        status(&r.proof_report, LeanTheoremKind::MigrationO1),
        &LeanTheoremStatus::Proved,
        "{}",
        raw(&r)
    );
    assert!(matches!(
        status(&r.proof_report, LeanTheoremKind::MigrationO3),
        LeanTheoremStatus::Failed { .. }
    ));
}

const PLANT: &str = r#"
syntax = "proto3";

package plant;

import "buf/validate/validate.proto";
import "conform/options.proto";

message Batch {
  option (buf.validate.message).cel = { id: "spent_nonnegative" expression: "this.spent >= 0" };
  option (buf.validate.message).cel = { id: "spent_within_budget" expression: "this.spent <= this.budget" };
  option (buf.validate.message).cel = { id: "reworks_within_limit" expression: "this.reworks <= this.max_reworks" };
  option (conform.message).invariant = "this.state != plant.Batch.State.RELEASED || this.open == 0";
  enum State {
    UNSPECIFIED = 0;
    PLANNING = 1;
    EXECUTING = 2;
    RELEASED = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 budget = 2;
  int64 spent = 3;
  int64 reworks = 4;
  int64 max_reworks = 5;
  int64 needs_signoff = 6;
  // How many of its steps are not complete.
  int64 open = 7;
}

message Step {
  option (buf.validate.message).cel = { id: "starts_nonnegative" expression: "this.starts >= 0" };
  option (buf.validate.message).cel = { id: "starts_within_limit" expression: "this.starts <= this.max_starts" };
  enum State {
    UNSPECIFIED = 0;
    IDLE = 1;
    RUNNING = 2;
    COMPLETE = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 starts = 2;
  int64 max_starts = 3;
  string batch_id = 4 [(conform.field).reference = "Batch"];
}

message Candidate {
  option (conform.message).invariant = "this.state != plant.Candidate.State.RELEASED || this.signed_off >= this.needs_signoff";
  enum State {
    UNSPECIFIED = 0;
    SUBMITTED = 1;
    RELEASED = 2 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 signed_off = 2;
  int64 needs_signoff = 3;
  string batch_id = 4 [(conform.field).reference = "Batch"];
}

service Plant {
  rpc CreateBatch(CreateBatchRequest) returns (CreateBatchResponse) {
    option (conform.method).action = {
      output: "Batch.PLANNING"
      guard: "request.budget >= 0 && request.max_reworks >= 0"
      set: { field: "batch.budget" to: "request.budget" }
      set: { field: "batch.spent" to: "0" }
      set: { field: "batch.reworks" to: "0" }
      set: { field: "batch.max_reworks" to: "request.max_reworks" }
      set: { field: "batch.needs_signoff" to: "request.needs_signoff" }
      set: { field: "batch.open" to: "0" }
    };
  }
  rpc AddStep(AddStepRequest) returns (AddStepResponse) {
    option (conform.method).action = {
      input: "Batch.PLANNING"
      output: ["Batch.PLANNING", "Step.IDLE"]
      guard: "request.max_starts > 0"
      set: { field: "step.starts" to: "0" }
      set: { field: "step.max_starts" to: "request.max_starts" }
      set: { field: "step.batch_id" to: "batch.id" }
      set: { field: "batch.open" to: "batch.open + 1" }
    };
  }
  rpc ExecuteBatch(ExecuteBatchRequest) returns (ExecuteBatchResponse) {
    option (conform.method).action = {
      input: "Batch.PLANNING"
      output: "Batch.EXECUTING"
    };
  }
  rpc StartStep(StartStepRequest) returns (StartStepResponse) {
    option (conform.method).action = {
      input: ["Step.IDLE", "Batch.EXECUTING"]
      output: ["Step.RUNNING", "Batch.EXECUTING"]
      guard: "step.batch_id == batch.id && step.starts < step.max_starts"
      set: { field: "step.starts" to: "step.starts + 1" }
    };
  }
  rpc SubmitCandidate(SubmitCandidateRequest) returns (SubmitCandidateResponse) {
    option (conform.method).action = {
      input: ["Step.RUNNING", "Batch.EXECUTING"]
      output: ["Step.COMPLETE", "Batch.EXECUTING", "Candidate.SUBMITTED"]
      guard: "step.batch_id == batch.id"
      set: { field: "batch.open" to: "batch.open - 1" }
      set: { field: "candidate.signed_off" to: "0" }
      set: { field: "candidate.needs_signoff" to: "batch.needs_signoff" }
      set: { field: "candidate.batch_id" to: "batch.id" }
    };
  }
  rpc ReleaseBatch(ReleaseBatchRequest) returns (ReleaseBatchResponse) {
    option (conform.method).action = {
      input: ["Candidate.SUBMITTED", "Batch.EXECUTING"]
      output: ["Candidate.RELEASED", "Batch.RELEASED"]
      guard: "candidate.batch_id == batch.id && candidate.signed_off >= candidate.needs_signoff && batch.open == 0"
    };
  }
}

message CreateBatchRequest {
  string batch_id = 1;
  int64 budget = 2;
  int64 max_reworks = 3;
  int64 needs_signoff = 4;
}

message CreateBatchResponse {}

message AddStepRequest {
  string batch_id = 1;
  string step_id = 2;
  int64 max_starts = 3;
}

message AddStepResponse {}

message ExecuteBatchRequest {
  string batch_id = 1;
}

message ExecuteBatchResponse {}

message StartStepRequest {
  string step_id = 1;
  string batch_id = 2;
}

message StartStepResponse {}

message SubmitCandidateRequest {
  string step_id = 1;
  string batch_id = 2;
  string candidate_id = 3;
}

message SubmitCandidateResponse {}

message ReleaseBatchRequest {
  string candidate_id = 1;
  string batch_id = 2;
}

message ReleaseBatchResponse {}
"#;

fn o1_failure(r: &MigrationLeanReport) -> &str {
    match status(&r.proof_report, LeanTheoremKind::MigrationO1) {
        LeanTheoremStatus::Failed { message, .. } => message,
        other => panic!("O1 is {other:?}: {}", raw(r)),
    }
}

#[test]
fn lean_proves_a_model_with_many_rules_migrating_to_itself() {
    let b = bundle(PLANT, PLANT, "");
    let rules = b.proof_bundle.source.matches("private theorem").count();
    assert!(rules >= 8, "only {rules} rules");
    let Some(r) = prove(&b, "many-rules") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Proved, "{}", raw(&r));
}

#[test]
fn lean_proves_renamed_combined_and_changed_rules() {
    let rule = |id: &str, e: &str| {
        format!("option (buf.validate.message).cel = {{ id: \"{id}\" expression: \"{e}\" }};")
    };
    let with_rules = |rules: &[String]| {
        FROM.replace(&rule("qty_nonneg", "this.qty >= 0"), &rules.join("\n  "))
            .replace("int64 qty = 2;", "int64 qty = 2;\n  int64 spare = 3;")
            .replace(
                "      guard: \"request.qty",
                "      set: { field: \"order.spare\" to: \"request.qty\" }\n      guard: \"request.qty",
            )
    };
    let old = with_rules(&[
        rule("qty_nonneg", "this.qty >= 0"),
        rule("spare_covers", "this.spare >= this.qty"),
    ]);
    let new = with_rules(&[
        rule("qty_nonneg", "this.qty + this.spare >= 0"),
        rule("spare_at_least_qty", "this.spare >= this.qty"),
        rule("spare_nonneg", "this.spare >= 0"),
    ]);
    let Some(r) = prove(&bundle(&old, &new, ""), "renamed") else {
        return;
    };
    assert_eq!(r.status, LeanStatus::Proved, "{}", raw(&r));
}

#[test]
fn lean_proves_models_with_hardly_any_rules() {
    let bare = r#"
syntax = "proto3";
package one;
import "buf/validate/validate.proto";
import "conform/options.proto";
message Tag {
  enum State {
    UNSPECIFIED = 0;
    ON = 1 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 n = 2;
}
service Tags {
  rpc Make(MakeRequest) returns (MakeResponse) {
    option (conform.method).action = { output: "Tag.ON" set: { field: "tag.n" to: "1" } };
  }
}
message MakeRequest {}
message MakeResponse { string tag_id = 1; }
"#;
    let ruled = bare.replace(
        "message Tag {",
        "message Tag {\n  option (buf.validate.message).cel = { id: \"n_positive\" expression: \"this.n > 0\" };",
    );
    for (model, tag) in [(bare, "bare"), (ruled.as_str(), "one-rule")] {
        let Some(r) = prove(&bundle(model, model, ""), tag) else {
            return;
        };
        assert_eq!(r.status, LeanStatus::Proved, "{}", raw(&r));
    }
}
