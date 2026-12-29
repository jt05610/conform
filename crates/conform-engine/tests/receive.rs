#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError, Model};
use conform_proto::wiring::Wiring;
use serde_json::{json, Value};

const CHANNEL: &str = "shop.v1/Sold->Stock.TakeSmall,Stock.TakeBulk";
const MESSAGE: &str = "sales.v1.Sold";

fn compiled(ds: &[u8], cel: &[u8]) -> conform_proto::Compiled {
    match conform_proto::front::compile(ds, cel) {
        Ok(c) => c,
        Err(a) => panic!(
            "{}",
            a.diagnostics
                .iter()
                .map(|d| d.render_files(&a.files))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

fn shop_files(shop: &str) -> Files {
    files_of([SALES, STOCK, shop])
}

fn files_of([sales, stock, shop]: [&str; 3]) -> Files {
    let sources = [
        ("sales.proto", sales),
        ("stock.proto", stock),
        ("shop.proto", shop),
    ];
    proto::compile_srcs("receive", &sources)
}

fn open((ds, cel): (Vec<u8>, Vec<u8>)) -> Option<(Engine, postgres::Client)> {
    let dsn = fresh_dsn()?;
    let model = Model::load_unverified(&ds, &cel).unwrap();
    let mut e = Engine::connect_unverified(&dsn, model).unwrap();
    e.migrate().unwrap();
    Some((e, postgres::Client::connect(&dsn, postgres::NoTls).unwrap()))
}

const SALES: &str = include_str!("fixtures/receive/sales.proto");
const STOCK: &str = include_str!("fixtures/receive/stock.proto");
const SHOP_ROOT: &str = include_str!("fixtures/receive/shop.proto");

fn app() -> Option<(Engine, postgres::Client)> {
    open(shop_files(SHOP_ROOT))
}

fn app_with_deadline() -> Option<(Engine, postgres::Client)> {
    let bulk = "to: [\"stock.v1.Stock.TakeSmall\", \"stock.v1.Stock.TakeBulk\"]";
    assert!(SHOP_ROOT.contains(bulk));
    open(shop_files(&SHOP_ROOT.replace(
        bulk,
        "to: \"stock.v1.Stock.TakeSmall\"\n  leave_by: \"event.time + duration('1h')\"\n  on_leave_by: \"stock.v1.Stock.TakeBulk\"",
    )))
}

fn app_with_fan_out() -> Option<(Engine, postgres::Client)> {
    let to = "to: [\"stock.v1.Stock.TakeSmall\", \"stock.v1.Stock.TakeBulk\"]";
    assert!(SHOP_ROOT.contains(to));
    open(shop_files(
        &SHOP_ROOT.replace(to, &format!("{to}\n  fan_out: true")),
    ))
}

fn take_all(e: &mut Engine, now: Option<&str>) -> usize {
    std::iter::from_fn(|| {
        let out = e.receive(now).unwrap();
        assert!(out.faulty.is_empty(), "{:?}", out.faulty);
        out.fired
    })
    .count()
}

fn enqueue(c: &mut postgres::Client, channel: &str, message: &str, payload: Value) -> uuid::Uuid {
    c.query_one(
        "INSERT INTO incoming (event_id, source, channel, message, payload)
         SELECT id, uuid, $1, $2, $3 FROM event ORDER BY id DESC LIMIT 1 RETURNING source",
        &[&channel, &message, &payload],
    )
    .unwrap()
    .get(0)
}

fn consumer(c: &mut postgres::Client, source: uuid::Uuid) -> Vec<String> {
    c.query(
        "SELECT e.type FROM received r JOIN event e ON e.uuid = r.event WHERE r.source = $1 ORDER BY e.id",
        &[&source],
    )
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

fn count(c: &mut postgres::Client, table: &str) -> i64 {
    c.query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .unwrap()
        .get(0)
}

#[test]
fn the_wiring_names_the_channel_and_its_receivers() {
    let (ds, cel) = shop_files(SHOP_ROOT);
    let w = Wiring::from_ir(&compiled(&ds, &cel).ir);
    assert_eq!(w.channels[0].name, CHANNEL);
    let to: Vec<&str> = (w.channels[0].receivers.iter())
        .map(|r| r.action.as_str())
        .collect();
    assert_eq!(to, ["TakeSmall", "TakeBulk"]);
}

type Queued = (uuid::Uuid, String, String, Value, Option<String>);

fn inbox(c: &mut postgres::Client) -> Vec<Queued> {
    c.query(
        "SELECT source, message, channel, payload, (due_at AT TIME ZONE 'UTC')::text
         FROM incoming ORDER BY channel",
        &[],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    .collect()
}

#[test]
fn a_step_puts_its_message_in_the_inbox_once_for_each_channel_that_takes_it() {
    let Some((mut e, mut c)) = app_with_deadline() else {
        return;
    };
    let mut sale = req("Sell", NO, json!({"amount": 50}));
    sale.occurred_at = Some("2020-01-01T10:00:00Z".into());
    e.begin_batch().unwrap();
    e.fire(&sale).unwrap();
    e.rollback_batch().unwrap();
    assert!(inbox(&mut c).is_empty());
    e.fire(&sale).unwrap();
    assert!(e.fire(&sale).unwrap().deduplicated);
    let queued = |channel: &str, due: Option<&str>| {
        (
            sale.uuid,
            MESSAGE.to_string(),
            channel.to_string(),
            json!({"amount": 50}),
            due.map(str::to_string),
        )
    };
    let got = inbox(&mut c);
    assert_eq!(
        got,
        [
            queued("shop.v1/Sold->Stock.Record", None),
            queued(CHANNEL, Some("2020-01-01 11:00:00")),
        ]
    );
    assert_eq!(take_all(&mut e, Some("2020-01-01T10:00:01Z")), 2);
    assert!(e.fire(&sale).unwrap().deduplicated);
    assert!(inbox(&mut c).is_empty());
    let mut takers = consumer(&mut c, sale.uuid);
    takers.sort();
    assert_eq!(takers, ["Record", "TakeSmall"]);
}

#[test]
fn engines_that_receive_at_the_same_time_take_every_message_once() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    for _ in 0..20 {
        e.fire(&req("Sell", NO, json!({"amount": 50}))).unwrap();
    }
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let here = format!("{}?options=-c%20search_path%3D{schema}", dsn().unwrap());
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let here = here.clone();
            std::thread::spawn(move || {
                let (ds, cel) = shop_files(SHOP_ROOT);
                let model = Model::load_unverified(&ds, &cel).unwrap();
                take_all(&mut Engine::connect_unverified(&here, model).unwrap(), None)
            })
        })
        .collect();
    let taken: usize = workers.into_iter().map(|w| w.join().unwrap()).sum();
    assert_eq!(taken, 40);
    assert_eq!(count(&mut c, "received"), 40);
    assert_eq!(count(&mut c, "event"), 60);
    assert_eq!(count(&mut c, "incoming"), 0);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn the_first_accepting_receiver_fires_and_the_receipt_is_written_with_it() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    let source = sell(&mut e, 50);
    let out = e.receive(None).unwrap().fired.unwrap();
    assert!(!out.deduplicated);
    assert_eq!(consumer(&mut c, source), ["TakeSmall"]);
    let r = c
        .query_one("SELECT source, message, channel FROM received", &[])
        .unwrap();
    assert_eq!(
        (
            r.get::<_, uuid::Uuid>(0),
            r.get::<_, String>(1),
            r.get::<_, String>(2)
        ),
        (source, MESSAGE.to_string(), CHANNEL.to_string())
    );
    let size: Value = c
        .query_one(
            "SELECT attributes->'size' FROM object_current WHERE type = 'Lot'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(size, json!(50));
}

#[test]
fn a_second_receiver_takes_the_message_when_the_first_refuses() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    let source = sell(&mut e, 500);
    e.receive(None).unwrap().fired.unwrap();
    assert_eq!(consumer(&mut c, source), ["TakeBulk"]);
    assert_eq!(count(&mut c, "event"), 2);
}

#[test]
fn fan_out_gives_each_receiver_a_copy_that_fires_independently() {
    let Some((mut e, mut c)) = app_with_fan_out() else {
        return;
    };
    let source = sell(&mut e, 50);
    assert_eq!(count(&mut c, "incoming"), 3);
    assert_eq!(take_all(&mut e, None), 3);
    let mut takers = consumer(&mut c, source);
    takers.sort();
    assert_eq!(takers, ["Record", "TakeBulk", "TakeSmall"]);
    assert_eq!(count(&mut c, "incoming"), 0);
}

#[test]
fn the_inbox_deletion_and_receipt_commit_with_the_firing() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    let source = sell(&mut e, 50);
    c.batch_execute("CREATE FUNCTION fail_deletion() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'simulated failure'; END $$;
        CREATE TRIGGER fail_deletion BEFORE DELETE ON incoming FOR EACH ROW EXECUTE FUNCTION fail_deletion()")
        .unwrap();
    assert!(matches!(e.receive(None), Err(EngineError::Db(_))));
    assert_eq!(count(&mut c, "incoming"), 2);
    assert_eq!(count(&mut c, "received"), 0);
    for table in ["event", "object", "log_head", "model"] {
        assert_eq!(count(&mut c, table), 1, "{table}");
    }
    c.batch_execute("DROP TRIGGER fail_deletion ON incoming")
        .unwrap();
    e.receive(None).unwrap().fired.unwrap();
    assert_eq!(count(&mut c, "incoming"), 1);
    assert_eq!(consumer(&mut c, source), ["TakeSmall"]);
    let id: uuid::Uuid = c
        .query_one("SELECT event FROM received", &[])
        .unwrap()
        .get(0);
    assert_ne!(id, source);
    assert_eq!(id.get_version_num(), 4);
}

#[test]
fn a_message_that_nobody_takes_yet_waits_and_holds_up_none_behind_it() {
    let Some((mut e, mut c)) = refs() else {
        return;
    };
    let place = |e: &mut Engine, id: &str| {
        let no: &[(&str, &str)] = &[];
        e.fire(&req("Place", no, json!({ "order_id": id })))
            .unwrap();
    };
    let channel = "fulfilment.v1/ShipmentSent->Orders.Ship";
    let message = "shipments.v1.ShipmentSent";
    place(&mut e, "o2");
    let early = enqueue(&mut c, channel, message, json!({"order_id": "o1"}));
    assert_eq!(take_all(&mut e, None), 1, "`Schedule` takes the order");
    let ready = enqueue(&mut c, channel, message, json!({"order_id": "o2"}));
    let row = |c: &mut postgres::Client| -> String {
        c.query_one(
            "SELECT i::text FROM incoming i WHERE source = $1",
            &[&early],
        )
        .unwrap()
        .get(0)
    };
    let before = row(&mut c);
    e.receive(None).unwrap().fired.expect("the one behind it");
    assert_eq!(consumer(&mut c, ready), ["Ship"]);
    assert!(e.receive(None).unwrap().fired.is_none());
    assert_eq!(count(&mut c, "event"), 3);
    assert_eq!(row(&mut c), before);
    place(&mut e, "o1");
    e.receive(None).unwrap().fired.expect("the early one");
    assert_eq!(consumer(&mut c, early), ["Schedule", "Ship"]);
    assert_eq!(take_all(&mut e, None), 1, "`Schedule` takes the order");
    assert_eq!(count(&mut c, "incoming"), 0);
}

#[test]
fn a_message_that_waited_past_its_deadline_goes_where_the_model_says() {
    let Some((mut e, mut c)) = app_with_deadline() else {
        return;
    };
    let sell = |e: &mut Engine, amount: i64| {
        let mut sale = req("Sell", NO, json!({ "amount": amount }));
        sale.occurred_at = Some("2020-01-01T10:00:00Z".into());
        e.fire(&sale).unwrap();
        sale.uuid
    };
    let take = |e: &mut Engine, at: &str| take_all(e, Some(at));
    let small = sell(&mut e, 50);
    assert_eq!(take(&mut e, "2020-01-01T10:00:01Z"), 2);
    assert_eq!(consumer(&mut c, small).len(), 2);
    assert!(consumer(&mut c, small).contains(&"TakeSmall".to_string()));

    let big = sell(&mut e, 500);
    assert_eq!(take(&mut e, "2020-01-01T10:59:59.999Z"), 1);
    assert_eq!(consumer(&mut c, big), ["Record"]);
    assert_eq!(
        e.next_deadline().unwrap().as_deref(),
        Some("2020-01-01T11:00:00.000000Z")
    );
    assert_eq!(take(&mut e, "2020-01-01T11:00:00Z"), 1);
    assert_eq!(count(&mut c, "incoming"), 0);
    let late: Vec<(String, bool)> = c
        .query(
            "SELECT e.type, e.time = '2020-01-01T11:00:00Z' FROM received r JOIN event e ON e.uuid = r.event
             WHERE r.source = $1 AND e.type <> 'Record'",
            &[&big],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(late, [("TakeBulk".to_string(), true)]);

    let forgotten = sell(&mut e, 50);
    assert_eq!(take(&mut e, "2020-01-01T12:00:00Z"), 2);
    assert!(consumer(&mut c, forgotten).contains(&"TakeBulk".to_string()));

    sell(&mut e, 5000);
    assert_eq!(take(&mut e, "2020-01-01T12:00:00Z"), 1);
    assert_eq!(count(&mut c, "incoming"), 1);
    assert_eq!(e.next_deadline().unwrap(), None);
    assert!(e.replay().unwrap().ok());
    assert!(e.receive(Some("yesterday")).is_err());
}

#[test]
fn receive_skips_a_locked_inbox_row() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    sell(&mut e, 50);
    let mut tx = c.transaction().unwrap();
    tx.query_one(
        "SELECT source FROM incoming WHERE channel = $1 FOR UPDATE",
        &[&CHANNEL],
    )
    .unwrap();
    assert_eq!(take_all(&mut e, None), 1);
    tx.rollback().unwrap();
    assert!(e.receive(None).unwrap().fired.is_some());
    assert!(e.receive(None).unwrap().fired.is_none());
}

fn refs() -> Option<(Engine, postgres::Client)> {
    let shipments =
        include_str!("../../conform-proto/tests/fixtures/composition_refs/shipments.proto")
            .replace(
                "message ScheduleRequest {\n  string shipment_id = 1;",
                "message ScheduleRequest {",
            )
            .replace(
                "message ScheduleResponse {}",
                "message ScheduleResponse {\n  string shipment_id = 1;\n}",
            );
    let (ds, cel) = proto::compile_srcs(
        "refs",
        &[
            (
                "orders.proto",
                include_str!("../../conform-proto/tests/fixtures/composition_refs/orders.proto"),
            ),
            ("shipments.proto", &shipments),
            (
                "fulfilment.proto",
                include_str!(
                    "../../conform-proto/tests/fixtures/composition_refs/fulfilment.proto"
                ),
            ),
        ],
    );
    open((ds, cel))
}

#[test]
fn a_message_carrying_an_existing_objects_id_makes_the_receiver_act_on_exactly_that_object() {
    let Some((mut e, mut c)) = refs() else {
        return;
    };
    for id in ["o1", "o2"] {
        e.fire(&req(
            "Place",
            &[] as &[(&str, &str)],
            json!({ "order_id": id }),
        ))
        .unwrap();
    }
    assert_eq!(take_all(&mut e, None), 2, "`Schedule` takes both orders");
    let channel = "fulfilment.v1/ShipmentSent->Orders.Ship";
    let message = "shipments.v1.ShipmentSent";
    enqueue(&mut c, channel, message, json!({"order_id": "o2"}));
    assert!(e.receive(None).unwrap().fired.is_some());
    let state =
        |e: &mut Engine, id: &str| e.get_related("Order", id).unwrap().unwrap().object.state;
    assert_eq!(
        (state(&mut e, "o1"), state(&mut e, "o2")),
        ("placed".to_string(), "shipped".to_string())
    );
    enqueue(&mut c, channel, message, json!({"order_id": "nope"}));
    assert!(e.receive(None).unwrap().fired.is_none());
    assert_eq!(count(&mut c, "incoming"), 1);
}

#[test]
fn a_receiver_request_contains_the_id_used_to_bind_its_object() {
    let Some((mut e, mut c)) = refs() else {
        return;
    };
    e.fire(&req(
        "Place",
        &[] as &[(&str, &str)],
        json!({"order_id": "o1"}),
    ))
    .unwrap();
    assert_eq!(take_all(&mut e, None), 1, "`Schedule` takes the order");
    enqueue(
        &mut c,
        "fulfilment.v1/ShipmentSent->Orders.Ship",
        "shipments.v1.ShipmentSent",
        json!({"order_id": "o1"}),
    );
    let event = e.receive(None).unwrap().fired.unwrap().event_id;
    let request: Value = c
        .query_one(
            "SELECT attributes->'request' FROM event WHERE id = $1",
            &[&event],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        request["order_id"], "o1",
        "receiver request lost its bound object id"
    );
}

const BILLED_ORDERS: &str = r#"
syntax = "proto3";
package orders.v1;
import "conform/options.proto";
message Order {
  enum State {
    UNSPECIFIED = 0;
    OPEN = 1;
    UPDATED = 2 [(conform.state).terminal = true];
    NEW = 3 [(conform.state).interface = true];
  }
  State state = 1;
  string bill_id = 2 [(conform.field).reference = "billing.v1.Bill"];
}
message OrderUpdated {
  string bill_id = 1 [(conform.field).reference = "billing.v1.Bill"];
}
service Orders {
  rpc Place(PlaceRequest) returns (PlaceResponse) {
    option (conform.method).action = {
      input: "Order.NEW"
      output: "Order.OPEN"
      emit: "orders.v1.OrderUpdated{bill_id: order.bill_id}"
    };
  }
  rpc Update(UpdateRequest) returns (UpdateResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.UPDATED"
      emit: "orders.v1.OrderUpdated{bill_id: order.bill_id}"
    };
  }
}
message PlaceRequest { string order_id = 1; }
message PlaceResponse {}
message UpdateRequest { string order_id = 1; }
message UpdateResponse {}
"#;

const BILLED_BILLING: &str = r#"
syntax = "proto3";
package billing.v1;
import "conform/options.proto";
message Bill {
  enum State {
    UNSPECIFIED = 0;
    DRAFT = 1;
    BILLED = 2 [(conform.state).terminal = true];
    WAITING = 3 [(conform.state).interface = true];
  }
  State state = 1;
}
service Billing {
  rpc CreateBill(CreateRequest) returns (CreateResponse) {
    option (conform.method).action = { input: "Bill.WAITING" output: "Bill.DRAFT" };
  }
  rpc ApplyUpdate(ApplyRequest) returns (ApplyResponse) {
    option (conform.method).action = { input: "Bill.DRAFT" output: "Bill.BILLED" };
  }
}
message CreateRequest { string bill_id = 1; }
message CreateResponse {}
message ApplyRequest { string bill_id = 1; }
message ApplyResponse {}
"#;

const BILLED_SHOP: &str = r#"
syntax = "proto3";
package shop.v1;
import "conform/options.proto";
import "orders.proto";
import "billing.proto";
option (conform.file).channel = {
  from: "orders.v1.OrderUpdated"
  to: ["billing.v1.Billing.CreateBill", "billing.v1.Billing.ApplyUpdate"]
};
service Shop {
  rpc Start(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      output: ["orders.v1.Order.NEW", "billing.v1.Bill.WAITING"]
      set: { field: "order.bill_id" to: "request.bill_id" }
    };
  }
  rpc Place(orders.v1.PlaceRequest) returns (orders.v1.PlaceResponse) {
    option (conform.method).forward = "orders.v1.Orders.Place";
  }
  rpc Update(orders.v1.UpdateRequest) returns (orders.v1.UpdateResponse) {
    option (conform.method).forward = "orders.v1.Orders.Update";
  }
}
message StartRequest { string order_id = 1; string bill_id = 2; }
message StartResponse {}
"#;

