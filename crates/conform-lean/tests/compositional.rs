//! Compositional Lean 4 proofs: each leaf compiles separately to its own `.olean`, and `Composite.lean` imports them
//! says what holds of them together. That every message can be taken is proved of the whole net.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit_compositional, resolve_lean, run_lean_compositional, CompositionalBundle,
    CompositionalReport, LeanConfig, LeanReport, LeanRunnerConfig, LeanStatus, LeanTheoremKind,
    LeanTheoremStatus,
};
use std::path::PathBuf;

const ORDERS: &str = r#"
syntax = "proto3";
package orders.v1;
import "conform/options.proto";
message Order {
  enum State {
    UNSPECIFIED = 0;
    PLACED = 1 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 weight = 2;
}
message OrderPlaced {
  string order_id = 1;
  int64 weight = 2;
}
service Orders {
  rpc Place(PlaceRequest) returns (PlaceResponse) {
    option (conform.method).action = {
      output: "Order.PLACED"
      guard: "request.weight > 0"
      set: { field: "order.weight" to: "request.weight" }
      emit: "orders.v1.OrderPlaced{order_id: request.order_id, weight: request.weight}"
    };
  }
}
message PlaceRequest { string order_id = 1; int64 weight = 2; }
message PlaceResponse {}
"#;

const SHIPMENTS: &str = r#"
syntax = "proto3";
package shipments.v1;
import "conform/options.proto";
message Shipment {
  enum State {
    UNSPECIFIED = 0;
    SCHEDULED = 1;
    SENT = 2 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 weight = 2;
}
service Shipments {
  rpc Schedule(ScheduleRequest) returns (ScheduleResponse) {
    option (conform.method).action = {
      output: "Shipment.SCHEDULED"
      guard: "request.weight > 0"
      set: { field: "shipment.weight" to: "request.weight" }
    };
  }
  rpc Dispatch(DispatchRequest) returns (DispatchResponse) {
    option (conform.method).action = { input: "Shipment.SCHEDULED" output: "Shipment.SENT" };
  }
}
message ScheduleRequest { int64 weight = 2; }
message ScheduleResponse { string shipment_id = 1; }
message DispatchRequest { string shipment_id = 1; }
message DispatchResponse {}
"#;

const FULFILMENT: &str = r#"
syntax = "proto3";
package fulfilment.v1;
import "conform/options.proto";
import "orders.proto";
import "shipments.proto";
option (conform.file).channel = {
  from: "orders.v1.OrderPlaced"
  to: "shipments.v1.Shipments.Schedule"
};
service Fulfilment {
  rpc PlaceOrder(orders.v1.PlaceRequest) returns (orders.v1.PlaceResponse) {
    option (conform.method).forward = "orders.v1.Orders.Place";
  }
  rpc Dispatch(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Dispatch";
  }
}
"#;

const RECEIVABLE: &str = "thm_receivable_orders_v1_OrderPlaced_Shipments_Schedule";

fn weakened_orders() -> String {
    ORDERS.replace("request.weight > 0", "request.weight >= 0")
}

fn compositional(srcs: &[(&str, &str)]) -> CompositionalBundle {
    let (ds, cel) = proto::compile_srcs("model", srcs);
    let analysis = conform_proto::front::analyze(&ds, &cel);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.diagnostics
    );
    let config = LeanConfig {
        module_name: "Composite".into(),
    };
    emit_compositional(&analysis.ir.expect("ir"), &config).expect("emit_compositional")
}

fn shop(orders: &str) -> CompositionalBundle {
    compositional(&[
        ("orders.proto", orders),
        ("shipments.proto", SHIPMENTS),
        ("fulfilment.proto", FULFILMENT),
    ])
}

fn work_dir(tag: &str) -> PathBuf {
    let base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "conform-compositional-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn prove(bundle: &CompositionalBundle, dir: &PathBuf) -> Option<CompositionalReport> {
    let bin: PathBuf = match resolve_lean(None) {
        Some(p) => p,
        None if std::env::var_os("CONFORM_REQUIRE_LEAN").is_some() => {
            panic!("CONFORM_REQUIRE_LEAN is set but lean is unavailable")
        }
        None => {
            eprintln!("BLOCKED: lean unavailable; nothing was checked");
            return None;
        }
    };
    Some(run_lean_compositional(
        bundle,
        &LeanRunnerConfig {
            executable: Some(bin),
            artifacts_dir: Some(dir.clone()),
            model_hash: None,
        },
    ))
}

fn status<'a>(report: &'a LeanReport, name: &str) -> &'a LeanTheoremStatus {
    &report
        .theorems
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no theorem {name} in {:?}", report.theorems))
        .status
}

fn assert_no_sorry(report: &CompositionalReport) {
    for r in report.leaves.values().chain([&report.composite]) {
        for t in &r.theorems {
            assert!(
                !t.axioms.iter().any(|a| a == "sorryAx"),
                "{}.{}",
                r.module_name,
                t.name
            );
        }
    }
}

