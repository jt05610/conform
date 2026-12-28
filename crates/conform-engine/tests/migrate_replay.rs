//! Replay through migration events.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::Engine;
use serde_json::json;

fn replay_ok(e: &mut Engine) -> usize {
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    r.events
}

#[test]
fn a_migrated_log_replays_clean_before_and_after_new_firings() {
    let Some((dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    let before = max_event(&mut c) as usize;
    let mut new = v2_engine(&dsn);
    apply_1_2(&mut new).unwrap();
    assert_eq!(
        replay_ok(&mut new),
        before + 1,
        "the migration event counts"
    );
    go(&mut new, "Finish", &[("item", &ids.b)]);
    go(&mut new, "Ship", &[("item", &ids.c)]);
    new.fire(&req(
        "AddItem",
        NO,
        json!({"key": "n", "bin_id": "bin", "qty": 4}),
    ))
    .unwrap();
    go(&mut new, "Ship", &[("item", &ids.b)]);
    assert_eq!(replay_ok(&mut new), before + 5);
}

const DISABLE_APPEND_ONLY: &str = "\
    ALTER TABLE event DISABLE TRIGGER conform_append_only;\
    ALTER TABLE object DISABLE TRIGGER conform_append_only;\
    ALTER TABLE event_object DISABLE TRIGGER conform_append_only;\
    ALTER TABLE object_change DISABLE TRIGGER conform_append_only;\
    ALTER TABLE object_value DISABLE TRIGGER conform_append_only;\
    ALTER TABLE object_object DISABLE TRIGGER conform_append_only;\
    ALTER TABLE event_emitted DISABLE TRIGGER conform_append_only;\
    ALTER TABLE received DISABLE TRIGGER conform_append_only;\
    ALTER TABLE expired DISABLE TRIGGER conform_append_only;\
    ALTER TABLE model DISABLE TRIGGER conform_append_only;";
const ENABLE_APPEND_ONLY: &str = "\
    ALTER TABLE event ENABLE TRIGGER conform_append_only;\
    ALTER TABLE object ENABLE TRIGGER conform_append_only;\
    ALTER TABLE event_object ENABLE TRIGGER conform_append_only;\
    ALTER TABLE object_change ENABLE TRIGGER conform_append_only;\
    ALTER TABLE object_value ENABLE TRIGGER conform_append_only;\
    ALTER TABLE object_object ENABLE TRIGGER conform_append_only;\
    ALTER TABLE event_emitted ENABLE TRIGGER conform_append_only;\
    ALTER TABLE received ENABLE TRIGGER conform_append_only;\
    ALTER TABLE expired ENABLE TRIGGER conform_append_only;\
    ALTER TABLE model ENABLE TRIGGER conform_append_only;";

fn tamper(sql: &str, expect: &str) {
    let Some((dsn, _old, mut c, _ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    let ev = apply_1_2(&mut new).unwrap().event_id.unwrap();
    replay_ok(&mut new);
    c.batch_execute(DISABLE_APPEND_ONLY).unwrap();
    c.execute(sql, &[&ev]).unwrap();
    c.batch_execute(ENABLE_APPEND_ONLY).unwrap();
    let r = new.replay().unwrap();
    assert!(!r.ok());
    assert!(
        r.mismatches.iter().any(|m| m.contains(expect)),
        "{expect}: {:?} {:?}",
        r.mismatches,
        r.violations
    );
}

#[test]
fn a_tampered_migration_row_is_caught_with_a_precise_mismatch() {
    tamper(
        "UPDATE object_value SET value = '999' WHERE event_id = $1 AND attribute = 'held'
         AND object_id IN (SELECT object_id FROM object_value WHERE attribute = 'reserved' AND value = '7')",
        "attribute held replay 14",
    );
    tamper(
        "UPDATE object_change SET state = 'new' WHERE event_id = $1 AND state = 'removed'",
        "replay state Some(\"removed\"), view new",
    );
}

#[test]
fn a_tampered_stored_mapping_is_caught() {
    tamper(
        "UPDATE event SET attributes = jsonb_set(attributes, '{ir,new_types}', '[\"Ghost\"]')
         WHERE id = $1",
        "does not hash to its mapping_hash",
    );
    tamper(
        "UPDATE event SET attributes = jsonb_set(attributes, '{from_hash}', '\"nope\"') WHERE id = $1",
        "from_hash differs",
    );
}

#[test]
fn a_tampered_request_from_before_the_migration_is_caught_through_the_value_the_mapping_read() {
    let Some((dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    apply_1_2(&mut new).unwrap();
    // The mapping reads `reserved`, which replay derives from the request that set it, so another
    // number there makes the derived `held` disagree with the stored one.
    c.batch_execute("ALTER TABLE event DISABLE TRIGGER conform_append_only")
        .unwrap();
    c.execute(
        "UPDATE event SET attributes = jsonb_set(attributes, '{request,reserved}', '8')
         WHERE id = (SELECT min(event_id) FROM object_change
                     WHERE object_id = (SELECT id FROM object WHERE external_id = $1))",
        &[&ids.a],
    )
    .unwrap();
    c.batch_execute("ALTER TABLE event ENABLE TRIGGER conform_append_only")
        .unwrap();
    let r = new.replay().unwrap();
    assert!(
        r.mismatches
            .iter()
            .any(|m| m.contains("attribute held replay 16")),
        "{:?}",
        r.mismatches
    );
}

#[test]
fn successive_migrations_replay() {
    let Some((dsn, _old, _c, ids)) = world_v1() else {
        return;
    };
    let mut v2 = v2_engine(&dsn);
    apply_1_2(&mut v2).unwrap();
    go(&mut v2, "Finish", &[("item", &ids.b)]);
    let v3 = variant(MIG_V2, "VersionThree");
    let m23 = r#"type { name: "Item" field { name: "tag" value: "old.tag + 1" } }"#;
    let report = migration_report(MIG_V2, &v3, m23).to_string();
    let mut e3 = verified_engine(&dsn, &v3);
    let s = apply(&mut e3, uuid::Uuid::new_v4(), MIG_V2, m23, &report).unwrap();
    assert!(s.applied && s.objects_changed == 4, "{s:?}");
    assert_eq!(
        e3.get_related("Item", &ids.a)
            .unwrap()
            .unwrap()
            .object
            .attributes["tag"],
        11
    );
    go(&mut e3, "Ship", &[("item", &ids.b)]);
    let v4 = variant(&v3, "VersionFour");
    let m34 = r#"type { name: "Item" field { name: "tag" value: "old.tag * 2 + old.reserved" } }"#;
    let report = migration_report(&v3, &v4, m34).to_string();
    let mut e4 = verified_engine(&dsn, &v4);
    apply(&mut e4, uuid::Uuid::new_v4(), &v3, m34, &report).unwrap();
    assert_eq!(
        e4.get_related("Item", &ids.a)
            .unwrap()
            .unwrap()
            .object
            .attributes["tag"],
        11 * 2 + 7
    );
    go(&mut e4, "AddBin", NO);
    replay_ok(&mut e4);
    assert!(matches!(
        e3.fire(&req("AddBin", NO, json!({}))),
        Err(conform_engine::EngineError::ModelMismatch { .. })
    ));
}
