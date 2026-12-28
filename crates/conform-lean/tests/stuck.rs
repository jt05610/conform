//! A model in which a message or a deadline can get stuck for ever is refused by name; one in which it only has to
//! wait is proved.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit, emit_compositional, resolve_lean, run_lean, run_lean_compositional, CompositionalBundle,
    LeanConfig, LeanReport, LeanRunnerConfig, LeanStatus, LeanTheoremKind, LeanTheoremStatus,
};

const RECEIVABLE: &str = "thm_receivable_stuck_maker_v1_Placed_Worker_Take";
const ESCAPE: &str = "thm_deadline_escape_Job_running";

fn plant(worker: &str) -> CompositionalBundle {
    plant_with(worker, "")
}

fn plant_with(worker: &str, more: &str) -> CompositionalBundle {
    let plant = include_str!("fixtures/stuck/plant.proto");
    let end = plant.rfind("};").expect("the channel");
    let plant = format!("{}{more}\n{}", &plant[..end], &plant[end..]);
    let (ds, cel) = proto::compile_srcs(
        "plant",
        &[
            ("maker.proto", include_str!("fixtures/stuck/maker.proto")),
            ("worker.proto", worker),
            ("plant.proto", &plant),
        ],
    );
    let a = conform_proto::front::analyze(&ds, &cel);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    let config = LeanConfig {
        module_name: "Composite".into(),
    };
    emit_compositional(&a.ir.expect("ir"), &config).expect("emit")
}

fn lean() -> Option<LeanRunnerConfig> {
    let executable = resolve_lean(None);
    if executable.is_none() {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "no lean"
        );
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        return None;
    }
    Some(LeanRunnerConfig {
        executable,
        ..Default::default()
    })
}

fn failure(report: &LeanReport, theorem: &str) -> Option<String> {
    let t = (report.theorems.iter())
        .find(|t| t.name == theorem)
        .unwrap_or_else(|| panic!("no {theorem} in {:?}", report.theorems));
    match &t.status {
        LeanTheoremStatus::Proved => None,
        LeanTheoremStatus::Failed { reasons, .. } => Some(reasons.join("\n")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn hermetic_every_channel_has_its_theorem() {
    let whole = plant(include_str!("fixtures/stuck/waits.proto"))
        .rules
        .expect("the whole net");
    let of: Vec<&str> = (whole.theorems.iter())
        .filter(|t| t.kind == LeanTheoremKind::Receivable)
        .map(|t| t.lean_name.as_str())
        .collect();
    assert_eq!(of, [RECEIVABLE]);
    let audit = format!("#print axioms Whole.{RECEIVABLE}");
    assert!(whole.source.contains(&audit));
}

#[test]
fn lean_accepts_a_message_that_waits() {
    let Some(cfg) = lean() else { return };
    let r = run_lean_compositional(&plant(include_str!("fixtures/stuck/waits.proto")), &cfg);
    let whole = r.rules.expect("the whole net");
    assert_eq!(failure(&whole, RECEIVABLE), None);
    assert_eq!(r.status, LeanStatus::Proved);
}

#[test]
fn lean_refuses_a_message_that_nothing_can_ever_take() {
    let Some(cfg) = lean() else { return };
    for (worker, why) in [
        (
            include_str!("fixtures/stuck/closes.proto"),
            "while the Slot of slot_id is closed",
        ),
        (
            include_str!("fixtures/stuck/never.proto"),
            "Worker.Take stays refused by its guard while the Slot of slot_id is ready",
        ),
    ] {
        let r = run_lean_compositional(&plant(worker), &cfg);
        assert_eq!(r.status, LeanStatus::Failed);
        assert!(r.leaves.values().all(|l| l.status == LeanStatus::Proved));
        let said = failure(&r.rules.expect("the whole net"), RECEIVABLE).expect("refused");
        assert!(said.contains(why), "{said}");
    }
}

#[test]
fn lean_accepts_the_deadline_of_a_message_only_if_it_leads_somewhere() {
    let Some(cfg) = lean() else { return };
    let prove = |to: &str| {
        let deadline = format!(
            r#"  leave_by: "event.time + duration('24h')"
  on_leave_by: "stuck.worker.v1.Worker.{to}""#
        );
        let worker = include_str!("fixtures/stuck/expires.proto");
        run_lean_compositional(&plant_with(worker, &deadline), &cfg)
    };
    let name = |to: &str| format!("thm_receivable_stuck_maker_v1_Placed_Worker_{to}");
    let there = prove("GiveUp");
    let whole = there.rules.expect("the whole net");
    assert_eq!(failure(&whole, &name("GiveUp")), None);
    assert_eq!(there.status, LeanStatus::Proved);
    let nowhere = prove("Rescue");
    let whole = nowhere.rules.expect("the whole net");
    let said = failure(&whole, &name("Rescue")).expect("refused");
    assert!(
        said.contains("while the Slot of slot_id is closed"),
        "{said}"
    );
}

#[test]
fn lean_accepts_a_deadline_only_if_some_action_can_always_act() {
    let Some(cfg) = lean() else { return };
    let prove = |src: &str| {
        let a = proto::analyze_src(src);
        assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
        run_lean(
            &emit(&a.ir.expect("ir"), &LeanConfig::default()).expect("emit"),
            &cfg,
        )
    };
    let covered = prove(include_str!("fixtures/stuck/deadline_covered.proto"));
    assert_eq!(covered.status, LeanStatus::Proved, "{:?}", covered.theorems);
    let refused = prove(include_str!("fixtures/stuck/deadline_refused.proto"));
    let said = failure(&refused, ESCAPE).expect("refused");
    assert!(said.contains("Jobs.Expire is refused"), "{said}");
}

#[test]
fn a_message_that_waits_for_another_one_in_several_states() {
    let (ds, cel) = proto::compile_srcs(
        "shop",
        &[
            (
                "orders.proto",
                include_str!("fixtures/restart/orders.proto"),
            ),
            ("bills.proto", include_str!("fixtures/restart/bills.proto")),
            ("shop.proto", include_str!("fixtures/restart/shop.proto")),
        ],
    );
    let ir = conform_proto::front::analyze(&ds, &cel).ir.expect("ir");
    let bundle = emit_compositional(&ir, &LeanConfig::default()).expect("emit");
    let Some(cfg) = lean() else { return };
    let r = run_lean_compositional(&bundle, &cfg);
    let rules = r.rules.expect("the whole net");
    // Lean read all of it: what is left open is so because of the model.
    assert!(rules.diagnostics.is_empty(), "{:?}", rules.diagnostics);
    let why = failure(
        &rules,
        "thm_receivable_orders_Started_Bills_Start_Bills_Resume",
    );
    let sent = "no way found for orders.Started to a receiver while the Bill of bill_id is sent";
    assert_eq!(why.as_deref(), Some(sent));
}
