//! Prints the mean latency of a non-batch firing, so a change to the firing path can be compared
//! (`cargo test -p conform-engine --test fire_latency -- --nocapture`). Asserts only that it ran.
mod common;
use common::*;
use serde_json::json;
use std::time::Instant;

#[test]
fn fire_latency_is_measured() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    let h = go(&mut e, "RegisterHousehold", NO).created["household"][0].clone();
    let f = go(&mut e, "RegisterFood", NO).created["food"][0].clone();
    let l = go(&mut e, "ProvisionList", &[("household", &h)]).created["list"][0].clone();
    let add = |e: &mut conform_engine::Engine| {
        let r = req(
            "AddNewLine",
            &[("list", &l), ("food", &f)],
            json!({"quantity": 1}),
        );
        let i = e.fire(&r).unwrap().created["item"][0].clone();
        let b = [("item", &i), ("list", &l), ("food", &f)];
        go(e, "CheckItem", &b);
        go(e, "UncheckItem", &b);
        go(e, "RemoveUncheckedItem", &b);
    };
    add(&mut e); // warm up
    const ROUNDS: u32 = 300;
    let t = Instant::now();
    for _ in 0..ROUNDS {
        add(&mut e);
    }
    let per = t.elapsed() / (ROUNDS * 4);
    println!("FIRE_LATENCY_US {}", per.as_micros());
}
