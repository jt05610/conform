//! `Engine::events`: the log in order, with transitions and bindings, optionally after an event.
mod common;
use common::*;

#[test]
fn events_list_the_log_in_order_and_since_skips_to_after_an_event() {
    let Some((mut e, _c)) = fresh(SHOP) else {
        return;
    };
    e.migrate().unwrap();
    assert!(e.events(None).unwrap().is_empty());
    let hh = go(&mut e, "RegisterHousehold", NO);
    let list = go(
        &mut e,
        "ProvisionList",
        &[("household", hh.created["household"][0].clone())],
    );
    let all = e.events(None).unwrap();
    let names: Vec<_> = all.iter().map(|x| x.transition.as_str()).collect();
    assert_eq!(names, ["RegisterHousehold", "ProvisionList"]);
    assert_eq!(
        all[1].bindings["household"],
        [hh.created["household"][0].clone()]
    );
    assert_eq!(all[1].bindings["list"], [list.created["list"][0].clone()]);
    assert!(all[0].time.ends_with('Z'));
    let after = e.events(Some(all[0].uuid)).unwrap();
    assert_eq!(after, all[1..]);
    assert!(e.events(Some(all[1].uuid)).unwrap().is_empty());
    assert!(e.events(Some(uuid::Uuid::new_v4())).is_err());
}
