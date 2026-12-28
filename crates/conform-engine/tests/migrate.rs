//! Applying a verified migration: what it writes, what it refuses, and that a refusal writes nothing.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError, MigrationSummary};
use serde_json::{json, Value};

fn item(e: &mut Engine, id: &str) -> conform_engine::StoredObject {
    e.get_related("Item", id).unwrap().unwrap().object
}

fn stock(e: &mut Engine, id: &str) -> conform_engine::StoredObject {
    e.get_related("Stock", id).unwrap().unwrap().object
}

fn applied(e: &mut Engine) -> MigrationSummary {
    let s = apply_1_2(e).unwrap();
    assert!(s.applied && !s.already_applied);
    s
}

fn refused_writes_nothing(
    c: &mut postgres::Client,
    old: &mut Engine,
    run: impl FnOnce() -> Result<MigrationSummary, EngineError>,
) -> EngineError {
    let before = (counts(c), log_fingerprint(c, i64::MAX));
    let models: i64 = c
        .query_one("SELECT count(*) FROM model", &[])
        .unwrap()
        .get(0);
    let head = old.head_model_hash().unwrap();
    let err = run().unwrap_err();
    assert_eq!((counts(c), log_fingerprint(c, i64::MAX)), before, "{err}");
    assert_eq!(
        c.query_one("SELECT count(*) FROM model", &[])
            .unwrap()
            .get::<_, i64>(0),
        models,
        "no model row either"
    );
    assert_eq!(old.head_model_hash().unwrap(), head, "head unchanged");
    go(old, "AddBin", NO); // the old engine still fires
    err
}

#[test]
fn adopting_decimal6_keeps_the_stored_integers_and_writes_no_rows() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut old = unverified_engine(&dsn, LEDGER_V0);
    old.migrate().unwrap();
    let open = |e: &mut Engine, n: i64| {
        e.fire(&req("OpenStock", NO, json!({"key": "s", "opening": n})))
            .unwrap()
            .created["stock"][0]
            .clone()
    };
    let s = open(&mut old, 1_500_000);
    let t = open(&mut old, -250_000);
    for amount in [100_000, 25] {
        old.fire(&req(
            "AddStock",
            &[("stock", &s)],
            json!({"key": "e", "amount": amount}),
        ))
        .unwrap();
    }
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let before = log_fingerprint(&mut c, i64::MAX);
    let stored_before: Vec<Value> = [&s, &t].map(|i| stock(&mut old, i).attributes).to_vec();

    let mut new = verified_engine(&dsn, LEDGER_V1);
    let report = migration_report(LEDGER_V0, LEDGER_V1, LEDGER_ADOPT);
    let sum = apply(
        &mut new,
        uuid::Uuid::new_v4(),
        LEDGER_V0,
        LEDGER_ADOPT,
        &report.to_string(),
    )
    .unwrap();
    assert_eq!((sum.objects_examined, sum.objects_changed), (4, 0));
    let ev = sum.event_id.unwrap();
    let rows: i64 = c
        .query_one(
            "SELECT count(*) FROM object_change WHERE event_id = $1",
            &[&ev],
        )
        .unwrap()
        .get(0);
    assert_eq!(rows, 0);
    assert!(
        log_fingerprint(&mut c, ev - 1) == before,
        "old rows untouched"
    );
    assert_eq!(
        [&s, &t].map(|i| stock(&mut new, i).attributes).to_vec(),
        stored_before
    );
    assert_eq!(stock(&mut new, &s).attributes["opening"], 1_500_000);
    let more = json!({"key": "e", "amount": 500_000});
    new.fire(&req("AddStock", &[("stock", &s)], more)).unwrap();
    assert_eq!(
        stock(&mut new, &s).attributes["quantity"],
        1_500_000 + 100_025 + 500_000
    );
    let r = new.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn a_migration_that_changes_states_and_values() {
    let Some((dsn, _old, mut c, ids)) = world_v1() else {
        return;
    };
    let last = max_event(&mut c);
    let before = log_fingerprint(&mut c, last);
    let mut new = v2_engine(&dsn);
    let sum = applied(&mut new);
    assert_eq!((sum.objects_examined, sum.objects_changed), (5, 4));
    assert_eq!(sum.from_hash, hash_of(MIG_V1));
    assert_eq!(sum.to_hash, hash_of(MIG_V2));
    let ev = sum.event_id.unwrap();
    assert!(ev > last, "the event sorts after every existing one");
    assert_eq!(
        log_fingerprint(&mut c, last),
        before,
        "append-only: old rows are byte-identical"
    );
    assert_eq!(new.head_model_hash().unwrap(), Some(sum.to_hash.clone()));

    let a = item(&mut new, &ids.a);
    assert_eq!(
        (a.state.as_str(), a.attributes["qty"].clone()),
        ("new", json!(5))
    );
    assert_eq!(a.attributes["held"], 14, "reserved * 2");
    assert_eq!(a.attributes["tag"], 10, "constant");
    assert_eq!(
        a.attributes["reserved"], 7,
        "an attribute of both models carries over"
    );
    assert!(
        a.attributes.get("batch").is_none(),
        "dropped from the stored JSON"
    );
    assert_eq!(
        item(&mut new, &ids.d).state,
        "removed",
        "archived -> removed"
    );
    assert_eq!(item(&mut new, &ids.b).state, "picking");
    assert_eq!(item(&mut new, &ids.c).state, "done");
    assert_eq!(item(&mut new, &ids.b).attributes["held"], 8);
    let rows = c
        .query(
            &format!("SELECT o.external_id, c.state, {CHANGED_FIELDS} FROM {CHANGES} JOIN object o ON o.id = c.object_id WHERE c.event_id = $1 ORDER BY o.id"),
            &[&ev],
        )
        .unwrap();
    let got: Vec<(String, String, Vec<String>)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        got,
        vec![
            (ids.a.clone(), "new".into(), f(&["batch", "held", "tag"])),
            (
                ids.b.clone(),
                "picking".into(),
                f(&["batch", "held", "tag"])
            ),
            (ids.c.clone(), "done".into(), f(&["batch", "held", "tag"])),
            (
                ids.d.clone(),
                "removed".into(),
                f(&["batch", "held", "tag", "state"])
            ),
        ]
    );
    assert_eq!(a.attributes["bin_id"], "bin", "a reference keeps its id");
    let row = c
        .query_one(
            "SELECT type, model_id, attributes FROM event WHERE id = $1",
            &[&ev],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "conform.migration");
    let attrs: Value = row.get(2);
    assert_eq!(attrs["from_hash"], sum.from_hash);
    assert_eq!(attrs["to_hash"], sum.to_hash);
    assert_eq!(attrs["mapping_hash"], sum.mapping_hash);
    assert_eq!(attrs["ir"]["mapping_hash"], sum.mapping_hash);
    assert_eq!(attrs["report"]["status"], "proved");
    assert_eq!(
        attrs["counts"],
        json!({"objects_examined": 5, "objects_changed": 4})
    );
    let head_model: i64 = c
        .query_one("SELECT model_id FROM log_head", &[])
        .unwrap()
        .get(0);
    assert_eq!(row.get::<_, i64>(1), head_model);
    go(&mut new, "AddBin", NO);
}

