//! Places whose tokens are vectors of ids: Lean proves that no object is in two of them, and does not when a step is
//! broken.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit, resolve_lean, run_lean, LeanConfig, LeanReport, LeanRunnerConfig, LeanStatus,
    LeanTheoremKind, LeanTheoremStatus,
};
use conform_proto::ir::{ActionIr, Ir};

fn file(name: &str) -> String {
    let path = format!("{}/tests/fixtures/kitchen/{name}.proto", proto::CRATE);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn ir_of(kitchen: &str, more: &[(&str, &str)]) -> Ir {
    let (pizza, oven) = (file("pizza"), file("oven"));
    let mut srcs = vec![("pizza.proto", &*pizza), ("oven.proto", &*oven)];
    srcs.extend(more);
    srcs.push(("kitchen.proto", kitchen));
    let (ds, cel) = proto::compile_srcs("vectors", &srcs);
    let a = conform_proto::front::analyze(&ds, &cel);
    a.ir.unwrap_or_else(|| panic!("{:#?}", a.diagnostics))
}

fn proof(ir: &Ir) -> Option<LeanReport> {
    let bundle = emit(ir, &LeanConfig::default()).expect("emit");
    let Some(bin) = resolve_lean(None) else {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "CONFORM_REQUIRE_LEAN is set but lean is unavailable"
        );
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        return None;
    };
    let cfg = LeanRunnerConfig {
        executable: Some(bin),
        ..Default::default()
    };
    Some(run_lean(&bundle, &cfg))
}

fn action<'a>(ir: &'a mut Ir, name: &str) -> &'a mut ActionIr {
    let mut actions = ir.actions.iter_mut();
    actions.find(|a| a.name.ends_with(name)).unwrap()
}

/// The steps at which Lean cannot show that an object is in one token at most.
fn breaks(ir: &Ir) -> Option<Vec<String>> {
    let r = proof(ir)?;
    assert_eq!(r.status, LeanStatus::Failed, "{r:?}");
    let theorems = r.theorems.into_iter();
    let failed = theorems.filter(|t| t.kind == LeanTheoremKind::Multiplicity);
    let mut at: Vec<String> = failed
        .filter_map(|t| match t.status {
            LeanTheoremStatus::Failed {
                failing_actions, ..
            } => Some(failing_actions),
            _ => None,
        })
        .flatten()
        .collect();
    at.sort();
    at.dedup();
    Some(at)
}

#[test]
fn a_bake_that_leaves_the_oven_free_is_not_proved() {
    let mut ir = ir_of(&file("kitchen"), &[]);
    let free = ir.types.iter().find(|t| t.name == "Oven").unwrap();
    let free = free.states.iter().position(|s| s.name == "free").unwrap();
    let oven = ir.types.iter().position(|t| t.name == "Oven").unwrap();
    let bake = action(&mut ir, "Bake");
    let arc = bake.arc_variables.iter_mut().find(|v| v.ty == oven);
    arc.unwrap().output = Some(free);
    let Some(at) = breaks(&ir) else { return };
    assert!(at.iter().any(|a| a.ends_with("Bake")), "{at:?}");
}

#[test]
fn a_take_out_from_any_oven_is_not_proved() {
    let mut ir = ir_of(&file("kitchen"), &[]);
    action(&mut ir, "TakeOut").vectors.clear();
    let Some(at) = breaks(&ir) else { return };
    assert!(!at.is_empty());
}

#[test]
fn a_token_of_three_objects_is_proved() {
    let names = [("Oven", "Tray"), ("oven", "tray"), ("Turn", "Slide")];
    let tray = (names.iter()).fold(file("oven"), |text, (from, to)| text.replace(from, to));
    let edits = [
        (
            "import \"oven.proto\";",
            "import \"oven.proto\";\nimport \"tray.proto\";",
        ),
        (
            "[(conform.field).reference = \"oven.Oven\"];",
            "[(conform.field).reference = \"oven.Oven\"];\n  string tray_id = 3 [(conform.field).reference = \"tray.Tray\"];",
        ),
        ("\"oven.Oven.FREE\"]", "\"oven.Oven.FREE\", \"tray.Tray.FREE\"]"),
        ("string oven_id = 2; }", "string oven_id = 2; string tray_id = 3; }"),
    ];
    let kitchen = edits.iter().fold(file("kitchen"), |text, (from, to)| {
        assert!(text.contains(from), "no `{from}`");
        text.replace(from, to)
    });
    let ir = ir_of(&kitchen, &[("tray.proto", &tray)]);
    let Some(r) = proof(&ir) else { return };
    assert_eq!(r.status, LeanStatus::Proved, "{r:?}");
    let of = |t: &&conform_lean::LeanTheoremResult| t.kind == LeanTheoremKind::Multiplicity;
    assert_eq!(r.theorems.iter().filter(of).count(), 4, "{r:?}");

    let mut broken = ir.clone();
    action(&mut broken, "TakeOut").vectors.clear();
    assert_ne!(proof(&broken).unwrap().status, LeanStatus::Proved);
}

#[test]
fn the_clock_can_always_empty_a_place_with_a_deadline() {
    let files = ["pizza", "oven", "kitchen"].map(|name| {
        let path = format!("{}/tests/fixtures/timed_kitchen/{name}.proto", proto::CRATE);
        (
            format!("{name}.proto"),
            std::fs::read_to_string(path).unwrap(),
        )
    });
    let srcs = files.each_ref().map(|(f, s)| (f.as_str(), s.as_str()));
    let (ds, cel) = proto::compile_srcs("timed_vectors", &srcs);
    let ir = conform_proto::front::analyze(&ds, &cel).ir.unwrap();
    let Some(r) = proof(&ir) else { return };
    assert_eq!(r.status, LeanStatus::Proved, "{r:?}");
    let of = |t: &&conform_lean::LeanTheoremResult| t.kind == LeanTheoremKind::DeadlineEscape;
    assert_eq!(r.theorems.iter().filter(of).count(), 3, "{r:?}");
}
