//! The options in `(conform.file)`, `(conform.method)`, `(conform.message)` and `(conform.field)` for channels, forwards,
//! messages, rules and decimals.
mod common;
use common::*;
use conform_proto::ir::Ir;
use conform_proto::{front, Analysis, Severity};

const KITCHEN: &str = r#"syntax = "proto3";
package kitchen;
import "conform/options.proto";
message Pizza {
  option (conform.message).invariant = "this.price >= 150";
  enum State { UNSPECIFIED = 0; ORDERED = 1; BAKED = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 price = 2 [(conform.field).decimal = 2];
}
message PizzaBaked {
  string pizza_id = 1 [(conform.field).reference = "Pizza"];
  int64 price = 2 [(conform.field).decimal = 2];
}
service Kitchen {
  rpc Order(OrderRequest) returns (Done) { option (conform.method).action = {
    output: "Pizza.ORDERED" set: { field: "pizza.price" to: "250" }
  }; }
  rpc Bake(BakeRequest) returns (Done) { option (conform.method).action = {
    input: "Pizza.ORDERED" output: "Pizza.BAKED"
    emit: "PizzaBaked{pizza_id: request.pizza_id, price: pizza.price}"
  }; }
}
message OrderRequest { string pizza_id = 1; }
message BakeRequest { string pizza_id = 1; }
message Done {}
"#;

const TABLE: &str = r#"syntax = "proto3";
package table;
import "conform/options.proto";
message Plate {
  enum State { UNSPECIFIED = 0; FULL = 1; LATE = 3; COLD = 2 [(conform.state).terminal = true]; }
  State state = 1;
  int64 price = 2 [(conform.field).decimal = 2];
}
service Table {
  rpc Serve(ServeRequest) returns (Served) { option (conform.method).action = {
    output: "Plate.FULL" set: { field: "plate.price" to: "request.price" }
  }; }
  rpc Forget(ServeRequest) returns (Served) { option (conform.method).action = {
    output: "Plate.LATE" set: { field: "plate.price" to: "request.price" }
  }; }
  rpc Eat(EatRequest) returns (Eaten) { option (conform.method).action = {
    input: "Plate.FULL | Plate.LATE" output: "Plate.COLD"
  }; }
}
message ServeRequest { int64 price = 1 [(conform.field).decimal = 2]; }
message Served { string plate_id = 1; }
message EatRequest { string plate_id = 1; }
message Eaten {}
"#;

const SHOP: &str = r#"syntax = "proto3";
package shop;
import "conform/options.proto";
import "kitchen.proto";
import "table.proto";
option (conform.file).channel = {
  from: "kitchen.PizzaBaked"
  to: "table.Table.Serve"
  leave_by: "event.time + duration('1h')"
  on_leave_by: "table.Table.Forget"
};
service Shop {
  rpc Buy(kitchen.OrderRequest) returns (kitchen.Done) { option (conform.method).forward = "kitchen.Kitchen.Order"; }
}
message Baked {
  option (conform.message).from = "kitchen.PizzaBaked";
  string pizza_id = 1 [(conform.field).reference = "kitchen.Pizza"];
  int64 price = 2 [(conform.field).decimal = 2];
}
"#;

fn analyze(edits: &[(&str, &str)]) -> Analysis {
    let mut files = [
        ("kitchen.proto", KITCHEN),
        ("table.proto", TABLE),
        ("shop.proto", SHOP),
    ]
    .map(|(f, s)| (f, s.to_string()));
    for (from, to) in edits {
        let hit = files.iter_mut().filter(|(_, s)| s.contains(from));
        let mut n = 0;
        hit.for_each(|(_, s)| {
            *s = s.replace(from, to);
            n += 1;
        });
        assert!(n > 0, "no file has `{from}`");
    }
    let files = files.each_ref().map(|(f, s)| (*f, s.as_str()));
    let (ds, cel) = compile_srcs("new_options", &files);
    front::analyze(&ds, &cel)
}

fn ir(edits: &[(&str, &str)]) -> Ir {
    let a = analyze(edits);
    assert!(a.diagnostics.is_empty(), "{:#?}", a.diagnostics);
    a.ir.unwrap()
}

fn errors(edits: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let errors = analyze(edits).diagnostics.into_iter();
    let errors = errors.filter(|d| d.severity == Severity::Error);
    errors.map(|d| (d.code, d.message)).collect()
}

#[test]
fn a_channel_copies_the_fields_of_the_same_name() {
    let new = ir(&[]);
    assert_eq!(new.channels.len(), 1);
    assert_eq!(new.channels[0].receivers.len(), 2);
    assert_eq!(new.channels[0].receivers[0].map.len(), 1);
    assert_eq!(new.channels[0].leave_after_ms, Some(3_600_000));
}

#[test]
fn fan_out_gives_each_receiver_an_independent_channel() {
    let new = ir(&[
        (
            "to: \"table.Table.Serve\"",
            "to: [\"table.Table.Serve\", \"kitchen.Kitchen.Bake\"]\n  fan_out: true",
        ),
        (
            "  leave_by: \"event.time + duration('1h')\"\n  on_leave_by: \"table.Table.Forget\"\n",
            "",
        ),
    ]);
    assert_eq!(new.channels.len(), 2);
    let to: Vec<&str> = new
        .channels
        .iter()
        .map(|c| new.actions[c.receivers[0].to].name.as_str())
        .collect();
    assert_eq!(to, ["Table.Serve", "Kitchen.Bake"]);
}

#[test]
fn fan_out_rejects_deadlines_and_empty_receiver_lists() {
    let deadline = errors(&[(
        "to: \"table.Table.Serve\"",
        "to: [\"table.Table.Serve\"]\n  fan_out: true",
    )]);
    assert!(
        deadline.iter().any(|(code, message)| {
            *code == "bad_option"
                && message.contains("fan-out channel")
                && message.contains("leave_by")
        }),
        "{deadline:?}"
    );

    let empty = errors(&[("to: \"table.Table.Serve\"", "fan_out: true")]);
    assert!(
        empty.iter().any(|(code, message)| {
            *code == "bad_option"
                && message.contains("fan-out channel")
                && message.contains("no receiver")
        }),
        "{empty:?}"
    );
}

#[test]
fn a_rule_is_proved_and_refuses_nothing() {
    let new = ir(&[]);
    assert!(new.invariants.is_empty(), "{:?}", new.invariants);
    let names: Vec<_> = new
        .model_invariants
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, ["Pizza"]);
    let second =
        "\"this.price >= 150\";\n  option (conform.message).invariant = \"this.price <= 900\";";
    let two = ir(&[("\"this.price >= 150\";", second)]);
    let names: Vec<_> = two
        .model_invariants
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, ["Pizza_1", "Pizza_2"]);
}

