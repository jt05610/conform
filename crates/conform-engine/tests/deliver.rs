//! `Engine::deliver`: the calls to a service, as rows.
#![allow(clippy::result_large_err)] // EngineError carries a Violation by value
mod common;
use common::*;
use conform_engine::{Engine, EngineError, NamedService};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

const NET: &str = "timeout.v1";
const ORDERS: &str = include_str!("fixtures/timeout.proto");
const LONG: Duration = Duration::from_secs(60);

fn orders() -> Option<(Engine, postgres::Client)> {
    let (mut e, c) = fresh(ORDERS)?;
    e.migrate().unwrap();
    Some((e, c))
}

fn place(e: &mut Engine) -> String {
    let request = json!({"lead_time": "3600s"});
    e.fire(&req("Place", NO, request)).unwrap().created["order"][0].clone()
}

fn calls(c: &mut postgres::Client) -> i64 {
    let row = c.query_one("SELECT count(*) FROM call", &[]).unwrap();
    row.get(0)
}

#[test]
fn a_call_is_written_with_its_step_once_the_net_has_a_service() {
    let Some((mut e, mut c)) = orders() else {
        return;
    };
    assert_eq!(e.model().packages().into_iter().collect::<Vec<_>>(), [NET]);
    place(&mut e);
    assert_eq!(calls(&mut c), 0);
    let noted = |waiting, unsent| {
        let package = NET.to_string();
        [NamedService {
            package,
            waiting,
            unsent,
        }]
    };
    e.name_service(NET).unwrap();
    assert_eq!(e.services().unwrap(), noted(0, 1));
    e.begin_batch().unwrap();
    place(&mut e);
    e.rollback_batch().unwrap();
    assert_eq!(calls(&mut c), 0);
    let id = place(&mut e);
    e.name_service(NET).unwrap();
    assert_eq!(e.services().unwrap(), noted(1, 1));
    let done = e.deliver(NET, LONG, |call| {
        assert_eq!(call.rpc, "timeout.v1.Orders/Place");
        assert_eq!(call.objects, format!("Order {id}"));
        assert_eq!(call.request, [0x0a, 3, 0x08, 0x90, 0x1c]);
        let made = BTreeMap::from([("order_id".to_string(), vec![id.clone()])]);
        assert_eq!(call.made, made);
        Ok(())
    });
    assert!(done.unwrap());
    assert_eq!(calls(&mut c), 0);
    let objects = c.query_one("SELECT count(*) FROM call_object", &[]);
    assert_eq!(objects.unwrap().get::<_, i64>(0), 0);
    assert!(!e.deliver(NET, LONG, |_| panic!("there is none")).unwrap());
}

#[test]
fn a_step_that_was_open_when_the_service_was_named_is_counted() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = unverified_engine(&dsn, ORDERS);
    e.migrate().unwrap();
    e.begin_batch().unwrap();
    place(&mut e);
    let strict = format!("{dsn}%20-c%20default_transaction_isolation%3Dserializable");
    let mut other = unverified_engine(&strict, ORDERS);
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let naming = std::thread::spawn(move || {
        other.name_service(NET).unwrap();
        other.services().unwrap()
    });
    let waits = "SELECT 1 FROM pg_locks WHERE NOT granted AND locktype = 'advisory'";
    while c.query_opt(waits, &[]).unwrap().is_none() {
        assert!(!naming.is_finished(), "it did not wait for the step");
        std::thread::sleep(Duration::from_millis(5));
    }
    e.commit_batch().unwrap();
    assert_eq!(naming.join().unwrap()[0].unsent, 1);
}

