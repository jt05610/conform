//! `on_leave_by`: the engine takes the step at the deadline.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::{json, Value};

const TIMEOUT: &str = include_str!("fixtures/timeout.proto");
const DEADLINE: &str = include_str!("fixtures/deadline.proto");

fn fire(
    e: &mut Engine,
    t: &str,
    id: Option<&str>,
    at: Option<&str>,
    request: Value,
) -> Vec<String> {
    let mut r = match id {
        Some(id) => req(t, &[("order", id)], request),
        None => req(t, NO, request),
    };
    r.occurred_at = at.map(str::to_string);
    e.fire(&r)
        .unwrap()
        .created
        .remove("order")
        .unwrap_or_default()
}

fn place(e: &mut Engine, lead: &str) -> String {
    fire(e, "Place", None, None, json!({"lead_time": lead})).remove(0)
}

fn pay(e: &mut Engine, id: &str, at: &str) {
    fire(e, "Pay", Some(id), Some(at), json!({"order_id": id}));
}

fn reschedule(e: &mut Engine, id: &str, at: Option<&str>, lead: &str) {
    fire(
        e,
        "Reschedule",
        Some(id),
        at,
        json!({"order_id": id, "lead_time": lead}),
    );
}

fn ship(e: &mut Engine, id: &str) {
    fire(e, "Ship", Some(id), None, json!({"order_id": id}));
}