#[test]
fn hermetic_the_composite_imports_its_leaves() {
    let b = shop(ORDERS);
    let modules: Vec<(&str, &str)> = b
        .leaves
        .iter()
        .map(|l| (l.package.as_str(), l.bundle.module_name.as_str()))
        .collect();
    assert_eq!(
        modules,
        [
            ("orders.v1", "Leaf_orders_v1"),
            ("shipments.v1", "Leaf_shipments_v1")
        ]
    );
    let orders = &b.leaves[0].bundle;
    assert!(orders.source.contains("namespace Leaf_orders_v1"));
    assert!(!orders.source.contains("import "));

    let c = &b.composite;
    assert_eq!(c.module_name, "Composite");
    assert!(c
        .source
        .starts_with("import Leaf_orders_v1\nimport Leaf_shipments_v1\n"));
    assert!(!c.source.contains("inductive Step"), "{}", c.source);
    assert!(!c.source.contains("structure State"), "{}", c.source);
    assert!(
        c.source
            .lines()
            .all(|l| l.starts_with("--") || !l.contains("sorry")),
        "{}",
        c.source
    );
    assert!(c.theorems.is_empty(), "{:?}", c.theorems);
    let whole = &b.rules.as_ref().expect("the channel").theorems;
    assert!(
        (whole.iter()).any(|t| t.kind == LeanTheoremKind::Receivable && t.lean_name == RECEIVABLE),
        "{whole:?}"
    );
    for leaf in &b.leaves {
        for t in &leaf.bundle.theorems {
            let line = format!("#print axioms {}.{}", leaf.bundle.module_name, t.lean_name);
            assert!(c.source.contains(&line), "missing {line}");
        }
    }
}

#[test]
fn hermetic_weakening_the_sender_leaves_the_receiver_module_unchanged() {
    let (clean, weak) = (shop(ORDERS), shop(&weakened_orders()));
    assert_eq!(clean.leaves[1].bundle, weak.leaves[1].bundle);
    assert_ne!(clean.leaves[0].bundle.source, weak.leaves[0].bundle.source);
}

#[test]
fn lean_proves_every_composite_fixture() {
    macro_rules! fixtures {
        ($dir:literal: $($file:literal),*) => {
            vec![$(($file, include_str!(concat!("../../", $dir, "/", $file)))),*]
        };
    }
    for (tag, srcs) in [
        (
            "refs",
            fixtures!("conform-proto/tests/fixtures/composition_refs":
                "orders.proto", "shipments.proto", "fulfilment.proto"),
        ),
        (
            "nested",
            fixtures!("conform-proto/tests/fixtures/composition":
                "orders.proto", "shipments.proto", "fulfilment.proto", "billing.proto", "shop.proto"),
        ),
    ] {
        let Some(report) = prove(&compositional(&srcs), &work_dir(tag)) else {
            return;
        };
        assert_eq!(report.status, LeanStatus::Proved, "{tag}: {report:?}");
    }
}

/// Two receivers of one channel are alternatives: a sale of at most 100 goes to `TakeSmall`, one of at
/// most 1000 to `TakeBulk`. What the sender sends has to be what one of them takes, not what both take.
#[test]
fn lean_proves_a_channel_when_one_of_its_receivers_accepts() {
    let sales = include_str!("../../conform-engine/tests/fixtures/receive/sales.proto");
    let stock = include_str!("../../conform-engine/tests/fixtures/receive/stock.proto");
    let root = include_str!("../../conform-engine/tests/fixtures/receive/shop.proto");
    let shop = |most: &str| {
        let sales = sales.replace(
            " emit:",
            &format!(" guard: \"request.amount <= {most}\" emit:"),
        );
        compositional(&[
            ("sales.proto", &sales),
            ("stock.proto", stock),
            ("shop.proto", root),
        ])
    };
    let Some(report) = prove(&shop("1000"), &work_dir("either")) else {
        return;
    };
    assert_eq!(report.status, LeanStatus::Proved, "{:?}", report.composite);
    let report = prove(&shop("1001"), &work_dir("neither")).unwrap();
    assert_eq!(report.rules.unwrap().status, LeanStatus::Failed);
}

#[test]
fn hermetic_a_single_leaf_is_not_a_composite() {
    let (ds, cel) = proto::compile_srcs("model", &[("orders.proto", ORDERS)]);
    let ir = conform_proto::front::analyze(&ds, &cel).ir.expect("ir");
    let err = emit_compositional(&ir, &LeanConfig::default()).unwrap_err();
    assert_eq!(err[0].code, "not_composite");
}

