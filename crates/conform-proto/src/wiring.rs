//! The channels of a composite, flattened: what the engine reads when it puts a message in the inbox and takes it out.
use crate::ir::{Expr, Ir};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq)]
pub struct Wiring {
    pub channels: Vec<WiredChannel>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WiredChannel {
    pub name: String,
    pub message: String,
    pub receivers: Vec<WiredReceiver>,
    pub leave_after_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WiredReceiver {
    #[serde(rename = "name")]
    pub action: String,
    pub map: Vec<(String, Expr)>,
    pub arcs: Vec<(String, String)>,
    pub late: bool,
}

/// The receivers of a channel in the order in which they are offered a message, of which the first that accepts
/// takes it: from the deadline on the `late` ones come first, before it they do not come at all.
pub fn in_turn<R>(
    receivers: &[R],
    late: impl Fn(&R) -> bool + Copy,
    is_due: bool,
) -> impl Iterator<Item = &R> {
    let first = receivers.iter().filter(move |r| is_due && late(r));
    first.chain(receivers.iter().filter(move |r| !late(r)))
}

impl Wiring {
    pub fn from_ir(ir: &Ir) -> Wiring {
        let action = |i: usize| ir.actions[i].activity.clone();
        Wiring {
            channels: ir
                .channels
                .iter()
                .map(|c| WiredChannel {
                    name: c.name(ir),
                    message: c.message.clone(),
                    receivers: c
                        .receivers
                        .iter()
                        .map(|r| WiredReceiver {
                            action: action(r.to),
                            map: r.map.clone(),
                            arcs: r
                                .arcs
                                .iter()
                                .map(|(ri, f)| {
                                    (ir.actions[r.to].arc_variables[*ri].name.clone(), f.clone())
                                })
                                .collect(),
                            late: r.late,
                        })
                        .collect(),
                    leave_after_ms: c.leave_after_ms,
                })
                .collect(),
        }
    }
}
