mod common;
use common::*;
use conform_engine::{Engine, EngineError, FireOutcome, FireRequest};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn req<S: AsRef<str>>(t: &str, b: &[(&str, S)], request: Value) -> FireRequest {
    let mut bindings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (r, id) in b {
        bindings
            .entry(r.to_string())
            .or_default()
            .push(id.as_ref().to_string());
    }
    FireRequest {
        uuid: uuid::Uuid::new_v4(),
        transition: t.into(),
        bindings,
        create: Default::default(),
        request,
        occurred_at: None,
    }
}

fn go<S: AsRef<str>>(e: &mut Engine, t: &str, b: &[(&str, S)], request: Value) -> FireOutcome {
    e.fire(&req(t, b, request)).unwrap()
}

fn setup(e: &mut Engine) -> (String, String, String) {
    e.migrate().unwrap();
    let h = go(e, "RegisterHousehold", NO, json!({})).created["household"][0].clone();
    let f = go(e, "RegisterFood", NO, json!({})).created["food"][0].clone();
    let l = go(e, "ProvisionList", &[("household", &h)], json!({})).created["list"][0].clone();
    (h, l, f)
}

fn add_line(e: &mut Engine, l: &str, f: &str) -> String {
    go(
        e,
        "AddNewLine",
        &[("list", &l), ("food", &f)],
        json!({"quantity": 2}),
    )
    .created["item"][0]
        .clone()
        .clone()
}

fn count(c: &mut postgres::Client, table: &str) -> i64 {
    c.query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .unwrap()
        .get(0)
}

fn counts(c: &mut postgres::Client) -> Vec<i64> {
    [
        "event",
        "object",
        "event_object",
        "object_change",
        "object_value",
        "object_object",
    ]
    .iter()
    .map(|t| count(c, t))
    .collect()
}

#[test]
fn creates_an_item() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let item = add_line(&mut e, &l, &f);
    let row = c
        .query_one(
            "SELECT state, attributes->>'quantity' FROM object_current WHERE id = $1",
            &[&item],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "unchecked");
    assert_eq!(row.get::<_, String>(1), "2");
    assert_eq!(count(&mut c, "event"), 4);
    let quals: Vec<String> = c
        .query(
            "SELECT DISTINCT eo.qualifier FROM event_object eo JOIN event e ON e.id = eo.event_id
             WHERE e.type = 'AddNewLine' ORDER BY 1",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(quals, ["food", "item", "list"]);
}

#[test]
fn check_item_closes_the_line_and_creates_purchase() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let item = add_line(&mut e, &l, &f);
    let out = go(
        &mut e,
        "CheckItem",
        &[("item", &item), ("list", &l), ("food", &f)],
        json!({}),
    );
    let state: String = c
        .query_one("SELECT state FROM object_current WHERE id = $1", &[&item])
        .unwrap()
        .get(0);
    assert_eq!(state, "checked");
    let food = e.get_related("Food", &f).unwrap().unwrap().object;
    assert_eq!(food.attributes["open"], false);
    let purchase = out.created["purchase"][0].clone();
    let ty: String = c
        .query_one(
            "SELECT type FROM object WHERE external_id = $1",
            &[&purchase],
        )
        .unwrap()
        .get(0);
    assert_eq!(ty, "Purchase");
}

#[test]
fn not_enabled_is_rejected_and_writes_nothing() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let item = add_line(&mut e, &l, &f);
    let b = [("item", &item), ("list", &l), ("food", &f)];
    go(&mut e, "CheckItem", &b, json!({}));
    let before = counts(&mut c);
    let err = e.fire(&req("CheckItem", &b, json!({}))).err().unwrap();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert_eq!(counts(&mut c), before);
}

#[test]
fn guard_on_request_field() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let before = counts(&mut c);
    let err = e
        .fire(&req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            json!({"quantity": 0}),
        ))
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert_eq!(counts(&mut c), before);
}

#[test]
fn unchanged_participant_gets_no_change_row() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    add_line(&mut e, &l, &f);
    let b = [("list", &l), ("food", &f)];
    let out = go(&mut e, "MergeIntoLine", &b, json!({}));
    for id in [l, f] {
        let iid = internal(&mut c, &id);
        let ch: i64 = c
            .query_one(
                "SELECT count(*) FROM object_change WHERE event_id = $1 AND object_id = $2",
                &[&out.event_id, &iid],
            )
            .unwrap()
            .get(0);
        let eo: i64 = c
            .query_one(
                "SELECT count(*) FROM event_object WHERE event_id = $1 AND object_id = $2",
                &[&out.event_id, &iid],
            )
            .unwrap()
            .get(0);
        assert_eq!((ch, eo), (0, 1));
    }
}

