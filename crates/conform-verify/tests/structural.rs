//! Structural analysis against the examples of Reisig, *Understanding Petri Nets* (2013), then random nets, then the
//! skeleton of a real model.
#![allow(clippy::needless_range_loop)]

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_verify::structural::{Net, NotDecided};
use proto::analyze_src;

/// A net from `(transition, places it takes from, places it puts on)`; a repeated name is weight 2.
fn net(places: &[&str], ts: &[(&str, &[&str], &[&str])], m0: &[&str]) -> Net {
    let at = |p: &str| {
        places
            .iter()
            .position(|x| *x == p)
            .unwrap_or_else(|| panic!("no place {p}"))
    };
    let mut n = Net {
        places: places.iter().map(|p| p.to_string()).collect(),
        transitions: ts.iter().map(|t| t.0.to_string()).collect(),
        pre: vec![vec![0; ts.len()]; places.len()],
        post: vec![vec![0; ts.len()]; places.len()],
        m0: vec![0; places.len()],
        transition_actions: vec![],
        left_out: vec![],
    };
    for (j, (_, from, to)) in ts.iter().enumerate() {
        from.iter().for_each(|p| n.pre[at(p)][j] += 1);
        to.iter().for_each(|p| n.post[at(p)][j] += 1);
    }
    m0.iter().for_each(|p| n.m0[at(p)] += 1);
    n
}

fn sorted(mut v: Vec<Vec<i128>>) -> Vec<Vec<i128>> {
    v.sort();
    v
}

// The mutual exclusion net, Fig. 3.2 (p.113): A, B, C and E, F, G are the two processes' idle,
// waiting and critical places, D the lock.
fn mutex() -> Net {
    net(
        &["A", "B", "C", "D", "E", "F", "G"],
        &[
            ("a", &["A"], &["B"]),
            ("b", &["B", "D"], &["C"]),
            ("c", &["C"], &["A", "D"]),
            ("d", &["E"], &["F"]),
            ("e", &["F", "D"], &["G"]),
            ("f", &["G"], &["E", "D"]),
        ],
        &["A", "D", "E"],
    )
}

#[test]
fn mutex_invariants() {
    let n = mutex();
    assert_eq!(
        sorted(n.transition_invariants().unwrap()),
        [vec![0, 0, 0, 1, 1, 1], vec![1, 1, 1, 0, 0, 0]]
    );
}

// Fig. 9.3 (p.99) as the text describes it: {A,B,C,D} is a cotrap (siphon) that holds no trap,
// and tokens can pile up in E.
fn siphon_without_trap() -> Net {
    net(
        &["A", "B", "C", "D", "E"],
        &[
            ("a", &["A"], &["B"]),
            ("b", &["B"], &["C"]),
            ("c", &["C"], &["D"]),
            ("d", &["D"], &["A"]),
            ("s", &["D"], &["E"]),
        ],
        &["A"],
    )
}

#[test]
fn the_minimal_siphon_is_found() {
    let n = siphon_without_trap();
    assert_eq!(
        n.minimal_siphons(&[0, 1, 2, 3, 4], 1000).unwrap(),
        [vec![0, 1, 2, 3]]
    );
}

