//! Compositional structure of composed models: channel flux balance and its mutants, place soundness of DAG and cyclic
//! graphs of leaves, and a chain of 8.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_proto::ir::Ir;
use conform_verify::compositional::{
    self, ChannelFluxReport, ChannelFluxStatus, ChannelSoundness, CompositionalSoundness,
    FluxReport, TopologyKind, UncoveredKind,
};
use conform_verify::structural::NotDecided;
use conform_verify::{search, Search, SearchLimits};

fn searched(ir: &Ir) -> Search {
    let found = search(ir, &SearchLimits::default()).unwrap();
    assert_eq!(found.broken, None);
    found
}

fn compositional_soundness(ir: &Ir) -> Result<CompositionalSoundness, NotDecided> {
    compositional::compositional_soundness(ir, &searched(ir))
}

fn flux_report(ir: &Ir) -> Result<FluxReport, NotDecided> {
    compositional::flux_report(ir, &searched(ir))
}

type Files = Vec<(String, String)>;

fn files(list: &[(&str, &str)]) -> Files {
    list.iter()
        .map(|(f, s)| (f.to_string(), s.to_string()))
        .collect()
}

fn edited(files: &Files, edits: &[(&str, &str, &str)]) -> Files {
    let mut out = files.clone();
    for (file, from, to) in edits {
        let (_, src) = out
            .iter_mut()
            .find(|(f, _)| f == file)
            .unwrap_or_else(|| panic!("no file {file}"));
        assert!(src.contains(from), "{file} has no `{from}`");
        *src = src.replacen(from, to, 1);
    }
    out
}

fn ir_of(name: &str, files: &Files) -> Ir {
    let srcs: Vec<(&str, &str)> = files
        .iter()
        .map(|(f, s)| (f.as_str(), s.as_str()))
        .collect();
    let (ds, cel) = proto::compile_srcs(name, &srcs);
    let a = conform_proto::front::analyze(&ds, &cel);
    let errors: Vec<String> = a
        .diagnostics
        .iter()
        .filter(|d| d.severity == conform_proto::Severity::Error)
        .map(|d| d.render_files(&a.files))
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:#?}");
    a.ir.expect("compiles")
}

const SHOP: [(&str, &str); 5] = [
    (
        "orders.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/orders.proto"),
    ),
    (
        "shipments.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/shipments.proto"),
    ),
    (
        "billing.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/billing.proto"),
    ),
    (
        "fulfilment.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/fulfilment.proto"),
    ),
    (
        "shop.proto",
        include_str!("../../conform-proto/tests/fixtures/composition/shop.proto"),
    ),
];

const REFS_ORDERS: &str =
    include_str!("../../conform-proto/tests/fixtures/composition_refs/orders.proto");
const REFS_SHIPMENTS: &str =
    include_str!("../../conform-proto/tests/fixtures/composition_refs/shipments.proto");

fn refs_cyclic() -> Files {
    files(&[
        ("orders.proto", REFS_ORDERS),
        ("shipments.proto", REFS_SHIPMENTS),
        (
            "fulfilment.proto",
            include_str!("../../conform-proto/tests/fixtures/composition_refs/fulfilment.proto"),
        ),
    ])
}

const DESK: &str = r#"
syntax = "proto3";
package desk.v1;
import "conform/options.proto";
import "orders.proto";
import "shipments.proto";

option (conform.file).channel = {
  from: "shipments.v1.ShipmentSent"
  to: "orders.v1.Orders.Ship"
};

service Desk {
  rpc PlaceOrder(orders.v1.PlaceRequest) returns (orders.v1.PlaceResponse) {
    option (conform.method).forward = "orders.v1.Orders.Place";
  }
  rpc Schedule(shipments.v1.ScheduleRequest) returns (shipments.v1.ScheduleResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Schedule";
  }
  rpc Dispatch(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Dispatch";
  }
}

message OrderPlaced {
  option (conform.message).from = "orders.v1.OrderPlaced";
  string order_id = 1 [(conform.field).reference = "orders.v1.Order"];
}
"#;

fn refs_dag() -> Files {
    files(&[
        ("orders.proto", REFS_ORDERS),
        ("shipments.proto", REFS_SHIPMENTS),
        ("desk.proto", DESK),
    ])
}