#[test]
fn mistakes_are_reported() {
    let cases = [
        (
            "table.Table.Serve",
            "table.Table/Serve",
            "bad_option",
            "`table.Table/Serve` has to be `<package>.<Service>.<Rpc>`",
        ),
        (
            "table.Table.Serve",
            "table.Table.Nope",
            "unknown_rpc",
            "table.Table/Nope",
        ),
        (
            "kitchen.Kitchen.Order",
            "kitchen.Kitchen.Nope",
            "unknown_rpc",
            "kitchen.Kitchen/Nope",
        ),
        (
            "from = \"kitchen.PizzaBaked\"",
            "from = \"kitchen.Pizza\"",
            "unknown_output",
            "kitchen.Pizza",
        ),
        (
            "from: \"kitchen.PizzaBaked\"",
            "from: \"kitchen.Nope\"",
            "unknown_output",
            "kitchen.Nope",
        ),
        ("this.price >= 150", "this.cost >= 150", "cel_type", "cost"),
        (
            "message Done {}",
            "message Done { option (conform.message).invariant = \"true\"; }",
            "rule_without_object",
            "Done",
        ),
        (
            "emit: \"PizzaBaked{pizza_id: request.pizza_id, price: pizza.price}\"",
            "emit: \"Pizza{price: pizza.price}\"",
            "unknown_output",
            "Pizza",
        ),
        // The same name with another type is a mistake, not a field to leave out.
        (
            "message ServeRequest { int64 price = 1 [(conform.field).decimal = 2]; }",
            "message ServeRequest { bool price = 1; }",
            "cel_type",
            "price",
        ),
    ];
    for (from, to, code, words) in cases {
        let all = errors(&[(from, to)]);
        assert!(
            all.iter().any(|(c, m)| *c == code && m.contains(words)),
            "{to}: {all:#?}"
        );
    }
}