fn billed() -> Option<(Engine, postgres::Client)> {
    let (ds, cel) = proto::compile_srcs(
        "billed",
        &[
            ("orders.proto", BILLED_ORDERS),
            ("billing.proto", BILLED_BILLING),
            ("shop.proto", BILLED_SHOP),
        ],
    );
    open((ds, cel))
}

#[test]
fn a_message_finds_the_object_that_was_started_with_its_sender() {
    let Some((mut e, mut c)) = billed() else {
        return;
    };
    e.fire(&req(
        "Start",
        NO,
        json!({"order_id": "o1", "bill_id": "b1"}),
    ))
    .unwrap();
    let place = req("Place", &[("order", "o1")], json!({"order_id": "o1"}));
    e.fire(&place).unwrap();
    assert!(e.receive(None).unwrap().fired.is_some());
    assert_eq!(consumer(&mut c, place.uuid), ["CreateBill"]);
    let state =
        |e: &mut Engine, ty: &str, id: &str| e.get_related(ty, id).unwrap().unwrap().object.state;
    assert_eq!(state(&mut e, "Bill", "b1"), "draft");
    assert_eq!(state(&mut e, "Order", "o1"), "open");
    let update = req("Update", &[("order", "o1")], json!({"order_id": "o1"}));
    e.fire(&update).unwrap();
    assert!(e.receive(None).unwrap().fired.is_some());
    assert_eq!(consumer(&mut c, update.uuid), ["ApplyUpdate"]);
    assert_eq!(state(&mut e, "Bill", "b1"), "billed");
    assert_eq!(state(&mut e, "Order", "o1"), "updated");
    let rows: Vec<(String, String)> = c
        .query("SELECT type, external_id FROM object ORDER BY type", &[])
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        rows,
        [
            ("Bill".to_string(), "b1".to_string()),
            ("Order".to_string(), "o1".to_string())
        ]
    );
}