fn ship_from_nowhere() -> [(&'static str, &'static str, &'static str); 2] {
    [
        (
            "orders.proto",
            "SHIPPED = 2 [(conform.state).terminal = true];",
            "SHIPPED = 2 [(conform.state).terminal = true];\n    HELD = 3;",
        ),
        (
            "orders.proto",
            r#"input: "Order.PLACED""#,
            r#"input: "Order.HELD""#,
        ),
    ]
}

const INVOICES: &str = r#"
syntax = "proto3";
package invoices.v1;
import "conform/options.proto";

message Invoice {
  enum State {
    UNSPECIFIED = 0;
    RAISED = 1 [(conform.state).terminal = true];
  }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "orders.v1.Order"];
}

service Invoices {
  rpc Raise(RaiseRequest) returns (RaiseResponse) {
    option (conform.method).action = {
      output: "Invoice.RAISED"
      set: { field: "invoice.order_id" to: "request.order_id" }
    };
  }
}

message RaiseRequest {
  string order_id = 2 [(conform.field).reference = "orders.v1.Order"];
}
message RaiseResponse {
  string invoice_id = 1;
}
"#;

/// shipments -> invoices with the order's id on the channel; orders is wired to nothing, so
/// the order the id names is owned by a leaf that is not upstream of invoices.
const LEDGER: &str = r#"
syntax = "proto3";
package ledger.v1;
import "conform/options.proto";
import "invoices.proto";
import "orders.proto";
import "shipments.proto";

option (conform.file).channel = {
  from: "shipments.v1.ShipmentSent"
  to: "invoices.v1.Invoices.Raise"
};
// ORDER_CHANNEL

service Ledger {
  rpc PlaceOrder(orders.v1.PlaceRequest) returns (orders.v1.PlaceResponse) {
    option (conform.method).forward = "orders.v1.Orders.Place";
  }
  rpc Ship(orders.v1.ShipRequest) returns (orders.v1.ShipResponse) {
    option (conform.method).forward = "orders.v1.Orders.Ship";
  }
  rpc Schedule(shipments.v1.ScheduleRequest) returns (shipments.v1.ScheduleResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Schedule";
  }
  rpc Dispatch(shipments.v1.DispatchRequest) returns (shipments.v1.DispatchResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Dispatch";
  }
}

message OrderPlaced {
  option (conform.message).from = "orders.v1.OrderPlaced";
  string order_id = 1 [(conform.field).reference = "orders.v1.Order"];
}
"#;

fn ledger() -> Files {
    files(&[
        ("orders.proto", REFS_ORDERS),
        ("shipments.proto", REFS_SHIPMENTS),
        ("invoices.proto", INVOICES),
        ("ledger.proto", LEDGER),
    ])
}

fn ledger_wired() -> Files {
    edited(
        &ledger(),
        &[
            (
                "ledger.proto",
                "// ORDER_CHANNEL",
                r#"option (conform.file).channel = {
  from: "orders.v1.OrderPlaced"
  to: "shipments.v1.Shipments.Schedule"
};"#,
            ),
            (
                "ledger.proto",
                r#"  rpc Schedule(shipments.v1.ScheduleRequest) returns (shipments.v1.ScheduleResponse) {
    option (conform.method).forward = "shipments.v1.Shipments.Schedule";
  }
"#,
                "",
            ),
            (
                "ledger.proto",
                r#"message OrderPlaced {
  option (conform.message).from = "orders.v1.OrderPlaced";
  string order_id = 1 [(conform.field).reference = "orders.v1.Order"];
}"#,
                "",
            ),
        ],
    )
}

const SALES: &str = r#"
syntax = "proto3";
package sales.v1;
import "conform/options.proto";

message Sale {
  enum State {
    UNSPECIFIED = 0;
    MADE = 1 [(conform.state).terminal = true];
  }
  State state = 1;
}

message Sold {
  int64 amount = 1;
}

service Sales {
  rpc Sell(SellRequest) returns (SellResponse) {
    option (conform.method).action = { output: "Sale.MADE" emit: "sales.v1.Sold{amount: request.amount}" };
  }
}