#[test]
fn an_object_mid_interaction_completes_under_the_new_model() {
    let Some((dsn, _old, _c, ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    applied(&mut new);
    assert_eq!(item(&mut new, &ids.b).state, "picking");
    go(&mut new, "Finish", &[("item", &ids.b)]);
    assert_eq!(item(&mut new, &ids.b).state, "done");
    go(&mut new, "Ship", &[("item", &ids.b)]);
    assert_eq!(item(&mut new, &ids.b).state, "shipped");
}

#[test]
fn terminal_objects_stay_terminal_and_a_revived_one_can_act() {
    let Some((dsn, _old, _c, ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    applied(&mut new);
    let err = new
        .fire(&req("Remove", &[("item", &ids.d)], json!({})))
        .unwrap_err();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert_eq!(item(&mut new, &ids.d).state, "removed");
    go(&mut new, "Ship", &[("item", &ids.c)]);
    assert_eq!(item(&mut new, &ids.c).state, "shipped");
}

#[test]
fn data_outside_the_verified_bounds_is_refused_and_nothing_is_written() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let bad = add_item(&mut old, 1, 60, "big");
    let mut new = v2_engine(&dsn);
    let err = refused_writes_nothing(&mut c, &mut old, || apply_1_2(&mut new));
    let EngineError::MigrationData { total, offending } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(*total, 1);
    assert!(
        offending[0].contains("held_small") && offending[0].contains(&bad),
        "{offending:?}"
    );
    assert!(matches!(
        new.fire(&req("AddBin", NO, json!({}))),
        Err(EngineError::ModelMismatch { .. })
    ));
}

#[test]
fn offenders_are_listed_up_to_a_cap_with_the_total() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    for i in 0..25 {
        add_item(&mut old, 1, 60, &format!("big{i}"));
    }
    let mut new = v2_engine(&dsn);
    let err = refused_writes_nothing(&mut c, &mut old, || apply_1_2(&mut new));
    let EngineError::MigrationData { total, offending } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(
        (*total, offending.len()),
        (25, conform_engine::MIGRATION_OFFENDER_CAP)
    );
}

#[test]
fn every_report_check_refuses() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let good = migration_report(MIG_V1, MIG_V2, MIG_1_2);
    let with = |k: &str, v: Value| {
        let mut r = good.clone();
        r[k] = v;
        r
    };
    let edited = MIG_1_2.replace(r#"value: "10""#, r#"value: "11""#);
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "from_hash",
            with("from_hash", json!("0".repeat(64))),
            MIG_1_2,
        ),
        ("to_hash", with("to_hash", json!("0".repeat(64))), MIG_1_2),
        (
            "mapping_hash",
            with("mapping_hash", json!("0".repeat(64))),
            MIG_1_2,
        ),
        ("mapping_hash", good.clone(), &edited),
        ("weakened", with("weakened", json!(["relations"])), MIG_1_2),
        (
            "weakened",
            {
                let mut r = good.clone();
                r.as_object_mut().unwrap().remove("weakened");
                r
            },
            MIG_1_2,
        ),
        ("status", with("status", json!("exported")), MIG_1_2),
        (
            "status",
            with("status", json!("bounded_model_checked")),
            MIG_1_2,
        ),
        ("kind", with("kind", json!("verify")), MIG_1_2),
        (
            "kind",
            {
                let mut r = good.clone();
                r.as_object_mut().unwrap().remove("kind");
                r
            },
            MIG_1_2,
        ),
    ];
    for (check, report, migration) in cases {
        let mut new = v2_engine(&dsn);
        let err = refused_writes_nothing(&mut c, &mut old, || {
            apply(
                &mut new,
                uuid::Uuid::new_v4(),
                MIG_V1,
                migration,
                &report.to_string(),
            )
        });
        let EngineError::MigrationReport { check: got, .. } = &err else {
            panic!("{err:?}")
        };
        assert_eq!(got, check, "{report}");
    }
    let mut new = v2_engine(&dsn);
    let err = refused_writes_nothing(&mut c, &mut old, || {
        apply(&mut new, uuid::Uuid::new_v4(), MIG_V1, MIG_1_2, "not json")
    });
    assert!(matches!(err, EngineError::MigrationReport { .. }));
}

