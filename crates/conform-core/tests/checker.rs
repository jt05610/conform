//! G1: checker tests over invented domains (Ticket/Agent, Widget/Gadget) and the order net.

#![allow(clippy::result_large_err)] // `Violation` is the frozen G0 contract type

mod common;

use common::*;
use conform_core::checker::*;
use conform_core::contracts::*;

fn fire(
    c: &Checker,
    st: &mut ExecutionState,
    t: &str,
    pairs: &[(&str, &[&str])],
) -> Result<Event, Violation> {
    c.fire(st, t, &bind(pairs), &EventMeta::default())
}

fn ok(c: &Checker, st: &mut ExecutionState, t: &str, pairs: &[(&str, &[&str])]) {
    if let Err(v) = fire(c, st, t, pairs) {
        panic!("{t} should fire: {v:?}");
    }
}

fn kind(r: Result<Event, Violation>) -> String {
    r.expect_err("expected violation").kind
}

fn holds(st: &ExecutionState, place: &str, id: &str) -> bool {
    st.marking[place].contains(id)
}

#[test]
fn independent_creation_and_synchronization() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(&c, &mut st, "Staff", &[("agent", &["a1"])]);
    ok(&c, &mut st, "Open", &[("ticket", &["k1"])]);
    assert!(holds(&st, "AIdle", "a1") && holds(&st, "TOpen", "k1"));
    assert_eq!(
        kind(fire(
            &c,
            &mut st,
            "Assign",
            &[("ticket", &["k1"]), ("agent", &["zz"])]
        )),
        "unknown_object"
    );
    ok(
        &c,
        &mut st,
        "Assign",
        &[("ticket", &["k1"]), ("agent", &["a1"])],
    );
    assert!(holds(&st, "TActive", "k1") && holds(&st, "ABusy", "a1"));
    assert!(!holds(&st, "TOpen", "k1") && !holds(&st, "AIdle", "a1"));
    ok(&c, &mut st, "Open", &[("ticket", &["k2"])]);
    let r = fire(
        &c,
        &mut st,
        "Assign",
        &[("ticket", &["k2"]), ("agent", &["a1"])],
    );
    let v = r.unwrap_err();
    assert_eq!(v.kind, "missing_token");
}

#[test]
fn agent_is_reused_across_firings_and_run_completes() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(&c, &mut st, "Staff", &[("agent", &["a1"])]);
    for k in ["k1", "k2", "k3"] {
        ok(&c, &mut st, "Open", &[("ticket", &[k])]);
        ok(
            &c,
            &mut st,
            "Assign",
            &[("ticket", &[k]), ("agent", &["a1"])],
        );
        assert!(
            c.check_completion(&st).len() == 1,
            "agent busy and ticket active: incomplete"
        );
        ok(
            &c,
            &mut st,
            "Resolve",
            &[("ticket", &[k]), ("agent", &["a1"])],
        );
    }
    assert!(holds(&st, "AIdle", "a1"));
    assert_eq!(
        c.check_completion(&st).len(),
        1,
        "an idle agent is not final"
    );
    ok(&c, &mut st, "Retire", &[("agent", &["a1"])]);
    assert!(
        c.check_completion(&st).is_empty(),
        "terminal tickets + retired agent"
    );
    assert_eq!(st.events.len(), 11);
}

#[test]
fn structural_and_identity_failures() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(&c, &mut st, "Staff", &[("agent", &["a1"])]);
    ok(&c, &mut st, "Open", &[("ticket", &["k1"])]);
    assert_eq!(kind(fire(&c, &mut st, "Nope", &[])), "unknown_transition");
    assert_eq!(
        kind(fire(&c, &mut st, "Assign", &[("ticket", &["k1"])])),
        "binding_names"
    );
    assert_eq!(
        kind(fire(&c, &mut st, "Open", &[("ticket", &["k8", "k9"])])),
        "binding_multiplicity"
    );
    assert_eq!(
        kind(fire(
            &c,
            &mut st,
            "Assign",
            &[("ticket", &["a1"]), ("agent", &["a1"])]
        )),
        "duplicate_binding"
    );
    ok(&c, &mut st, "Staff", &[("agent", &["a2"])]);
    assert_eq!(
        kind(fire(
            &c,
            &mut st,
            "Assign",
            &[("ticket", &["a2"]), ("agent", &["a1"])]
        )),
        "object_type"
    );
    assert_eq!(
        kind(fire(&c, &mut st, "Open", &[("ticket", &["a1"])])),
        "object_identity"
    );
}