message SellRequest {
  int64 amount = 1;
}
message SellResponse {
  string sale_id = 1;
}
"#;

const STOCK: &str = r#"
syntax = "proto3";
package stock.v1;
import "conform/options.proto";

message Lot {
  enum State {
    UNSPECIFIED = 0;
    SMALL = 1 [(conform.state).terminal = true];
    BULK = 2 [(conform.state).terminal = true];
  }
  State state = 1;
  int64 size = 2;
}

service Stock {
  rpc TakeSmall(TakeRequest) returns (TakeResponse) {
    option (conform.method).action = {
      output: "Lot.SMALL"
      guard: "request.amount <= 100"
      set: { field: "lot.size" to: "request.amount" }
    };
  }
  rpc TakeBulk(TakeRequest) returns (TakeResponse) {
    option (conform.method).action = {
      output: "Lot.BULK"
      guard: "request.amount <= 1000"
      set: { field: "lot.size" to: "request.amount" }
    };
  }
  rpc Record(TakeRequest) returns (TakeResponse) {
    option (conform.method).action = { output: "Lot.SMALL" set: { field: "lot.size" to: "request.amount" } };
  }
}

message TakeRequest {
  int64 amount = 1;
}
message TakeResponse {
  string lot_id = 1;
}
"#;

const SALES_SHOP: &str = r#"
syntax = "proto3";
package shop.v1;
import "conform/options.proto";
import "sales.proto";
import "stock.proto";

option (conform.file).channel = {
  from: "sales.v1.Sold"
  to: ["stock.v1.Stock.TakeSmall", "stock.v1.Stock.TakeBulk"]
};

option (conform.file).channel = {
  from: "sales.v1.Sold"
  to: "stock.v1.Stock.Record"
};

service Shop {
  rpc Sell(sales.v1.SellRequest) returns (sales.v1.SellResponse) {
    option (conform.method).forward = "sales.v1.Sales.Sell";
  }
}
"#;

/// Coins lent from a vault to a bank and repaid: nothing creates either, so the conservation
/// laws are real and cross the membrane through both channels.
const VAULT: &str = r#"
syntax = "proto3";
package vault.v1;
import "conform/options.proto";

message Coin {
  enum State {
    UNSPECIFIED = 0;
    READY = 1;
    LENT = 2;
    GONE = 3 [(conform.state).terminal = true];
  }
  State state = 1;
}

message Lent {
  string loan_id = 1 [(conform.field).reference = "bank.v1.Loan"];
}

service Coins {
  rpc Lend(LendRequest) returns (LendResponse) {
    option (conform.method).action = {
      input: "Coin.READY"
      output: "Coin.LENT"
      emit: "vault.v1.Lent{loan_id: request.loan_id}"
    };
  }
  rpc Return(ReturnRequest) returns (ReturnResponse) {
    option (conform.method).action = { input: "Coin.LENT" output: "Coin.READY" };
  }
}

message LendRequest {
  string coin_id = 1;
  string loan_id = 2 [(conform.field).reference = "bank.v1.Loan"];
}
message LendResponse {}
message ReturnRequest {
  string coin_id = 1;
}
message ReturnResponse {}
"#;

const BANK: &str = r#"
syntax = "proto3";
package bank.v1;
import "conform/options.proto";

message Loan {
  enum State {
    UNSPECIFIED = 0;
    IDLE = 1;
    ACTIVE = 2;
    GONE = 3 [(conform.state).terminal = true];
  }
  State state = 1;
}

message Repaid {
  string coin_id = 1 [(conform.field).reference = "vault.v1.Coin"];
}

service Loans {
  rpc Borrow(BorrowRequest) returns (BorrowResponse) {
    option (conform.method).action = { input: "Loan.IDLE" output: "Loan.ACTIVE" };
  }
  rpc Repay(RepayRequest) returns (RepayResponse) {
    option (conform.method).action = {
      input: "Loan.ACTIVE"
      output: "Loan.IDLE"
      emit: "bank.v1.Repaid{coin_id: request.coin_id}"
    };
  }
}

message BorrowRequest {
  string loan_id = 1;
}
message BorrowResponse {}
message RepayRequest {
  string loan_id = 1;
  string coin_id = 2 [(conform.field).reference = "vault.v1.Coin"];
}
message RepayResponse {}
"#;