#[test]
fn same_uuid_returns_same_outcome() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let r = req(
        "AddNewLine",
        &[("list", &l), ("food", &f)],
        json!({"quantity": 3}),
    );
    let a = e.fire(&r).unwrap();
    let n = count(&mut c, "event");
    let b = e.fire(&r).unwrap();
    assert!(!a.deduplicated && b.deduplicated);
    assert_eq!((a.event_id, &a.created), (b.event_id, &b.created));
    assert_eq!(count(&mut c, "event"), n);
}

fn second_engine(dsn_with_schema: &str) -> Engine {
    Engine::connect_unverified(dsn_with_schema, unverified(SHOP).unwrap()).unwrap()
}

fn pair() -> Option<(Engine, Engine, postgres::Client)> {
    let (e1, mut c) = fresh(SHOP)?;
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let e2 = second_engine(&format!(
        "{}?options=-c%20search_path%3D{schema}",
        dsn().unwrap()
    ));
    Some((e1, e2, c))
}

fn race(
    mut e1: Engine,
    mut e2: Engine,
    r1: FireRequest,
    r2: FireRequest,
) -> [Result<FireOutcome, Box<EngineError>>; 2] {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b2 = barrier.clone();
    let t = std::thread::spawn(move || {
        b2.wait();
        e2.fire(&r2).map_err(Box::new)
    });
    barrier.wait();
    let a = e1.fire(&r1).map_err(Box::new);
    [a, t.join().unwrap()]
}

#[test]
fn same_uuid_concurrently() {
    let Some((mut e1, e2, mut c)) = pair() else {
        return;
    };
    let (_, l, f) = setup(&mut e1);
    let r = req(
        "AddNewLine",
        &[("list", &l), ("food", &f)],
        json!({"quantity": 1}),
    );
    let r2 = FireRequest {
        uuid: r.uuid,
        transition: r.transition.clone(),
        bindings: r.bindings.clone(),
        create: Default::default(),
        request: r.request.clone(),
        occurred_at: None,
    };
    let n = count(&mut c, "event");
    let [a, b] = race(e1, e2, r, r2);
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.event_id, b.event_id);
    assert_eq!(a.created, b.created);
    assert_eq!(count(&mut c, "event"), n + 1);
}

#[test]
fn conflicting_firings_one_wins() {
    let Some((mut e1, e2, _c)) = pair() else {
        return;
    };
    let (_, l, f) = setup(&mut e1);
    let item = add_line(&mut e1, &l, &f);
    let b = [("item", &item), ("list", &l), ("food", &f)];
    let rs = race(
        e1,
        e2,
        req("CheckItem", &b, json!({})),
        req("CheckItem", &b, json!({})),
    );
    let oks = rs.iter().filter(|r| r.is_ok()).count();
    let rejected = rs
        .iter()
        .filter(|r| matches!(r, Err(err) if matches!(**err, EngineError::Rejected(_))))
        .count();
    assert_eq!((oks, rejected), (1, 1));
}

#[test]
fn unknown_object_is_typed_error() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, _) = setup(&mut e);
    let err = e
        .fire(&req(
            "AddNewLine",
            &[("list", l.as_str()), ("food", "999999")],
            json!({"quantity": 1}),
        ))
        .err()
        .unwrap();
    assert!(
        matches!(&err, EngineError::Rejected(v) if v.kind == "unknown_object"),
        "{err:?}"
    );
}

#[test]
fn wrong_type_is_rejected() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, _, f) = setup(&mut e);
    let before = counts(&mut c);
    let err = e
        .fire(&req(
            "AddNewLine",
            &[("list", &f), ("food", &f)],
            json!({"quantity": 1}),
        ))
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
    assert_eq!(counts(&mut c), before);
}

#[test]
fn same_object_in_two_arc_variables_does_not_hang() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let item = add_line(&mut e, &l, &f);
    let r = e.fire(&req(
        "CheckItem",
        &[("item", &item), ("list", &item), ("food", &f)],
        json!({}),
    ));
    assert!(r.is_err());
}

#[test]
fn request_with_unknown_field_is_error() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let err = e
        .fire(&req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            json!({"quantity": 1, "nope": true}),
        ))
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Proto(_)), "{err:?}");
}

#[test]
fn terminal_object_cannot_be_fired_again() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    let item = add_line(&mut e, &l, &f);
    go(
        &mut e,
        "RemoveUncheckedItem",
        &[("item", &item), ("list", &l), ("food", &f)],
        json!({}),
    );
    let s: String = c
        .query_one("SELECT state FROM object_current WHERE id = $1", &[&item])
        .unwrap()
        .get(0);
    assert_eq!(s, "removed");
    let err = e
        .fire(&req(
            "CheckItem",
            &[("item", &item), ("list", &l), ("food", &f)],
            json!({}),
        ))
        .err()
        .unwrap();
    assert!(matches!(err, EngineError::Rejected(_)), "{err:?}");
}

