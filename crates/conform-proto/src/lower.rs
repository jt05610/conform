//! IR to `NormalizedModel`.

use crate::ir::*;
use conform_core::contracts as c;

pub fn lower(ir: &Ir) -> c::NormalizedModel {
    let mut places = vec![];
    let mut completion = c::CompletionSpec::default();
    for (ti, t) in ir.types.iter().enumerate() {
        for si in (0..t.states.len()).filter(|&s| t.states[s].place.is_none()) {
            places.push(c::PlaceDecl {
                id: ir.place_id(ti, si),
                place_type: vec![t.name.clone()],
                state: t.states[si].name.clone(),
                leave_by: t.states[si].leave_by.clone(),
                leave_by_of: 0,
                on_leave_by: t.states[si]
                    .on_leave_by
                    .iter()
                    .map(|&ai| ir.actions[ai].name.clone())
                    .collect(),
                correlation: false,
            });
        }
        for &s in &t.terminal {
            completion.terminal_places.push(ir.place_id(ti, s));
        }
    }
    places.extend(ir.places.iter().enumerate().map(|(i, p)| {
        let states = p.types.iter().enumerate().filter_map(|(at, &t)| {
            let state = ir.types[t].states.iter().find(|s| s.place == Some(i))?;
            Some((at, state))
        });
        let timed = states.into_iter().find(|(_, s)| s.leave_by.is_some());
        let steps = timed.iter().flat_map(|(_, s)| &s.on_leave_by);
        c::PlaceDecl {
            id: p.name.clone(),
            place_type: p.types.iter().map(|&t| ir.types[t].name.clone()).collect(),
            state: p.name.clone(),
            leave_by: timed.and_then(|(_, s)| s.leave_by.clone()),
            leave_by_of: timed.map_or(0, |(at, _)| at),
            on_leave_by: steps.map(|&ai| ir.actions[ai].name.clone()).collect(),
            correlation: p.correlation,
        }
    }));
    let transitions = ir.actions.iter().map(|a| lower_action(ir, a)).collect();
    c::NormalizedModel {
        schema_version: c::SCHEMA_VERSION,
        name: ir.domain.clone(),
        net_id: format!("{}-net", ir.domain),
        object_types: ir
            .types
            .iter()
            .map(|t| c::ObjectTypeDecl {
                name: t.name.clone(),
                attributes: t
                    .attrs
                    .iter()
                    .map(|a| c::AttributeDecl {
                        name: a.name.clone(),
                        scale: a.scale,
                        boolean: a.boolean,
                        reference: a.reference.is_some(),
                        time: None,
                    })
                    .chain(t.times.iter().map(|a| c::AttributeDecl {
                        name: a.name.clone(),
                        scale: 0,
                        boolean: false,
                        reference: false,
                        time: Some(a.kind),
                    }))
                    .collect(),
            })
            .collect(),
        places,
        transitions,
        completion,
        invariants: ir
            .invariants
            .iter()
            .map(|i| c::InvariantDecl {
                name: i.name.clone(),
                object_type: ir.types[i.ty].name.clone(),
                left: i.left.clone(),
                op: i.op,
                right: i.right.clone(),
            })
            .collect(),
    }
}

fn lower_action(ir: &Ir, a: &ActionIr) -> c::TransitionDecl {
    let mut order: Vec<&ArcVariableIr> = a.arc_variables.iter().collect();
    order.sort_by(|x, y| x.name.cmp(&y.name));
    let arc_variables = order
        .iter()
        .map(|r| c::ArcVariableDecl {
            name: r.name.clone(),
            object_type: ir.types[r.ty].name.clone(),
            min: r.min,
            max: r.max,
            input: if r.whole_place {
                c::InputMode::WholePlace
            } else if r.inputs.len() > 1 {
                c::InputMode::Any
            } else {
                c::InputMode::All
            },
            preserve: r.preserves(),
            select: r.select.as_ref().map(|s| c::SelectDecl {
                filter: s.filter.as_ref().map(|f| c::SelectFilter {
                    attribute: f.attribute.clone(),
                    value: f.value.clone(),
                }),
            }),
        })
        .collect();
    // The arcs of a vector of ids follow, one for all its variables.
    let alone = |r: &ArcVariableIr, s: usize| ir.types[r.ty].states[s].place.is_none();
    let mut arcs = vec![];
    for r in &order {
        for &i in r.inputs.iter().filter(|&&i| alone(r, i)) {
            let id = if r.inputs.len() == 1 {
                format!("{}.{}.in", a.name, r.name)
            } else {
                format!("{}.{}.in.{}", a.name, r.name, ir.types[r.ty].states[i].name)
            };
            arcs.push(c::ArcDecl {
                id,
                direction: c::ArcDirection::Input,
                place: ir.place_id(r.ty, i),
                variables: vec![r.name.clone()],
            });
        }
    }
    for r in &order {
        if let Some(o) = r.output.filter(|&o| alone(r, o)) {
            arcs.push(c::ArcDecl {
                id: format!("{}.{}.out", a.name, r.name),
                direction: c::ArcDirection::Output,
                place: ir.place_id(r.ty, o),
                variables: vec![r.name.clone()],
            });
        }
    }
    for v in &a.vectors {
        let place = ir.places[v.place].name.clone();
        let (way, direction) = match v.input {
            true => ("in", c::ArcDirection::Input),
            false => ("out", c::ArcDirection::Output),
        };
        let names = v.variables.iter().map(|&r| a.arc_variables[r].name.clone());
        arcs.push(c::ArcDecl {
            id: format!("{}.{place}.{way}", a.name),
            direction,
            place,
            variables: names.collect(),
        });
    }
    let rn = |i: usize| a.arc_variables[i].name.clone();
    c::TransitionDecl {
        id: a.name.clone(),
        activity: a.activity.clone(),
        arc_variables,
        arcs,
        creates: a
            .arc_variables
            .iter()
            .filter(|r| r.created)
            .map(|r| r.name.clone())
            .collect(),
        params: a
            .params
            .iter()
            .map(|p| c::ParamDecl {
                name: p.name.clone(),
                scale: p.scale,
                boolean: p.boolean,
                reference: p.reference.is_some(),
                time: None,
            })
            .chain(a.time_params.iter().map(|p| c::ParamDecl {
                name: p.name.clone(),
                scale: 0,
                boolean: false,
                reference: false,
                time: Some(p.kind),
            }))
            .collect(),
        guards: a
            .guards
            .iter()
            .map(|g| c::Guard {
                left: g.left.clone(),
                op: g.op,
                right: g.right.clone(),
            })
            .collect(),
        updates: a
            .updates
            .iter()
            .chain(&a.time_updates)
            .map(|u| c::Update {
                arc_variable: rn(u.arc_variable),
                attribute: u.attribute.clone(),
                op: u.op,
                value: u.value.clone(),
            })
            .collect(),
    }
}