fn billed_log(shop: &str) -> Option<(Wiring, Vec<String>)> {
    let (ds, cel) = proto::compile_srcs(
        "billed",
        &[
            ("orders.proto", BILLED_ORDERS),
            ("billing.proto", BILLED_BILLING),
            ("shop.proto", shop),
        ],
    );
    let wiring = Wiring::from_ir(&compiled(&ds, &cel).ir);
    let (mut e, mut c) = open((ds, cel))?;
    e.fire(&req(
        "Start",
        NO,
        json!({"order_id": "o1", "bill_id": "b1"}),
    ))
    .unwrap();
    e.fire(&req("Place", &[("order", "o1")], json!({"order_id": "o1"})))
        .unwrap();
    assert!(e.receive(None).unwrap().fired.is_some());
    e.fire(&req(
        "Update",
        &[("order", "o1")],
        json!({"order_id": "o1"}),
    ))
    .unwrap();
    let mut log: Vec<String> = c
        .query("SELECT type FROM event", &[])
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    log.sort();
    Some((wiring, log))
}

#[test]
fn implicit_commands_route_and_log_as_same_name_forwards_do() {
    let start = BILLED_SHOP.find("  rpc Place(").unwrap();
    let end = start + BILLED_SHOP[start..].find("\n}\n").unwrap() + 1;
    let implicit = format!("{}{}", &BILLED_SHOP[..start], &BILLED_SHOP[end..]);
    let (Some(explicit), Some(implicit)) = (billed_log(BILLED_SHOP), billed_log(&implicit)) else {
        return;
    };
    assert_eq!(explicit.1.len(), 4);
    assert_eq!(implicit, explicit);
}