#[test]
fn completion_edge_cases() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    assert!(c.check_completion(&c.initial_state()).is_empty());

    let mut st = c.initial_state();
    ok(&c, &mut st, "Open", &[("ticket", &["k1"])]);
    ok(&c, &mut st, "Fork", &[("ticket", &["k1"])]);
    assert!(holds(&st, "TDone", "k1") && holds(&st, "TActive", "k1"));
    let v = c.check_completion(&st);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].kind, "incomplete");
    assert_eq!(
        v[0].observed.as_ref().unwrap()["leftover"]["k1"],
        serde_json::json!(["TActive"])
    );

    let mut st = c.initial_state();
    ok(&c, &mut st, "Open", &[("ticket", &["k1"])]);
    ok(&c, &mut st, "Drop", &[("ticket", &["k1"])]);
    let v = c.check_completion(&st);
    assert_eq!(
        v[0].observed.as_ref().unwrap()["no_token"],
        serde_json::json!(["k1"])
    );

    let mut st = c.initial_state();
    ok(&c, &mut st, "Staff", &[("agent", &["a1"])]);
    ok(&c, &mut st, "Open", &[("ticket", &["k1"])]);
    ok(
        &c,
        &mut st,
        "Assign",
        &[("ticket", &["k1"]), ("agent", &["a1"])],
    );
    let v = c.check_completion(&st);
    let leftover = &v[0].observed.as_ref().unwrap()["leftover"];
    assert_eq!(leftover["a1"], serde_json::json!(["ABusy"]));
    assert_eq!(leftover["k1"], serde_json::json!(["TActive"]));
    let mut st = c.initial_state();
    ok(&c, &mut st, "Staff", &[("agent", &["a1"])]);
    assert_eq!(c.check_completion(&st).len(), 1);
    ok(&c, &mut st, "Retire", &[("agent", &["a1"])]);
    assert!(c.check_completion(&st).is_empty());
}

#[test]
fn replay_reports_event_level_failures() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    let good = vec![
        event(1, "Staff", &[("agent", &["a1"])]),
        event(2, "Open", &[("ticket", &["k1"])]),
        event(3, "Assign", &[("ticket", &["k1"]), ("agent", &["a1"])]),
        event(4, "Resolve", &[("ticket", &["k1"]), ("agent", &["a1"])]),
        event(5, "Retire", &[("agent", &["a1"])]),
    ];
    let opts = ReplayOptions {
        require_complete: true,
        ..Default::default()
    };
    let r = c.replay(&good, &opts);
    assert!(r.ok, "{:?}", r.violations);
    assert_eq!(r.replayed, 5);
    assert_eq!(r.state.events.len(), 5);

    let k = |mut evs: Vec<Event>, f: &dyn Fn(&mut Vec<Event>)| {
        f(&mut evs);
        c.replay(&evs, &ReplayOptions::default())
            .violations
            .first()
            .map(|v| v.kind.clone())
    };
    assert_eq!(
        k(good.clone(), &|e| e[1].sequence = 7).as_deref(),
        Some("event_sequence")
    );
    assert_eq!(
        k(good.clone(), &|e| e[1].id = "ev1".into()).as_deref(),
        Some("duplicate_event_id")
    );
    assert_eq!(
        k(good.clone(), &|e| e[1].id = " ".into()).as_deref(),
        Some("event_identity")
    );
    assert_eq!(
        k(good.clone(), &|e| e[1].activity = "Bogus".into()).as_deref(),
        Some("unknown_activity")
    );
    assert_eq!(
        k(good.clone(), &|e| e[1].time = "yesterday".into()).as_deref(),
        Some("malformed_event")
    );
    assert_eq!(
        k(good.clone(), &|e| e[1].time =
            "2026-01-01T00:00:00+02:00".into())
        .as_deref(),
        Some("malformed_event")
    );
    assert_eq!(
        k(good.clone(), &|e| e.swap(1, 2)).as_deref(),
        Some("event_sequence")
    );
    let r = c.replay(&good[..3], &opts);
    assert!(!r.ok);
    assert_eq!(r.violations[0].kind, "incomplete");
    assert!(c.replay(&good[..3], &ReplayOptions::default()).ok);
    let mut bad = good.clone();
    bad[3].objects = bind(&[("ticket", &["k1"]), ("agent", &["a9"])]);
    let r = c.replay(&bad, &ReplayOptions::default());
    assert_eq!(r.violations[0].event_id.as_deref(), Some("ev4"));
    assert_eq!(r.violations[0].activity.as_deref(), Some("Resolve"));
    assert_eq!(r.replayed, 3);
}

