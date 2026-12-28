//! Places whose tokens are vectors of ids, from the `.proto` files to steps: a kitchen above pizzas and ovens.
mod common;

use common::*;
use conform_core::checker::*;
use conform_core::contracts::*;
use conform_proto::ir::ModuleKind;
use conform_proto::{front, Severity};

const FILES: [(&str, &str); 3] = [
    ("pizza.proto", include_str!("fixtures/kitchen/pizza.proto")),
    ("oven.proto", include_str!("fixtures/kitchen/oven.proto")),
    (
        "kitchen.proto",
        include_str!("fixtures/kitchen/kitchen.proto"),
    ),
];

fn sources(edits: &[(&str, &str)]) -> (Vec<u8>, Vec<u8>) {
    let mut srcs = FILES.map(|(f, s)| (f, s.to_string()));
    for (from, to) in edits {
        let hit = srcs.iter_mut().find(|(_, s)| s.contains(from));
        let (_, s) = hit.unwrap_or_else(|| panic!("no file has `{from}`"));
        *s = s.replace(from, to);
    }
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, s.as_str())).collect();
    compile_srcs("kitchen", &srcs)
}

fn compile(edits: &[(&str, &str)]) -> conform_proto::Compiled {
    let (ds, cel) = sources(edits);
    front::compile(&ds, &cel).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
}

fn errors(edits: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    let (ds, cel) = sources(edits);
    let Err(a) = front::compile(&ds, &cel) else {
        return vec![];
    };
    let errors = a.diagnostics.into_iter();
    errors
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (d.code, d.message))
        .collect()
}

fn fire(
    c: &Checker,
    st: &mut ExecutionState,
    t: &str,
    ids: &[(&str, &str)],
) -> Result<Event, String> {
    let ids = ids
        .iter()
        .map(|(v, id)| (v.to_string(), [id.to_string()].into_iter().collect()))
        .collect();
    c.fire(st, t, &ids, &EventMeta::default())
        .map_err(|v| v.to_string())
}

#[test]
fn the_kitchen_runs_from_start_to_finish() {
    let m = compile(&[]).model;
    let c = Checker::new(&m).unwrap();
    let mut st = c.initial_state();
    let mut run = |t: &str, ids: &[(&str, &str)]| fire(&c, &mut st, t, ids);
    let (p1, p2, o1) = (("pizza", "p1"), ("pizza", "p2"), ("oven", "o1"));
    run("Ovens.TurnOn", &[o1]).unwrap();
    for p in [p1, p2] {
        run("Pizzas.Toss", &[p]).unwrap();
        run("Pizzas.Top", &[p]).unwrap();
    }
    run("Kitchen.Bake", &[p1, o1]).unwrap();
    assert_eq!(
        run("Kitchen.Bake", &[p2, o1]).unwrap_err(),
        "Bake: o1 is Baking, not free"
    );
    assert_eq!(
        run("Ovens.TurnOff", &[o1]).unwrap_err(),
        "TurnOff: o1 is Baking, not free"
    );
    run("Kitchen.TakeOut", &[p1, o1]).unwrap();
    run("Kitchen.Bake", &[p2, o1]).unwrap();
    run("Kitchen.TakeOut", &[p2, o1]).unwrap();
    run("Pizzas.Plate", &[p1]).unwrap();
    run("Pizzas.Plate", &[p2]).unwrap();
    run("Ovens.TurnOff", &[o1]).unwrap();
    assert_eq!(c.check_completion(&st), vec![]);
}

#[test]
fn the_place_belongs_to_the_composite() {
    let ir = compile(&[]).ir;
    let kitchen = ir.modules.iter().position(|m| m.package == "kitchen");
    let kitchen = kitchen.unwrap();
    assert_eq!(ir.modules[kitchen].kind, ModuleKind::Composite);
    assert_eq!(ir.modules[kitchen].children.len(), 2);
    assert_eq!(ir.roots(), [kitchen]);
    let mut rpcs: Vec<&str> = ir.modules[kitchen]
        .commands
        .iter()
        .map(|c| c.rpc.as_str())
        .collect();
    rpcs.sort();
    let all = [
        "Bake", "Plate", "TakeOut", "Top", "Toss", "TurnOff", "TurnOn",
    ];
    assert_eq!(rpcs, all.map(|r| format!("Kitchen.{r}")));
    // A leaf by itself knows nothing of it.
    let pizza = ir.modules.iter().position(|m| m.package == "pizza");
    let pizza = ir.subtree(pizza.unwrap());
    assert!(pizza.places.is_empty());
    let states: Vec<&str> = pizza.types[0]
        .states
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(states, ["tossed", "topped", "out", "plated"]);
    assert_eq!(pizza.actions.len(), 3);
    // The kitchen with all below it is the whole model.
    assert_eq!(ir.subtree(kitchen).places[0].types.len(), 2);
}

#[test]
fn a_guard_reads_an_object_in_a_vector() {
    let (enter, leave) = (
        "  State state = 1;\n}\nservice Pizzas",
        "input: \"Baking\"\n",
    );
    let edits = [
        (
            enter,
            "  State state = 1;\n  int64 minutes = 2;\n}\nservice Pizzas",
        ),
        (
            leave,
            "input: \"Baking\"\n      guard: \"pizza.minutes >= 5\"\n",
        ),
    ];
    // Nothing sets the field yet in this spelling, so the model is refused for that, and not for the guard.
    let codes: Vec<&str> = errors(&edits).iter().map(|e| e.0).collect();
    assert_eq!(codes, ["attribute_uninitialized"]);
}