fn timer_rows(c: &mut postgres::Client) -> Vec<(i64, i64, String, String)> {
    c.query(
        "SELECT object_id, change_event_id,
                to_char(leave_by AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char(due_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM timers ORDER BY object_id",
        &[],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect()
}

#[test]
fn timer_created_on_entry_moved_on_reschedule_and_deleted_on_caller_transition() {
    let Some((mut e, mut c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    assert_eq!(e.next_deadline().unwrap(), None);

    let id = place(&mut e, "3600s");
    assert!(timer_rows(&mut c).is_empty());
    assert_eq!(e.next_deadline().unwrap(), None);

    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    assert_eq!(
        e.next_deadline().unwrap().as_deref(),
        Some("2099-01-01T11:00:00.000000Z")
    );
    let rows = timer_rows(&mut c);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, "2099-01-01T11:00:00.000000Z");
    assert_eq!(rows[0].3, "2099-01-01T11:00:00.000000Z");

    reschedule(&mut e, &id, Some("2099-01-01T10:30:00Z"), "7200s");
    assert_eq!(
        e.next_deadline().unwrap().as_deref(),
        Some("2099-01-01T12:00:00.000000Z")
    );
    let rows2 = timer_rows(&mut c);
    assert_eq!(rows2.len(), 1);
    assert!(rows2[0].1 > rows[0].1);
    assert_eq!(rows2[0].2, "2099-01-01T12:00:00.000000Z");

    ship(&mut e, &id);
    assert!(timer_rows(&mut c).is_empty());
    assert_eq!(e.next_deadline().unwrap(), None);
    assert!(e.tick(Some("2099-01-01T13:00:00Z")).unwrap().is_none());
    assert!(e.replay().unwrap().ok());
}

#[test]
fn direct_fire_of_timeout_action_is_refused() {
    let Some((mut e, _c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    let err = e
        .fire(&req("Expire", &[("order", &id)], json!({"order_id": id})))
        .unwrap_err();
    assert!(
        matches!(err, EngineError::Unsupported(ref m) if m.contains("tick")),
        "{err:?}"
    );
}

#[test]
fn an_action_guard_reads_the_timestamp_and_duration_fields_at_the_supplied_firing_time() {
    let guarded = TIMEOUT.replace(
        "output: \"Order.PAID\"\n      set: { field: \"order.since\" to: \"event.time\" }",
        "output: \"Order.PAID\"\n      guard: \"event.time > order.since + order.lead_time\"\n      set: { field: \"order.since\" to: \"event.time\" }",
    );
    assert_ne!(guarded, TIMEOUT);
    let Some((mut e, _)) = fresh(&guarded) else {
        return;
    };
    e.migrate().unwrap();
    let mut place = req("Place", NO, json!({"lead_time": "10s"}));
    place.occurred_at = Some("2020-01-01T00:00:00Z".into());
    let id = e.fire(&place).unwrap().created["order"][0].clone();

    let pay = |at: &str| {
        let mut request = req("Pay", &[("order", id.as_str())], json!({"order_id": id}));
        request.occurred_at = Some(at.into());
        request
    };
    match e.fire(&pay("2020-01-01T00:00:10Z")).unwrap_err() {
        EngineError::Rejected(v) => assert_eq!(v.kind, "guard_failed"),
        other => panic!("expected the time guard to refuse equality, got {other:?}"),
    }
    e.fire(&pay("2020-01-01T00:00:10.001Z")).unwrap();
}

#[test]
fn tick_before_deadline_does_nothing_and_tick_at_deadline_fires_and_emits() {
    let Some((mut e, mut c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2020-01-01T10:00:00Z");

    assert!(e.tick(Some("2020-01-01T10:59:59Z")).unwrap().is_none());
    assert_eq!(timer_rows(&mut c).len(), 1);

    let ticked = e
        .tick(Some("2020-01-01T11:00:00Z"))
        .unwrap()
        .expect("due timer should fire");
    assert_eq!(ticked.object_type, "Order");
    assert_eq!(ticked.object, id);
    assert_eq!(ticked.action, "Expire");
    assert_eq!(
        ticked.leave_by.as_deref(),
        Some("2020-01-01T11:00:00.000000Z")
    );
    assert!(!ticked.outcome.deduplicated);

    assert_eq!(
        e.get_related("Order", &id).unwrap().unwrap().object.state,
        "cancelled"
    );
    assert!(timer_rows(&mut c).is_empty());
    assert_eq!(e.next_deadline().unwrap(), None);

    let emitted: Vec<(String, Value)> = c
        .query("SELECT message, payload FROM event_emitted", &[])
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        emitted,
        vec![(
            "timeout.v1.OrderExpired".to_string(),
            json!({"order_id": id})
        )]
    );

    let expired_count: i64 = c
        .query_one("SELECT count(*) FROM expired", &[])
        .unwrap()
        .get(0);
    assert_eq!(expired_count, 1);

    assert!(e.tick(Some("2020-01-01T12:00:00Z")).unwrap().is_none());

    let rep = e.replay().unwrap();
    assert!(rep.ok(), "{:?} {:?}", rep.violations, rep.mismatches);
}

#[test]
fn aba_reentry_fires_both_visits_with_distinct_event_uuids() {
    let aba_proto = TIMEOUT.replace(r#"output: "Order.CANCELLED""#, r#"output: "Order.HOLD""#);
    assert_ne!(aba_proto, TIMEOUT);
    let Some((mut e, mut c)) = fresh(&aba_proto) else {
        return;
    };
    e.migrate().unwrap();

    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2020-01-01T10:00:00Z");
    let first = e
        .tick(Some("2020-01-01T11:00:00Z"))
        .unwrap()
        .expect("first visit expires");
    assert_eq!(
        e.get_related("Order", &id).unwrap().unwrap().object.state,
        "hold"
    );

    fire(
        &mut e,
        "Resume",
        Some(&id),
        Some("2020-01-02T10:00:00Z"),
        json!({"order_id": id}),
    );
    assert_eq!(timer_rows(&mut c).len(), 1);
    let second = e
        .tick(Some("2020-01-02T11:00:00Z"))
        .unwrap()
        .expect("second visit expires");
    assert_ne!(first.outcome.event_id, second.outcome.event_id);

    let uuids: Vec<uuid::Uuid> = c
        .query("SELECT event FROM expired ORDER BY leave_by", &[])
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(uuids.len(), 2);
    assert_ne!(uuids[0], uuids[1]);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn no_caller_can_use_up_the_event_id_of_a_deadline() {
    let Some((mut e, mut c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2020-01-01T10:00:00Z");
    // What the id once was: a hash of numbers that can be guessed.
    let guess = "SELECT md5('conform.timer:' || object_id || ':' || change_event_id || ':Orders.Expire')::uuid FROM timers";
    let mut taken = req("Place", NO, json!({"lead_time": "3600s"}));
    taken.uuid = c.query_one(guess, &[]).unwrap().get(0);
    e.fire(&taken).unwrap();
    let ticked = e.tick(Some("2020-01-01T11:00:00Z")).unwrap();
    assert_eq!(ticked.unwrap().object, id);
    assert_ne!(e.events(None).unwrap().pop().unwrap().uuid, taken.uuid);
}

#[test]
fn guarded_fallback_tries_next_on_leave_by_action() {
    let guarded = TIMEOUT
        .replace(
            r#"on_leave_by: "Orders.Expire""#,
            r#"on_leave_by: ["Orders.Retry", "Orders.Expire"]"#,
        )
        .replace(
            "  rpc Expire(OrderRequest)",
            r#"  rpc Retry(OrderRequest) returns (OrderResponse) {
    option (conform.method).action = {
      input: "Order.PAID"
      output: "Order.PAID"
      guard: "order.attempts > 0"
      set: { field: "order.since" to: "event.time" }
      set: { field: "order.attempts" to: "order.attempts - 1" }
    };
  }
  rpc Expire(OrderRequest)"#,
        );
    assert_ne!(guarded, TIMEOUT);
    let Some((mut e, _c)) = fresh(&guarded) else {
        return;
    };
    e.migrate().unwrap();

    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2020-01-01T10:00:00Z");
    let ticked = e
        .tick(Some("2020-01-01T11:00:00Z"))
        .unwrap()
        .expect("fallback Expire should fire");
    assert_eq!(ticked.action, "Expire");
    assert_eq!(
        e.get_related("Order", &id).unwrap().unwrap().object.state,
        "cancelled"
    );
    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_timeout_that_every_action_refuses_is_reported_as_against_the_proof() {
    // Not proved: `prove` refuses this model, so only an unverified engine runs it.
    let refusing = TIMEOUT
        .replace(
            "  rpc Expire(OrderRequest) returns (OrderResponse) {\n    option (conform.method).action = {",
            "  rpc Expire(OrderRequest) returns (OrderResponse) {\n    option (conform.method).action = {\n      guard: \"order.attempts > 0\"",
        );
    assert_ne!(refusing, TIMEOUT);
    let Some((mut e, mut c)) = fresh(&refusing) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2020-01-01T10:00:00Z");
    let events = e.replay().unwrap().events;
    let state = e.get_related("Order", &id).unwrap().unwrap().object.state;

    let err = e.tick(Some("2020-01-01T11:00:00Z")).unwrap_err();
    assert!(
        matches!(&err, EngineError::NotAsProved(m) if m.contains(&id)),
        "{err:?}"
    );
    assert_eq!(e.replay().unwrap().events, events);
    assert_eq!(
        e.get_related("Order", &id).unwrap().unwrap().object.state,
        state
    );
    assert_eq!(timer_rows(&mut c).len(), 1);
}

#[test]
fn replay_detects_tampered_or_missing_timers_row() {
    let Some((mut e, mut c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    let id = place(&mut e, "3600s");
    pay(&mut e, &id, "2099-01-01T10:00:00Z");
    assert!(e.replay().unwrap().ok());

    c.execute(
        "UPDATE timers SET leave_by = leave_by + interval '10 seconds'",
        &[],
    )
    .unwrap();
    let out = e.replay().unwrap();
    assert!(
        out.mismatches.iter().any(|m| m.starts_with("timer ")),
        "{:?}",
        out.mismatches
    );

    c.execute("DELETE FROM timers", &[]).unwrap();
    let out = e.replay().unwrap();
    assert!(
        out.mismatches.iter().any(|m| m.starts_with("timer ")),
        "{:?}",
        out.mismatches
    );
}

#[test]
fn apply_migration_rebuilds_and_clears_timers() {
    let passive = DEADLINE.replace("package deadline.v1;", "package migtime.v1;");
    let active = passive
        .replace(
            "PAID = 2 [(conform.state).leave_by = \"this.since + this.lead_time\"];",
            "PAID = 2 [(conform.state) = { leave_by: \"this.since + this.lead_time\" on_leave_by: \"Orders.Expire\" }];\n    EXPIRED = 4 [(conform.state).terminal = true];",
        )
        .replace(
            "  rpc Ship(OrderRequest)",
            "  rpc Expire(OrderRequest) returns (OrderResponse) {\n    option (conform.method).action = { input: \"Order.PAID\" output: \"Order.EXPIRED\" };\n  }\n  rpc Ship(OrderRequest)",
        );
    let mig_add = r#"
type {
  name: "Order"
  state { from: "placed" to: "placed" }
  state { from: "paid" to: "paid" }
  state { from: "shipped" to: "shipped" }
}
"#;
    let mig_remove = r#"
type {
  name: "Order"
  state { from: "placed" to: "placed" }
  state { from: "paid" to: "paid" }
  state { from: "shipped" to: "shipped" }
  state { from: "expired" to: "shipped" }
}
"#;
    let Some(dsn) = fresh_dsn() else {
        return;
    };
    let mut e1 = unverified_engine(&dsn, &passive);
    e1.migrate().unwrap();
    let id = fire(&mut e1, "Place", None, None, json!({"lead_time": "3600s"})).remove(0);
    fire(
        &mut e1,
        "Pay",
        Some(&id),
        Some("2099-01-01T10:00:00Z"),
        json!({"order_id": id}),
    );
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    assert!(timer_rows(&mut c).is_empty());

    let mut e2 = verified_engine(&dsn, &active);
    let rep1 = migration_report(&passive, &active, mig_add).to_string();
    apply(&mut e2, uuid::Uuid::new_v4(), &passive, mig_add, &rep1).unwrap();
    assert_eq!(timer_rows(&mut c).len(), 1);
    assert_eq!(
        e2.next_deadline().unwrap().as_deref(),
        Some("2099-01-01T11:00:00.000000Z")
    );
    assert!(e2.replay().unwrap().ok());

    let mut e3 = verified_engine(&dsn, &passive);
    let rep2 = migration_report(&active, &passive, mig_remove).to_string();
    apply(&mut e3, uuid::Uuid::new_v4(), &active, mig_remove, &rep2).unwrap();
    assert!(timer_rows(&mut c).is_empty());
    assert_eq!(e3.next_deadline().unwrap(), None);
    assert!(e3.replay().unwrap().ok());
}

#[test]
fn tick_validates_batch_and_now_argument() {
    let Some((mut e, _c)) = fresh(TIMEOUT) else {
        return;
    };
    e.migrate().unwrap();
    assert!(matches!(
        e.tick(Some("not-a-timestamp")),
        Err(EngineError::BadValue { ref field, .. }) if field == "now"
    ));
    e.begin_batch().unwrap();
    assert!(matches!(e.tick(None), Err(EngineError::Batch(_))));
    e.rollback_batch().unwrap();
}

#[test]
fn an_engine_on_an_old_model_does_not_put_a_deadline_off() {
    let Some((mut old, mut c)) = fresh(TIMEOUT) else {
        return;
    };
    old.migrate().unwrap();
    let id = place(&mut old, "3600s");
    pay(&mut old, &id, "2020-01-01T10:00:00Z");
    let timers = timer_rows(&mut c);
    move_head_to(&mut c, &variant(TIMEOUT, "Another"));
    let got = old.tick(None);
    assert!(
        matches!(got, Err(EngineError::ModelMismatch { .. })),
        "{got:?}"
    );
    assert_eq!(timer_rows(&mut c), timers);
}

fn jobs(fields: &str, set: &str, restart: &str, deadline: &str) -> String {
    let lose = if deadline.is_empty() {
        ""
    } else {
        r#"rpc Lose(JobRequest) returns (JobResponse) {
    option (conform.method).action = { input: "Job.RUNNING(order)" output: "Job.LOST(order)" };
  }"#
    };
    format!(
        r#"syntax = "proto3";
package jobs;
import "conform/options.proto";
import "google/protobuf/duration.proto";
import "google/protobuf/timestamp.proto";
message Job {{
  enum State {{
    UNSPECIFIED = 0;
    WAITING = 1;
    RUNNING = 2{deadline};
    DONE = 3 [(conform.state).terminal = true];
    LOST = 4 [(conform.state).terminal = true];
  }}
  State state = 1;
  {fields}
}}
service Jobs {{
  rpc Add(AddRequest) returns (AddResponse) {{
    option (conform.method).action = {{ output: "Job.WAITING(order)" {set} }};
  }}
  rpc Start(JobRequest) returns (JobResponse) {{
    option (conform.method).action = {{ input: "Job.WAITING(order)" output: "Job.RUNNING(order)" {restart} }};
  }}
  rpc Finish(JobRequest) returns (JobResponse) {{
    option (conform.method).action = {{ input: "Job.RUNNING(order)" output: "Job.DONE(order)" }};
  }}
  {lose}
}}
message AddRequest {{}}
message AddResponse {{ string order_id = 1; }}
message JobRequest {{ string order_id = 1; }}
message JobResponse {{}}
"#
    )
}

fn jobs_with_deadline(field: &str, restart: &str) -> String {
    jobs(
        &format!("google.protobuf.Timestamp {field} = 2;"),
        &format!(r#"set: {{ field: "order.{field}" to: "event.time" }}"#),
        restart,
        &format!(
            r#" [(conform.state) = {{ leave_by: "this.{field} + duration('1h')" on_leave_by: "Jobs.Lose" }}]"#
        ),
    )
}

fn state(e: &mut Engine, id: &str) -> String {
    let job = e.get_related("Job", id).unwrap().unwrap().object;
    job.state
}

fn deadline(c: &mut postgres::Client, id: &str) -> Option<String> {
    let id = internal(c, id);
    let timer = timer_rows(c).into_iter().find(|t| t.0 == id);
    timer.map(|t| t.2)
}

#[test]
fn a_deadline_that_a_migration_adds_counts_for_the_objects_that_are_there() {
    let old = jobs("", "", "", "");
    let added = r#"type { name: "Job" field { name: "started" value: "event.time" } }"#;
    for restart in ["", r#"set: { field: "order.started" to: "event.time" }"#] {
        let new = jobs_with_deadline("started", restart);
        let Some(dsn) = fresh_dsn() else { return };
        let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
        let mut e = unverified_engine(&dsn, &old);
        e.migrate().unwrap();
        let [waiting, running, done] =
            [(); 3].map(|()| fire(&mut e, "Add", None, None, json!({})).remove(0));
        for id in [&running, &done] {
            go(&mut e, "Start", &[("order", id)]);
        }
        go(&mut e, "Finish", &[("order", &done)]);

        let report = migration_report(&old, &new, added).to_string();
        let mut e = verified_engine(&dsn, &new);
        assert!(
            apply(&mut e, uuid::Uuid::new_v4(), &old, added, &report)
                .unwrap()
                .applied
        );
        let due: String = c
            .query_one(
                "SELECT to_char((date_trunc('milliseconds', time) + interval '1 hour') AT TIME ZONE 'UTC',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 FROM event WHERE type = 'conform.migration'",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(deadline(&mut c, &running), Some(due.clone()));
        assert_eq!(timer_rows(&mut c).len(), 1);
        let r = e.replay().unwrap();
        assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);

        go(&mut e, "Start", &[("order", &waiting)]);
        assert!(deadline(&mut c, &waiting) >= Some(due));
        assert!(e.tick(None).unwrap().is_none());
        for _ in 0..2 {
            assert!(e.tick(Some("2099-01-01T00:00:00Z")).unwrap().is_some());
        }
        for id in [&waiting, &running] {
            assert_eq!(state(&mut e, id), "lost");
        }
        assert_eq!(state(&mut e, &done), "done");
        let r = e.replay().unwrap();
        assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    }
}

#[test]
fn a_time_field_that_gets_another_name_keeps_the_deadline_that_is_past() {
    let old = jobs_with_deadline("begun", "").replace(" on_leave_by: \"Jobs.Lose\"", "");
    let new = jobs_with_deadline("started", "");
    let renamed = r#"type { name: "Job" field { name: "started" value: "old.begun" } }"#;
    let Some(dsn) = fresh_dsn() else { return };
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let mut e = unverified_engine(&dsn, &old);
    e.migrate().unwrap();
    let id = fire(&mut e, "Add", None, Some("2020-01-01T10:00:00Z"), json!({})).remove(0);
    go(&mut e, "Start", &[("order", &id)]);
    let report = migration_report(&old, &new, renamed).to_string();
    let mut e = verified_engine(&dsn, &new);
    apply(&mut e, uuid::Uuid::new_v4(), &old, renamed, &report).unwrap();
    assert_eq!(
        deadline(&mut c, &id).unwrap(),
        "2020-01-01T11:00:00.000000Z"
    );
    assert!(e.tick(None).unwrap().is_some());
    assert_eq!(state(&mut e, &id), "lost");
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}
