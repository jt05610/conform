//! A place whose tokens are vectors of ids, written for the proof as pairs of its first object with each other one.
//!
//! No object is in two tokens, so a token is known from any of its objects, and the pairs say the same as the vector.
//! That no object is in two pairs is not taken for granted: the proof has to show it of the pairs, for every step.

use conform_proto::ir::{
    BindIr, Formula, Ir, ModelInvariantIr, OpKind, PathIr, PathStep, PlaceIr, RelOpIr, RelationIr,
    RequireIr,
};

pub(crate) fn as_pairs(ir: &Ir) -> Ir {
    let mut out = ir.clone();
    // The relations of each place, one for each object after the first.
    let mut pairs = vec![];
    for p in &ir.places {
        let first = out.relations.len();
        for (&target, variable) in p.types.iter().zip(&p.variables).skip(1) {
            out.relations.push(RelationIr {
                name: match p.types.len() {
                    2 => p.name.clone(),
                    _ => format!("{}_{variable}", p.name),
                },
                source: p.types[0],
                target,
                correlation: p.correlation,
                span: p.span,
            });
        }
        pairs.push(first);
    }
    for (ai, a) in out.actions.iter_mut().enumerate() {
        // The clock knows whose deadline it is, and that object is in one token: the others are bound through it.
        if let Some(due) = ir.due_variable(ai) {
            for v in a.vectors.iter().filter(|v| v.input) {
                let first = v.variables[0];
                for (i, &r) in v.variables.iter().enumerate().filter(|(_, r)| **r != due) {
                    let (from, pair, inverse) = match i {
                        0 => {
                            let at = v.variables.iter().position(|r| *r == due);
                            (
                                due,
                                at.expect("the deadline of an object in the token"),
                                true,
                            )
                        }
                        _ => (first, i, false),
                    };
                    a.arc_variables[r].bind = Some(BindIr {
                        from,
                        relation: pairs[v.place] + pair - 1,
                        inverse,
                    });
                }
            }
        }
        let edges = |input: bool| -> Vec<(usize, usize, usize)> {
            let arcs = a.vectors.iter().filter(|v| v.input == input);
            arcs.flat_map(|v| {
                let others = v.variables[1..].iter().enumerate();
                others.map(|(i, &o)| (pairs[v.place] + i, v.variables[0], o))
            })
            .collect()
        };
        let (taken, put) = (edges(true), edges(false));
        for &(relation, owner_arc_variable, member_arc_variable) in &taken {
            a.requires.push(RequireIr {
                relation,
                owner_arc_variable,
                member_arc_variable,
                span: a.span,
            });
        }
        // A pair that the step takes and puts back stays as it is.
        let gone = taken.iter().filter(|e| !put.contains(e));
        let new = put.iter().filter(|e| !taken.contains(e));
        let ops = gone
            .map(|e| (OpKind::Unlink, e))
            .chain(new.map(|e| (OpKind::Link, e)));
        for (kind, &(relation, from_arc_variable, to_arc_variable)) in ops {
            a.ops.push(RelOpIr {
                kind,
                relation,
                from_arc_variable,
                to_arc_variable,
                span: a.span,
            });
        }
        a.vectors.clear();
    }
    for (p, first) in ir.places.iter().zip(&pairs) {
        if !p.correlation {
            whole_tokens(ir, p, *first, &mut out.model_invariants);
        }
    }
    for s in out.types.iter_mut().flat_map(|t| &mut t.states) {
        s.place = None;
    }
    out.places.clear();
    out
}

/// That an object in a place with a deadline has the others of its token there. The clock needs them.
// shortcut: of a token with two objects of the kind of its first one, and a third, only the first is stated, so such a
// deadline is not proved; state it from the object with the deadline when a model needs it.
fn whole_tokens(ir: &Ir, p: &PlaceIr, first: usize, rules: &mut Vec<ModelInvariantIr>) {
    let place = ir.places.iter().position(|x| x.name == p.name);
    let state = |ty: usize| ir.types[ty].states.iter().position(|s| s.place == place);
    let timed = |ty: &usize| {
        let state = state(*ty).map(|s| &ir.types[*ty].states[s]);
        state.is_some_and(|s| !s.on_leave_by.is_empty())
    };
    let Some(due) = p.types.iter().position(timed) else {
        return;
    };
    let to_first = (due > 0).then_some((due, 0, due));
    let alone = p.types.iter().filter(|t| **t == p.types[0]).count() == 1;
    let to_others = (1..p.types.len()).filter(|i| alone && *i != due);
    for (from, to, pair) in to_first.into_iter().chain(to_others.map(|i| (0, i, i))) {
        let (ty, end_ty) = (p.types[from], p.types[to]);
        let (Some(here), Some(there)) = (state(ty), state(end_ty)) else {
            continue;
        };
        let in_state = |var, ty, state| Box::new(Formula::InState { var, ty, state });
        let relation = PathStep::Relation {
            relation: first + pair - 1,
            inverse: to == 0,
        };
        let together = Formula::Quant {
            all: false,
            var: 1,
            source: PathIr {
                var: 0,
                steps: vec![relation],
                end_ty,
            },
            body: in_state(1, end_ty, there),
        };
        rules.push(ModelInvariantIr {
            name: format!("{}_with_{}", p.name, p.variables[to]),
            module: None,
            ty,
            formula: Formula::Implies(in_state(0, ty, here), Box::new(together)),
            span: p.span,
        });
    }
}
