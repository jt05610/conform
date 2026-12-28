mod common;
use common::*;
use conform_engine::Engine;
use serde_json::json;

fn session(e: &mut Engine) {
    e.migrate().unwrap();
    let h = go(e, "RegisterHousehold", NO).created["household"][0].clone();
    let f = go(e, "RegisterFood", NO).created["food"][0].clone();
    let l = go(e, "ProvisionList", &[("household", &h)]).created["list"][0].clone();
    let add = e
        .fire(&common::req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            json!({"quantity": 2}),
        ))
        .unwrap();
    let i = add.created["item"][0].clone();
    let b = [("item", &i), ("list", &l), ("food", &f)];
    go(e, "CheckItem", &b);
    go(e, "UncheckItem", &b);
    go(e, "RemoveUncheckedItem", &b);
}

#[test]
fn replay_accepts_engine_log() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    session(&mut e);
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    assert_eq!(r.events, 7);
}

#[test]
fn replay_of_empty_log_is_ok() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    let r = e.replay().unwrap();
    assert!(r.ok());
    assert_eq!(r.events, 0);
}

#[test]
fn replay_detects_tampered_event_type() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    session(&mut e);
    c.batch_execute(
        "ALTER TABLE event DISABLE TRIGGER conform_append_only;
         UPDATE event SET type = 'CheckItem' WHERE type = 'AddNewLine';
         ALTER TABLE event ENABLE TRIGGER conform_append_only;",
    )
    .unwrap();
    let r = e.replay().unwrap();
    assert!(!r.violations.is_empty());
}

/// The log was written by one model and replayed by an engine holding another one with the same net:
/// the history is checked under the stored version, so nothing is flagged, and the other engine may not write.
#[test]
fn replay_checks_history_under_the_model_that_wrote_it() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    session(&mut e);
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let dsn = format!(
        "{}?options=-c%20search_path%3D{schema}",
        common::dsn().unwrap()
    );
    let other = variant(SHOP, "Comment");
    let m = unverified(&other).unwrap();
    let mut b = Engine::connect_unverified(&dsn, m).unwrap();
    let r = b.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    assert_eq!(r.events, 7);
    let head = b.head_model_hash().unwrap().unwrap();
    assert_eq!(head, hash_of(SHOP));
}

fn stricter() -> String {
    let s = SHOP.replace(
        r#"guard: "request.quantity > 0 &&"#,
        r#"guard: "request.quantity > 5 &&"#,
    );
    assert_ne!(s, SHOP);
    s
}

fn two_segments() -> (Engine, postgres::Client, String, String) {
    let (mut a, mut c) = fresh(SHOP).unwrap();
    a.migrate().unwrap();
    let h = go(&mut a, "RegisterHousehold", NO).created["household"][0].clone();
    let f = go(&mut a, "RegisterFood", NO).created["food"][0].clone();
    let l = go(&mut a, "ProvisionList", &[("household", &h)]).created["list"][0].clone();
    let i = a
        .fire(&common::req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            json!({"quantity": 2}),
        ))
        .unwrap()
        .created["item"][0]
        .clone();
    let strict = stricter();
    let hash_b = common::move_head_to(&mut c, &strict);
    let mut b = common::engine_on(&mut c, &strict);
    let t = [("item", &i), ("list", &l), ("food", &f)];
    go(&mut b, "CheckItem", &t);
    go(&mut b, "UncheckItem", &t);
    let hash_a = hash_of(SHOP);
    (b, c, hash_a, hash_b)
}

#[test]
fn replay_checks_each_segment_under_its_own_model_and_reports_the_unmigrated_change() {
    if common::dsn().is_none() {
        return;
    }
    let (mut b, mut c, hash_a, hash_b) = two_segments();
    let r = b.replay().unwrap();
    assert!(r.violations.is_empty(), "{:?}", r.violations); // quantity 2 passed under the old guard
    assert_eq!(r.events, 6);
    assert_eq!(r.mismatches.len(), 1, "{:?}", r.mismatches);
    let m = &r.mismatches[0];
    let first_b: i64 = c
        .query_one(
            "SELECT min(id) FROM event WHERE model_id = (SELECT model_id FROM log_head)",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(m.contains("model changed without a migration"), "{m}");
    assert!(m.contains(&format!("event {first_b}")), "{m}");
    assert!(m.contains(&hash_a) && m.contains(&hash_b), "{m}");
}

#[test]
fn migration_events_are_reserved_and_a_malformed_one_is_a_mismatch() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    session(&mut e);
    let err = e
        .fire(&common::req(conform_engine::MIGRATION_EVENT, NO, json!({})))
        .unwrap_err();
    assert!(
        matches!(err, conform_engine::EngineError::Unsupported(_)),
        "{err:?}"
    );
    c.execute(
        "INSERT INTO event (uuid, model_id, type, time, attributes)
         SELECT gen_random_uuid(), model_id, 'conform.migration', now(), '{}' FROM event LIMIT 1",
        &[],
    )
    .unwrap();
    let r = e.replay().unwrap();
    assert!(
        r.mismatches
            .iter()
            .any(|m| m.contains("the stored migration is unreadable")),
        "{:?}",
        r.mismatches
    );
}