fn sell(e: &mut Engine, amount: i64) -> uuid::Uuid {
    let sale = req("Sell", NO, json!({ "amount": amount }));
    e.fire(&sale).unwrap();
    sale.uuid
}

#[test]
fn the_message_of_the_first_step_goes_first_whatever_its_uuid_and_the_clock() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    let [first, second] = [u128::MAX, 1].map(uuid::Uuid::from_u128);
    for uuid in [first, second] {
        let mut sale = req("Sell", NO, json!({"amount": 50}));
        sale.uuid = uuid;
        e.fire(&sale).unwrap();
    }
    c.execute(
        "UPDATE incoming SET queued_at = queued_at + interval '1 hour' WHERE source = $1",
        &[&first],
    )
    .unwrap();
    e.receive(None).unwrap().fired.unwrap();
    e.receive(None).unwrap().fired.unwrap();
    assert_eq!(consumer(&mut c, first), ["TakeSmall", "Record"]);
    assert!(consumer(&mut c, second).is_empty());
    assert_eq!(take_all(&mut e, None), 2);
    assert_eq!(consumer(&mut c, second), ["TakeSmall", "Record"]);
}

fn replay_after(sql: &str) -> Option<Vec<String>> {
    let (mut e, mut c) = app()?;
    sell(&mut e, 50);
    e.receive(None).unwrap().fired.unwrap();
    let clean = e.replay().unwrap();
    assert!(clean.ok(), "{:?}", clean.mismatches);
    c.batch_execute(&format!(
        "ALTER TABLE received DISABLE TRIGGER conform_append_only; {sql}"
    ))
    .unwrap();
    let r = e.replay().unwrap();
    assert!(r.violations.is_empty(), "{:?}", r.violations);
    Some(r.mismatches)
}

#[test]
fn replay_finds_a_waiting_message_that_was_deleted() {
    let Some(found) = replay_after("DELETE FROM incoming") else {
        return;
    };
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("neither waiting nor received"),
        "{found:?}"
    );
    assert!(found[0].contains("Stock.Record"), "{found:?}");
}

#[test]
fn replay_finds_a_receipt_of_a_message_that_its_source_never_sent() {
    let Some(found) = replay_after("UPDATE received SET source = event") else {
        return;
    };
    assert!(found.iter().any(|m| m.contains("never sent")), "{found:?}");
}

#[test]
fn replay_finds_a_receipt_whose_events_are_not_in_the_log() {
    let Some(found) = replay_after(
        "ALTER TABLE received DROP CONSTRAINT received_event_fkey, DROP CONSTRAINT received_source_fkey;
         UPDATE received SET event = gen_random_uuid(), source = gen_random_uuid()",
    ) else {
        return;
    };
    for expect in ["never sent", "which is not in the log"] {
        assert!(found.iter().any(|m| m.contains(expect)), "{found:?}");
    }
}

