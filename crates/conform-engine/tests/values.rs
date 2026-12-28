//! Attribute values are stored once, as deltas (`object_value`): a creation assigns every attribute, a change only
//! those it changed, a removal is a NULL value.
mod common;
use common::*;
use serde_json::{json, Value};

fn values_at(c: &mut postgres::Client, object: &str, event: i64) -> Vec<(String, Option<Value>)> {
    c.query(
        "SELECT attribute, value FROM object_value
         WHERE object_id = (SELECT id FROM object WHERE external_id = $1) AND event_id = $2 ORDER BY attribute",
        &[&object, &event],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

fn change_events(c: &mut postgres::Client, object: &str) -> Vec<i64> {
    c.query(
        "SELECT event_id FROM object_change WHERE object_id = (SELECT id FROM object WHERE external_id = $1) ORDER BY 1",
        &[&object],
    )
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

fn some(v: Value) -> Option<Value> {
    Some(v)
}

#[test]
fn a_creation_assigns_every_attribute_and_a_state_change_assigns_none() {
    let Some((_dsn, mut old, mut c, ids)) = world_v1() else {
        return;
    };
    // gamma: AddItem (qty 2, reserved 1), then Pick and Finish, which change only its state
    let events = change_events(&mut c, &ids.c);
    assert_eq!(events.len(), 3);
    assert_eq!(
        values_at(&mut c, &ids.c, events[0]),
        [
            ("batch".to_string(), some(json!(9))),
            ("bin_id".to_string(), some(json!("bin"))),
            ("qty".to_string(), some(json!(2))),
            ("reserved".to_string(), some(json!(1))),
        ]
    );
    assert!(values_at(&mut c, &ids.c, events[1]).is_empty());
    assert!(values_at(&mut c, &ids.c, events[2]).is_empty());
    let n: i64 = c
        .query_one(
            "SELECT count(*) FROM object_value WHERE object_id = (SELECT id FROM object WHERE external_id = $1)",
            &[&ids.c],
        )
        .unwrap()
        .get(0);
    assert_eq!(n, 4, "only the creation assigned values");
    let now = old.get_related("Item", &ids.c).unwrap().unwrap().object;
    assert_eq!(now.state, "done");
    assert_eq!(
        now.attributes,
        json!({"batch": 9, "bin_id": "bin", "qty": 2, "reserved": 1})
    );
}

#[test]
fn a_migration_assigns_only_what_it_changed_and_a_dropped_field_is_a_null_value() {
    let Some((dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    let ev = apply_1_2(&mut new).unwrap().event_id.unwrap();
    // alpha: reserved 7, so held = 14; tag is set to 10; batch is dropped. qty and reserved are unchanged.
    assert_eq!(
        values_at(&mut c, &ids.a, ev),
        [
            ("batch".to_string(), None),
            ("held".to_string(), some(json!(14))),
            ("tag".to_string(), some(json!(10))),
        ]
    );
    let a = new.get_related("Item", &ids.a).unwrap().unwrap().object;
    assert_eq!(
        a.attributes,
        json!({"bin_id": "bin", "qty": 5, "reserved": 7, "held": 14, "tag": 10})
    );
    let out = new.replay().unwrap();
    assert!(out.ok(), "{:?} {:?}", out.violations, out.mismatches);
}

fn history_rows_read(c: &mut postgres::Client, sql: &str) -> f64 {
    let plan: Value = c
        .query_one(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"), &[])
        .unwrap()
        .get(0);
    fn walk(n: &Value, sum: &mut f64) {
        let rel = n["Relation Name"].as_str().unwrap_or("");
        if rel == "object_change" || rel == "object_value" {
            let loops = n["Actual Loops"].as_f64().unwrap_or(1.0);
            let rows = n["Actual Rows"].as_f64().unwrap_or(0.0)
                + n["Rows Removed by Filter"].as_f64().unwrap_or(0.0)
                + n["Rows Removed by Index Recheck"].as_f64().unwrap_or(0.0);
            *sum += rows * loops;
        }
        for k in ["Plans"] {
            if let Some(children) = n[k].as_array() {
                for ch in children {
                    walk(ch, sum);
                }
            }
        }
    }
    let mut sum = 0.0;
    walk(&plan[0]["Plan"], &mut sum);
    sum
}

#[test]
fn reading_current_state_does_not_read_history() {
    let Some((_dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    c.batch_execute(
        "CREATE TEMP TABLE hot AS
           WITH e AS (
             INSERT INTO event (uuid, model_id, type, time, attributes)
             SELECT gen_random_uuid(), (SELECT model_id FROM log_head), 'Synthetic', now(), '{}'
             FROM generate_series(1, 5000) RETURNING id)
           SELECT id FROM e;",
    )
    .unwrap();
    let a = internal(&mut c, &ids.a);
    c.execute(
        "INSERT INTO object_change (event_id, object_id, state) SELECT id, $1, 'new' FROM hot",
        &[&a],
    )
    .unwrap();
    c.execute(
        "INSERT INTO object_value (object_id, attribute, event_id, value) SELECT $1, 'qty', id, to_jsonb(id) FROM hot",
        &[&a],
    )
    .unwrap();
    c.batch_execute("ANALYZE object_change; ANALYZE object_value;")
        .unwrap();
    let last: i64 = c.query_one("SELECT max(id) FROM hot", &[]).unwrap().get(0);
    let row = c
        .query_one(
            "SELECT state, attributes FROM object_current WHERE type = 'Item' AND id = $1",
            &[&ids.a],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "new");
    assert_eq!(row.get::<_, Value>(1)["qty"], json!(last));
    for sql in [
        format!(
            "SELECT * FROM object_current WHERE type = 'Item' AND id = '{}'",
            ids.a
        ),
        format!(
            "SELECT * FROM object_current WHERE type = 'Item' AND id = '{}'",
            ids.b
        ),
        format!("SELECT * FROM object_latest WHERE id = ANY('{{{a}}}')"),
        "SELECT * FROM object_latest".to_string(),
    ] {
        let read = history_rows_read(&mut c, &sql);
        assert!(read <= 60.0, "{sql}: read {read} rows of history");
    }
}