const LOANS: &str = r#"
syntax = "proto3";
package loans.v1;
import "bank.proto";
import "conform/options.proto";
import "vault.proto";

option (conform.file).channel = {
  from: "vault.v1.Lent"
  to: "bank.v1.Loans.Borrow"
};
option (conform.file).channel = {
  from: "bank.v1.Repaid"
  to: "vault.v1.Coins.Return"
};

service Desk {
  rpc Lend(vault.v1.LendRequest) returns (vault.v1.LendResponse) {
    option (conform.method).forward = "vault.v1.Coins.Lend";
  }
  rpc Repay(bank.v1.RepayRequest) returns (bank.v1.RepayResponse) {
    option (conform.method).forward = "bank.v1.Loans.Repay";
  }
}
"#;

const NAMES: [&str; 8] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
];

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn leaf(name: &str) -> String {
    let c = cap(name);
    format!(
        r#"
syntax = "proto3";
package {name}.v1;
import "conform/options.proto";

message {c} {{
  enum State {{
    UNSPECIFIED = 0;
    OPEN = 1;
    DONE = 2 [(conform.state).terminal = true];
    // MORE_STATES
  }}
  State state = 1;
}}

message {c}Done {{
  string {name}_id = 1;
}}

service {c}s {{
  rpc Open{c}(OpenRequest) returns (OpenResponse) {{
    option (conform.method).action = {{ output: "{c}.OPEN({name})" }};
  }}
  rpc Finish{c}(FinishRequest) returns (FinishResponse) {{
    option (conform.method).action = {{
      input: "{c}.OPEN({name})"
      output: "{c}.DONE({name})"
      emit: "{name}.v1.{c}Done{{{name}_id: request.{name}_id}}"
    }};
  }}
  // MORE_RPCS
}}

message OpenRequest {{}}
message OpenResponse {{
  string {name}_id = 1;
}}
message FinishRequest {{
  string {name}_id = 1;
}}
message FinishResponse {{}}
// MORE_MESSAGES
"#
    )
}

fn chain(k: usize) -> Files {
    let names = &NAMES[..k];
    let mut out: Files = names
        .iter()
        .map(|n| (format!("{n}.proto"), leaf(n)))
        .collect();
    let mut src = String::from(
        "\nsyntax = \"proto3\";\npackage chain.v1;\nimport \"conform/options.proto\";\n",
    );
    for n in names {
        src += &format!("import \"{n}.proto\";\n");
    }
    for w in names.windows(2) {
        let (a, b) = (w[0], w[1]);
        src += &format!(
            "option (conform.file).channel = {{\n  from: \"{a}.v1.{A}Done\"\n  to: \"{b}.v1.{B}s.Open{B}\"\n}};\n",
            A = cap(a),
            B = cap(b)
        );
    }
    src += "service Chain {\n\n";
    let first = names[0];
    src += &format!(
        "  rpc Open{c}({first}.v1.OpenRequest) returns ({first}.v1.OpenResponse) {{\n    option (conform.method).forward = \"{first}.v1.{c}s.Open{c}\";\n  }}\n",
        c = cap(first)
    );
    for n in names {
        src += &format!(
            "  rpc Finish{c}({n}.v1.FinishRequest) returns ({n}.v1.FinishResponse) {{\n    option (conform.method).forward = \"{n}.v1.{c}s.Finish{c}\";\n  }}\n",
            c = cap(n)
        );
    }
    src += "  // MORE_RPCS\n}\n";
    let last = names[k - 1];
    src += &format!(
        "message LastDone {{\n  option (conform.message).from = \"{last}.v1.{}Done\";\n  string {last}_id = 1;\n}}\n",
        cap(last)
    );
    out.push(("chain.proto".into(), src));
    out
}

fn flux_channel<'a>(f: &'a FluxReport, part: &str) -> &'a ChannelFluxReport {
    f.channels
        .iter()
        .find(|c| c.channel.contains(part))
        .unwrap_or_else(|| panic!("no channel {part} in {:#?}", f.channels))
}

