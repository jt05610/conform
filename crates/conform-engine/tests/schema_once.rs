//! Schema setup runs once per schema version, not per open: opening takes no table locks, so it
//! cannot deadlock with a firing on the same database.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::Engine;
use std::time::{Duration, Instant};

#[test]
fn opening_while_another_engine_fires_does_not_deadlock() {
    let Some(dsn) = fresh_dsn() else {
        return;
    };
    let mut a = Engine::connect_unverified(&dsn, unverified(MIG_V1).unwrap()).unwrap();
    a.migrate().unwrap();
    let done = &*Box::leak(Box::new(std::sync::atomic::AtomicBool::new(false)));
    let opener = {
        let dsn = dsn.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut opens = 0;
            while opens < 100 && start.elapsed() < Duration::from_secs(30) {
                let mut b = Engine::connect_unverified(&dsn, unverified(MIG_V1).unwrap()).unwrap();
                b.migrate().map_err(|e| format!("{e:?}"))?;
                opens += 1;
            }
            Ok::<_, String>(opens)
        })
    };
    go(&mut a, "AddBin", NO);
    let firers: Vec<_> = (0..3)
        .map(|_| {
            let dsn = dsn.clone();
            std::thread::spawn(move || {
                let mut e = Engine::connect_unverified(&dsn, unverified(MIG_V1).unwrap()).unwrap();
                let mut fired = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    e.begin_batch().unwrap();
                    let item = add_item(&mut e, 5, 1, "x");
                    go(&mut e, "Pick", &[("item", &item)]);
                    e.commit_batch().unwrap();
                    fired += 1;
                }
                fired
            })
        })
        .collect();
    let opens = opener.join().unwrap();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    for f in firers {
        assert!(f.join().unwrap() > 0);
    }
    let opens = opens.unwrap_or_else(|e| panic!("{e}"));
    assert!(opens > 0);
}

fn version(c: &mut postgres::Client) -> i32 {
    c.query_one("SELECT version FROM schema_version", &[])
        .unwrap()
        .get(0)
}

#[test]
fn opening_at_the_current_version_runs_no_ddl() {
    let Some(dsn) = fresh_dsn() else {
        return;
    };
    let mut e = Engine::connect_unverified(&dsn, unverified(SHOP).unwrap()).unwrap();
    e.migrate().unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    let v = version(&mut c);
    // Another session holds the lock a firing holds. Any DDL on these tables would wait for it.
    let mut holder = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    holder
        .batch_execute("BEGIN; LOCK TABLE event, object_object IN ROW EXCLUSIVE MODE")
        .unwrap();
    let mut b = Engine::connect_unverified(
        &format!("{dsn}%20-c%20lock_timeout%3D2000"),
        unverified(SHOP).unwrap(),
    )
    .unwrap();
    b.migrate().unwrap();
    holder.batch_execute("ROLLBACK").unwrap();
    assert_eq!(version(&mut c), v);
    // The DDL path was not taken: a dropped view stays dropped.
    c.batch_execute("DROP VIEW relation_current").unwrap();
    b.migrate().unwrap();
    let n: i64 = c
        .query_one("SELECT count(*) FROM pg_views WHERE viewname = 'relation_current' AND schemaname = current_schema()", &[])
        .unwrap()
        .get(0);
    assert_eq!(n, 0);
}

#[test]
fn a_database_of_another_version_is_refused_and_not_changed() {
    let Some(dsn) = fresh_dsn() else {
        return;
    };
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    for other in [0, 1, 15] {
        c.batch_execute(&format!(
            "CREATE TABLE schema_version (only_row boolean PRIMARY KEY DEFAULT true, version int NOT NULL);
             INSERT INTO schema_version (version) VALUES ({other})"
        ))
        .unwrap();
        let mut e = Engine::connect_unverified(&dsn, unverified(SHOP).unwrap()).unwrap();
        let refused = e.migrate().expect_err("another version").to_string();
        assert!(
            refused.contains("made by another version of Conform"),
            "{refused}"
        );
        assert_eq!(version(&mut c), other);
        let tables: i64 = c
            .query_one(
                "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema()",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(tables, 1, "only schema_version");
        c.batch_execute("DROP TABLE schema_version").unwrap();
    }
}
