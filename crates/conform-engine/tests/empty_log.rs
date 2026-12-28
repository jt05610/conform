//! The head moves only with the event that justifies it, so an empty log never has a head.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::Engine;
use serde_json::json;

fn head_rows(c: &mut postgres::Client) -> i64 {
    c.query_one("SELECT count(*) FROM log_head", &[])
        .unwrap()
        .get(0)
}

#[test]
fn an_empty_committed_batch_sets_no_head() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    e.begin_batch().unwrap();
    e.commit_batch().unwrap();
    assert_eq!((head_rows(&mut c), e.head_model_hash().unwrap()), (0, None));
    e.atomically(|_| Ok(())).unwrap();
    assert_eq!(head_rows(&mut c), 0);
}

#[test]
fn rolled_back_and_failed_batches_and_rejected_firings_set_no_head() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    e.begin_batch().unwrap();
    go(&mut e, "RegisterHousehold", NO);
    e.rollback_batch().unwrap();
    assert_eq!(head_rows(&mut c), 0);
    e.begin_batch().unwrap();
    assert!(e.fire(&req("Nope", NO, json!({}))).is_err());
    let _ = e.commit_batch();
    assert_eq!(head_rows(&mut c), 0);
    assert!(e.fire(&req("Nope", NO, json!({}))).is_err());
    let bound = e.fire(&req("CheckItem", &[("item", "999")], json!({})));
    assert!(bound.is_err());
    assert_eq!(head_rows(&mut c), 0);
}

#[test]
fn reads_and_migrate_set_no_head_on_an_empty_log() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    assert!(e.get_related("Item", "1").unwrap().is_none());
    assert!(e.events(None).unwrap().is_empty());
    assert_eq!(e.head_model_hash().unwrap(), None);
    e.migrate().unwrap();
    assert_eq!(head_rows(&mut c), 0);
}

#[test]
fn an_empty_batch_then_a_migration_leaves_a_clean_empty_log() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut old = unverified_engine(&dsn, MIG_V1);
    old.migrate().unwrap();
    old.atomically(|_| Ok(())).unwrap();
    let mut new = v2_engine(&dsn);
    let s = apply_1_2(&mut new).unwrap();
    assert!(!s.applied && s.event_id.is_none());
    assert!(s.reason.unwrap().contains("no events"));
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    assert_eq!(counts(&mut c)[0], 0);
    assert!(new.replay().unwrap().ok());
    go(&mut new, "AddBin", NO);
    assert_eq!(new.head_model_hash().unwrap(), Some(hash_of(MIG_V2)));
    assert!(new.replay().unwrap().ok());
}

/// Blocks (no sleep) until some session waits for an advisory lock.
fn wait_for_lock_waiter(c: &mut postgres::Client) {
    while c
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
            &[],
        )
        .unwrap()
        .get::<_, i64>(0)
        == 0
    {
        std::thread::yield_now();
    }
}

#[test]
fn apply_migration_waits_for_a_first_firing_under_the_old_model_and_then_migrates() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut old = unverified_engine(&dsn, MIG_V1);
    old.migrate().unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    old.begin_batch().unwrap();
    go(&mut old, "AddBin", NO);
    let d = dsn.clone();
    let t = std::thread::spawn(move || apply_1_2(&mut v2_engine(&d)).unwrap());
    wait_for_lock_waiter(&mut c);
    old.commit_batch().unwrap();
    let s = t.join().unwrap();
    assert!(s.applied && s.event_id.is_some(), "{s:?}");
    assert!(v2_engine(&dsn).replay().unwrap().ok());
}

#[test]
fn a_lone_migration_event_is_reported_by_replay_with_the_state_of_the_log() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e: Engine = v2_engine(&dsn);
    e.migrate().unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let id: i64 = c
        .query_one(
            "INSERT INTO model (hash, descriptor_set, cel_json) VALUES ($1, $2, $3) RETURNING id",
            &[&hash_of(MIG_V2), &files(MIG_V2).0, &files(MIG_V2).1],
        )
        .unwrap()
        .get(0);
    c.execute(
        "INSERT INTO event (uuid, model_id, type, time, attributes)
         VALUES (gen_random_uuid(), $1, 'conform.migration', now(), '{}')",
        &[&id],
    )
    .unwrap();
    let r = e.replay().unwrap();
    let msg = r.mismatches.join("\n");
    assert!(
        msg.contains("a migration event with no event before it"),
        "{msg}"
    );
}