#[test]
fn lean_proves_a_clean_composite_from_separate_oleans() {
    let dir = work_dir("clean");
    let Some(report) = prove(&shop(ORDERS), &dir) else {
        return;
    };
    assert_eq!(
        report.status,
        LeanStatus::Proved,
        "{:?}\n{:?}",
        report.composite.raw_output,
        report.composite.diagnostics
    );
    for module in ["Leaf_orders_v1", "Leaf_shipments_v1"] {
        assert!(dir.join(format!("{module}.olean")).is_file(), "{module}");
    }
    assert!(dir.join("Composite.lean").is_file());
    assert_eq!(
        status(report.rules.as_ref().unwrap(), RECEIVABLE),
        &LeanTheoremStatus::Proved
    );
    assert_no_sorry(&report);
    assert_eq!(
        report.leaf_hashes.keys().collect::<Vec<_>>(),
        ["orders.v1", "shipments.v1"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lean_rejects_a_sender_that_sends_what_no_receiver_takes() {
    let dir = work_dir("weakened");
    let Some(report) = prove(&shop(&weakened_orders()), &dir) else {
        return;
    };
    assert_eq!(report.status, LeanStatus::Failed);
    for (package, leaf) in &report.leaves {
        assert_eq!(
            leaf.status,
            LeanStatus::Proved,
            "{package}: {:?}",
            leaf.raw_output
        );
    }
    assert_eq!(report.composite.status, LeanStatus::Proved);
    assert!(
        matches!(
            status(report.rules.as_ref().unwrap(), RECEIVABLE),
            LeanTheoremStatus::Failed { .. }
        ),
        "{:?}",
        report.rules
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn chain_leaf(k: usize, last: bool) -> String {
    let (output, emit) = if last {
        (String::new(), String::new())
    } else {
        (
            r#"message Passed {
  int64 weight = 1;
}"#
            .to_owned(),
            format!(r#"emit: "l{k}.v1.Passed{{weight: request.weight}}""#),
        )
    };
    format!(
        r#"syntax = "proto3";
package l{k}.v1;
import "conform/options.proto";
message Item{k} {{
  enum State {{
    UNSPECIFIED = 0;
    DONE = 1 [(conform.state).terminal = true];
  }}
  State state = 1;
  int64 weight = 2;
}}
{output}
service Stage{k} {{
  rpc Take{k}(TakeRequest) returns (TakeResponse) {{
    option (conform.method).action = {{
      output: "Item{k}.DONE(item)"
      set: {{ field: "item.weight" to: "request.weight" }}
      guard: "request.weight > 0"
      {emit}
    }};
  }}
}}
message TakeRequest {{ int64 weight = 2; }}
message TakeResponse {{ string item_id = 1; }}
"#
    )
}

fn chain(n: usize) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = (1..=n)
        .map(|k| (format!("l{k}.proto"), chain_leaf(k, k == n)))
        .collect();
    let imports: String = (1..=n)
        .map(|k| format!("import \"l{k}.proto\";\n"))
        .collect();
    let channels: String = (1..n)
        .map(|k| {
            let next = k + 1;
            format!(
                r#"option (conform.file).channel = {{
  from: "l{k}.v1.Passed"
  to: "l{next}.v1.Stage{next}.Take{next}"
}};
"#
            )
        })
        .collect();
    files.push((
        "chain.proto".into(),
        format!(
            r#"syntax = "proto3";
package chain.v1;
import "conform/options.proto";
{imports}{channels}
service Chain {{
  rpc Take(l1.v1.TakeRequest) returns (l1.v1.TakeResponse) {{
    option (conform.method).forward = "l1.v1.Stage1.Take1";
  }}
}}
"#
        ),
    ));
    files
}

#[test]
fn lean_proves_a_four_leaf_chain_leaf_by_leaf() {
    let files = chain(4);
    let srcs: Vec<(&str, &str)> = files
        .iter()
        .map(|(f, s)| (f.as_str(), s.as_str()))
        .collect();
    let bundle = compositional(&srcs);
    assert_eq!(bundle.leaves.len(), 4);
    let whole = bundle.rules.as_ref().expect("the channels");
    let each: Vec<&str> = (whole.theorems)
        .iter()
        .filter(|t| t.kind == LeanTheoremKind::Receivable)
        .map(|t| t.lean_name.as_str())
        .collect();
    assert_eq!(
        each,
        [
            "thm_receivable_l1_v1_Passed_Stage2_Take2",
            "thm_receivable_l2_v1_Passed_Stage3_Take3",
            "thm_receivable_l3_v1_Passed_Stage4_Take4",
        ]
    );
    let dir = work_dir("chain");
    let Some(report) = prove(&bundle, &dir) else {
        return;
    };
    assert_eq!(
        report.status,
        LeanStatus::Proved,
        "{:?}\n{:?}",
        report.composite.raw_output,
        report.composite.diagnostics
    );
    for k in 1..=4 {
        assert!(dir.join(format!("Leaf_l{k}_v1.olean")).is_file(), "l{k}");
        assert_eq!(
            report.leaves[&format!("l{k}.v1")].status,
            LeanStatus::Proved
        );
    }
    for d in each {
        assert_eq!(
            status(report.rules.as_ref().unwrap(), d),
            &LeanTheoremStatus::Proved
        );
    }
    assert_no_sorry(&report);
    let _ = std::fs::remove_dir_all(&dir);
}