fn sound_channel<'a>(s: &'a [ChannelSoundness], part: &str) -> &'a ChannelSoundness {
    s.iter()
        .find(|c| c.channel.contains(part))
        .unwrap_or_else(|| panic!("no channel {part} in {s:#?}"))
}

fn uncovered(f: &FluxReport, action: &str) -> UncoveredKind {
    f.uncovered_actions
        .iter()
        .find(|u| u.action == action)
        .unwrap_or_else(|| panic!("{action} is covered or unknown: {f:#?}"))
        .classification
}

#[test]
fn the_shop_is_balanced() {
    let ir = ir_of("shop", &files(&SHOP));
    let f = flux_report(&ir).unwrap();
    assert!(f.ok, "{f:#?}");
    assert_eq!(f.channels.len(), 2);
    for c in &f.channels {
        assert_eq!(c.status, ChannelFluxStatus::Balanced, "{c:#?}");
    }
    let c = flux_channel(&f, "OrderPlaced->");
    assert_eq!(c.producers, ["Orders.Place"]);
    assert_eq!(c.consumers, ["Shipments.Schedule"]);
    assert_eq!(c.source_leaves, ["orders.v1"]);
    assert_eq!(c.target_leaf, "shipments.v1");
    // Orders are only created and never come back: nothing is on a cycle, and every action is
    // at the edge of a lifecycle.
    assert!(f.covered_actions.is_empty());
    assert!(f
        .uncovered_actions
        .iter()
        .all(|u| u.classification == UncoveredKind::LifecycleBoundary));
    let f = flux_report(&ir_of(
        "sales",
        &files(&[
            ("sales.proto", SALES),
            ("stock.proto", STOCK),
            ("shop.proto", SALES_SHOP),
        ]),
    ))
    .unwrap();
    assert!(f.ok, "{f:#?}");
    assert_eq!(f.channels.len(), 2);
}

#[test]
fn a_channel_whose_receiver_can_never_fire_accumulates() {
    let ir = ir_of("desk", &refs_dag());
    let f = flux_report(&ir).unwrap();
    assert!(f.ok, "{f:#?}");
    let ir = ir_of("desk-held", &edited(&refs_dag(), &ship_from_nowhere()));
    let f = flux_report(&ir).unwrap();
    assert!(!f.ok);
    let c = flux_channel(&f, "ShipmentSent->Orders.Ship");
    assert_eq!(c.status, ChannelFluxStatus::Accumulating, "{c:#?}");
    assert!(c.detail.contains("OrderHeld"), "{}", c.detail);
    assert_eq!(uncovered(&f, "Orders.Ship"), UncoveredKind::NeverFires);
    assert_eq!(
        uncovered(&f, "Shipments.Dispatch"),
        UncoveredKind::StructuralLeak
    );
    assert_eq!(
        uncovered(&f, "Orders.Place"),
        UncoveredKind::LifecycleBoundary
    );
}

#[test]
fn a_channel_that_no_sender_feeds_is_unreachable() {
    let ir = ir_of(
        "chain-starved",
        &edited(
            &chain(2),
            &[
                ("alpha.proto", "// MORE_STATES", "HELD = 3;"),
                (
                    "alpha.proto",
                    r#"input: "Alpha.OPEN"#,
                    r#"input: "Alpha.HELD"#,
                ),
            ],
        ),
    );
    let f = flux_report(&ir).unwrap();
    assert!(!f.ok);
    let c = flux_channel(&f, "AlphaDone->Bravos.OpenBravo");
    assert_eq!(c.status, ChannelFluxStatus::Unreachable, "{c:#?}");
    assert_eq!(
        uncovered(&f, "Alphas.FinishAlpha"),
        UncoveredKind::NeverFires
    );
    assert!(flux_report(&ir_of("chain2", &chain(2))).unwrap().ok);
}