#[test]
fn a_search_past_its_cap_is_not_decided() {
    let n = siphon_without_trap();
    assert!(matches!(
        n.minimal_siphons(&[0, 1, 2, 3, 4], 1),
        Err(NotDecided(_))
    ));
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn random_net(r: &mut Rng) -> Net {
    let (np, nt) = (2 + r.below(4) as usize, 2 + r.below(4) as usize);
    let entries = |r: &mut Rng| -> Vec<Vec<i64>> {
        (0..np)
            .map(|_| {
                (0..nt)
                    .map(|_| [0, 0, 0, 1, 1, 2][r.below(6) as usize])
                    .collect()
            })
            .collect()
    };
    Net {
        places: (0..np).map(|p| format!("p{p}")).collect(),
        transitions: (0..nt).map(|t| format!("t{t}")).collect(),
        pre: entries(r),
        post: entries(r),
        m0: (0..np).map(|_| r.below(4) as i64).collect(),
        transition_actions: vec![],
        left_out: vec![],
    }
}

#[test]
fn invariants_hold_on_random_nets() {
    let mut r = Rng(0x9e3779b97f4a7c15);
    for _ in 0..300 {
        let n = random_net(&mut r);
        let inc = n.incidence();
        let (nt, np) = (n.transitions.len(), n.places.len());
        for x in n.transition_invariants().unwrap() {
            assert!(x.iter().all(|&v| v >= 0) && x.iter().any(|&v| v > 0));
            for p in 0..np {
                assert_eq!((0..nt).map(|t| inc[p][t] * x[t]).sum::<i128>(), 0, "{n:?}");
            }
        }
    }
}

#[test]
fn skeleton_of_a_real_model() {
    let ir = analyze_src(include_str!(
        "../../conform-proto/tests/fixtures/examples/jobs.proto"
    ))
    .ir
    .expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty());
    let place = |name: &str| n.places.iter().position(|p| p == name).unwrap();
    let action = |name: &str| {
        n.transitions
            .iter()
            .position(|t| t == name)
            .unwrap_or_else(|| panic!("{name} in {:?}", n.transitions))
    };
    let inc = n.incidence();
    let claim = action("JobCommands.ClaimJob");
    assert_eq!(inc[place("JobRunning")][claim], 1);
    assert_eq!(inc[place("WorkerBusy")][claim], 1);
    assert_eq!(inc[place("WorkerAvailable")][claim], -1);
    assert!(n.transition_invariants().unwrap().is_empty());
}

#[test]
fn skeleton_of_the_composed_shop_takes_from_its_channel() {
    let files = [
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
    let (ds, cel) = proto::compile_srcs("shop", &files);
    let analysis = conform_proto::front::analyze(&ds, &cel);
    for d in &analysis.diagnostics {
        println!("DIAG: {d:?}");
    }
    let ir = analysis.ir.expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty());
    let channel = n
        .places
        .iter()
        .position(|p| p.contains("->"))
        .expect("channel place");
    let schedule = n
        .transitions
        .iter()
        .position(|t| t == "Shipments.Schedule")
        .unwrap();
    let inc = n.incidence();
    assert_eq!(inc[channel][schedule], -1);
}

#[test]
fn on_leave_by_timeout_cycle_and_farkas_t_invariants() {
    let files = [(
        "timeout_cycle.proto",
        r#"
syntax = "proto3";
package timeout_cycle;
import "conform/options.proto";

message Cycle {
  enum State {
      UNSPECIFIED = 0;
      IDLE = 1;
      SETTLING = 2;
      CLEANING = 3;
  }
    State state = 1;
}

service CycleService {
    rpc StartClean (CycleRequest) returns (CycleDone) {
        option (conform.method).action = { input: "Cycle.SETTLING" output: "Cycle.CLEANING" };
    }
    rpc FinishClean (CycleRequest) returns (CycleDone) {
        option (conform.method).action = { input: "Cycle.CLEANING" output: "Cycle.SETTLING" };
    }
    rpc Remind (CycleRequest) returns (CycleDone) {
        option (conform.method).action = { input: "Cycle.SETTLING" output: "Cycle.SETTLING" };
    }
}
message CycleRequest { string cycle_id = 1; }
message CycleDone {}
"#,
    )];
    let (ds, cel) = proto::compile_srcs("timeout_cycle", &files);
    let analysis = conform_proto::front::analyze(&ds, &cel);
    for d in &analysis.diagnostics {
        println!("DIAG: {d:?}");
    }
    let ir = analysis.ir.expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty());

    let start_idx = n
        .transitions
        .iter()
        .position(|t| t == "CycleService.StartClean")
        .expect("StartClean");
    let finish_idx = n
        .transitions
        .iter()
        .position(|t| t == "CycleService.FinishClean")
        .expect("FinishClean");
    let remind_idx = n
        .transitions
        .iter()
        .position(|t| t == "CycleService.Remind")
        .expect("Remind");

    let inc = n.incidence();
    for (t_idx, name) in n.transitions.iter().enumerate() {
        if name == "CycleService.Remind" {
            for row in &inc {
                assert_eq!(
                    row[t_idx], 0,
                    "Remind should be a self-loop with 0 incidence"
                );
            }
        }
    }

    let t_invs = n.transition_invariants().unwrap();
    assert!(!t_invs.is_empty());
    assert!(t_invs.iter().any(|v| v[remind_idx] > 0));
    assert!(t_invs.iter().any(|v| v[start_idx] > 0 && v[finish_idx] > 0));
}

