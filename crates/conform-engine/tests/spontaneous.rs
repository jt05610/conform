//! `spontaneous`: the engine fires the action by itself as soon as it is enabled.
#![allow(clippy::result_large_err)]
mod common;
use common::*;
use conform_engine::{Engine, EngineError};
use serde_json::json;

const JOBS: &str = include_str!("fixtures/spontaneous.proto");

fn submit(e: &mut Engine, id: &str, size: i64) {
    let request = json!({"job_id": id, "size": size});
    e.fire(&req("Submit", NO, request)).unwrap();
}

fn install(e: &mut Engine, id: &str, room: i64) {
    let request = json!({"machine_id": id, "room": room});
    e.fire(&req("Install", NO, request)).unwrap();
}

fn job(e: &mut Engine, action: &str, id: &str) {
    e.fire(&req(action, &[("job", id)], json!({"job_id": id})))
        .unwrap();
}

fn clean(e: &mut Engine, id: &str) {
    let request = json!({"machine_id": id});
    e.fire(&req("Clean", &[("machine", id)], request)).unwrap();
}

fn settle(e: &mut Engine) -> Vec<String> {
    let mut out = vec![];
    while let Some(t) = e.tick(None).unwrap() {
        assert_eq!(t.leave_by, None);
        out.push(format!("{} {}", t.action, t.object));
        assert!(out.len() < 50, "never settles: {out:?}");
    }
    out
}

#[test]
fn starts_the_job_that_waited_longest_and_fits() {
    let Some((mut e, _c)) = fresh(JOBS) else {
        return;
    };
    e.migrate().unwrap();
    assert!(settle(&mut e).is_empty());
    submit(&mut e, "big", 9);
    submit(&mut e, "second", 1);
    submit(&mut e, "third", 1);
    assert!(settle(&mut e).is_empty(), "no machine yet");
    install(&mut e, "m1", 5);
    assert_eq!(settle(&mut e), ["Start second"]);
    install(&mut e, "m2", 10);
    assert_eq!(settle(&mut e), ["Start big"]);
    job(&mut e, "Finish", "second");
    assert!(settle(&mut e).is_empty(), "the machine is dirty");
    clean(&mut e, "m1");
    assert_eq!(settle(&mut e), ["Start third"]);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn a_crashed_job_starts_again_until_its_tries_are_used() {
    let Some((mut e, mut c)) = fresh(JOBS) else {
        return;
    };
    e.migrate().unwrap();
    submit(&mut e, "j", 1);
    install(&mut e, "m", 1);
    assert_eq!(settle(&mut e), ["Start j"]);
    job(&mut e, "Crash", "j");
    assert_eq!(settle(&mut e), ["Retry j"]);
    clean(&mut e, "m");
    assert_eq!(settle(&mut e), ["Start j"]);
    job(&mut e, "Crash", "j");
    assert_eq!(settle(&mut e), ["GiveUp j"]);
    let state: String = c
        .query_one("SELECT state FROM object_current WHERE id = 'j'", &[])
        .unwrap()
        .get(0);
    assert_eq!(state, "failed");
    assert!(e.replay().unwrap().ok());
}

#[test]
fn two_workers_do_not_fire_the_same_step() {
    let Some(dsn) = fresh_dsn() else { return };
    let mut e = Engine::connect_unverified(&dsn, unverified(JOBS).unwrap()).unwrap();
    e.migrate().unwrap();
    for i in 0..10 {
        submit(&mut e, &format!("j{i}"), 1);
        install(&mut e, &format!("m{i}"), 1);
    }
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let mut w = Engine::connect_unverified(&dsn, unverified(JOBS).unwrap()).unwrap();
            std::thread::spawn(move || settle(&mut w))
        })
        .collect();
    let mut fired: Vec<String> = workers
        .into_iter()
        .flat_map(|w| w.join().unwrap())
        .collect();
    fired.sort();
    let want: Vec<String> = (0..10).map(|i| format!("Start j{i}")).collect();
    assert_eq!(fired, want);
    assert!(e.replay().unwrap().ok());
}

#[test]
fn nobody_can_call_it() {
    let Some((mut e, _c)) = fresh(JOBS) else {
        return;
    };
    e.migrate().unwrap();
    submit(&mut e, "j", 1);
    install(&mut e, "m", 1);
    let r = req(
        "Start",
        &[("job", "j"), ("machine", "m")],
        json!({"job_id": "j", "machine_id": "m"}),
    );
    let err = e.fire(&r).unwrap_err();
    assert!(
        matches!(&err, EngineError::Unsupported(m) if m.contains("spontaneous")),
        "{err:?}"
    );
}

#[test]
fn a_step_that_overflows_is_skipped_and_told() {
    let twice = JOBS.replace("to: \"job.tries + 1\"", "to: \"job.size + job.size\"");
    assert_ne!(twice, JOBS);
    let Some((mut e, _c)) = fresh(&twice) else {
        return;
    };
    e.migrate().unwrap();
    for n in 0..40 {
        submit(&mut e, &format!("large {n}"), i64::MAX);
    }
    submit(&mut e, "small", 1);
    install(&mut e, "m", i64::MAX);
    assert_eq!(settle(&mut e), ["Start small"]);
    install(&mut e, "m2", i64::MAX);
    assert!(settle(&mut e).is_empty());
    let skipped = e.take_skipped();
    assert_eq!(skipped.len(), 40, "{skipped:?}");
    for text in ["Job large 0", "Start", "tries"] {
        assert!(skipped[0].contains(text), "{skipped:?}");
    }
    assert!(e.take_skipped().is_empty());
}