fn rr_engine(c: &mut postgres::Client) -> Engine {
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let dsn = format!(
        "{}?options=-c%20search_path%3D{schema}%20-c%20default_transaction_isolation%3Drepeatable%5C%20read",
        dsn().unwrap()
    );
    Engine::connect_unverified(&dsn, unverified(SHOP).unwrap()).unwrap()
}

#[test]
fn not_exists_race_holds_under_repeatable_read_default() {
    let Some((mut e0, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, _) = setup(&mut e0);
    let (mut e1, mut e2) = (rr_engine(&mut c), rr_engine(&mut c));
    let mode: String = c
        .query_one("SHOW default_transaction_isolation", &[])
        .unwrap()
        .get(0);
    assert_ne!(mode, "repeatable read", "control client keeps the default");
    for _ in 0..20 {
        let f = go(&mut e0, "RegisterFood", NO, json!({})).created["food"][0].clone();
        let mk = || {
            req(
                "AddNewLine",
                &[("list", &l), ("food", &f)],
                json!({"quantity": 1}),
            )
        };
        let (r1, r2) = (mk(), mk());
        let barrier = std::sync::Barrier::new(2);
        let rs = std::thread::scope(|s| {
            let t = s.spawn(|| {
                barrier.wait();
                e2.fire(&r2).map_err(Box::new)
            });
            barrier.wait();
            let a = e1.fire(&r1).map_err(Box::new);
            [a, t.join().unwrap()]
        });
        let oks = rs.iter().filter(|r| r.is_ok()).count();
        let open: i64 = c
            .query_one(
                "SELECT count(*) FROM object_current WHERE state = 'unchecked' AND attributes->>'food_id' = $1",
                &[&f],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            (oks, open),
            (1, 1),
            "{:?}",
            rs.map(|r| r.map(|o| o.event_id))
        );
    }
}

#[test]
fn event_time_is_monotonic_per_object() {
    let Some((mut e1, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e1);
    let item = add_line(&mut e1, &l, &f);
    let b = [("item", &item), ("list", &l), ("food", &f)];
    // Hold the item's row lock while a firing waits for it; the event must be stamped after the wait.
    let mut blocker = postgres::Client::connect(
        &format!(
            "{}?options=-c%20search_path%3D{}",
            dsn().unwrap(),
            c.query_one("SELECT current_schema()", &[])
                .unwrap()
                .get::<_, String>(0)
        ),
        postgres::NoTls,
    )
    .unwrap();
    let mut tx = blocker.transaction().unwrap();
    tx.query(
        "SELECT id FROM object WHERE external_id = $1 FOR UPDATE",
        &[&item],
    )
    .unwrap();
    let released: String = std::thread::scope(|s| {
        let t = s.spawn(|| go(&mut e1, "CheckItem", &b, json!({})));
        std::thread::sleep(std::time::Duration::from_millis(400));
        let at = tx
            .query_one("SELECT clock_timestamp()::text", &[])
            .unwrap()
            .get(0);
        tx.commit().unwrap();
        t.join().unwrap();
        at
    });
    go(&mut e1, "UncheckItem", &b, json!({}));
    go(&mut e1, "CheckItem", &b, json!({}));
    let item_id = internal(&mut c, &item);
    let times: Vec<(i64, bool)> = c
        .query(
            "SELECT e.id, e.time >= $2::text::timestamptz FROM event e
             JOIN event_object eo ON eo.event_id = e.id WHERE eo.object_id = $1 ORDER BY e.id",
            &[&item_id, &released],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(times.len(), 4);
    assert!(
        !times[0].1 && times[1].1 && times[2].1 && times[3].1,
        "{times:?}"
    );
    let ordered: bool = c
        .query_one(
            "SELECT bool_and(time >= prev) FROM (SELECT e.time, lag(e.time) OVER (ORDER BY e.id) AS prev
             FROM event e JOIN event_object eo ON eo.event_id = e.id WHERE eo.object_id = $1) q
             WHERE prev IS NOT NULL",
            &[&item_id],
        )
        .unwrap()
        .get(0);
    assert!(ordered);
}

#[test]
fn event_records_model() {
    let Some(dsn) = common::fresh_dsn() else {
        return;
    };
    let model = common::verified_shop();
    let hash = model.hash().to_string();
    let mut e = Engine::connect(&dsn, model).unwrap();
    let mut c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    setup(&mut e);
    let rows = c
        .query(
            "SELECT m.hash, m.verification IS NOT NULL FROM event ev JOIN model m ON m.id = ev.model_id",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 3);
    for r in rows {
        assert_eq!(r.get::<_, String>(0), hash);
        assert!(r.get::<_, bool>(1));
    }
    let (mut u, mut c) = fresh(SHOP).unwrap();
    setup(&mut u);
    let r = c
        .query_one(
            "SELECT m.hash, m.verification IS NULL FROM event ev JOIN model m ON m.id = ev.model_id LIMIT 1",
            &[],
        )
        .unwrap();
    assert_eq!(r.get::<_, String>(0), hash);
    assert!(r.get::<_, bool>(1));
}

#[test]
fn model_row_is_inserted_once() {
    for _ in 0..10 {
        let Some((mut e1, e2, mut c)) = pair() else {
            return;
        };
        e1.migrate().unwrap();
        let [a, b] = race(
            e1,
            e2,
            req("RegisterHousehold", NO, json!({})),
            req("RegisterFood", NO, json!({})),
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(count(&mut c, "model"), 1);
        assert_eq!(count(&mut c, "event"), 2);
    }
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    let (_, l, f) = setup(&mut e);
    add_line(&mut e, &l, &f);
    assert_eq!(count(&mut c, "model"), 1);
}

#[test]
fn occurred_at_is_the_event_time_and_insert_time_is_kept_apart() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    let mut r = req("RegisterHousehold", NO, json!({}));
    r.occurred_at = Some("2020-01-02T03:04:05+02:00".into());
    let given = e.fire(&r).unwrap().event_id;
    let none = go(&mut e, "RegisterFood", NO, json!({})).event_id;
    let t = |c: &mut postgres::Client, id: i64| -> (String, bool) {
        let row = c
            .query_one(
                "SELECT to_char(time AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS'), time = inserted_at
                 FROM event WHERE id = $1",
                &[&id],
            )
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(t(&mut c, given), ("2020-01-02T01:04:05".into(), false));
    assert!(t(&mut c, none).1);
    let ins: bool = c
        .query_one(
            "SELECT inserted_at > now() - interval '1 hour' FROM event WHERE id = $1",
            &[&given],
        )
        .unwrap()
        .get(0);
    assert!(ins);
}

#[test]
fn a_bad_occurred_at_is_refused_before_the_database() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    for bad in ["yesterday", "2020-01-02T03:04:05", "2020-01-02 03:04:05Z"] {
        let mut r = req("RegisterHousehold", NO, json!({}));
        r.occurred_at = Some(bad.into());
        match e.fire(&r) {
            Err(EngineError::BadValue { field, reason }) => {
                assert_eq!(field, "occurred_at");
                assert!(reason.contains("RFC 3339 with an offset"), "{reason}");
            }
            other => panic!("{bad}: {other:?}"),
        }
    }
    assert_eq!(count(&mut c, "event"), 0);
}

#[test]
fn disjoint_objects_do_not_wait_for_an_open_firing() {
    use std::sync::mpsc;
    use std::time::Duration;
    let Some((mut first, mut second, _)) = pair() else {
        return;
    };
    first.migrate().unwrap();
    let a = go(&mut first, "RegisterFood", NO, json!({})).created["food"][0].clone();
    let b = go(&mut first, "RegisterFood", NO, json!({})).created["food"][0].clone();
    // The first firing has written and holds its locks until the batch commits.
    first.begin_batch().unwrap();
    first
        .fire(&req("CloseFood", &[("food", &a)], json!({})))
        .unwrap();
    let (done_tx, done_rx) = mpsc::channel();
    let second_thread = std::thread::spawn(move || {
        let result = second.fire(&req("CloseFood", &[("food", &b)], json!({})));
        done_tx.send(result).unwrap();
    });
    let result = done_rx.recv_timeout(Duration::from_secs(5));
    first.commit_batch().unwrap();
    second_thread.join().unwrap();
    result
        .expect("disjoint firing blocked on the first transaction")
        .unwrap();
}

#[test]
fn the_event_keeps_the_whole_request_and_the_object_only_what_a_rule_names() {
    let Some((mut e, mut c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    let h = go(&mut e, "RegisterHousehold", NO, json!({})).created["household"][0].clone();
    let l = go(&mut e, "ProvisionList", &[("household", &h)], json!({})).created["list"][0].clone();
    let f = go(&mut e, "RegisterFood", NO, json!({})).created["food"][0].clone();
    let request = json!({"quantity": 2, "note": "ripe", "list_id": l, "food_id": f});
    let out = e
        .fire(&req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            request.clone(),
        ))
        .unwrap();
    let stored: serde_json::Value = c
        .query_one(
            "SELECT attributes FROM event WHERE id = $1",
            &[&out.event_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored, json!({ "request": request }));
    let item = e
        .get_related("ShoppingItem", &out.created["item"][0])
        .unwrap()
        .unwrap()
        .object;
    assert_eq!(
        item.attributes,
        json!({"quantity": 2, "list_id": l, "food_id": f})
    );
}
