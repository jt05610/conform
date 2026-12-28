//! The example models compile cleanly and their normalized JSON round trips.

use conform_core::contracts::NormalizedModel;

mod common;

const EXAMPLES: &[(&str, &str)] = &[
    ("orders", include_str!("fixtures/examples/orders.proto")),
    ("jobs", include_str!("fixtures/examples/jobs.proto")),
];

#[test]
fn normalized_json_round_trips() {
    for &(d, src) in EXAMPLES {
        let model = common::compile_model(src)
            .unwrap_or_else(|a| panic!("{d}: {:#?}", a.diagnostics))
            .model;
        let text = serde_json::to_string_pretty(&model).unwrap();
        assert_eq!(NormalizedModel::from_json_str(&text).unwrap(), model);
    }
}

#[test]
fn examples_lint_clean() {
    for &(d, src) in EXAMPLES {
        let c = common::compile_model(src).unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
        assert!(
            c.diagnostics
                .iter()
                .all(|x| x.severity == conform_proto::Severity::Note),
            "{d}: {:?}",
            c.diagnostics
        );
    }
}
