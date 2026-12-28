//! Fields that count objects. What is said of them is compared with every state that the search walks through.

#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_proto::ir::Ir;
use conform_verify::counts::{counts, Count};
use conform_verify::{object_name, search_each, SearchLimits};
use std::collections::BTreeSet;

/// A sensor is paired with a station while it is in `Paired`, and a step moves it to another station.
const MODEL: &str = r#"
syntax = "proto3";
package counts;
import "conform/options.proto";
message Station {
  // Always true. The search tells states apart only by the fields that a rule reads.
  option (conform.message).invariant = "this.live + this.all > -99";
  enum State { UNSPECIFIED = 0; OPEN = 1; CLOSED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 live = 2;
  int64 all = 3;
  int64 seen = 4;
}
message Sensor {
  enum State { UNSPECIFIED = 0; LIVE = 1; DOWN = 2; GONE = 3 [(conform.state).terminal = true]; }
  State state = 1;
  string station_id = 2 [(conform.field).reference = "Station"];
}
service Counts {
  rpc Open(OpenRequest) returns (Done) { option (conform.method).action = {
    output: "Station.OPEN"
    set: { field: "station.live" to: "0" }
    set: { field: "station.all" to: "0" }
    set: { field: "station.seen" to: "0" }
  }; }
  rpc Close(OpenRequest) returns (Done) { option (conform.method).action = {
    input: "Station.OPEN" output: "Station.CLOSED"
  }; }
  rpc Add(PairRequest) returns (Done) { option (conform.method).action = {
    input: "Station.OPEN" output: ["Station.OPEN", "Sensor.DOWN"]
    set: { field: "sensor.station_id" to: "station.id" }
    set: { field: "station.all" to: "station.all + 1" }
  }; }
  rpc Up(PairRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.OPEN", "Sensor.DOWN"] output: ["Station.OPEN", "Sensor.LIVE"]
    guard: "sensor.station_id == station.id"
    set: { field: "station.live" to: "station.live + 1" }
  }; }
  rpc Fail(PairRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.OPEN", "Sensor.LIVE"] output: ["Station.OPEN", "Sensor.DOWN"]
    guard: "sensor.station_id == station.id"
    set: { field: "station.live" to: "station.live - 1" }
  }; }
  rpc See(PairRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.OPEN", "Sensor.LIVE"] output: ["Station.OPEN", "Sensor.LIVE"]
    guard: "sensor.station_id == station.id"
    set: { field: "station.seen" to: "station.seen + 1" }
    guard: "station.seen < 2"
  }; }
  rpc Move(MoveRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.OPEN(old)", "Station.OPEN(new)", "Sensor.LIVE"]
    output: ["Station.OPEN(old)", "Station.OPEN(new)", "Sensor.LIVE"]
    guard: "sensor.station_id == old.id"
    set: { field: "sensor.station_id" to: "new.id" }
    set: { field: "old.live" to: "old.live - 1" }
    set: { field: "old.all" to: "old.all - 1" }
    set: { field: "new.live" to: "new.live + 1" }
    set: { field: "new.all" to: "new.all + 1" }
  }; }
  rpc Remove(PairRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.OPEN", "Sensor.DOWN"] output: ["Station.OPEN", "Sensor.GONE"]
    guard: "sensor.station_id == station.id"
    set: { field: "station.all" to: "station.all - 1" }
  }; }
  rpc RemoveLeft(PairRequest) returns (Done) { option (conform.method).action = {
    input: ["Station.CLOSED", "Sensor.LIVE | Sensor.DOWN"] output: ["Station.CLOSED", "Sensor.GONE"]
    guard: "sensor.station_id == station.id"
  }; }
}
message OpenRequest { string station_id = 1; }
message PairRequest { string station_id = 1; string sensor_id = 2; }
message MoveRequest { string old_id = 1; string new_id = 2; string sensor_id = 3; }
message Done {}
"#;

fn ir_of(text: &str) -> Ir {
    let (ds, cel) = proto::compile_srcs("counts", &[("counts.proto", text)]);
    let a = conform_proto::front::analyze(&ds, &cel);
    a.ir.unwrap_or_else(|| panic!("{:?}", a.diagnostics))
}

