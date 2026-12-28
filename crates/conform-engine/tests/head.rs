//! The log's current model: stored sources, the head, and refusing a model that is not the head.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::json;
use std::sync::{Arc, Barrier};

fn other() -> String {
    variant(SHOP, "Another")
}

#[test]
fn head_is_unset_on_an_empty_log_and_set_by_the_first_firing() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    assert_eq!(e.head_model_hash().unwrap(), None);
    go(&mut e, "RegisterHousehold", NO);
    assert_eq!(e.head_model_hash().unwrap(), Some(hash_of(SHOP)));
}

#[test]
fn sources_are_stored_and_reload_to_the_same_model() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    go(&mut e, "RegisterHousehold", NO);
    let row = c
        .query_one("SELECT descriptor_set, cel_json FROM model", &[])
        .unwrap();
    let (ds, cel) = files(SHOP);
    assert_eq!(row.get::<_, Vec<u8>>(0), ds);
    assert_eq!(row.get::<_, Vec<u8>>(1), cel);
    let hash = hash_of(SHOP);
    let m = e.load_stored_model(&hash).unwrap();
    assert_eq!(m.hash(), hash);
    let mut again = Engine::connect_unverified(
        &format!(
            "{}?options=-c%20search_path%3D{}",
            common::dsn().unwrap(),
            schema(&mut c)
        ),
        m,
    )
    .unwrap();
    go(&mut again, "RegisterFood", NO);
    assert!(again.replay().unwrap().ok());
    assert!(matches!(
        e.load_stored_model("nope"),
        Err(EngineError::Model(m)) if m[0].contains("nope")
    ));
}

fn schema(c: &mut postgres::Client) -> String {
    c.query_one("SELECT current_schema()", &[]).unwrap().get(0)
}

#[test]
fn a_different_model_is_refused_and_writes_nothing() {
    let Some((mut a, mut c)) = fresh(SHOP) else {
        return;
    };
    a.migrate().unwrap();
    let h = go(&mut a, "RegisterHousehold", NO).created["household"][0].clone();
    let before = counts(&mut c);
    let other = other();
    let mut b = engine_on(&mut c, &other);
    let err = b.fire(&req("RegisterFood", NO, json!({}))).unwrap_err();
    let EngineError::ModelMismatch { head, engine } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(
        (head.as_str(), engine.as_str()),
        (hash_of(SHOP).as_str(), hash_of(&other).as_str())
    );
    let msg = err.to_string();
    assert!(
        msg.contains(head) && msg.contains(engine) && msg.contains("verified migration"),
        "{msg}"
    );
    assert_eq!(counts(&mut c), before);
    let rows: i64 = c
        .query_one("SELECT count(*) FROM model", &[])
        .unwrap()
        .get(0);
    assert_eq!(rows, 1, "the refused model left no row");
    assert!(matches!(
        b.begin_batch(),
        Err(EngineError::ModelMismatch { .. })
    ));
    assert!(matches!(b.commit_batch(), Err(EngineError::Batch(_))));
    assert!(b.get_related("Household", &h).unwrap().is_some());
    go(&mut a, "RegisterFood", NO);
}

#[test]
fn an_engine_with_a_cached_model_row_stops_writing_when_the_head_moves() {
    let Some((mut a, mut c)) = fresh(SHOP) else {
        return;
    };
    a.migrate().unwrap();
    go(&mut a, "RegisterHousehold", NO);
    go(&mut a, "RegisterFood", NO); // `a` has cached its model row now
    common::move_head_to(&mut c, &other());
    let before = counts(&mut c);
    let err = a.fire(&req("RegisterFood", NO, json!({}))).unwrap_err();
    assert!(matches!(err, EngineError::ModelMismatch { .. }), "{err:?}");
    assert_eq!(counts(&mut c), before);
}