#[test]
fn it_waits_longer_after_each_failure() {
    let Some((mut e, mut c)) = orders() else {
        return;
    };
    e.name_service(NET).unwrap();
    place(&mut e);
    for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
        let error = format!("not in {seconds} s");
        assert!(e.deliver(NET, LONG, |_| Err(error.clone())).unwrap());
        let noted = c.query_one("SELECT error FROM call", &[]).unwrap();
        assert_eq!(noted.get::<_, String>(0), error);
        assert!(!e.deliver(NET, LONG, |_| panic!("too early")).unwrap());
        let wait = "SELECT extract(epoch FROM due_at - clock_timestamp())::float8 FROM call";
        let next: f64 = c.query_one(wait, &[]).unwrap().get(0);
        let expected = f64::from(seconds);
        assert!((expected - 0.9..=expected).contains(&next), "{next}");
        c.batch_execute("UPDATE call SET due_at = clock_timestamp()")
            .unwrap();
    }
}

#[test]
fn a_call_waits_for_the_earlier_one_that_another_engine_holds() {
    let Some((mut one, mut c)) = orders() else {
        return;
    };
    let mut two = engine_on(&mut c, ORDERS);
    one.name_service(NET).unwrap();
    let id = place(&mut one);
    go(&mut one, "Pay", &[("order", &id)]);
    let done = one.deliver(NET, LONG, |first| {
        assert_eq!(first.step, "Place");
        let none = two.deliver(NET, LONG, |call| panic!("too early: {call:?}"));
        assert!(!none.unwrap());
        place(&mut two);
        let done = two.deliver(NET, LONG, |other| {
            assert_eq!(other.step, "Place");
            assert_ne!(other.event, first.event);
            Ok(())
        });
        assert!(done.unwrap());
        Ok(())
    });
    assert!(done.unwrap());
    let done = two.deliver(NET, LONG, |call| {
        assert_eq!(call.step, "Pay");
        Ok(())
    });
    assert!(done.unwrap());
    assert_eq!(calls(&mut c), 0);
}