#[test]
fn a_migration_that_does_not_resolve_is_refused_with_its_diagnostics() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    let err = refused_writes_nothing(&mut c, &mut old, || {
        apply(
            &mut new,
            uuid::Uuid::new_v4(),
            MIG_V1,
            "",
            &v1_to_v2_report(),
        )
    });
    let EngineError::MigrationInvalid(d) = &err else {
        panic!("{err:?}")
    };
    assert!(d.iter().any(|l| l.contains("unmapped_state")), "{d:?}");
    let mut unv = unverified_engine(&dsn, MIG_V2);
    assert!(matches!(
        apply_1_2(&mut unv),
        Err(EngineError::Unverified(_))
    ));
}

#[test]
fn head_checks() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    assert!(matches!(
        new.fire(&req("AddBin", NO, json!({}))),
        Err(EngineError::ModelMismatch { .. })
    ));
    let first = applied(&mut new);
    // the old engine is refused after it
    assert!(matches!(
        old.fire(&req("AddBin", NO, json!({}))),
        Err(EngineError::ModelMismatch { .. })
    ));
    assert!(matches!(
        old.begin_batch(),
        Err(EngineError::ModelMismatch { .. })
    ));
    let before = (counts(&mut c), log_fingerprint(&mut c, i64::MAX));
    let again = apply_1_2(&mut new).unwrap();
    assert!(again.applied && again.already_applied);
    assert_eq!(
        (again.event_id, again.objects_changed),
        (first.event_id, first.objects_changed)
    );
    let mut other = v2_engine(&dsn);
    assert!(apply_1_2(&mut other).unwrap().already_applied);
    assert_eq!((counts(&mut c), log_fingerprint(&mut c, i64::MAX)), before);
    let other_map = MIG_1_2.replace(r#"value: "10""#, r#"value: "11""#);
    let report = migration_report(MIG_V1, MIG_V2, &other_map).to_string();
    let err = apply(&mut new, uuid::Uuid::new_v4(), MIG_V1, &other_map, &report).unwrap_err();
    let EngineError::MigrationHead { head, from, to, .. } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(
        (head.as_str(), from.as_str(), to.as_str()),
        (
            first.to_hash.as_str(),
            first.from_hash.as_str(),
            first.to_hash.as_str()
        )
    );
    assert!(err.to_string().contains(head));
    assert_eq!((counts(&mut c), log_fingerprint(&mut c, i64::MAX)), before);
    c.batch_execute(
        "ALTER TABLE model DISABLE TRIGGER conform_append_only;
         UPDATE model SET hash = 'someone-else' WHERE id = (SELECT model_id FROM log_head);
         ALTER TABLE model ENABLE TRIGGER conform_append_only;",
    )
    .unwrap();
    let err = apply(
        &mut new,
        uuid::Uuid::new_v4(),
        MIG_V1,
        MIG_1_2,
        &v1_to_v2_report(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::MigrationHead { .. }), "{err:?}");
}