#[test]
fn replay_finds_a_receipt_of_a_step_that_is_no_receiver_of_the_channel() {
    let Some(found) =
        replay_after("UPDATE received SET event = (SELECT uuid FROM event WHERE type = 'Sell')")
    else {
        return;
    };
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`Sell` is not a receiver"), "{found:?}");
}

#[test]
fn replay_finds_a_waiting_message_that_was_changed_or_taken_already() {
    for (sql, expect) in [
        ("UPDATE incoming SET payload = '{\"amount\": 1}'", "payload"),
        (
            "UPDATE incoming SET channel = (SELECT channel FROM received)",
            "both waiting and received",
        ),
    ] {
        let Some(found) = replay_after(sql) else {
            return;
        };
        assert!(found.iter().any(|m| m.contains(expect)), "{found:?}");
    }
}

fn migrate_shop(c: &mut postgres::Client, shop: &str) -> Result<Engine, EngineError> {
    migrate_files(c, &shop_files(SHOP_ROOT), &shop_files(shop), "")
}

fn migrate_files(
    c: &mut postgres::Client,
    old: &Files,
    new: &Files,
    change: &str,
) -> Result<Engine, EngineError> {
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let here = format!("{}?options=-c%20search_path%3D{schema}", dsn().unwrap());
    let report = report_for(new, "proved");
    let model = Model::load_verified(&new.0, &new.1, &report).unwrap();
    let mut e = Engine::connect(&here, model).unwrap();
    e.apply_migration(
        uuid::Uuid::new_v4(),
        &old.0,
        &old.1,
        change,
        &proto::migration_cel(&old.0, change),
        &migration_report_of(old, new, change).to_string(),
    )?;
    Ok(e)
}

#[test]
fn a_migration_that_removes_the_channel_of_a_waiting_message_is_refused() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    sell(&mut e, 50);
    let bulk = ", \"stock.v1.Stock.TakeBulk\"";
    assert!(SHOP_ROOT.contains(bulk));
    let fewer = SHOP_ROOT.replace(bulk, "");
    let (before, head) = (counts(&mut c), e.head_model_hash().unwrap());
    let refused = match migrate_shop(&mut c, &fewer) {
        Ok(_) => panic!("the migration left a message without a channel"),
        Err(e) => e,
    };
    let EngineError::MigrationData { total, offending } = refused else {
        panic!("{refused}");
    };
    assert_eq!(total, 1, "{offending:?}");
    for name in ["1 message", MESSAGE, CHANNEL, "old server"] {
        assert!(offending[0].contains(name), "{offending:?}");
    }
    assert_eq!(counts(&mut c), before);
    assert_eq!(e.head_model_hash().unwrap(), head);
    assert_eq!(count(&mut c, "incoming"), 2);
    assert_eq!(take_all(&mut e, None), 2);
    let mut new = migrate_shop(&mut c, &fewer).unwrap();
    let r = new.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

