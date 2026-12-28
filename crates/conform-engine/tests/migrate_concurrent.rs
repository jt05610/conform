//! A migration against concurrent firings and a concurrent identical migration. No sleeps: the test
//! waits on Postgres's own lock table until the threads are queued.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::EngineError;
use serde_json::json;
use std::sync::{Arc, Barrier};

fn waiting(c: &mut postgres::Client) -> i64 {
    c.query_one(
        &format!(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
             AND ((classid::bigint << 32) | objid::bigint) = {HEAD_LOCK}"
        ),
        &[],
    )
    .unwrap()
    .get(0)
}

fn wait_for(c: &mut postgres::Client, n: i64) {
    while waiting(c) < n {
        std::thread::yield_now();
    }
}

#[test]
fn a_batch_in_flight_when_the_migration_starts_is_migrated() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    // the batch holds the shared head lock until it commits; the item it adds is not yet visible
    old.begin_batch().unwrap();
    let added = add_item(&mut old, 2, 5, "in flight");
    let migrating = {
        let dsn = dsn.clone();
        std::thread::spawn(move || apply_1_2(&mut v2_engine(&dsn)).unwrap())
    };
    wait_for(&mut c, 1);
    old.commit_batch().unwrap();
    let sum = migrating.join().unwrap();
    assert_eq!(sum.objects_examined, 6, "the in-flight item was seen");
    let mut new = v2_engine(&dsn);
    assert_eq!(
        new.get_related("Item", &added)
            .unwrap()
            .unwrap()
            .object
            .attributes["held"],
        10
    );
    assert!(new.replay().unwrap().ok());
}

#[test]
fn a_queued_firing_either_precedes_the_migration_or_is_refused_after_it() {
    if dsn().is_none() {
        return;
    }
    for _ in 0..8 {
        let Some((dsn, old, mut c, _ids)) = world_v1() else {
            return;
        };
        // stand in for the head's holder: both threads queue behind this exclusive lock
        let mut gate = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
        gate.batch_execute(&format!("BEGIN; SELECT pg_advisory_xact_lock({HEAD_LOCK})"))
            .unwrap();
        let firing = {
            let dsn = dsn.clone();
            std::thread::spawn(move || {
                let mut old = old;
                let _ = dsn;
                add_item_result(&mut old)
            })
        };
        let migrating = {
            let dsn = dsn.clone();
            std::thread::spawn(move || apply_1_2(&mut v2_engine(&dsn)).unwrap())
        };
        wait_for(&mut c, 2);
        gate.batch_execute("COMMIT").unwrap();
        let fired = firing.join().unwrap();
        let sum = migrating.join().unwrap();
        let mig = sum.event_id.unwrap();
        let after: i64 = c
            .query_one(
                "SELECT count(*) FROM event e JOIN model m ON m.id = e.model_id
                 WHERE e.id > $1 AND m.hash = $2",
                &[&mig, &sum.from_hash],
            )
            .unwrap()
            .get(0);
        assert_eq!(after, 0);
        match fired {
            Ok((event, id)) => {
                assert!(event < mig);
                assert_eq!(sum.objects_examined, 6);
                let mut new = v2_engine(&dsn);
                assert_eq!(
                    new.get_related("Item", &id)
                        .unwrap()
                        .unwrap()
                        .object
                        .attributes["tag"],
                    10
                );
            }
            Err(e) => {
                assert!(matches!(e, EngineError::ModelMismatch { .. }), "{e:?}");
                assert_eq!(sum.objects_examined, 5);
            }
        }
    }
}

fn add_item_result(old: &mut conform_engine::Engine) -> Result<(i64, String), EngineError> {
    old.fire(&req(
        "AddItem",
        NO,
        json!({"key": "q", "bin_id": "bin", "qty": 1}),
    ))
    .map(|o| (o.event_id, o.created["item"][0].clone()))
}

#[test]
fn two_engines_applying_the_same_migration_one_applies_one_is_idempotent() {
    let Some((dsn, _old, mut c, _ids)) = world_v1() else {
        return;
    };
    let barrier = Arc::new(Barrier::new(2));
    let run = || {
        let (dsn, barrier) = (dsn.clone(), barrier.clone());
        std::thread::spawn(move || {
            let mut e = v2_engine(&dsn);
            let id = uuid::Uuid::new_v4();
            barrier.wait();
            let s = apply(&mut e, id, MIG_V1, MIG_1_2, &v1_to_v2_report()).unwrap();
            (id, s)
        })
    };
    let both = [run(), run()].map(|t| t.join().unwrap());
    let results = [both[0].1.clone(), both[1].1.clone()];
    assert_eq!(
        results.iter().filter(|r| r.already_applied).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results[0].event_id, results[1].event_id,
        "the loser reports the winner's event"
    );
    let winner = both.iter().find(|(_, s)| !s.already_applied).unwrap();
    let stored: uuid::Uuid = c
        .query_one(
            "SELECT uuid FROM event WHERE id = $1",
            &[&winner.1.event_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored, winner.0);
    let events: i64 = c
        .query_one(
            "SELECT count(*) FROM event WHERE type = 'conform.migration'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(events, 1);
}
