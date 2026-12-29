//! Tests for the Lean 4 OCPN emitter and kernel-checked theorem prover.
//!
//! Hermetic tests run without `lean`. Execution tests require `lean` (resolved via
//! `CONFORM_LEAN`, `PATH`, or `~/.elan/bin/lean`); if unavailable, they print `BLOCKED`
//! and return unless `CONFORM_REQUIRE_LEAN=1` is set.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit, resolve_lean, run_lean, LeanBundle, LeanConfig, LeanReport, LeanRunnerConfig, LeanStatus,
    LeanTheoremKind, LeanTheoremSpec, LeanTheoremStatus,
};
use proto::{analyze_src, compile_srcs};
use std::path::PathBuf;

const ORDERS: &str = include_str!("../../conform-verify/tests/fixtures/orders.proto");
const JOBS: &str = include_str!("../../conform-verify/tests/fixtures/jobs.proto");
const STOCK: &str = include_str!("../../conform-verify/tests/fixtures/numeric/stock.proto");
const OVERDRAW: &str = include_str!("../../conform-verify/tests/fixtures/numeric/overdraw.proto");
const INVENTORY: &str = include_str!("../../conform-verify/tests/fixtures/inventory.proto");

fn lean_bin() -> Option<PathBuf> {
    if let Some(p) = resolve_lean(None) {
        Some(p)
    } else if std::env::var_os("CONFORM_REQUIRE_LEAN").is_some() {
        panic!("CONFORM_REQUIRE_LEAN is set but lean is unavailable");
    } else {
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        None
    }
}

fn compile_ir(src: &str) -> conform_proto::ir::Ir {
    let analysis = analyze_src(src);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.diagnostics
    );
    analysis.ir.expect("ir")
}