/// 60 rounds (the suite's loop, about 11 s); `CONFORM_RACE_ROUNDS=300` for a longer one.
fn race_rounds() -> usize {
    std::env::var("CONFORM_RACE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
}

#[test]
fn engines_with_different_models_race_and_exactly_one_writes() {
    if common::dsn().is_none() {
        return;
    }
    for _ in 0..race_rounds() {
        let Some((mut first, mut c)) = fresh(SHOP) else {
            return;
        };
        first.migrate().unwrap(); // empty log: the head is up for grabs
        drop(first);
        let (dsn, other) = (
            format!(
                "{}?options=-c%20search_path%3D{}",
                common::dsn().unwrap(),
                schema(&mut c)
            ),
            other(),
        );
        let barrier = Arc::new(Barrier::new(2));
        let run = |src: String| {
            let (dsn, barrier) = (dsn.clone(), barrier.clone());
            std::thread::spawn(move || {
                let m = unverified(&src).unwrap();
                let mut e = Engine::connect_unverified(&dsn, m).unwrap();
                barrier.wait();
                e.fire(&req("RegisterHousehold", NO, json!({}))).map(|_| ())
            })
        };
        let results = [run(SHOP.to_string()), run(other.clone())].map(|t| t.join().unwrap());
        let ok = results.iter().filter(|r| r.is_ok()).count();
        let refused = results
            .iter()
            .filter(|r| matches!(r, Err(EngineError::ModelMismatch { .. })))
            .count();
        assert_eq!((ok, refused), (1, 1), "{results:?}");
        let models: i64 = c
            .query_one(
                "SELECT count(DISTINCT m.hash) FROM event e JOIN model m ON m.id = e.model_id",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(models, 1);
    }
}

#[test]
fn a_batch_holds_the_shared_head_lock_until_it_ends() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    go(&mut e, "RegisterHousehold", NO);
    let try_exclusive = format!("SELECT pg_try_advisory_xact_lock({HEAD_LOCK})");
    let can_move_head = |c: &mut postgres::Client| -> bool {
        let mut tx = c.transaction().unwrap();
        tx.query_one(&try_exclusive, &[]).unwrap().get(0)
    };
    assert!(can_move_head(&mut c));
    e.begin_batch().unwrap();
    assert!(!can_move_head(&mut c));
    go(&mut e, "RegisterFood", NO);
    assert!(!can_move_head(&mut c));
    e.commit_batch().unwrap();
    assert!(can_move_head(&mut c));
    e.begin_batch().unwrap();
    assert!(!can_move_head(&mut c));
    e.rollback_batch().unwrap();
    assert!(can_move_head(&mut c));
}

/// The interleaving that let two models write to an empty log: B decides the log is empty (its batch
/// begins, read-only), A then writes the first event and commits, and B's first firing must still be
/// refused, because it re-reads the head after A's commit.
#[test]
fn a_batch_that_began_on_an_empty_log_is_refused_after_another_model_wrote_first() {
    let Some((mut b, mut c)) = fresh(SHOP) else {
        return;
    };
    b.migrate().unwrap();
    b.begin_batch().unwrap(); // empty log: nothing to refuse yet, nothing written
    let mut a = engine_on(&mut c, &other());
    go(&mut a, "RegisterHousehold", NO);
    let err = b
        .fire(&req("RegisterHousehold", NO, json!({})))
        .unwrap_err();
    assert!(matches!(err, EngineError::ModelMismatch { .. }), "{err:?}");
    assert!(matches!(b.commit_batch(), Err(EngineError::Batch(_))));
    assert_eq!(counts(&mut c)[0], 1);
    assert_eq!(a.head_model_hash().unwrap(), Some(hash_of(&other())));
}

#[test]
fn the_first_event_decides_the_head_in_both_orders() {
    for first_is_shop in [true, false] {
        let Some((mut e, mut c)) = fresh(SHOP) else {
            return;
        };
        e.migrate().unwrap();
        let mut o = engine_on(&mut c, &other());
        let (w, l) = if first_is_shop {
            (&mut e, &mut o)
        } else {
            (&mut o, &mut e)
        };
        go(w, "RegisterHousehold", NO);
        let err = l.fire(&req("RegisterFood", NO, json!({}))).unwrap_err();
        assert!(matches!(err, EngineError::ModelMismatch { .. }), "{err:?}");
    }
}

#[test]
fn a_comment_in_the_model_leaves_the_log_open_to_it() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    go(&mut e, "RegisterHousehold", NO);
    let commented = format!("// Why this model is as it is.\n\n{SHOP}");
    assert_ne!(files(&commented).0, files(SHOP).0);
    let mut other = engine_on(&mut c, &commented);
    go(&mut other, "RegisterFood", NO);
    go(&mut e, "RegisterFood", NO);
    assert!(other.replay().unwrap().ok());
}
