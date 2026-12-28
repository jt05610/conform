mod common;
use common::*;
use conform_engine::Engine;
use conform_engine::{EngineError, Model};

#[test]
fn migrate_is_idempotent() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    e.migrate().unwrap();
    let mut names = |kind: &str| -> Vec<String> {
        c.query(
            &format!(
                "SELECT {kind}name FROM pg_{kind}s WHERE schemaname = current_schema() ORDER BY 1"
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
    };
    assert_eq!(
        names("table"),
        [
            "call",
            "call_object",
            "event",
            "event_emitted",
            "event_object",
            "expired",
            "incoming",
            "log_head",
            "model",
            "object",
            "object_change",
            "object_object",
            "object_value",
            "received",
            "schema_version",
            "service",
            "timers"
        ]
    );
    assert_eq!(
        names("view"),
        [
            "object_current",
            "object_latest",
            "relation_current",
            "relation_latest"
        ]
    );
}

#[test]
fn load_accepts_fixture() {
    unverified(SHOP).unwrap_or_else(|e| panic!("{e}"));
}

fn unverified_msg(r: Result<Model, EngineError>) -> String {
    match r {
        Err(EngineError::Unverified(m)) => m,
        Err(e) => panic!("wrong error: {e:?}"),
        Ok(_) => panic!("model was accepted"),
    }
}

#[test]
fn load_verified_accepts_matching_passing_report() {
    let report = report_json(SHOP, "proved");
    let m = Model::load_verified(&files(SHOP).0, &files(SHOP).1, &report).unwrap();
    assert!(m.is_verified());
    assert_eq!(m.hash(), hash_of(SHOP));
    assert!(!unverified(SHOP).unwrap().is_verified());
}

#[test]
fn load_verified_refuses_wrong_hash() {
    let report = report_json(SHOP, "proved");
    let changed = variant(SHOP, "Edited");
    let (ds, cel) = files(&changed);
    let msg = unverified_msg(Model::load_verified(&ds, &cel, &report));
    assert!(msg.contains("hash"), "{msg}");
}

#[test]
fn load_verified_refuses_changed_descriptor_set() {
    let report = report_json(SHOP, "proved");
    let (mut other, cel) = files(SHOP);
    other.extend_from_slice(&[0x5a, 0x00]); // an unknown field at the end of the message
    let msg = unverified_msg(Model::load_verified(&other, &cel, &report));
    assert!(msg.contains("hash"), "{msg}");
}

#[test]
fn load_verified_refuses_non_passing_report() {
    for status in [
        "counterexample",
        "inconclusive",
        "missing_tool",
        "unsupported_input",
        "execution_failure",
        "exported",
        "bounded_model_checked",
    ] {
        let report = report_json(SHOP, status);
        let msg = unverified_msg(Model::load_verified(
            &files(SHOP).0,
            &files(SHOP).1,
            &report,
        ));
        assert!(msg.contains("status") && msg.contains(status), "{msg}");
    }
    let hash = hash_of(SHOP);
    let report = serde_json::json!({ "model_hash": hash }).to_string();
    let msg = unverified_msg(Model::load_verified(
        &files(SHOP).0,
        &files(SHOP).1,
        &report,
    ));
    assert!(msg.contains("status"), "{msg}");
}

#[test]
fn load_verified_refuses_garbage() {
    for text in ["", "not json"] {
        let msg = unverified_msg(Model::load_verified(&files(SHOP).0, &files(SHOP).1, text));
        assert!(msg.contains("JSON"), "{msg}");
    }
    for text in ["[]", "{}", r#"{"model_hash": 7}"#] {
        let msg = unverified_msg(Model::load_verified(&files(SHOP).0, &files(SHOP).1, text));
        assert!(msg.contains("model_hash"), "{msg}");
    }
}

#[test]
fn connect_refuses_unverified_model() {
    let Some(dsn) = fresh_dsn() else {
        return;
    };
    let m = unverified(SHOP).unwrap();
    assert!(matches!(
        Engine::connect(&dsn, m),
        Err(EngineError::Unverified(_))
    ));
    let report = report_json(SHOP, "proved");
    let m = Model::load_verified(&files(SHOP).0, &files(SHOP).1, &report).unwrap();
    Engine::connect(&dsn, m).unwrap();
}

#[test]
#[allow(clippy::result_large_err)] // the closure returns EngineError, which clippy 1.98 flags
fn load_verified_refuses_weakened_report() {
    let with = |weakened: serde_json::Value| {
        let mut r: serde_json::Value = serde_json::from_str(&report_json(SHOP, "proved")).unwrap();
        r["weakened"] = weakened;
        Model::load_verified(&files(SHOP).0, &files(SHOP).1, &r.to_string())
    };
    for entry in [
        "no_termination_check",
        "no_reachability_check",
        "allow_deadlock",
        "any_check",
    ] {
        let msg = unverified_msg(with(serde_json::json!([entry])));
        assert!(msg.contains(entry), "{msg}");
    }
    let msg = unverified_msg(with(serde_json::json!(["allow_deadlock", "any_check"])));
    assert!(
        msg.contains("allow_deadlock") && msg.contains("any_check"),
        "{msg}"
    );
    for bad in [
        serde_json::Value::Null,
        serde_json::json!("allow_deadlock"),
        serde_json::json!([1]),
    ] {
        let msg = unverified_msg(with(bad));
        assert!(msg.contains("weakened"), "{msg}");
    }
    with(serde_json::json!([])).unwrap();
}

#[test]
fn a_database_error_says_what_the_server_said() {
    let Some((mut e, mut c)) = common::fresh(common::SHOP) else {
        return;
    };
    e.migrate().unwrap();
    let ins = "INSERT INTO model (hash, descriptor_set, cel_json) VALUES ('x', '', '')";
    c.execute(ins, &[]).unwrap();
    let err = conform_engine::EngineError::from(c.execute(ins, &[]).unwrap_err()).to_string();
    assert!(
        err.contains("duplicate key") && err.contains("model_hash_verified"),
        "{err}"
    );
}

/// Regression: `object_attributes_at` referenced `object_value` unqualified, so a schema-qualified
/// read of one schema's `object_current` resolved the attributes in the *caller's* search_path.
/// The reader below sits on the OTHER schema: each schema's rows must come back with their own
/// schema's values. Both schemas create their first item with the same internal id, so a wrong
/// resolution leaks the other schema's data instead of erroring.
#[test]
fn object_current_reads_only_its_own_schema() {
    let Some((mut ea, mut ca)) = common::fresh(common::MIG_V1) else {
        return;
    };
    let Some((mut eb, mut cb)) = common::fresh(common::MIG_V1) else {
        return;
    };
    ea.migrate().unwrap();
    eb.migrate().unwrap();
    let item_a = common::add_item(&mut ea, 5, 7, "alpha");
    let item_b = common::add_item(&mut eb, 3, 4, "beta");
    let schema = |c: &mut postgres::Client| -> String {
        c.query_one("SELECT current_schema()", &[]).unwrap().get(0)
    };
    let (schema_a, schema_b) = (schema(&mut ca), schema(&mut cb));
    for c in [&mut ca, &mut cb] {
        let protected: i64 = c.query_one(
            "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = current_schema() AND p.proname = 'object_attributes_at'
               AND format('search_path=pg_catalog, %I, pg_temp', current_schema()) = ANY(p.proconfig)",
            &[],
        ).unwrap().get(0);
        assert_eq!(
            protected, 1,
            "the function must bind to its own schema, not the caller's full path"
        );
    }
    let mut reader = postgres::Client::connect(
        &format!(
            "{}?options=-c%20search_path%3D{schema_b}",
            common::dsn().unwrap()
        ),
        postgres::NoTls,
    )
    .unwrap();
    for (s, item, want) in [(&schema_a, &item_a, "5"), (&schema_b, &item_b, "3")] {
        let qty: String = reader
            .query_one(
                &format!("SELECT attributes->>'qty' FROM {s}.object_current WHERE id = $1"),
                &[&item],
            )
            .unwrap_or_else(|e| {
                panic!("reading {s}.object_current from search_path {schema_b}: {e}")
            })
            .get(0);
        assert_eq!(
            qty, want,
            "{s}.object_current resolved attributes through the caller's search_path"
        );
    }
}
