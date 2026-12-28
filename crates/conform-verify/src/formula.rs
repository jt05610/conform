//! A model invariant ([`Formula`]) read on one state, with the meaning the Lean theorem gives it.

use conform_core::contracts::{parse_decimal, CmpOp, ExecutionState};
use conform_proto::ir::{FOperand, FTerm, Formula, Ir, ModelInvariantIr};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;

type Vars = BTreeMap<usize, String>;

pub(crate) fn broken_invariant<'a>(
    ir: &'a Ir,
    st: &ExecutionState,
) -> Option<(&'a ModelInvariantIr, String)> {
    ir.model_invariants.iter().find_map(|inv| {
        let ty = &ir.types[inv.ty].name;
        let mut of_type = st.objects.values().filter(|o| &o.object_type == ty);
        let bad =
            of_type.find(|o| !holds(ir, st, &mut Vars::from([(0, o.id.clone())]), &inv.formula))?;
        Some((inv, bad.id.clone()))
    })
}

fn holds(ir: &Ir, st: &ExecutionState, vars: &mut Vars, f: &Formula) -> bool {
    match f {
        Formula::Not(a) => !holds(ir, st, vars, a),
        Formula::And(a, b) => holds(ir, st, vars, a) && holds(ir, st, vars, b),
        Formula::Or(a, b) => holds(ir, st, vars, a) || holds(ir, st, vars, b),
        Formula::Implies(a, b) => !holds(ir, st, vars, a) || holds(ir, st, vars, b),
        Formula::Quant { .. } => unreachable!("only conform-lean writes it"),
        Formula::InState { var, ty, state } => st
            .marking
            .get(&ir.place_id(*ty, *state))
            .is_some_and(|held| held.contains(&vars[var])),
        Formula::Cmp { left, op, right } => {
            let order = order(ir, st, vars, left, right);
            match op {
                CmpOp::Eq => order == Ordering::Equal,
                CmpOp::Ne => order != Ordering::Equal,
                CmpOp::Lt => order == Ordering::Less,
                CmpOp::Le => order != Ordering::Greater,
                CmpOp::Gt => order == Ordering::Greater,
                CmpOp::Ge => order != Ordering::Less,
            }
        }
    }
}

fn order(ir: &Ir, st: &ExecutionState, vars: &Vars, l: &[FTerm], r: &[FTerm]) -> Ordering {
    // A reference is an id, not a number: the front end lets it stand only alone on a side.
    if let (Some(a), Some(b)) = (reference(ir, st, vars, l), reference(ir, st, vars, r)) {
        return a.cmp(b);
    }
    let ((a, a_scale), (b, b_scale)) = (sum(st, vars, l), sum(st, vars, r));
    let up = |n: i128, by: u8| n * 10i128.pow(u32::from(by));
    up(a, b_scale.saturating_sub(a_scale)).cmp(&up(b, a_scale.saturating_sub(b_scale)))
}

fn reference<'a>(ir: &Ir, st: &'a ExecutionState, vars: &Vars, side: &[FTerm]) -> Option<&'a str> {
    let [FTerm {
        operand: FOperand::Attr { var, ty, attribute },
        ..
    }] = side
    else {
        return None;
    };
    let attr = ir.types[*ty].attrs.iter().find(|a| &a.name == attribute)?;
    attr.reference?;
    st.objects
        .get(&vars[var])?
        .attributes
        .get(attribute)?
        .as_str()
}

fn sum(st: &ExecutionState, vars: &Vars, terms: &[FTerm]) -> (i128, u8) {
    let number = |text: &str| match text {
        "true" => (1, 0),
        "false" => (0, 0),
        _ => parse_decimal(text).unwrap_or((0, 0)),
    };
    terms.iter().fold((0, 0), |(total, scale), t| {
        let (n, s) = match &t.operand {
            FOperand::Const(text) => number(text),
            FOperand::Attr { var, attribute, .. } => {
                let stored = st.objects.get(&vars[var]);
                match stored.and_then(|o| o.attributes.get(attribute)) {
                    Some(Value::String(text)) => number(text),
                    Some(v) => number(&v.to_string()),
                    None => (0, 0),
                }
            }
        };
        let n = if t.negative { -n } else { n };
        let wide = scale.max(s);
        let up = |n: i128, from: u8| n * 10i128.pow(u32::from(wide - from));
        (up(total, scale) + up(n, s), wide)
    })
}
