#![allow(clippy::result_large_err)]
mod common;
use common::*;
use serde_json::json;

const IMMUTABLE_TABLES: [(&str, &str); 10] = [
    ("event", "type"),
    ("object", "type"),
    ("event_object", "qualifier"),
    ("object_change", "state"),
    ("object_value", "value"),
    ("object_object", "op"),
    ("event_emitted", "payload"),
    ("received", "channel"),
    ("expired", "leave_by"),
    ("model", "hash"),
];

fn row_count(c: &mut postgres::Client, table: &str) -> i64 {
    c.query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .unwrap()
        .get(0)
}

fn has_trigger(c: &mut postgres::Client, table: &str) -> bool {
    c.query_one(
        "SELECT count(*) > 0 FROM information_schema.triggers
         WHERE trigger_name = 'conform_append_only'
           AND event_object_table = $1
           AND trigger_schema = current_schema()",
        &[&table],
    )
    .unwrap()
    .get(0)
}

fn assert_reject(c: &mut postgres::Client, sql: &str) {
    let err = c.batch_execute(sql).unwrap_err();
    let db = err.as_db_error().expect("a database error");
    assert_eq!(
        db.code().code(),
        "23001",
        "expected restrict_violation for: {sql}, got: {db}"
    );
    assert!(
        db.message().contains("append-only"),
        "message should mention append-only: {}",
        db.message()
    );
}

#[test]
fn every_immutable_table_rejects_update_and_delete() {
    let Some((mut e, mut c)) = fresh(MIG_V1) else {
        return;
    };
    e.migrate().unwrap();
    fill_v1(&mut e);
    for (table, col) in IMMUTABLE_TABLES {
        let before = row_count(&mut c, table);
        if before == 0 {
            continue;
        }
        assert_reject(
            &mut c,
            &format!(
                "UPDATE {table} SET {col} = {col} WHERE ctid = (SELECT min(ctid) FROM {table})"
            ),
        );
        assert_eq!(
            row_count(&mut c, table),
            before,
            "UPDATE should not have changed {table}"
        );
        assert_reject(
            &mut c,
            &format!("DELETE FROM {table} WHERE ctid = (SELECT min(ctid) FROM {table})"),
        );
        assert_eq!(
            row_count(&mut c, table),
            before,
            "DELETE should not have changed {table}"
        );
    }
}

#[test]
fn mutable_tables_are_not_blocked() {
    let Some((mut e, mut c)) = fresh(MIG_V1) else {
        return;
    };
    e.migrate().unwrap();
    fill_v1(&mut e);
    for table in [
        "log_head",
        "timers",
        "incoming",
        "service",
        "call",
        "call_object",
        "schema_version",
    ] {
        assert!(
            !has_trigger(&mut c, table),
            "mutable table {table} should NOT have conform_append_only"
        );
    }
}

#[test]
fn normal_engine_operations_succeed_with_triggers_active() {
    let Some((dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    for (table, _) in IMMUTABLE_TABLES {
        assert!(has_trigger(&mut c, table), "trigger missing on {table}");
    }
    let mut new = v2_engine(&dsn);
    apply_1_2(&mut new).unwrap();
    go(&mut new, "Finish", &[("item", &ids.b)]);
    go(&mut new, "Ship", &[("item", &ids.b)]);
    new.fire(&req(
        "AddItem",
        NO,
        json!({"key": "n", "bin_id": "bin", "qty": 4}),
    ))
    .unwrap();
    let r = new.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
    for (table, _) in IMMUTABLE_TABLES {
        assert!(has_trigger(&mut c, table), "trigger lost on {table}");
    }
}