fn waits_for_delivery(old: [&str; 3], new: [&str; 3], change: &str, names: &[&str]) {
    let (old, new) = (files_of(old), files_of(new));
    let Some((mut e, mut c)) = open(old.clone()) else {
        return;
    };
    sell(&mut e, 50);
    sell(&mut e, 50);
    let (before, head) = (counts(&mut c), e.head_model_hash().unwrap());
    let refused = match migrate_files(&mut c, &old, &new, change) {
        Ok(_) => panic!("the change would read the messages in another way"),
        Err(e) => e,
    };
    let EngineError::MigrationData { total, offending } = refused else {
        panic!("{refused}");
    };
    assert!(total >= 2, "{total} {offending:?}");
    for name in [&["2 messages", CHANNEL, "old server"], names].concat() {
        assert!(offending[0].contains(name), "{name}: {offending:?}");
    }
    assert_eq!(counts(&mut c), before);
    assert_eq!(e.head_model_hash().unwrap(), head);
    assert_eq!(take_all(&mut e, None), 4);
    let mut new = migrate_files(&mut c, &old, &new, change).unwrap();
    let r = new.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn a_migration_that_changes_the_decimals_of_a_waiting_message_is_refused() {
    // Without the guards, since a receiver whose guard reads a decimal cannot be proved.
    let stock: Vec<&str> = STOCK.lines().filter(|l| !l.contains("guard:")).collect();
    let stock = stock.join("\n");
    let scaled = |source: &str, scale: u8| {
        let option = format!(" [(conform.field).decimal = {scale}];");
        let source = source.replace("int64 amount = 1;", &format!("int64 amount = 1{option}"));
        source.replace("int64 size = 2;", &format!("int64 size = 2{option}"))
    };
    waits_for_delivery(
        [&scaled(SALES, 2), &scaled(&stock, 2), SHOP_ROOT],
        [&scaled(SALES, 3), &scaled(&stock, 3), SHOP_ROOT],
        r#"type { name: "Lot" field { name: "size" value: "old.size * 10" } }"#,
        &["Sold field amount options [conform.field] decimal: 2, now 3"],
    );
}

#[test]
fn a_migration_that_renames_a_field_of_a_waiting_message_is_refused() {
    let sales = SALES
        .replacen("int64 amount", "int64 total", 1)
        .replace("Sold{amount:", "Sold{total:");
    let stock = STOCK.replace("amount", "total");
    waits_for_delivery(
        [SALES, STOCK, SHOP_ROOT],
        [&sales, &stock, SHOP_ROOT],
        "",
        &["Sold field amount", "Sold field total"],
    );
}

#[test]
fn a_migration_that_changes_what_a_receiver_reads_from_a_waiting_message_is_refused() {
    let sales = SALES
        .replacen(
            "int64 amount = 1;",
            "int64 amount = 1;\n  int64 gross = 2;",
            1,
        )
        .replace("Sold{", "Sold{gross: request.amount, ");
    assert_eq!(sales.matches("gross").count(), 2);
    let stock = STOCK.replace("amount", "gross");
    waits_for_delivery(
        [&sales, STOCK, SHOP_ROOT],
        [&sales, &stock, SHOP_ROOT],
        "",
        &["receivers TakeSmall map amount"],
    );
}

#[test]
fn a_message_sent_before_a_migration_is_taken_after_it() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    let sale = sell(&mut e, 50);
    let mut new = migrate_shop(&mut c, &variant(SHOP_ROOT, "Unused")).unwrap();
    let r = new.replay().unwrap();
    assert!(r.ok(), "waiting: {:?} {:?}", r.violations, r.mismatches);
    assert_eq!(take_all(&mut new, None), 2);
    assert_eq!(consumer(&mut c, sale), ["TakeSmall", "Record"]);
    let r = new.replay().unwrap();
    assert!(r.ok(), "received: {:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn a_faulty_message_is_reported_and_holds_up_none_behind_it() {
    let Some((mut e, mut c)) = refs() else {
        return;
    };
    e.fire(&req("Place", NO, json!({"order_id": "o1"})))
        .unwrap();
    assert_eq!(take_all(&mut e, None), 1, "`Schedule` takes the order");
    let (ship, sent) = (
        "fulfilment.v1/ShipmentSent->Orders.Ship",
        "shipments.v1.ShipmentSent",
    );
    let bad = enqueue(&mut c, ship, sent, json!({}));
    enqueue(&mut c, "fulfilment.v1/ShipmentSent->Gone", sent, json!({}));
    c.execute(
        "UPDATE incoming SET due_at = '2020-01-01Z' WHERE channel LIKE '%Gone'",
        &[],
    )
    .unwrap();
    e.fire(&req("Place", NO, json!({"order_id": "o2"})))
        .unwrap();
    c.execute("DELETE FROM incoming WHERE message <> $1", &[&sent])
        .unwrap();
    let good = enqueue(&mut c, ship, sent, json!({"order_id": "o1"}));

    let out = e.receive(None).unwrap();
    assert!(out.fired.is_some());
    assert_eq!(consumer(&mut c, good), ["Ship"]);
    let check = |faulty: &[conform_engine::FaultyMessage]| {
        assert_eq!(faulty.len(), 2, "{faulty:?}");
        assert_eq!(
            (faulty[0].source, &*faulty[0].message, &*faulty[0].channel),
            (bad, sent, ship)
        );
        assert!(faulty[0].reason.contains("order_id"), "{faulty:?}");
        assert!(faulty[1].reason.contains("no such channel"), "{faulty:?}");
    };
    check(&out.faulty);
    let out = e.receive(None).unwrap();
    assert!(out.fired.is_none());
    check(&out.faulty);
    assert_eq!(count(&mut c, "incoming"), 2);
    assert_eq!(e.next_deadline().unwrap(), None);
}

#[test]
fn a_message_whose_firing_fails_on_its_value_waits_too() {
    let record = "to: \"request.amount\" } };\n  }\n}";
    let stock = include_str!("fixtures/receive/stock.proto");
    assert!(stock.contains(record));
    let stock = stock.replace(
        record,
        &record.replace("amount", "amount + request.amount + request.amount"),
    );
    let Some((mut e, mut c)) = open(proto::compile_srcs(
        "receive_large",
        &[
            ("sales.proto", include_str!("fixtures/receive/sales.proto")),
            ("stock.proto", &stock),
            ("shop.proto", SHOP_ROOT),
        ],
    )) else {
        return;
    };
    let large = sell(&mut e, i64::MAX);
    let small = sell(&mut e, 50);
    for taker in ["TakeSmall", "Record"] {
        let out = e.receive(None).unwrap();
        assert!(out.fired.is_some());
        assert_eq!(consumer(&mut c, small).last().unwrap(), taker);
        assert_eq!(out.faulty.len(), 1, "{:?}", out.faulty);
        assert_eq!(out.faulty[0].source, large);
        assert!(
            out.faulty[0].reason.starts_with("Record: "),
            "{:?}",
            out.faulty
        );
    }
    assert!(e.receive(None).unwrap().fired.is_none());
    assert_eq!(count(&mut c, "incoming"), 2);
    assert_eq!(count(&mut c, "received"), 2);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_number_that_is_missing_or_has_the_wrong_type_is_a_fault() {
    for payload in ["{}", r#"{"amount": "many"}"#, r#"{"amount": [1]}"#] {
        let Some((mut e, mut c)) = app() else {
            return;
        };
        sell(&mut e, 50);
        c.batch_execute(&format!("UPDATE incoming SET payload = '{payload}'"))
            .unwrap();
        let out = e.receive(None).unwrap();
        assert!(out.fired.is_none(), "{payload}");
        assert_eq!(out.faulty.len(), 2, "{payload}: {:?}", out.faulty);
        for m in &out.faulty {
            assert!(m.reason.contains("bad value for `amount`"), "{m:?}");
        }
        assert_eq!(count(&mut c, "incoming"), 2);
    }
}

#[test]
fn a_worker_on_the_old_model_reports_no_fault_and_changes_nothing() {
    let Some((mut old, mut c)) = app() else {
        return;
    };
    sell(&mut old, 50);
    assert_eq!(take_all(&mut old, None), 2);
    let second = SHOP_ROOT.rfind("option (conform.file).channel").unwrap();
    let service = SHOP_ROOT.find("service Shop").unwrap();
    let shop = format!("{}{}", &SHOP_ROOT[..second], &SHOP_ROOT[service..]).replacen(
        "\n};",
        "\n  leave_by: \"event.time + duration(\\\"1h\\\")\"\n  on_leave_by: \"stock.v1.Stock.Record\"\n};",
        1,
    );
    let mut new = migrate_shop(&mut c, &shop).unwrap();
    let mut sale = req("Sell", NO, json!({"amount": 5000}));
    sale.occurred_at = Some("2020-01-01T10:00:00Z".into());
    new.fire(&sale).unwrap();
    let (before, waiting) = (counts(&mut c), inbox(&mut c));
    assert_eq!(waiting.len(), 1);
    let got = old.receive(None);
    assert!(
        matches!(got, Err(EngineError::ModelMismatch { .. })),
        "{got:?}"
    );
    assert_eq!(inbox(&mut c), waiting);
    assert_eq!(counts(&mut c), before);
    assert!(new.next_deadline().unwrap().is_some());
    assert_eq!(take_all(&mut new, None), 1);
    assert_eq!(consumer(&mut c, sale.uuid), ["Record"]);
}

#[test]
fn replay_is_clean_while_other_connections_send_and_receive() {
    let Some((mut e, mut c)) = app() else {
        return;
    };
    sell(&mut e, 50);
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let here = format!("{}?options=-c%20search_path%3D{schema}", dsn().unwrap());
    let done = std::sync::atomic::AtomicBool::new(false);
    let replays = std::sync::atomic::AtomicUsize::new(0);
    let found: Vec<Vec<String>> = std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                let (ds, cel) = shop_files(SHOP_ROOT);
                let model = Model::load_unverified(&ds, &cel).unwrap();
                let mut e = Engine::connect_unverified(&here, model).unwrap();
                let mut sold = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    // A longer log makes a slower replay. Without a limit, that gives a still longer log.
                    if sold >= 10 * (replays.load(std::sync::atomic::Ordering::Relaxed) + 1) {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        continue;
                    }
                    sell(&mut e, 50);
                    e.receive(None).unwrap();
                    sold += 1;
                }
            });
        }
        // Until 20 replays ran and 20 steps were written while one was running, however slow the machine.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut found = vec![];
        let mut during = 0;
        let found = loop {
            let before = count(&mut c, "event");
            match e.replay() {
                Ok(r) => found.push(r.mismatches),
                Err(err) => break Err(err),
            }
            during += count(&mut c, "event") - before;
            replays.store(found.len(), std::sync::atomic::Ordering::Relaxed);
            let enough = found.len() >= 20 && during >= 20;
            if enough || std::time::Instant::now() > deadline {
                break Ok(found);
            }
        };
        // Before any panic, or the writers never stop.
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let found = found.unwrap();
        assert!(
            during >= 20,
            "only {during} transitions were written during the replays"
        );
        found
    });
    assert!(found.iter().all(Vec::is_empty), "{found:?}");
}