#[test]
fn replay_from_continues_a_replayed_prefix() {
    let m = ticket_model();
    let c = Checker::new(&m).unwrap();
    let evs = vec![
        event(1, "Staff", &[("agent", &["a1"])]),
        event(2, "Open", &[("ticket", &["k1"])]),
        event(3, "Assign", &[("ticket", &["k1"]), ("agent", &["a1"])]),
    ];
    let o = ReplayOptions::default();
    let head = c.replay(&evs[..2], &o);
    let tail = c.replay_from(head.state, &evs[2..], &o);
    let whole = c.replay(&evs, &o);
    assert!(tail.ok, "{:?}", tail.violations);
    assert_eq!(tail.state, whole.state);
    let again = c.replay_from(whole.state.clone(), &evs[2..], &o);
    assert_eq!(again.violations[0].kind, "duplicate_event_id");
    let mut late = evs[2].clone();
    late.id = "fresh".into(); // sequence 3 is already taken
    let again = c.replay_from(whole.state, &[late], &o);
    assert_eq!(again.violations[0].kind, "event_sequence");
}

#[test]
fn set_bindings_and_branching() {
    let m = widget_model();
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    ok(
        &c,
        &mut st,
        "Build",
        &[("widget", &["w1"]), ("gadgets", &["g1", "g2", "g3"])],
    );
    ok(
        &c,
        &mut st,
        "Build",
        &[("widget", &["w2"]), ("gadgets", &["h1"])],
    );
    assert_eq!(
        kind(fire(
            &c,
            &mut st,
            "Build",
            &[("widget", &["w3"]), ("gadgets", &[])]
        )),
        "binding_multiplicity"
    );
    assert_eq!(
        kind(fire(
            &c,
            &mut st,
            "Build",
            &[("widget", &["w3"]), ("gadgets", &["a", "b", "c", "d"])]
        )),
        "binding_multiplicity"
    );
    ok(&c, &mut st, "Pass", &[("gadget", &["g1"])]);
    ok(&c, &mut st, "Pass", &[("gadget", &["g2"])]);
    ok(&c, &mut st, "Scrap", &[("gadget", &["g3"])]);
    assert_eq!(
        kind(fire(&c, &mut st, "Pass", &[("gadget", &["g3"])])),
        "missing_token",
        "branch is exclusive"
    );
    ok(&c, &mut st, "Pass", &[("gadget", &["h1"])]);
    ok(
        &c,
        &mut st,
        "Ship",
        &[("widget", &["w2"]), ("gadgets", &["h1"])],
    );
    assert!(holds(&st, "WShipped", "w2") && holds(&st, "GShipped", "h1"));
    assert_eq!(c.check_completion(&st).len(), 1);
}

