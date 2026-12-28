#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::EngineError;
use serde_json::{json, Value};

const EMITTED: &str = include_str!("fixtures/emitted.proto");

fn place(id: &str) -> conform_engine::FireRequest {
    req(
        "Place",
        &[] as &[(&str, &str)],
        json!({"order_id": id, "total": 7}),
    )
}

fn rows(c: &mut postgres::Client) -> Vec<(uuid::Uuid, String, Value)> {
    c.query(
        "SELECT e.uuid, m.message, m.payload FROM event_emitted m JOIN event e ON e.id = m.event_id
         ORDER BY e.uuid",
        &[],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

#[test]
fn an_emitting_firing_writes_its_message_with_the_event() {
    let Some((mut e, mut c)) = fresh(EMITTED) else {
        return;
    };
    e.migrate().unwrap();
    let r = place("o1");
    e.fire(&r).unwrap();
    assert_eq!(
        rows(&mut c),
        vec![(
            r.uuid,
            "emitted.v1.OrderPlaced".to_string(),
            json!({"order_id": "o1", "total": 8, "source": "web"}),
        )]
    );
    let waiting: i64 = c
        .query_one("SELECT count(*) FROM incoming", &[])
        .unwrap()
        .get(0);
    assert_eq!(waiting, 0);
}

#[test]
fn an_action_without_emit_writes_nothing() {
    let Some((mut e, mut c)) = fresh(EMITTED) else {
        return;
    };
    e.migrate().unwrap();
    e.fire(&place("o1")).unwrap();
    e.fire(&req("Ship", &[("order", "o1")], json!({"order_id": "o1"})))
        .unwrap();
    assert_eq!(rows(&mut c).len(), 1);
}

#[test]
fn a_repeated_event_id_writes_once() {
    let Some((mut e, mut c)) = fresh(EMITTED) else {
        return;
    };
    e.migrate().unwrap();
    let r = place("o1");
    e.fire(&r).unwrap();
    assert!(e.fire(&r).unwrap().deduplicated);
    assert_eq!(rows(&mut c).len(), 1);
}

#[test]
fn a_rolled_back_batch_writes_nothing() {
    let Some((mut e, mut c)) = fresh(EMITTED) else {
        return;
    };
    e.migrate().unwrap();
    e.begin_batch().unwrap();
    e.fire(&place("o1")).unwrap();
    let err = e
        .fire(&req("Ship", &[("order", "o2")], json!({"order_id": "o2"})))
        .unwrap_err();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert!(rows(&mut c).is_empty());
    assert!(e.commit_batch().is_err());
    assert!(rows(&mut c).is_empty());
}

#[test]
fn replay_checks_the_emitted_messages() {
    let Some((mut engine, mut db)) = fresh(EMITTED) else {
        return;
    };
    engine.migrate().unwrap();
    let request = place("durable");
    engine.fire(&request).unwrap();
    assert!(engine.replay().unwrap().ok());
    db.batch_execute("ALTER TABLE event_emitted DISABLE TRIGGER conform_append_only")
        .unwrap();
    db.execute("UPDATE event_emitted SET payload = '{}'::jsonb", &[])
        .unwrap();
    db.batch_execute("ALTER TABLE event_emitted ENABLE TRIGGER conform_append_only")
        .unwrap();
    assert!(!engine.replay().unwrap().ok());
}