#[test]
fn postgres_takes_a_call_back_from_a_lost_machine() {
    let Some((mut lost, mut c)) = orders() else {
        return;
    };
    let mut other = engine_on(&mut c, ORDERS);
    lost.name_service(NET).unwrap();
    place(&mut lost);
    let began = std::time::Instant::now();
    let limit = Duration::from_millis(500);
    let done = lost.deliver(NET, limit, |mine| {
        assert!(!other.deliver(NET, LONG, |_| panic!("it is held")).unwrap());
        while !other
            .deliver(NET, LONG, |call| {
                assert_eq!(call.event, mine.event);
                Ok(())
            })
            .unwrap()
        {
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(began.elapsed() >= limit);
        Ok(())
    });
    assert!(done.is_err(), "{done:?}");
    assert_eq!(calls(&mut c), 0);
}

fn migrate_orders(c: &mut postgres::Client, new: &str) -> Result<Engine, EngineError> {
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let dsn = format!("{}?options=-c%20search_path%3D{schema}", dsn().unwrap());
    let report = migration_report(ORDERS, new, "").to_string();
    let mut e = verified_engine(&dsn, new);
    apply(&mut e, uuid::Uuid::new_v4(), ORDERS, "", &report)?;
    Ok(e)
}

#[test]
fn a_call_from_before_a_migration_is_made_after_it() {
    let Some((mut old, mut c)) = orders() else {
        return;
    };
    old.name_service(NET).unwrap();
    place(&mut old);
    let row = c.query_one("SELECT request FROM call", &[]).unwrap();
    let request: Vec<u8> = row.get(0);
    let other = ORDERS
        .replace("rpc Hold(OrderRequest)", "rpc Hold(HoldRequest)")
        .replace(
            "message OrderResponse {}",
            "message OrderResponse {}\nmessage HoldRequest { string order_id = 1; int64 days = 2; }",
        );
    let mut new = migrate_orders(&mut c, &other).unwrap();
    let migration = new.events(None).unwrap().pop().unwrap();
    assert_eq!(migration.transition, "conform.migration");
    assert!(migration.bindings.is_empty(), "{migration:?}");
    let done = new.deliver(NET, LONG, |call| {
        assert_eq!((call.step.as_str(), &call.request), ("Place", &request));
        Ok(())
    });
    assert!(done.unwrap());
    assert_eq!(calls(&mut c), 0);
}

fn waits_for_the_service(new: &str, names: &[&str]) {
    let Some((mut old, mut c)) = orders() else {
        return;
    };
    old.name_service(NET).unwrap();
    place(&mut old);
    let before = counts(&mut c);
    let refused = migrate_orders(&mut c, new).err();
    let Some(EngineError::MigrationData { total, offending }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(total, 1, "{offending:?}");
    for name in [&["1 call", "timeout.v1.Orders/Place", "old server"], names].concat() {
        assert!(offending[0].contains(name), "{name}: {offending:?}");
    }
    assert_eq!(counts(&mut c), before);
    assert!(old.deliver(NET, LONG, |_| Ok(())).unwrap());
    migrate_orders(&mut c, new).unwrap();
}

#[test]
fn a_migration_that_changes_the_request_of_a_waiting_call_is_refused() {
    let new = ORDERS.replacen("Duration lead_time = 1;", "Duration lead_time = 2;", 1);
    waits_for_the_service(&new, &["PlaceRequest", "lead_time", "1, now 2"]);
}

#[test]
fn a_migration_that_changes_the_answer_that_names_the_new_ids_is_refused() {
    let answer = "message PlaceResponse {\n  string order_id = 1;";
    assert!(ORDERS.contains(answer));
    let new = ORDERS
        .replace(answer, "message PlaceResponse {\n  string made_id = 1;")
        .replace("output: \"Order.PLACED\"", "output: \"Order.PLACED(made)\"");
    let (place, others) = new.split_once("rpc Pay(").unwrap();
    let new = format!(
        "{}rpc Pay({others}",
        place.replace("field: \"order.", "field: \"made.")
    );
    waits_for_the_service(&new, &["PlaceResponse", "order_id"]);
}

#[test]
fn a_migration_that_removes_the_step_of_a_waiting_call_is_refused() {
    let new = ORDERS.replace("rpc Place(", "rpc Order(");
    waits_for_the_service(&new, &["the new model does not have"]);
}

#[test]
fn a_free_call_is_found_behind_many_that_wait() {
    let Some((mut e, mut c)) = orders() else {
        return;
    };
    e.name_service(NET).unwrap();
    place(&mut e);
    // No ANALYZE, neither here nor by Postgres itself.
    for table in ["call", "call_object"] {
        c.batch_execute(&format!(
            "ALTER TABLE {table} SET (autovacuum_enabled = off)"
        ))
        .unwrap();
    }
    c.batch_execute(
        "DELETE FROM call;
         INSERT INTO object SELECT -n, 'Order', 'stuck ' || n FROM generate_series(1, 10000) n;
         WITH e AS (
           INSERT INTO event (uuid, model_id, type, time, attributes)
           SELECT gen_random_uuid(), (SELECT model_id FROM log_head), 'Pay', now(), '{}'
           FROM generate_series(1, 110000) RETURNING id),
         n AS (SELECT id, row_number() OVER (ORDER BY id) - 1 AS n FROM e),
         c AS (
           INSERT INTO call (event_id, package, rpc, request, made, due_at)
           SELECT id, 'timeout.v1', 'timeout.v1.Orders/Pay', '', '{}',
                  CASE WHEN n < 10000 THEN 'infinity' ELSE now() END FROM n)
         INSERT INTO call_object SELECT id, 'timeout.v1', -(n % 10000) - 1 FROM n;",
    )
    .unwrap();
    for _ in 0..3 {
        let id = place(&mut e);
        let began = std::time::Instant::now();
        let mut took = Duration::MAX;
        let done = e.deliver(NET, LONG, |call| {
            took = began.elapsed();
            assert_eq!(call.objects, format!("Order {id}"));
            Ok(())
        });
        assert!(done.unwrap());
        println!("FOUND_MS {}", took.as_millis());
        // 0.16 s on a machine that has nothing else to do, and minutes with a query that reads whole tables.
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