#[test]
fn order_net_valid_trace_matches_python_reference() {
    let m = order_model();
    let c = Checker::new(&m).unwrap();
    let trace = vec![
        event(
            1,
            "CreateOrder",
            &[("order", &["o1"]), ("items", &["i1", "i2"])],
        ),
        event(2, "PayOrder", &[("order", &["o1"])]),
        event(3, "PackItem", &[("items", &["i2"])]),
        event(4, "PackItem", &[("items", &["i1"])]),
        event(
            5,
            "ShipOrder",
            &[("order", &["o1"]), ("items", &["i1", "i2"])],
        ),
    ];
    let r = c.replay(
        &trace,
        &ReplayOptions {
            require_complete: true,
            ..Default::default()
        },
    );
    assert!(r.ok, "{:?}", r.violations);
    assert_eq!(r.replayed, 5);
    assert!(r.state.marking["OrderShipped"].contains("o1"));
    assert!(r.state.marking["ItemShipped"].contains("i1"));
    let early = vec![trace[0].clone(), trace[1].clone(), {
        let mut e = trace[4].clone();
        e.sequence = 3;
        e
    }];
    assert_eq!(
        c.replay(&early, &ReplayOptions::default()).violations[0].kind,
        "missing_token"
    );
    let r = c.replay(
        &trace[..4],
        &ReplayOptions {
            require_complete: true,
            ..Default::default()
        },
    );
    assert_eq!(r.violations[0].kind, "incomplete");
}

#[test]
fn replay_accepts_absent_optional_arc_variable_only() {
    let mut m = ticket_model();
    let open = m.transitions.iter_mut().find(|t| t.id == "Open").unwrap();
    let mut extra = open.arc_variables[0].clone();
    extra.name = "extra".into();
    extra.object_type = "Agent".into();
    extra.min = 0;
    open.arc_variables.push(extra);
    let mut arc = open.arcs[0].clone();
    arc.id = "open-extra-in".into();
    arc.direction = ArcDirection::Input;
    arc.place = "AIdle".into();
    arc.variables = vec!["extra".into()];
    open.arcs.push(arc);
    let c = Checker::new(&m).unwrap();

    // Fired with the optional arc variable bound to nothing, then replayed from the stored event
    // without it: the stored event drops empty arc variables.
    let mut st = c.initial_state();
    let mut ev = fire(&c, &mut st, "Open", &[("ticket", &["k1"]), ("extra", &[])]).unwrap();
    ev.objects.remove("extra");
    assert!(c.replay(&[ev], &ReplayOptions::default()).ok);

    let ev = event(1, "Open", &[("extra", &[])]);
    let r = c.replay(&[ev], &ReplayOptions::default());
    assert_eq!(r.violations[0].kind, "binding_names");
}

#[test]
fn test_on_leave_by_validation_and_checking() {
    let mut m = ticket_model();
    let p = m.places.iter_mut().find(|p| p.id == "TOpen").unwrap();
    p.leave_by = Some(Expr {
        terms: vec![Term {
            negative: false,
            operand: Operand::Own {
                attribute: "deadline".into(),
            },
        }],
    });
    p.on_leave_by = vec!["Resolve".into()];

    let mut m2 = m.clone();
    let p2 = m2.places.iter_mut().find(|p| p.id == "TActive").unwrap();
    p2.on_leave_by = vec!["Resolve".into()];
    let res = Checker::new(&m2);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(err
        .diagnostics()
        .iter()
        .any(|d| d.code == "bad_option" && d.location.contains("/on_leave_by")));

    let mut m3 = m.clone();
    let p3 = m3.places.iter_mut().find(|p| p.id == "TOpen").unwrap();
    p3.on_leave_by = vec!["UnknownTrans".into()];
    let res = Checker::new(&m3);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(err
        .diagnostics()
        .iter()
        .any(|d| d.code == "unknown_transition" && d.location.contains("/on_leave_by")));
}