#[test]
fn a_timeout_action_moves_its_state_and_its_message_in_the_net() {
    let files = vec![
        (
            "orders.proto",
            r#"
syntax = "proto3";
package orders;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";

message Order {
  enum State {
      UNSPECIFIED = 0;
      PLACED = 1 [(conform.state) = {
      leave_by: "this.placed_at + duration('60s')"
      on_leave_by: "Orders.Expire"
    }];
      EXPIRED = 2 [(conform.state).terminal = true];
  }
    State state = 1;
    google.protobuf.Timestamp placed_at = 2;
}

message OrderExpired {
    string order_id = 1;
}

service Orders {
    rpc Place (PlaceRequest) returns (PlaceResponse) {
        option (conform.method).action = {
          output: "Order.PLACED"
          set: { field: "order.placed_at" to: "event.time" }
        };
    }
    rpc Expire (ExpireRequest) returns (ExpireResponse) {
        option (conform.method).action = {
          input: "Order.PLACED"
          output: "Order.EXPIRED"
          emit: "orders.OrderExpired{order_id: request.order_id}"
        };
    }
}
message PlaceRequest { string order_id = 1; }
message PlaceResponse {}
message ExpireRequest { string order_id = 1; }
message ExpireResponse {}
"#,
        ),
        (
            "billing.proto",
            r#"
syntax = "proto3";
package billing;
import "conform/options.proto";

message BillingRecord {
  enum State {
      UNSPECIFIED = 0;
      VOIDED = 1 [(conform.state).terminal = true];
  }
    State state = 1;
}

service Billing {
    rpc Void (VoidRequest) returns (VoidResponse) {
        option (conform.method).action = { output: "BillingRecord.VOIDED(billing)" };
    }
}
message VoidRequest {}
message VoidResponse { string billing_id = 1; }
"#,
        ),
        (
            "shop.proto",
            r#"
syntax = "proto3";
package shop;
import "conform/options.proto";
import "orders.proto";
import "billing.proto";

option (conform.file).channel = {
  from: "orders.OrderExpired"
  to: "billing.Billing.Void"
};

service Shop {
    rpc Place (orders.PlaceRequest) returns (orders.PlaceResponse) {
        option (conform.method).forward = "orders.Orders.Place";
    }
}
"#,
        ),
    ];
    let (ds, cel) = proto::compile_srcs("shop", &files);
    let ir = conform_proto::front::analyze(&ds, &cel)
        .ir
        .expect("compiles");

    let orders_mod = ir
        .modules
        .iter()
        .position(|m| m.package == "orders")
        .unwrap();
    let sub = ir.subtree(orders_mod);
    let sub_net = Net::from_ir(&sub).unwrap();
    assert!(sub_net.transitions.iter().any(|t| t == "Orders.Expire"));

    let n = Net::from_ir(&ir).unwrap();
    let expire_idx = n
        .transitions
        .iter()
        .position(|t| t == "Orders.Expire")
        .unwrap();
    let placed_idx = n
        .places
        .iter()
        .position(|p| p == "OrderPlaced")
        .expect("placed place");
    let expired_idx = n
        .places
        .iter()
        .position(|p| p == "OrderExpired")
        .expect("expired place");
    let channel_idx = n
        .places
        .iter()
        .position(|p| p.contains("OrderExpired->"))
        .expect("channel place");

    let inc = n.incidence();
    assert_eq!(inc[placed_idx][expire_idx], -1);
    assert_eq!(inc[expired_idx][expire_idx], 1);
    assert_eq!(inc[channel_idx][expire_idx], 1);
}

