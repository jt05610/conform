//! `MigrationIr` JSON and `apply_object` against a plain decimal reference.
use conform_core::contracts::{format_decimal, parse_decimal};
use conform_core::migration::*;
use std::collections::BTreeMap;

fn term(neg: bool, coeff: &str, attr: Option<(&str, u8)>) -> LinearTerm {
    LinearTerm {
        negative: neg,
        coefficient: coeff.into(),
        coefficient_scale: parse_decimal(coeff).unwrap().1,
        attribute: attr.map(|(n, s)| OldAttribute {
            name: n.into(),
            scale: s,
        }),
    }
}

fn ir(attr_scale: u8, terms: Vec<LinearTerm>) -> MigrationIr {
    MigrationIr {
        from_hash: "a".into(),
        to_hash: "b".into(),
        mapping_hash: String::new(),
        types: vec![TypeMigration {
            name: "T".into(),
            states: vec![
                StateMapping {
                    from: "old".into(),
                    from_index: 0,
                    to: "new".into(),
                    to_index: 1,
                    revives: false,
                },
                StateMapping {
                    from: "end".into(),
                    from_index: 1,
                    to: "live".into(),
                    to_index: 0,
                    revives: true,
                },
            ],
            attributes: vec![AttributeMigration {
                name: "v".into(),
                scale: attr_scale,
                expr: LinearExpr { terms },
                bool_value: None,
            }],
            times: vec![],
            references: vec![],
            dropped_fields: vec!["note".into()],
        }],
        new_types: vec!["N".into()],
    }
    .seal()
}