#[test]
fn a_cycle_through_two_leaves_is_covered_by_a_transition_invariant() {
    let ir = ir_of(
        "loans",
        &files(&[
            ("vault.proto", VAULT),
            ("bank.proto", BANK),
            ("loans.proto", LOANS),
        ]),
    );
    let f = flux_report(&ir).unwrap();
    let mut covered = f.covered_actions.clone();
    covered.sort();
    assert_eq!(
        covered,
        ["Coins.Lend", "Coins.Return", "Loans.Borrow", "Loans.Repay"]
    );
    assert!(f.uncovered_actions.is_empty());
    // Nothing creates a coin or a loan, so no channel can ever be used.
    for c in &f.channels {
        assert_eq!(c.status, ChannelFluxStatus::Unreachable, "{c:#?}");
    }
}

#[test]
fn a_dag_of_leaves_is_sound() {
    let s = compositional_soundness(&ir_of("shop", &files(&SHOP))).unwrap();
    assert!(s.ok, "{s:#?}");
    let TopologyKind::AcyclicDag { order } = &s.topology else {
        panic!("{:?}", s.topology)
    };
    let at = |p: &str| order.iter().position(|x| x == p).unwrap();
    assert!(at("orders.v1") < at("shipments.v1"));
    assert!(at("shipments.v1") < at("billing.v1"));
    assert!(s.leaves.iter().all(|l| l.ok));
    let s = compositional_soundness(&ir_of("desk", &refs_dag())).unwrap();
    assert!(s.ok, "{s:#?}");
    let c = sound_channel(&s.channels, "ShipmentSent->Orders.Ship");
    assert_eq!(c.references, ["Order"]);
    assert_eq!(c.target_leaf, "orders.v1");
}

fn parked() -> Files {
    edited(
        &chain(2),
        &[
            ("bravo.proto", "// MORE_STATES", "PARKED = 3;"),
            (
                "bravo.proto",
                "// MORE_RPCS",
                r#"rpc Park(ParkRequest) returns (ParkResponse) {
    option (conform.method).action = { input: "Bravo.OPEN" output: "Bravo.PARKED" };
  }"#,
            ),
            (
                "bravo.proto",
                "// MORE_MESSAGES",
                "message ParkRequest {\n  string bravo_id = 1;\n}\nmessage ParkResponse {}",
            ),
            (
                "chain.proto",
                "// MORE_RPCS",
                r#"rpc ParkBravo(bravo.v1.ParkRequest) returns (bravo.v1.ParkResponse) {
    option (conform.method).forward = "bravo.v1.Bravos.Park";
  }"#,
            ),
        ],
    )
}

#[test]
fn a_state_with_no_way_to_end_is_unsound() {
    let model = parked();
    let s = compositional_soundness(&ir_of("chain-parked", &model)).unwrap();
    assert!(!s.ok);
    let bravo = s.leaves.iter().find(|l| l.leaf == "bravo.v1").unwrap();
    assert_eq!(bravo.stuck_states, ["Bravo.parked"]);
    assert!(bravo.unreachable_states.is_empty() && bravo.dead_actions.is_empty());
    assert!(s.leaves.iter().find(|l| l.leaf == "alpha.v1").unwrap().ok);
    assert!(s.channels.iter().all(|c| c.ok), "{:#?}", s.channels);
    assert!(
        compositional_soundness(&ir_of("chain2", &chain(2)))
            .unwrap()
            .ok
    );
}

#[test]
fn a_receiver_that_can_never_fire_is_unsound() {
    let ir = ir_of("desk-held", &edited(&refs_dag(), &ship_from_nowhere()));
    let s = compositional_soundness(&ir).unwrap();
    assert!(!s.ok);
    let orders = s.leaves.iter().find(|l| l.leaf == "orders.v1").unwrap();
    assert_eq!(orders.dead_actions, ["Orders.Ship"]);
    assert_eq!(orders.unreachable_states, ["Order.shipped", "Order.held"]);
    assert_eq!(orders.stuck_states, ["Order.placed"]);
    let c = sound_channel(&s.channels, "ShipmentSent->Orders.Ship");
    assert!(c.producer_reachable && !c.consumer_reachable, "{c:#?}");
    assert_eq!(c.unmarked_siphon, ["OrderHeld"]);
    assert!(!c.ok);
}