#[test]
fn hermetic_emit_is_deterministic_and_escapes_keywords() {
    let src = r#"
syntax = "proto3";
package open_test;
import "conform/options.proto";
message Ep {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1;
    END = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
message Req { string ep_id = 1; }
message Empty {}
service EpSvc {
  rpc Open(Req) returns (Empty) {
    option (conform.method).action = { output: "Ep.OPEN" };
  }
  rpc End(Req) returns (Empty) {
    option (conform.method).action = { input: "Ep.OPEN" output: "Ep.END" };
  }
}
"#;
    let ir = compile_ir(src);
    let b1 = emit(&ir, &LeanConfig::default()).expect("emit 1");
    let b2 = emit(&ir, &LeanConfig::default()).expect("emit 2");
    assert_eq!(b1.source, b2.source);
    assert!(b1.source.contains("| s_open"));
    assert!(b1.source.contains("| s_end"));
    assert!(b1.source.contains("#print axioms Design.thm_single_token"));
}

#[test]
fn hermetic_invalid_module_name_is_rejected() {
    let ir = compile_ir(ORDERS);
    let cfg = LeanConfig {
        module_name: "open".to_owned(),
        ..Default::default()
    };
    let diags = emit(&ir, &cfg).expect_err("should reject keyword module name");
    assert!(diags.iter().any(|d| d.code == "unsafe_module_name"));
}

#[test]
fn lean_proves_orders_and_jobs() {
    let Some(bin) = lean_bin() else { return };
    for (name, src) in [("orders", ORDERS), ("jobs", JOBS)] {
        let ir = compile_ir(src);
        let bundle = emit(&ir, &LeanConfig::default()).expect(name);
        let report = run_lean(
            &bundle,
            &LeanRunnerConfig {
                executable: Some(bin.clone()),
                ..Default::default()
            },
        );
        assert_eq!(
            report.status,
            LeanStatus::Proved,
            "{name} failed: {:?}",
            report.raw_output
        );
        assert!(!report.theorems.is_empty());
        for t in &report.theorems {
            assert_eq!(t.status, LeanTheoremStatus::Proved, "{name}::{}", t.name);
            assert!(!t.axioms.iter().any(|a| a == "sorryAx"));
        }
    }
}

#[test]
fn lean_proves_an_action_with_a_firing_time_guard() {
    let Some(bin) = lean_bin() else { return };
    let src = r#"
syntax = "proto3";
package timed_guard;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Job {
  enum State {
    UNSPECIFIED = 0;
    STARTED = 1;
    FINISHED = 2 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp since = 2;
  google.protobuf.Duration lead_time = 3;
}
service Jobs {
  rpc Start(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      output: "Job.STARTED"
      set: { field: "job.since" to: "event.time" }
      set: { field: "job.lead_time" to: "request.lead_time" }
    };
  }
  rpc Finish(JobRequest) returns (JobResponse) {
    option (conform.method).action = {
      input: "Job.STARTED"
      output: "Job.FINISHED"
      guard: "event.time > job.since + job.lead_time"
    };
  }
}
message StartRequest { google.protobuf.Duration lead_time = 1; }
message StartResponse { string job_id = 1; }
message JobRequest { string job_id = 1; }
message JobResponse {}
"#;
    let ir = compile_ir(src);
    let bundle = emit(&ir, &LeanConfig::default()).expect("emit time guard");
    assert!(bundle.source.contains("(event_time : Int)"));
    let report = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(
        report.status,
        LeanStatus::Proved,
        "time guard proof failed: {:?}",
        report.raw_output
    );
}

#[test]
fn lean_proves_stock_unbounded_and_catches_overdraw() {
    let Some(bin) = lean_bin() else { return };
    let stock_ir = compile_ir(STOCK);
    let stock_bundle = emit(&stock_ir, &LeanConfig::default()).expect("stock");
    let stock_report = run_lean(
        &stock_bundle,
        &LeanRunnerConfig {
            executable: Some(bin.clone()),
            ..Default::default()
        },
    );
    assert_eq!(
        stock_report.status,
        LeanStatus::Proved,
        "stock failed: {:?}",
        stock_report.raw_output
    );

    let over_ir = compile_ir(OVERDRAW);
    let over_bundle = emit(&over_ir, &LeanConfig::default()).expect("overdraw");
    let over_report = run_lean(
        &over_bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(over_report.status, LeanStatus::Failed);
    let failed_inv = over_report
        .theorems
        .iter()
        .find(|t| t.subject == "nonneg")
        .expect("nonneg theorem");
    match &failed_inv.status {
        LeanTheoremStatus::Failed {
            failing_actions, ..
        } => {
            assert!(
                failing_actions.iter().any(|a| a.contains("Overdraw")),
                "expected Overdraw in {failing_actions:?}"
            );
        }
        other => panic!("expected Failed for nonneg, got {other:?}"),
    }
}

#[test]
fn lean_proves_inventory_model_invariants() {
    let Some(bin) = lean_bin() else { return };
    let ir = compile_ir(INVENTORY);
    let bundle = emit(&ir, &LeanConfig::default()).expect("inventory");
    let report = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(
        report.status,
        LeanStatus::Proved,
        "inventory failed: {:?}",
        report.raw_output
    );
}

fn with_theorem(mut bundle: LeanBundle, name: &str, source: &str) -> LeanBundle {
    let end = format!("end {}\n", bundle.module_name);
    assert!(bundle.source.contains(&end));
    let start = bundle.source.split(&end).next().unwrap().lines().count() + 1;
    let lines = (start, start + source.lines().count() - 1);
    bundle.theorem_lines.insert(name.to_owned(), lines);
    bundle.source = bundle
        .source
        .replacen(&end, &format!("{source}\n\n{end}"), 1);
    bundle
        .source
        .push_str(&format!("#print axioms {}.{name}\n", bundle.module_name));
    bundle.theorems.push(LeanTheoremSpec {
        lean_name: name.to_owned(),
        kind: LeanTheoremKind::StateInvariant,
        subject: name.to_owned(),
        description: "hand-written".to_owned(),
        dependencies: Vec::new(),
    });
    bundle
}

fn with_proof(source: &str) -> Option<LeanReport> {
    let cfg = LeanRunnerConfig {
        executable: Some(lean_bin()?),
        ..Default::default()
    };
    let good = emit(&compile_ir(ORDERS), &LeanConfig::default()).expect("orders");
    Some(run_lean(&with_theorem(good, "thm_more", source), &cfg))
}

#[test]
fn lean_ends_a_proof_that_the_model_does_not_carry() {
    let limits = "not found within Lean's limits";
    let slow = "(n m k : Nat) : (n + m) * k + 3 = k * m + k * n + 3 := by \
                simp [Nat.mul_comm, Nat.add_comm, Nat.left_distrib]";
    let proof = |p: &str| format!("theorem thm_more {p}");
    let limited = |option: &str| format!("set_option {option} in\ntheorem thm_more {slow}");
    for (source, reason) in [
        (proof("(n : Nat) : n = 0 := by grind"), None),
        (proof("(n : Nat) : n = 0 := by omega"), None),
        (proof("(n : Nat) : n = 0 := by simp"), None),
        (proof("(n : Nat) : n = 0 ∧ n = n := by constructor"), None),
        (
            proof("(n : Nat) : n = 0 := by fail \"no rule says so\""),
            Some("no rule says so"),
        ),
        (limited("maxHeartbeats 1"), Some(limits)),
        (limited("maxRecDepth 20"), Some(limits)),
        (
            limited("maxHeartbeats 1").replace("thm_more", "slow")
                + "\ntheorem thm_more : 0 = 0 := by exact slow 0 0 0",
            Some(limits),
        ),
    ] {
        let Some(r) = with_proof(&source) else {
            return;
        };
        assert_eq!(
            r.status,
            LeanStatus::Failed,
            "{source}: {:?}",
            r.diagnostics
        );
        let more = r.theorems.iter().find(|t| t.name == "thm_more").unwrap();
        let LeanTheoremStatus::Failed { reasons, .. } = &more.status else {
            panic!("{source}: {:?}", more.status)
        };
        let expected: Vec<&str> = reason.into_iter().collect();
        assert_eq!(reasons.len(), expected.len(), "{source}: {reasons:?}");
        assert!((reasons.iter().zip(expected)).all(|(r, s)| r.contains(s)));
    }
}

#[test]
fn lean_ends_a_proof_that_is_written_wrongly() {
    for (proof, said) in [
        ("(n : Nat) : n = 0 := by exact trivial", "Type mismatch"),
        ("(n : Nat) : n = 0 := by exact n n", "Function expected"),
        ("(f : Nat → Nat) : f 0 = 0 := by cases f", "cases"),
        ("(n : Nat) : n = 0 := by assumption", "assumption"),
        ("(n : Nat) : n = 0 := by intro x y", "introN"),
    ] {
        let Some(r) = with_proof(&format!("theorem thm_more {proof}")) else {
            return;
        };
        assert_eq!(
            r.status,
            LeanStatus::ExecutionFailure,
            "{proof}: {:?}",
            r.theorems
        );
        let text = &r.diagnostics[0].message;
        for part in ["a fault in Conform", "hand-written", said] {
            assert!(text.contains(part), "no `{part}` in {text}");
        }
    }
}

#[test]
fn lean_runner_rejects_sorry_axiom() {
    let Some(bin) = lean_bin() else { return };
    let ir = compile_ir(ORDERS);
    let bundle = with_theorem(
        emit(&ir, &LeanConfig::default()).expect("orders"),
        "thm_bogus",
        "theorem thm_bogus : False := by sorry",
    );
    let report = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(report.status, LeanStatus::Failed);
    let bogus = report
        .theorems
        .iter()
        .find(|t| t.name == "thm_bogus")
        .expect("thm_bogus");
    match &bogus.status {
        LeanTheoremStatus::UnprovedAxiom { axioms } => {
            assert!(axioms.iter().any(|a| a == "sorryAx"));
        }
        other => panic!("expected UnprovedAxiom, got {other:?}"),
    }
}

#[test]
fn lean_runner_rejects_sorry_axiom_in_a_wrapped_list() {
    let Some(bin) = lean_bin() else { return };
    let ir = compile_ir(ORDERS);
    let name = "thm_bogus_with_a_name_long_enough_that_lean_wraps_its_printed_axiom_list";
    let bundle = with_theorem(
        emit(&ir, &LeanConfig::default()).expect("orders"),
        name,
        &format!(
            "theorem {name} (p : Prop) (f g : Nat → Nat) (h : ∀ x, f x = g x) : \
             (f = g) ∧ (p ∨ ¬p) := ⟨funext h, (fun _ => sorry) (Classical.em p)⟩"
        ),
    );
    let report = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    let raw = report.raw_output.as_deref().expect("raw output");
    let entry = raw
        .lines()
        .find(|l| l.contains(name) && l.contains("depends on axioms: ["))
        .unwrap_or_else(|| panic!("no axiom entry for {name}: {raw}"));
    assert!(!entry.contains(']'), "list is not wrapped: {raw}");
    assert_eq!(report.status, LeanStatus::Failed);
    let bogus = report
        .theorems
        .iter()
        .find(|t| t.name == name)
        .expect("long theorem");
    match &bogus.status {
        LeanTheoremStatus::UnprovedAxiom { axioms } => {
            for expected in ["sorryAx", "propext", "Classical.choice", "Quot.sound"] {
                assert!(axioms.iter().any(|a| a == expected), "{axioms:?}");
            }
        }
        other => panic!("expected UnprovedAxiom, got {other:?}"),
    }
}

#[test]
fn lean_proves_composed_refs() {
    let Some(bin) = lean_bin() else { return };
    let orders = include_str!("../../conform-proto/tests/fixtures/composition_refs/orders.proto");
    let shipments =
        include_str!("../../conform-proto/tests/fixtures/composition_refs/shipments.proto");
    let fulfilment =
        include_str!("../../conform-proto/tests/fixtures/composition_refs/fulfilment.proto");
    let (ds, cel) = compile_srcs(
        "fulfilment",
        &[
            ("orders.proto", orders),
            ("shipments.proto", shipments),
            ("fulfilment.proto", fulfilment),
        ],
    );
    let analysis = conform_proto::front::analyze(&ds, &cel);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.diagnostics
    );
    let ir = analysis.ir.expect("ir");
    let bundle = emit(&ir, &LeanConfig::default()).expect("composition_refs");
    let report = run_lean(
        &bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            ..Default::default()
        },
    );
    assert_eq!(
        report.status,
        LeanStatus::Proved,
        "composition_refs failed: {:?}",
        report.raw_output
    );
}
