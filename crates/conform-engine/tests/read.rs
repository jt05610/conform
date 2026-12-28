mod common;
use common::*;
use conform_engine::Engine;
use serde_json::json;

fn setup(e: &mut Engine) -> (String, String, String) {
    e.migrate().unwrap();
    let hh = go(e, "RegisterHousehold", NO).created["household"][0].clone();
    let l = go(e, "ProvisionList", &[("household", &hh)]).created["list"][0].clone();
    let (f, item) = add_line(e, &l, 2);
    (l, f, item)
}

fn add_line(e: &mut Engine, list: &str, quantity: i64) -> (String, String) {
    let f = go(e, "RegisterFood", NO).created["food"][0].clone();
    let line = req(
        "AddNewLine",
        &[("list", list), ("food", f.as_str())],
        json!({"quantity": quantity}),
    );
    let item = e.fire(&line).unwrap().created["item"][0].clone();
    (f, item)
}

#[test]
fn get_related_reflects_latest_firing() {
    let Some((mut e, _c)) = fresh(LEDGER_V0) else {
        return;
    };
    e.migrate().unwrap();
    let open = req("OpenStock", NO, json!({"key": "s", "opening": 5}));
    let s = e.fire(&open).unwrap().created["stock"][0].clone();
    let quantity = |e: &mut Engine| {
        e.get_related("Stock", &s)
            .unwrap()
            .unwrap()
            .object
            .attributes["quantity"]
            .clone()
    };
    assert_eq!(quantity(&mut e), 5);
    e.fire(&req(
        "AddStock",
        &[("stock", &s)],
        json!({"key": "e", "amount": 3}),
    ))
    .unwrap();
    assert_eq!(quantity(&mut e), 8);
}

#[test]
fn get_related_names_the_type_and_the_latest_state() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    let (l, f, item) = setup(&mut e);
    let o = e
        .get_related("ShoppingItem", &item)
        .unwrap()
        .unwrap()
        .object;
    assert_eq!(
        (o.object_type.as_str(), o.state.as_str()),
        ("ShoppingItem", "unchecked")
    );
    go(
        &mut e,
        "CheckItem",
        &[("item", &item), ("list", &l), ("food", &f)],
    );
    let o = e
        .get_related("ShoppingItem", &item)
        .unwrap()
        .unwrap()
        .object;
    assert_eq!(o.state, "checked");
    assert_eq!(e.get_related("ShoppingItem", "no-such-id").unwrap(), None);
}