#[test]
fn multi_origin_cancel_keeps_all_places_and_unfolds() {
    let src = r#"
syntax = "proto3";
package m;
import "conform/options.proto";

message X {
  enum State {
      UNSPECIFIED = 0;
      NEW = 1;
      IN_PROGRESS = 2;
      CLOSING = 3;
      COMPLETE = 4 [(conform.state).terminal = true];
      CANCELED = 5 [(conform.state).terminal = true];
  }
    State state = 1;
}

service Svc {
    rpc Create (XId) returns (Empty) {
        option (conform.method).action = { output: "X.NEW" };
    }
    rpc Start (XId) returns (Empty) {
        option (conform.method).action = { input: "X.NEW" output: "X.IN_PROGRESS" };
    }
    rpc BeginClose (XId) returns (Empty) {
        option (conform.method).action = { input: "X.IN_PROGRESS" output: "X.CLOSING" };
    }
    rpc Complete (XId) returns (Empty) {
        option (conform.method).action = { input: "X.CLOSING" output: "X.COMPLETE" };
    }
    rpc Cancel (XId) returns (Empty) {
        option (conform.method).action = { input: "X.NEW | X.IN_PROGRESS" output: "X.CANCELED" };
    }
}
message XId { string x_id = 1; }
message Empty {}
"#;
    let ir = analyze_src(src).ir.expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty(), "left_out: {:?}", n.left_out);
    assert_eq!(
        n.places,
        ["XNew", "XInProgress", "XClosing", "XComplete", "XCanceled"]
    );

    let place = |name: &str| n.places.iter().position(|p| p == name).unwrap();
    let trans = |name: &str| {
        n.transitions
            .iter()
            .position(|t| t == name)
            .unwrap_or_else(|| panic!("{name} in {:?}", n.transitions))
    };
    let cancel_new = trans("Svc.Cancel@new");
    let cancel_ip = trans("Svc.Cancel@in_progress");
    assert_eq!(n.action_of(cancel_new), "Svc.Cancel");
    assert_eq!(n.action_of(cancel_ip), "Svc.Cancel");

    let inc = n.incidence();
    assert_eq!(inc[place("XNew")][cancel_new], -1);
    assert_eq!(inc[place("XCanceled")][cancel_new], 1);
    assert_eq!(inc[place("XInProgress")][cancel_new], 0);

    assert_eq!(inc[place("XInProgress")][cancel_ip], -1);
    assert_eq!(inc[place("XCanceled")][cancel_ip], 1);
    assert_eq!(inc[place("XNew")][cancel_ip], 0);

    assert!(n.transition_invariants().unwrap().is_empty());
}