#[test]
fn two_objects_of_one_kind_need_names() {
    let place = "string oven_id = 2 [(conform.field).reference = \"oven.Oven\"];\n}";
    let two = "string first_id = 2 [(conform.field).reference = \"oven.Oven\"];
      string second_id = 3 [(conform.field).reference = \"oven.Oven\"];\n}";
    let frees = "\"pizza.Pizza.TOPPED\", \"oven.Oven.FREE\"";
    let named = "\"pizza.Pizza.TOPPED\", \"oven.Oven.FREE(first)\", \"oven.Oven.FREE(second)\"";
    let back = "\"pizza.Pizza.OUT\", \"oven.Oven.FREE\"";
    let back_named = "\"pizza.Pizza.OUT\", \"oven.Oven.FREE(first)\", \"oven.Oven.FREE(second)\"";
    let request = "Request { string pizza_id = 1; string oven_id = 2; }";
    let request_two = "Request { string pizza_id = 1; string first_id = 2; string second_id = 3; }";
    let good = [
        (place, two),
        (frees, named),
        (back, back_named),
        (request, request_two),
    ];
    let m = compile(&good).model;
    assert_eq!(
        m.place("Baking").unwrap().place_type,
        ["Pizza", "Oven", "Oven"]
    );
    let unnamed = "\"pizza.Pizza.TOPPED\", \"oven.Oven.FREE\", \"oven.Oven.FREE\"";
    let e = errors(&[good[0], (frees, unnamed), good[2], good[3]]);
    assert!(e.iter().any(|e| e.0 == "not_conserved"), "{e:?}");
}

#[test]
fn a_wrong_place_is_refused() {
    let baking = "output: \"Baking\"";
    let into = "output: [\"pizza.Pizza.OUT\", \"oven.Oven.FREE\"]";
    let cases: [(&[(&str, &str)], &str); 9] = [
        // The oven is lost.
        (&[(into, "output: \"pizza.Pizza.OUT\"")], "not_conserved"),
        // The oven is in two places.
        (
            &[(baking, "output: [\"Baking\", \"oven.Oven.FREE\"]")],
            "not_conserved",
        ),
        (&[(baking, "output: \"Cooling\"")], "unknown_place"),
        (&[(baking, "output: \"Baking(pizza)\"")], "bad_place"),
        (&[(into, "output: [\"pizza.Pizza.GONE\", \"oven.Oven.FREE\"]")], "unknown_state"),
        // TOSSED is a place inside the leaf.
        (&[("pizza.Pizza.TOPPED", "pizza.Pizza.TOSSED")], "not_an_interface"),
        (&[("string pizza_id = 1 [(conform.field).reference = \"pizza.Pizza\"];", "")], "bad_place"),
        (&[("message TakeOutRequest { string pizza_id = 1; string oven_id = 2; }", "message TakeOutRequest { string pizza_id = 1; }")], "bad_arc"),
        // A leaf does not move the objects of another one.
        (
            &[
                ("import \"conform/options.proto\";\n\nmessage Oven", "import \"conform/options.proto\";\nimport \"pizza.proto\";\n\nmessage Oven"),
                ("input: \"Oven.FREE\" output: \"Oven.OFF\"", "input: [\"Oven.FREE\", \"pizza.Pizza.TOPPED\"] output: [\"Oven.OFF\", \"pizza.Pizza.OUT\"]"),
                ("message TurnOffRequest { string oven_id = 1; }", "message TurnOffRequest { string oven_id = 1; string pizza_id = 2; }"),
            ],
            "foreign_object",
        ),
    ];
    for (edits, code) in cases {
        let e = errors(edits);
        assert!(e.iter().any(|e| e.0 == code), "{code} for {edits:?}: {e:?}");
    }
}

#[test]
fn a_part_that_cannot_take_such_a_place_yet_says_so() {
    let ir = compile(&[]).ir;
    let why = ir.no_vectors("a migration").unwrap_err();
    assert!(why.contains("Baking"), "{why}");
}

/// An order and its bill are opened together: the pair is a token of the shop, so neither part knows the other.
#[test]
fn a_part_may_have_objects_and_no_steps() {
    let part = |object: &str| {
        format!(
            "syntax = \"proto3\";\npackage {}s;\nimport \"conform/options.proto\";\nmessage {object} {{\n  enum State {{ UNSPECIFIED = 0; DONE = 1 [(conform.state) = {{ interface: true terminal: true }}]; }}\n  State state = 1;\n}}\n",
            object.to_lowercase()
        )
    };
    let shop = r#"
syntax = "proto3";
package shop;
import "bills.proto";
import "conform/options.proto";
import "orders.proto";
message Open {
  option (conform.message).place = {};
  string order_id = 1 [(conform.field).reference = "orders.Order"];
  string bill_id = 2 [(conform.field).reference = "bills.Bill"];
}
service Shop {
  rpc Place(Request) returns (Response) { option (conform.method).action = { output: "Open" }; }
  rpc Confirm(Request) returns (Response) { option (conform.method).action = {
    input: "Open"
    output: ["orders.Order.DONE", "bills.Bill.DONE"]
  }; }
}
message Request { string order_id = 1; string bill_id = 2; }
message Response {}
"#;
    let (orders, bills) = (part("Order"), part("Bill"));
    let (ds, cel) = compile_srcs(
        "shop",
        &[
            ("orders.proto", &orders),
            ("bills.proto", &bills),
            ("shop.proto", shop),
        ],
    );
    let ir = front::compile(&ds, &cel)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir;
    let [root] = ir.roots()[..] else {
        panic!("one root")
    };
    assert_eq!(ir.modules[root].children.len(), 2);
    let whole = ir.subtree(root);
    let names = |l: &[usize]| l.iter().map(|&t| whole.types[t].name.clone()).collect();
    let pair: Vec<String> = names(&whole.places[0].types);
    assert_eq!(pair, ["Order", "Bill"]);
}