#[test]
fn an_empty_log_is_a_no_op_and_the_new_engine_can_fire() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut new = v2_engine(&dsn);
    new.migrate().unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let sum = apply_1_2(&mut new).unwrap();
    assert!(!sum.applied && sum.event_id.is_none());
    assert_eq!(counts(&mut c), vec![0; 6]);
    let models: i64 = c
        .query_one("SELECT count(*) FROM model", &[])
        .unwrap()
        .get(0);
    assert_eq!(models, 0, "nothing recorded");
    go(&mut new, "AddBin", NO);
    assert_eq!(new.head_model_hash().unwrap(), Some(hash_of(MIG_V2)));
}

#[test]
fn a_firing_is_deduplicated_across_versions() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut old = unverified_engine(&dsn, MIG_V1);
    old.migrate().unwrap();
    go(&mut old, "AddBin", NO);
    let r = req(
        "AddItem",
        NO,
        json!({"key": "x", "bin_id": "bin", "qty": 3}),
    );
    let first = old.fire(&r).unwrap();
    let archive = req(
        "Archive",
        &[("item", first.created["item"][0].clone())],
        json!({}),
    );
    let done = old.fire(&archive).unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let mut new = v2_engine(&dsn);
    applied(&mut new);
    let rows = counts(&mut c);
    let again = new.fire(&r).unwrap();
    assert!(again.deduplicated);
    assert_eq!(
        (again.event_id, again.created),
        (first.event_id, first.created)
    );
    let again = new.fire(&archive).unwrap();
    assert!(again.deduplicated && again.event_id == done.event_id);
    assert_eq!(counts(&mut c), rows);
    assert!(matches!(
        old.fire(&r),
        Err(EngineError::ModelMismatch { .. })
    ));
}

/// Throughput of one migration over many objects: `cargo test --release -p conform-engine --test migrate
/// -- --ignored --nocapture`. Not part of the suite (timing is not an assertion).
#[test]
#[ignore]
fn throughput_on_twenty_thousand_objects() {
    let Some((dsn, _old, mut c, _ids)) = world_v1() else {
        return;
    };
    let ev: i64 = c
        .query_one("SELECT min(id) FROM event", &[])
        .unwrap()
        .get(0);
    c.execute(
        "INSERT INTO object (id, type, external_id) SELECT g, 'Item', g::text FROM generate_series(1000000, 1019999) g",
        &[],
    )
    .unwrap();
    c.execute(
        "INSERT INTO object_change (event_id, object_id, state) SELECT $1, g, 'new' FROM generate_series(1000000, 1019999) g",
        &[&ev],
    )
    .unwrap();
    c.execute(
        "INSERT INTO object_value (object_id, attribute, event_id, value)
         SELECT g, kv.key, $1, kv.value FROM generate_series(1000000, 1019999) g,
           jsonb_each(jsonb_build_object('qty', g % 50, 'reserved', g % 40, 'batch', 9, 'bin_id', 'bin')) kv",
        &[&ev],
    )
    .unwrap();
    let mut new = v2_engine(&dsn);
    let t = std::time::Instant::now();
    let s = apply_1_2(&mut new).unwrap();
    let secs = t.elapsed().as_secs_f64();
    println!(
        "{} objects ({} changed) in {secs:.2}s: {:.0} objects/s",
        s.objects_examined,
        s.objects_changed,
        s.objects_examined as f64 / secs
    );
}

