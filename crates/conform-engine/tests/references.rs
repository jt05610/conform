#![allow(clippy::result_large_err)]
//! A reference attribute is the external id of another object, stored as the string it is.
mod common;
use common::*;
use conform_engine::EngineError;
use serde_json::json;

const REFS: &str = include_str!("fixtures/references.proto");

fn schedule(order: &str) -> conform_engine::FireRequest {
    req(
        "Schedule",
        &[] as &[(&str, &str)],
        json!({"shipment_id": "s1", "order_id": order}),
    )
}

#[test]
fn fire_sets_a_reference_attribute_and_get_object_returns_it() {
    let Some((mut e, _c)) = fresh(REFS) else {
        return;
    };
    e.migrate().unwrap();
    e.fire(&schedule("123")).unwrap();
    let s = e.get_related("Shipment", "s1").unwrap().unwrap().object;
    assert_eq!(s.state, "scheduled");
    assert_eq!(s.attributes["order_id"], "123");
}

#[test]
fn a_reference_parameter_must_be_an_id() {
    let Some((mut e, _c)) = fresh(REFS) else {
        return;
    };
    e.migrate().unwrap();
    let r = req(
        "Schedule",
        &[] as &[(&str, &str)],
        json!({"shipment_id": "s1", "order_id": ""}),
    );
    assert!(matches!(e.fire(&r), Err(EngineError::Rejected(_))));
}

#[test]
fn a_firing_joins_references_only_when_the_ids_match() {
    let Some((mut e, _c)) = fresh(REFS) else {
        return;
    };
    e.migrate().unwrap();
    e.fire(&schedule("order-a")).unwrap();
    e.fire(&req(
        "IssueInvoice",
        &[] as &[(&str, &str)],
        json!({"invoice_id": "i-wrong", "order_id": "order-b"}),
    ))
    .unwrap();
    e.fire(&req(
        "IssueInvoice",
        &[] as &[(&str, &str)],
        json!({"invoice_id": "i-match", "order_id": "order-a"}),
    ))
    .unwrap();

    let match_invoice = |invoice_id: &str| {
        req(
            "MatchInvoice",
            &[("shipment", "s1"), ("invoice", invoice_id)],
            json!({}),
        )
    };
    assert!(matches!(
        e.fire(&match_invoice("i-wrong")),
        Err(EngineError::Rejected(_))
    ));
    e.fire(&match_invoice("i-match")).unwrap();
    assert_eq!(
        e.get_related("Shipment", "s1")
            .unwrap()
            .unwrap()
            .object
            .state,
        "sent"
    );
    assert_eq!(
        e.get_related("Invoice", "i-match")
            .unwrap()
            .unwrap()
            .object
            .state,
        "paid"
    );
}

#[test]
fn an_emit_reading_a_reference_puts_its_id_in_the_payload() {
    let Some((mut e, mut c)) = fresh(REFS) else {
        return;
    };
    e.migrate().unwrap();
    e.fire(&schedule("o1")).unwrap();
    let d = req(
        "Dispatch",
        &[("shipment", "s1")],
        json!({"shipment_id": "s1"}),
    );
    e.fire(&d).unwrap();
    let rows = c
        .query("SELECT message, payload FROM event_emitted", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, String>(0), "refs.v1.ShipmentSent");
    assert_eq!(
        rows[0].get::<_, serde_json::Value>(1),
        json!({"order_id": "o1"})
    );
}

#[test]
fn a_reference_is_no_longer_than_an_id() {
    let Some((mut e, _c)) = fresh(REFS) else {
        return;
    };
    e.migrate().unwrap();
    let refused = e.fire(&schedule(&"x".repeat(513))).unwrap_err();
    assert!(
        matches!(&refused, EngineError::BadValue { field, .. } if field == "order_id"),
        "{refused:?}"
    );
    e.fire(&schedule(&"x".repeat(512))).unwrap();
}

#[test]
fn a_step_whose_message_is_too_big_is_refused() {
    let src = REFS
        .replace(
            "string order_id = 1 [(conform.field).reference = \"refs.v1.Order\"];",
            "string order_id = 1 [(conform.field).reference = \"refs.v1.Order\"];\n  string a = 2;\n  string b = 3;\n  string c = 4;",
        )
        .replace(
            "string order_id = 2 [(conform.field).reference = \"refs.v1.Order\"];\n}\nmessage ScheduleResponse",
            "string order_id = 2 [(conform.field).reference = \"refs.v1.Order\"];\n  string note = 3;\n}\nmessage ScheduleResponse",
        )
        .replacen(
            "to: \"request.order_id\" }",
            "to: \"request.order_id\" }\n      emit: \"refs.v1.ShipmentSent{order_id: request.order_id, a: request.note, b: request.note, c: request.note}\"",
            1,
        )
        .replace(
            "ShipmentSent{order_id: shipment.order_id}",
            "ShipmentSent{order_id: shipment.order_id, a: '', b: '', c: ''}",
        );
    let Some((mut e, mut c)) = fresh(&src) else {
        return;
    };
    e.migrate().unwrap();
    let with_note = |bytes: usize| {
        let mut r = schedule("o1");
        r.request["note"] = json!("x".repeat(bytes));
        r
    };
    let refused = e.fire(&with_note(400_000)).unwrap_err().to_string();
    assert!(refused.contains("refs.v1.ShipmentSent"), "{refused}");
    assert!(refused.contains("1048576 bytes are the most"), "{refused}");
    assert_eq!(counts(&mut c)[0], 0);
    e.fire(&with_note(300_000)).unwrap();
}