#[test]
fn multi_origin_action_mapping() {
    let src = r#"
syntax = "proto3";
package m;
import "conform/options.proto";

message X {
  enum State {
      UNSPECIFIED = 0;
      NEW = 1;
      IN_PROGRESS = 2;
      CLOSING = 3;
      COMPLETE = 4 [(conform.state).terminal = true];
      CANCELED = 5;
  }
    State state = 1;
}

message Worker {
  enum State {
      UNSPECIFIED = 0;
      AVAILABLE = 1;
      BUSY = 2;
  }
    State state = 1;
}

service Svc {
    rpc Create (XReq) returns (Empty) {
        option (conform.method).action = { output: "X.NEW" };
    }
    rpc CreateWorker (WReq) returns (Empty) {
        option (conform.method).action = { output: "Worker.AVAILABLE(w)" };
    }
    rpc Start (XWReq) returns (Empty) {
        option (conform.method).action = {
          input: ["X.NEW", "Worker.AVAILABLE(w)"]
          output: ["X.IN_PROGRESS", "Worker.BUSY(w)"]
        };
    }
    rpc BeginClose (XWReq) returns (Empty) {
        option (conform.method).action = {
          input: ["X.IN_PROGRESS", "Worker.BUSY(w)"]
          output: ["X.CLOSING", "Worker.AVAILABLE(w)"]
        };
    }
    rpc Complete (XReq) returns (Empty) {
        option (conform.method).action = { input: "X.CLOSING" output: "X.COMPLETE" };
    }
    rpc Cancel (XReq) returns (Empty) {
        option (conform.method).action = { input: "X.NEW | X.IN_PROGRESS" output: "X.CANCELED" };
    }
    rpc Reopen (XReq) returns (Empty) {
        option (conform.method).action = { input: "X.CANCELED" output: "X.NEW" };
    }
}
message XReq { string x_id = 1; }
message WReq { string w_id = 1; }
message XWReq { string x_id = 1; string w_id = 2; }
message Empty {}
"#;
    let ir = analyze_src(src).ir.expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty(), "left_out: {:?}", n.left_out);
    for p in ["XNew", "XInProgress", "XClosing", "XComplete", "XCanceled"] {
        assert!(n.places.iter().any(|q| q == p), "missing {p}");
    }

    let invs = n.transition_invariants().unwrap();
    let folded: Vec<Vec<(&str, i128)>> = invs.iter().map(|v| n.fold_to_actions(v)).collect();
    assert!(
        folded.contains(&vec![("Svc.Cancel", 1), ("Svc.Reopen", 1)]),
        "expected Cancel+Reopen invariant in {folded:?}"
    );
}

#[test]
fn multi_origin_cross_product_and_cap() {
    let src = r#"
syntax = "proto3";
package m;
import "conform/options.proto";

message X {
  enum State {
      UNSPECIFIED = 0;
      NEW = 1;
      IN_PROGRESS = 2;
      CLOSING = 3;
      COMPLETE = 4 [(conform.state).terminal = true];
  }
    State state = 1;
}

service Svc {
    rpc Create (XReq) returns (Empty) {
        option (conform.method).action = { output: "X.NEW" };
    }
    rpc Pair (PairReq) returns (Empty) {
        option (conform.method).action = {
          input: ["X.NEW(a) | X.IN_PROGRESS(a)", "X.NEW(b) | X.IN_PROGRESS(b) | X.CLOSING(b)"]
          output: ["X.CLOSING(a)", "X.COMPLETE(b)"]
        };
    }
}
message XReq { string x_id = 1; }
message PairReq { string a_id = 1; string b_id = 2; }
message Empty {}
"#;
    let ir = analyze_src(src).ir.expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    assert!(n.left_out.is_empty());

    let pair_ts: Vec<&str> = n
        .transitions
        .iter()
        .enumerate()
        .filter(|&(t, _)| n.action_of(t) == "Svc.Pair")
        .map(|(_, name)| name.as_str())
        .collect();
    assert_eq!(
        pair_ts,
        [
            "Svc.Pair@new,new",
            "Svc.Pair@new,in_progress",
            "Svc.Pair@new,closing",
            "Svc.Pair@in_progress,new",
            "Svc.Pair@in_progress,in_progress",
            "Svc.Pair@in_progress,closing",
        ]
    );

    let x_new = n.places.iter().position(|p| p == "XNew").unwrap();
    let both_new = n
        .transitions
        .iter()
        .position(|t| t == "Svc.Pair@new,new")
        .unwrap();
    assert_eq!(n.pre[x_new][both_new], 2);

    assert!(Net::from_ir_with_cap(&ir, 5).is_err());

    let mut big = ir.clone();
    let pair = big
        .actions
        .iter_mut()
        .find(|a| a.name == "Svc.Pair")
        .unwrap();
    let four_origins = pair.arc_variables[1].clone();
    let mut big_arc = four_origins.clone();
    big_arc.inputs = vec![0, 1, 2, 3];
    pair.arc_variables = vec![big_arc; 7]; // 4^7 = 16_384 > MAX_UNFOLDED_TRANSITIONS
    assert!(Net::from_ir(&big).is_err());
}