#[test]
fn replay_is_refused_in_a_batch() {
    let Some((mut e, _c)) = app() else {
        return;
    };
    e.begin_batch().unwrap();
    assert!(matches!(e.replay(), Err(EngineError::Batch(_))));
    sell(&mut e, 50);
    e.commit_batch().unwrap();
    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_message_of_every_kind_an_emit_can_carry_is_sent_and_received() {
    let sales = include_str!("fixtures/receive/sales.proto")
        .replace(
            "  int64 amount = 1;\n}\n\nservice",
            "  int64 amount = 1;\n  string note = 2;\n  string earlier = 3 [(conform.field).reference = \"sales.v1.Sale\"];\n  bool urgent = 4;\n  int32 pieces = 5;\n  optional uint32 extra = 6;\n}\n\nservice",
        )
        .replace(
            "Sold{amount: request.amount}",
            "Sold{amount: request.amount, note: request.note, earlier: request.earlier, urgent: true, pieces: 3, extra: request.extra}",
        )
        .replace(
            "message SellRequest {\n  int64 amount = 1;\n",
            "message SellRequest {\n  int64 amount = 1;\n  string note = 2;\n  string earlier = 3 [(conform.field).reference = \"sales.v1.Sale\"];\n  uint32 extra = 4;\n",
        );
    let files = proto::compile_srcs(
        "receive",
        &[
            ("sales.proto", &sales),
            ("stock.proto", include_str!("fixtures/receive/stock.proto")),
            ("shop.proto", SHOP_ROOT),
        ],
    );
    let Some((mut e, mut c)) = open(files) else {
        return;
    };
    let sale = req(
        "Sell",
        NO,
        json!({"amount": 50, "note": "ripe", "earlier": "s-1", "extra": 0}),
    );
    e.fire(&sale).unwrap();
    assert_eq!(take_all(&mut e, None), 2);
    let payload: Value = c
        .query_one("SELECT payload FROM event_emitted", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        payload,
        json!({"amount": 50, "note": "ripe", "earlier": "s-1", "urgent": true, "pieces": 3, "extra": 0})
    );
}

#[test]
fn select_channel_receiver_moves_matching_items_and_replays() {
    let orders = r#"syntax = "proto3";
package orders;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message OrderCancelled { string order_id = 1 [(conform.field).reference = "Order"]; }
service Orders {
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc Cancel(CancelRequest) returns (CancelResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.CLOSED"
      emit: "orders.OrderCancelled{order_id: request.order_id}"
    };
  }
}
message OpenRequest { string order_id = 1; }
message OpenResponse {}
message CancelRequest { string order_id = 1; }
message CancelResponse {}
"#;
    let items = r#"syntax = "proto3";
package items;
import "conform/options.proto";
import "orders.proto";
message Item {
  enum State { UNSPECIFIED = 0; PICKED = 1; PACKED = 2; DROPPED = 3 [(conform.state).terminal = true]; }
  State state = 1;
  string order_id = 2 [(conform.field).reference = "orders.Order"];
  bool flagged = 3;
}
service Items {
  rpc Pick(PickRequest) returns (PickResponse) {
    option (conform.method).action = {
      output: "Item.PICKED"
      set: { field: "item.order_id" to: "request.order_id" }
      set: { field: "item.flagged" to: "false" }
    };
  }
  rpc Pack(PackRequest) returns (PackResponse) {
    option (conform.method).action = { input: "Item.PICKED" output: "Item.PACKED" };
  }
  rpc FlagPicked(FlagPickedRequest) returns (FlagPickedResponse) {
    option (conform.method).action = {
      input: "Item.PICKED(picked)"
      output: "Item.PICKED(picked)"
      select: { var: "picked" where: "picked.order_id == request.order_id" }
      set: { field: "picked.flagged" to: "true" }
    };
  }
  rpc DropAll(DropAllRequest) returns (DropAllResponse) {
    option (conform.method).action = {
      input: ["Item.PICKED(picked)", "Item.PACKED(packed)"]
      output: ["Item.DROPPED(picked)", "Item.DROPPED(packed)"]
      select: { var: "picked" where: "picked.order_id == request.order_id" }
      select: { var: "packed" where: "packed.order_id == request.order_id" }
    };
  }
}
message PickRequest { string item_id = 1; string order_id = 2 [(conform.field).reference = "orders.Order"]; }
message PickResponse {}
message PackRequest { string item_id = 1; }
message PackResponse {}
message FlagPickedRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message FlagPickedResponse {}
message DropAllRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message DropAllResponse {}
"#;
    let shop = r#"syntax = "proto3";
package shop;
import "conform/options.proto";
import "orders.proto";
import "items.proto";
option (conform.file).channel = {
  from: "orders.OrderCancelled"
  to: "items.Items.DropAll"
};
"#;
    let files = proto::compile_srcs(
        "select_rx_pg",
        &[
            ("orders.proto", orders),
            ("items.proto", items),
            ("shop.proto", shop),
        ],
    );
    let Some((mut e, _c)) = open(files) else {
        return;
    };
    for o in ["o1", "o2", "o3"] {
        e.fire(&req("Open", NO, json!({"order_id": o}))).unwrap();
    }
    for (id, o) in [("i1", "o1"), ("i2", "o1"), ("i3", "o1"), ("i4", "o2")] {
        e.fire(&req("Pick", NO, json!({"item_id": id, "order_id": o})))
            .unwrap();
    }
    e.fire(&req("Pack", &[("item", "i3")], json!({"item_id": "i3"})))
        .unwrap();

    // Same-place select + bulk set on o1.
    e.fire(&req("FlagPicked", NO, json!({"order_id": "o1"})))
        .unwrap();
    assert_eq!(
        e.get_related("Item", "i1")
            .unwrap()
            .unwrap()
            .object
            .attributes["flagged"],
        json!(true)
    );
    assert_eq!(
        e.get_related("Item", "i2")
            .unwrap()
            .unwrap()
            .object
            .attributes["flagged"],
        json!(true)
    );
    assert_eq!(
        e.get_related("Item", "i4")
            .unwrap()
            .unwrap()
            .object
            .attributes["flagged"],
        json!(false)
    );

    // Cancel o1 (has picked + packed items) and o3 (has 0 items).
    e.fire(&req(
        "Cancel",
        &[("order", "o1")],
        json!({"order_id": "o1"}),
    ))
    .unwrap();
    e.fire(&req(
        "Cancel",
        &[("order", "o3")],
        json!({"order_id": "o3"}),
    ))
    .unwrap();
    assert_eq!(take_all(&mut e, None), 2);
    for id in ["i1", "i2", "i3"] {
        assert_eq!(
            e.get_related("Item", id).unwrap().unwrap().object.state,
            "dropped"
        );
    }
    assert_eq!(
        e.get_related("Item", "i4").unwrap().unwrap().object.state,
        "picked"
    );
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}

