#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::json;

fn shop(e: &mut Engine) -> (String, String) {
    e.migrate().unwrap();
    let hh = go(e, "RegisterHousehold", NO).created["household"][0].clone();
    let l = go(e, "ProvisionList", &[("household", &hh)]).created["list"][0].clone();
    let f = go(e, "RegisterFood", NO).created["food"][0].clone();
    (l, f)
}

fn add(e: &mut Engine, l: &str, f: &str) -> Result<String, EngineError> {
    let r = req(
        "AddNewLine",
        &[("list", l), ("food", f)],
        json!({"quantity": 1}),
    );
    Ok(e.fire(&r)?.created["item"][0].clone())
}

#[test]
fn a_batch_commits_all_firings_and_each_sees_the_earlier_ones() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (l, f) = shop(&mut e);
    let before = counts(&mut c);
    e.begin_batch().unwrap();
    let item = add(&mut e, &l, &f).unwrap();
    go(
        &mut e,
        "CheckItem",
        &[("item", &item), ("list", &l), ("food", &f)],
    );
    assert_eq!(counts(&mut c), before); // not visible to other connections until commit
    e.commit_batch().unwrap();
    assert_ne!(counts(&mut c), before);
    assert_eq!(
        e.get_related("ShoppingItem", &item)
            .unwrap()
            .unwrap()
            .object
            .state,
        "checked"
    );
}

#[test]
fn a_rejected_firing_rolls_the_whole_batch_back() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (l, f) = shop(&mut e);
    let before = counts(&mut c);
    e.begin_batch().unwrap();
    add(&mut e, &l, &f).unwrap();
    let err = add(&mut e, &l, &f).unwrap_err();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert_eq!(counts(&mut c), before); // already rolled back, before anyone asks
    let err = add(&mut e, &l, &f).unwrap_err();
    assert!(matches!(err, EngineError::Batch(_)), "{err:?}");
    assert!(matches!(e.commit_batch(), Err(EngineError::Batch(_))));
    assert_eq!(counts(&mut c), before);
    add(&mut e, &l, &f).unwrap();
}

#[test]
fn rollback_discards_and_batches_do_not_nest() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (l, f) = shop(&mut e);
    let before = counts(&mut c);
    e.begin_batch().unwrap();
    assert!(matches!(e.begin_batch(), Err(EngineError::Batch(_))));
    add(&mut e, &l, &f).unwrap();
    e.rollback_batch().unwrap();
    assert_eq!(counts(&mut c), before);
    assert!(matches!(e.commit_batch(), Err(EngineError::Batch(_)))); // no batch open
}

#[test]
fn a_repeated_event_id_inside_a_batch_is_deduplicated() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (l, f) = shop(&mut e);
    let r = req(
        "AddNewLine",
        &[("list", l), ("food", f)],
        json!({"quantity": 1}),
    );
    e.begin_batch().unwrap();
    let first = e.fire(&r).unwrap();
    let again = e.fire(&r).unwrap();
    e.commit_batch().unwrap();
    assert!(!first.deduplicated && again.deduplicated);
    assert_eq!(first.event_id, again.event_id);
    let n: i64 = c
        .query_one("SELECT count(*) FROM event WHERE type = 'AddNewLine'", &[])
        .unwrap()
        .get(0);
    assert_eq!(n, 1);
}