#[test]
fn json_round_trip_and_stable_order() {
    let m = ir(
        6,
        vec![
            term(false, "0.000001", Some(("a", 0))),
            term(true, "5", None),
        ],
    );
    let json = serde_json::to_string_pretty(&m).unwrap();
    let back: MigrationIr = serde_json::from_str(&json).unwrap();
    assert_eq!(back, m);
    assert!(back.is_sealed());
    let keys: Vec<_> = ["from_hash", "to_hash", "mapping_hash", "types", "new_types"]
        .iter()
        .map(|k| json.find(&format!("\"{k}\"")).unwrap())
        .collect();
    assert!(keys.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(serde_json::to_string_pretty(&back).unwrap(), json);
    let mut t = m.clone();
    t.types[0].states[0].to = "other".into();
    assert!(!t.is_sealed());
}

#[test]
fn apply_maps_state_and_values() {
    let m = ir(
        3,
        vec![term(false, "2", Some(("a", 1))), term(true, "0.5", None)],
    );
    // a = 1.5 (scale 1): 2 * 1.5 - 0.5 = 2.5 = 2500 at scale 3.
    let (s, v) = m
        .apply_object("T", "old", &[("a".to_string(), 15)].into())
        .unwrap();
    assert_eq!((s.as_str(), v["v"]), ("new", 2500));
    assert_eq!(
        m.apply_object("T", "end", &[("a".to_string(), 0)].into())
            .unwrap()
            .0,
        "live"
    );
}

#[test]
fn apply_errors() {
    let m = ir(0, vec![term(false, "1", Some(("a", 0)))]);
    let none = BTreeMap::new();
    assert!(matches!(
        m.apply_object("X", "old", &none),
        Err(ApplyError::UnknownType(_))
    ));
    assert!(matches!(
        m.apply_object("T", "zzz", &none),
        Err(ApplyError::UnknownState { .. })
    ));
    assert!(matches!(
        m.apply_object("T", "old", &none),
        Err(ApplyError::MissingAttribute { .. })
    ));
}

#[test]
fn overflow_is_an_error_not_a_wrap() {
    let big = ir(6, vec![term(false, "1", Some(("a", 0)))]);
    // 10^6 * i128::MAX / 10^6 overflows when scaled up.
    assert!(matches!(
        big.apply_object("T", "old", &[("a".to_string(), i128::MAX / 10)].into()),
        Err(ApplyError::Overflow { .. })
    ));
    let sum = ir(
        0,
        vec![
            term(false, "1", Some(("a", 0))),
            term(false, "1", Some(("a", 0))),
        ],
    );
    assert!(matches!(
        sum.apply_object("T", "old", &[("a".to_string(), i128::MAX)].into()),
        Err(ApplyError::Overflow { .. })
    ));
    let sub = ir(
        0,
        vec![
            term(true, "1", Some(("a", 0))),
            term(true, "1", Some(("a", 0))),
        ],
    );
    assert!(matches!(
        sub.apply_object("T", "old", &[("a".to_string(), i128::MAX)].into()),
        Err(ApplyError::Overflow { .. })
    ));
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Reference: every term is evaluated as decimal text. `c * x` is formatted at scale cs+os, then
/// re-read at the target scale by appending zeros; no powers of ten, no shifting.
fn reference(scale: u8, terms: &[LinearTerm], vals: &BTreeMap<String, i128>) -> i128 {
    let mut total: i128 = 0;
    for t in terms {
        let (c, cs) = parse_decimal(&t.coefficient).unwrap();
        let (x, os) = match &t.attribute {
            Some(a) => (vals[&a.name], a.scale),
            None => (1, 0),
        };
        let text = format_decimal(c * x, cs + os);
        let (digits, frac) = text
            .split_once('.')
            .map_or((text.clone(), 0), |(i, f)| (format!("{i}{f}"), f.len()));
        let widened: i128 = format!("{digits}{}", "0".repeat(scale as usize - frac))
            .parse()
            .unwrap();
        total += if t.negative { -widened } else { widened };
    }
    total
}

#[test]
fn apply_matches_decimal_reference() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let names = ["a", "b", "c"];
    for case in 0..3000 {
        let scale = rng.below(7) as u8;
        let attr_scales: Vec<u8> = names.iter().map(|_| rng.below(4) as u8).collect();
        let mut terms = vec![];
        for _ in 0..1 + rng.below(4) {
            let k = rng.below(4) as usize;
            let attr = (k < 3 && attr_scales[k] <= scale).then(|| (names[k], attr_scales[k]));
            let cs = rng.below((scale - attr.map_or(0, |a| a.1)) as u64 + 1) as u8;
            let coeff = format_decimal(rng.below(2000) as i128 - 1000, cs).replace('-', "");
            terms.push(term(rng.below(2) == 0, &coeff, attr));
        }
        let vals: BTreeMap<String, i128> = names
            .iter()
            .map(|n| (n.to_string(), rng.below(2_000_001) as i128 - 1_000_000))
            .collect();
        let m = ir(scale, terms.clone());
        let (_, out) = m
            .apply_object("T", "old", &vals)
            .unwrap_or_else(|e| panic!("case {case}: {e}"));
        assert_eq!(
            out["v"],
            reference(scale, &terms, &vals),
            "case {case}: {terms:?} {vals:?}"
        );
    }
}

#[test]
fn bool_values_are_literals_or_old_bools() {
    let mut m = ir(0, vec![]);
    let attr = |name: &str, v: BoolValue| AttributeMigration {
        name: name.into(),
        scale: 0,
        expr: LinearExpr { terms: vec![] },
        bool_value: Some(v),
    };
    let old = |negated| BoolValue::Old {
        name: "flag".into(),
        negated,
    };
    m.types[0].attributes = vec![
        attr("t", BoolValue::Const(true)),
        attr("same", old(false)),
        attr("not", old(true)),
    ];
    for (flag, want) in [(0, [1, 0, 1]), (1, [1, 1, 0])] {
        let (_, v) = m
            .apply_object("T", "old", &BTreeMap::from([("flag".to_string(), flag)]))
            .unwrap();
        assert_eq!([v["t"], v["same"], v["not"]], want);
    }
}