#[test]
fn correlation_place_channel_receiver_moves_matching_pairs_and_replays() {
    let orders = r#"syntax = "proto3";
package orders;
import "conform/options.proto";
message Order {
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
}
message RouteClosed { string order_id = 1 [(conform.field).reference = "Order"]; }
service Orders {
  rpc Open(OpenRequest) returns (OpenResponse) {
    option (conform.method).action = { output: "Order.OPEN" };
  }
  rpc Close(CloseRequest) returns (CloseResponse) {
    option (conform.method).action = {
      input: "Order.OPEN"
      output: "Order.CLOSED"
      emit: "orders.RouteClosed{order_id: request.order_id}"
    };
  }
}
message OpenRequest { string order_id = 1; }
message OpenResponse {}
message CloseRequest { string order_id = 1; }
message CloseResponse {}
"#;
    let couriers = r#"syntax = "proto3";
package couriers;
import "conform/options.proto";
import "orders.proto";
message Courier {
  enum State { UNSPECIFIED = 0; ON_SHIFT = 1; OFF_SHIFT = 2; RETIRED = 3 [(conform.state).terminal = true]; }
  State state = 1;
}
message Assigned {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "orders.Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
message Delivered {
  option (conform.message).place = { correlation: true };
  string order_id = 1 [(conform.field).reference = "orders.Order"];
  string courier_id = 2 [(conform.field).reference = "Courier"];
}
service Couriers {
  rpc Add(AddRequest) returns (AddResponse) {
    option (conform.method).action = { output: "Courier.ON_SHIFT" };
  }
  rpc OffShift(OffShiftRequest) returns (OffShiftResponse) {
    option (conform.method).action = { input: "Courier.ON_SHIFT" output: "Courier.OFF_SHIFT" };
  }
  rpc Retire(RetireRequest) returns (RetireResponse) {
    option (conform.method).action = { input: "Courier.ON_SHIFT | Courier.OFF_SHIFT" output: "Courier.RETIRED" };
  }
  rpc Assign(AssignRequest) returns (AssignResponse) {
    option (conform.method).action = {
      input: ["Courier.ON_SHIFT"]
      output: ["Courier.ON_SHIFT", "Assigned"]
    };
  }
  rpc DeliverOnShift(DeliverOnShiftRequest) returns (DeliverOnShiftResponse) {
    option (conform.method).action = {
      input: ["Assigned(order, c)", "Courier.ON_SHIFT(c)"]
      output: ["Delivered(order, c)", "Courier.ON_SHIFT(c)"]
      select: { var: "c" }
    };
  }
}
message AddRequest { string courier_id = 1; }
message AddResponse {}
message OffShiftRequest { string courier_id = 1; }
message OffShiftResponse {}
message RetireRequest { string courier_id = 1; }
message RetireResponse {}
message AssignRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; string courier_id = 2; }
message AssignResponse {}
message DeliverOnShiftRequest { string order_id = 1 [(conform.field).reference = "orders.Order"]; }
message DeliverOnShiftResponse {}
"#;
    let dispatch = r#"syntax = "proto3";
package dispatch;
import "conform/options.proto";
import "orders.proto";
import "couriers.proto";
option (conform.file).channel = {
  from: "orders.RouteClosed"
  to: "couriers.Couriers.DeliverOnShift"
};
"#;
    let files = proto::compile_srcs(
        "corr_rx_pg",
        &[
            ("orders.proto", orders),
            ("couriers.proto", couriers),
            ("dispatch.proto", dispatch),
        ],
    );
    let Some((mut e, mut c)) = open(files) else {
        return;
    };
    for o in ["o1", "o2"] {
        e.fire(&req("Open", NO, json!({"order_id": o}))).unwrap();
    }
    for cid in ["c1", "c2", "c3"] {
        e.fire(&req("Add", NO, json!({"courier_id": cid}))).unwrap();
    }
    for (o, cid) in [("o1", "c1"), ("o1", "c2"), ("o1", "c3")] {
        e.fire(&req(
            "Assign",
            &[("order", o), ("courier", cid)],
            json!({"order_id": o, "courier_id": cid}),
        ))
        .unwrap();
    }
    e.fire(&req(
        "OffShift",
        &[("courier", "c2")],
        json!({"courier_id": "c2"}),
    ))
    .unwrap();
    // Close o1 (c1 & c3 on-shift -> Delivered, c2 off-shift -> stays Assigned) and o2 (0 pairs).
    e.fire(&req("Close", &[("order", "o1")], json!({"order_id": "o1"})))
        .unwrap();
    e.fire(&req("Close", &[("order", "o2")], json!({"order_id": "o2"})))
        .unwrap();
    assert_eq!(take_all(&mut e, None), 2);
    let rels = |c: &mut postgres::Client, place: &str| -> Vec<(String, String)> {
        c.query(
            "SELECT source_id, target_id FROM relation_current WHERE qualifier = $1 ORDER BY source_id, target_id",
            &[&place],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
    };
    assert_eq!(
        rels(&mut c, "Delivered"),
        vec![("o1".into(), "c1".into()), ("o1".into(), "c3".into())]
    );
    assert_eq!(rels(&mut c, "Assigned"), vec![("o1".into(), "c2".into())]);
    assert_eq!(
        e.get_related("Courier", "c1")
            .unwrap()
            .unwrap()
            .object
            .state,
        "on_shift"
    );
    let r = e.replay().unwrap();
    assert!(r.ok(), "{:?} {:?}", r.violations, r.mismatches);
}