fn apply_with(e: &mut Engine, id: uuid::Uuid) -> Result<MigrationSummary, EngineError> {
    apply(e, id, MIG_V1, MIG_1_2, &v1_to_v2_report())
}

#[test]
fn the_callers_event_id_is_stored_and_a_retry_with_any_id_is_already_applied() {
    let Some((dsn, _old, mut c, _ids)) = world_v1() else {
        return;
    };
    let mut new = v2_engine(&dsn);
    let id = uuid::Uuid::new_v4();
    let first = apply_with(&mut new, id).unwrap();
    let stored: uuid::Uuid = c
        .query_one(
            "SELECT uuid FROM event WHERE id = $1",
            &[&first.event_id.unwrap()],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored, id, "stored verbatim");
    let before = (counts(&mut c), log_fingerprint(&mut c, i64::MAX));
    for retry in [id, uuid::Uuid::new_v4()] {
        let again = apply_with(&mut new, retry).unwrap();
        assert!(again.already_applied && again.event_id == first.event_id);
    }
    assert_eq!((counts(&mut c), log_fingerprint(&mut c, i64::MAX)), before);
}

#[test]
fn an_event_id_already_in_the_log_is_refused() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let taken: uuid::Uuid = c
        .query_one("SELECT uuid FROM event ORDER BY id LIMIT 1", &[])
        .unwrap()
        .get(0);
    let mut new = v2_engine(&dsn);
    let err = refused_writes_nothing(&mut c, &mut old, || apply_with(&mut new, taken));
    assert!(
        matches!(err, EngineError::EventIdCollision(u) if u == taken),
        "{err:?}"
    );
}

#[test]
fn a_lean_proved_report_is_accepted_and_sorry_or_unproved_is_refused() {
    let Some((dsn, mut old, mut c, _ids)) = world_v1() else {
        return;
    };
    let thm = |name: &str, kind: &str, status: Value, axioms: Value| json!({"name": name, "kind": kind, "status": status, "axioms": axioms});
    let proved = || json!({"kind": "proved"});
    let theorems = |o1_status: Value, o1_axioms: Value| {
        json!([
            thm(
                "MigrationProof.thm_migration_o1",
                "migration_o1",
                o1_status,
                o1_axioms
            ),
            thm(
                "MigrationProof.thm_migration_o2",
                "migration_o2",
                proved(),
                json!(["propext", "Classical.choice", "Quot.sound"])
            ),
            thm(
                "MigrationProof.thm_migration_o3",
                "migration_o3",
                proved(),
                json!(["propext", "Quot.sound"])
            ),
            thm(
                "ToModel.thm_single_token",
                "single_token",
                proved(),
                json!([])
            ),
        ])
    };
    let mut good = migration_report(MIG_V1, MIG_V2, MIG_1_2);
    good["obligations"] = json!(["O1", "O2", "O3"]);
    good["theorems"] = theorems(proved(), json!(["propext", "Classical.choice"]));
    let with_theorems = |t: Value| {
        let mut r = good.clone();
        r["theorems"] = t;
        r
    };
    let failed = json!({"kind": "failed", "failing_actions": [], "message": "grind failed"});
    let refused = [
        with_theorems(theorems(proved(), json!(["propext", "sorryAx"]))),
        with_theorems(theorems(failed, json!(["propext"]))),
        with_theorems(theorems(json!("unproved_axiom"), json!([]))),
        with_theorems(json!([])),
        {
            let mut r = good.clone();
            r.as_object_mut().unwrap().remove("theorems");
            r
        },
        with_theorems(json!([good["theorems"][0], good["theorems"][1]])),
    ];
    for report in refused {
        let mut new = v2_engine(&dsn);
        let err = refused_writes_nothing(&mut c, &mut old, || {
            apply(
                &mut new,
                uuid::Uuid::new_v4(),
                MIG_V1,
                MIG_1_2,
                &report.to_string(),
            )
        });
        let EngineError::MigrationReport { check, .. } = &err else {
            panic!("{err:?}")
        };
        assert_eq!(check, "theorems", "{report}");
    }
    let mut new = v2_engine(&dsn);
    let s = apply(
        &mut new,
        uuid::Uuid::new_v4(),
        MIG_V1,
        MIG_1_2,
        &good.to_string(),
    )
    .unwrap();
    assert!(s.applied && !s.already_applied, "{s:?}");
    assert_eq!(new.head_model_hash().unwrap(), Some(hash_of(MIG_V2)));
}