/// The counts of `text`, and which of them are wrong in some state with two stations and two sensors.
fn judged(text: &str) -> (Vec<Count>, BTreeSet<String>) {
    let ir = ir_of(text);
    let all = counts(&ir).unwrap();
    let limits = SearchLimits {
        objects: 2,
        states: 20_000,
        ..Default::default()
    };
    let mut wrong = BTreeSet::new();
    let mut most = 0;
    search_each(&ir, &limits, &mut |f| {
        let open = f.after.marking.get("StationOpen");
        for station in open.into_iter().flat_map(|t| t.tokens()) {
            for c in &all {
                let place = |s: &str| {
                    let ty = ir.type_index("Sensor").unwrap();
                    let i = ir.types[ty].states.iter().position(|x| x.name == s);
                    ir.place_id(ty, i.unwrap())
                };
                let tokens = (c.of.iter()).filter_map(|(_, s)| f.after.marking.get(&place(s)));
                let its = |sensor: &Vec<String>| {
                    let of = &f.after.objects[&sensor[0]].attributes["station_id"];
                    of.as_str() == Some(object_name(&station[0]))
                };
                let n = tokens.flat_map(|t| t.tokens()).filter(|t| its(t)).count();
                let value = &f.after.objects[&station[0]].attributes[&c.field];
                if value.as_str() != Some(&n.to_string()) {
                    wrong.insert(c.field.clone());
                }
                most = most.max(n);
            }
        }
    })
    .unwrap();
    assert!(
        all.is_empty() || most == 2,
        "the search saw too little: {most}"
    );
    (all, wrong)
}

fn says(all: &[Count]) -> Vec<String> {
    let of = |c: &Count| {
        c.of.iter()
            .map(|x| x.1.as_str())
            .collect::<Vec<_>>()
            .join("+")
    };
    let text = |c: &Count| format!("{}={} {}", c.field, of(c), c.broken_by.join(","));
    all.iter().map(|c| text(c).trim_end().to_string()).collect()
}

#[test]
fn a_field_that_counts_is_found_and_right() {
    let (all, wrong) = judged(MODEL);
    // `seen` also only grows by one, and counts no objects.
    assert_eq!(says(&all), ["live=live", "all=live+down"]);
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn a_step_that_does_not_count_is_named() {
    let up = "    guard: \"sensor.station_id == station.id\"\n    set: { field: \"station.live\" to: \"station.live + 1\" }\n";
    let cases = [
        // It forgets, counts the wrong way, or counts twice.
        (
            "    set: { field: \"station.live\" to: \"station.live - 1\" }\n",
            "",
            "Counts.Fail",
        ),
        (
            "\"station.live - 1\"",
            "\"station.live + 1\"",
            "Counts.Fail",
        ),
        (
            "\"station.live - 1\"",
            "\"station.live - 2\"",
            "Counts.Fail",
        ),
        // It does not count what it adds, or changes it to anything.
        ("\"station.live - 1\"", "\"station.seen\"", "Counts.Fail"),
        // The sensor may be of another station.
        (up, &up[up.find("    set").unwrap()..], "Counts.Up"),
        // Only one of the two stations counts.
        (
            "    set: { field: \"new.live\" to: \"new.live + 1\" }\n",
            "",
            "Counts.Move",
        ),
        (
            "guard: \"sensor.station_id == old.id\"",
            "guard: \"sensor.station_id == new.id\"",
            "Counts.Move",
        ),
        // A new station that starts with a wrong number.
        (
            "\"station.live\" to: \"0\"",
            "\"station.live\" to: \"1\"",
            "Counts.Open",
        ),
    ];
    for (from, to, step) in cases {
        assert!(MODEL.contains(from), "no `{from}`");
        let (all, wrong) = judged(&MODEL.replacen(from, to, 1));
        let live = all.iter().find(|c| c.field == "live");
        let live = live.unwrap_or_else(|| panic!("nothing is said for `{to}`"));
        assert_eq!(live.broken_by, [step], "{to}: {live:?}");
        assert!(wrong.contains("live"), "{to}: it is right all the same");
        for c in all.iter().filter(|c| c.broken_by.is_empty()) {
            assert!(!wrong.contains(&c.field), "{to}: {c:?} is wrong");
        }
    }
}