#[test]
fn composed_channels_attach_to_unfolded_transitions() {
    let files = [
        (
            "left.proto",
            r#"
syntax = "proto3";
package left;
import "conform/options.proto";
message L {
  enum State { UNSPECIFIED = 0; A = 1; B = 2; C = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Done { string r_id = 1 [(conform.field).reference = "right.R"]; }
service Left {
    rpc Mk (Req) returns (Empty) { option (conform.method).action = { output: "L.A" }; }
    rpc Step (Req) returns (Empty) { option (conform.method).action = { input: "L.A" output: "L.B" }; }
    rpc Finish (Req) returns (Empty) {
        option (conform.method).action = {
          input: "L.A | L.B"
          output: "L.C"
          emit: "left.Done{r_id: request.r_id}"
        };
    }
}
message Req { string l_id = 1; string r_id = 2 [(conform.field).reference = "right.R"]; }
message Empty {}
"#,
        ),
        (
            "right.proto",
            r#"
syntax = "proto3";
package right;
import "conform/options.proto";
message R {
  enum State { UNSPECIFIED = 0; A = 1; B = 2; C = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
service Right {
    rpc MkR (Req) returns (Empty) { option (conform.method).action = { output: "R.A" }; }
    rpc StepR (Req) returns (Empty) { option (conform.method).action = { input: "R.A" output: "R.B" }; }
    rpc Close (Req) returns (Empty) {
        option (conform.method).action = { input: "R.A | R.B" output: "R.C" };
    }
}
message Req { string r_id = 1; }
message Empty {}
"#,
        ),
        (
            "top.proto",
            r#"
syntax = "proto3";
package top;
import "conform/options.proto";
import "left.proto";
import "right.proto";
option (conform.file).channel = {
  from: "left.Done"
  to: "right.Right.Close"
};
service Top {
    rpc MkL (left.Req) returns (left.Empty) { option (conform.method).forward = "left.Left.Mk"; }
    rpc MkR (right.Req) returns (right.Empty) { option (conform.method).forward = "right.Right.MkR"; }
}
"#,
        ),
    ];
    let (ds, cel) = proto::compile_srcs("composed_unfold", &files);
    let ir = conform_proto::front::analyze(&ds, &cel)
        .ir
        .expect("compiles");
    let n = Net::from_ir(&ir).unwrap();
    let column = |rows: &[Vec<i64>], transition: &str| -> Vec<(&str, i64)> {
        let t = n.transitions.iter().position(|t| t == transition).unwrap();
        n.places
            .iter()
            .zip(rows)
            .filter(|(_, row)| row[t] != 0)
            .map(|(p, row)| (p.as_str(), row[t]))
            .collect()
    };
    let channel = "top/Done->Right.Close";
    for (state, sender, receiver) in [
        ("A", "Left.Finish@a", "Right.Close@a"),
        ("B", "Left.Finish@b", "Right.Close@b"),
    ] {
        let (l, r) = (format!("L{state}"), format!("R{state}"));
        assert_eq!(column(&n.pre, sender), [(l.as_str(), 1)]);
        assert_eq!(column(&n.post, sender), [("LC", 1), (channel, 1)]);
        assert_eq!(column(&n.pre, receiver), [(r.as_str(), 1), (channel, 1)]);
        assert_eq!(column(&n.post, receiver), [("RC", 1)]);
    }
}