#[test]
fn an_id_from_a_leaf_that_is_not_upstream_breaks_the_channel() {
    let s = compositional_soundness(&ir_of("ledger", &ledger())).unwrap();
    assert!(!s.ok);
    let c = sound_channel(&s.channels, "ShipmentSent->Invoices.Raise");
    assert_eq!(c.references, ["Order"]);
    assert!(!c.ok);
    assert!(
        c.issues
            .iter()
            .any(|i| i.contains("owned by leaf orders.v1")
                && i.contains("not upstream of leaf invoices.v1")),
        "{:#?}",
        c.issues
    );
    let s = compositional_soundness(&ir_of("ledger-wired", &ledger_wired())).unwrap();
    assert!(s.ok, "{s:#?}");
    let TopologyKind::AcyclicDag { order } = &s.topology else {
        panic!("{:?}", s.topology)
    };
    assert_eq!(order, &["orders.v1", "shipments.v1", "invoices.v1"]);
}

#[test]
fn a_request_reply_cycle_is_sound() {
    let ir = ir_of("refs", &refs_cyclic());
    let s = compositional_soundness(&ir).unwrap();
    assert!(s.ok, "{s:#?}");
    assert_eq!(
        s.topology,
        TopologyKind::Cyclic {
            cycles: vec![vec!["orders.v1".to_string(), "shipments.v1".to_string()]]
        }
    );
    assert!(flux_report(&ir).unwrap().ok);
    let ir = ir_of("refs-held", &edited(&refs_cyclic(), &ship_from_nowhere()));
    let s = compositional_soundness(&ir).unwrap();
    let c = sound_channel(&s.channels, "ShipmentSent->Orders.Ship");
    assert_eq!(c.unmarked_siphon, ["OrderHeld"]);
    assert!(!s.ok && !c.ok, "{s:#?}");
}

#[test]
fn a_state_that_nothing_leads_to_is_no_fault_in_a_cycle() {
    let old = edited(
        &refs_cyclic(),
        &[
            (
                "orders.proto",
                "SHIPPED = 2 [(conform.state).terminal = true];",
                "SHIPPED = 2 [(conform.state).terminal = true];\n    OLD = 3;",
            ),
            (
                "orders.proto",
                r#"input: "Order.PLACED""#,
                r#"input: "Order.PLACED | Order.OLD""#,
            ),
        ],
    );
    let s = compositional_soundness(&ir_of("refs-old", &old)).unwrap();
    assert!(s.ok, "{s:#?}");
    assert_eq!(s.leaves[0].unreachable_states, ["Order.old"]);
}

#[test]
fn a_chain_of_eight_leaves() {
    let ir = ir_of("chain8", &chain(8));
    let start = std::time::Instant::now();
    let s = compositional_soundness(&ir).unwrap();
    let f = flux_report(&ir).unwrap();
    let took = start.elapsed();
    assert!(s.ok, "{s:#?}");
    assert!(f.ok, "{f:#?}");
    let TopologyKind::AcyclicDag { order } = &s.topology else {
        panic!("{:?}", s.topology)
    };
    let want: Vec<String> = NAMES.iter().map(|n| format!("{n}.v1")).collect();
    assert_eq!(order, &want);
    assert_eq!(s.channels.len(), 7);
    assert!(took.as_secs() < 30, "took {took:?}");
    let up_to = |states: usize| {
        let limits = SearchLimits {
            states,
            ..SearchLimits::default()
        };
        let found = search(&ir, &limits).unwrap();
        (
            found.complete,
            compositional::compositional_soundness(&ir, &found).unwrap(),
        )
    };
    let (complete, s) = up_to(100);
    assert!(complete && s.ok && s.undecided.is_empty(), "{s:#?}");
    let (complete, s) = up_to(5);
    assert!(!complete);
    assert_eq!(s.issues, Vec::<String>::new());
    let limit = |u: &String| u.contains("stopped at its limit");
    assert!(
        !s.undecided.is_empty() && s.undecided.iter().all(limit),
        "{s:#?}"
    );
}

#[test]
fn a_state_that_nothing_leads_to_is_named() {
    let model = edited(&chain(2), &[("bravo.proto", "// MORE_STATES", "LOST = 3;")]);
    let lost = compositional_soundness(&ir_of("chain-lost", &model)).unwrap();
    assert!(lost.ok, "{lost:#?}");
    assert_eq!(lost.leaves[1].unreachable_states, ["Bravo.lost"]);
}
