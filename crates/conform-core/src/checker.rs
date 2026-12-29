//! Domain-neutral net checker: enabled-binding checks, atomic firing, replay of observed events, identity/cardinality
//! validation and completion.

// `Violation` is the frozen G0 contract type; returning it by value is deliberate.
#![allow(clippy::result_large_err)]

use crate::contracts::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_TIME: &str = "1970-01-01T00:00:00Z";

fn net(kind: &str, message: impl Into<String>) -> Violation {
    Violation {
        kind: kind.into(),
        message: message.into(),
        event_id: None,
        activity: None,
        expected: None,
        observed: None,
    }
}

impl Violation {
    fn expect(mut self, v: Value) -> Self {
        self.expected = Some(v);
        self
    }
    fn observe(mut self, v: Value) -> Self {
        self.observed = Some(v);
        self
    }
    fn of_step(mut self, activity: &str) -> Self {
        self.activity = Some(activity.to_string());
        self
    }
    fn at_event(mut self, e: &Event) -> Self {
        self.event_id = Some(e.id.clone());
        self.activity = Some(e.activity.clone());
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct EventMeta {
    pub id: Option<String>,
    pub time: Option<String>,
    pub attributes: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, Debug)]
pub struct ReplayOptions {
    pub require_complete: bool,
    pub strict_sequence: bool,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        ReplayOptions {
            require_complete: false,
            strict_sequence: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReplayReport {
    pub ok: bool,
    pub violations: Vec<Violation>,
    pub replayed: usize,
    pub state: ExecutionState,
}

#[derive(Clone, Copy)]
pub struct Checker<'m> {
    model: &'m NormalizedModel,
    names: Option<&'m Names<'m>>,
}

pub type Names<'a> = dyn Fn(&str) -> String + 'a;

impl std::fmt::Debug for Checker<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Checker")
            .field("model", &self.model)
            .finish()
    }
}

fn shown(names: Option<&Names>, id: &str) -> String {
    names.map_or_else(|| id.to_string(), |f| f(id))
}

struct Plan {
    consume: Vec<(PlaceId, Vec<ObjectId>)>,
    produce: Vec<(PlaceId, Vec<ObjectId>)>,
    create: Vec<(ObjectId, ObjectTypeName)>,
    attributes: BTreeMap<ObjectId, BTreeMap<String, Value>>,
}

#[derive(Clone, Copy, Debug)]
struct Num {
    value: i128,
    scale: u8,
}

fn pow10(n: u8) -> Option<i128> {
    10i128.checked_pow(u32::from(n))
}

impl Num {
    fn rescale(self, scale: u8) -> Option<Num> {
        debug_assert!(scale >= self.scale);
        Some(Num {
            value: self.value.checked_mul(pow10(scale - self.scale)?)?,
            scale,
        })
    }
    fn align(a: Num, b: Num) -> Option<(Num, Num)> {
        let s = a.scale.max(b.scale);
        Some((a.rescale(s)?, b.rescale(s)?))
    }
    fn render(self) -> String {
        format_decimal(self.value, self.scale)
    }
}

fn num_error(kind: &str, msg: String) -> Violation {
    net(kind, msg)
}

fn parse_param(v: &Value, scale: u8, boolean: bool) -> Result<Num, String> {
    if boolean {
        return match v {
            Value::Bool(b) => Ok(Num {
                value: i128::from(*b),
                scale: 0,
            }),
            _ => Err("expected true or false".into()),
        };
    }
    let text = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        Value::Number(_) => {
            return Err("non-integer JSON numbers are rejected (binary floats are inexact); send a decimal string such as \"2.50\"".into())
        }
        _ => return Err("expected an integer or a decimal string".into()),
    };
    let (value, got) =
        parse_decimal(&text).ok_or_else(|| format!("{text:?} is not a decimal number"))?;
    if got > scale {
        return Err(format!(
            "{text:?} has {got} fractional digits, more than the declared scale {scale}"
        ));
    }
    Num { value, scale: got }
        .rescale(scale)
        .ok_or_else(|| "value out of range".to_string())
}

fn stored_num(
    rec: &ObjectRecord,
    attr: &AttributeDecl,
    names: Option<&Names>,
) -> Result<Num, Violation> {
    let bad = |why: String| {
        net(
            "attribute_corrupt",
            format!(
                "object {:?} attribute {:?}: {why}",
                shown(names, &rec.id),
                attr.name
            ),
        )
    };
    let v = rec
        .attributes
        .get(&attr.name)
        .ok_or_else(|| bad("missing".into()))?;
    parse_param(v, attr.scale, attr.boolean).map_err(bad)
}

struct EvalCtx<'a> {
    state: &'a ExecutionState,
    model: &'a NormalizedModel,
    bindings: Option<&'a Bindings>,
    params: BTreeMap<&'a str, Num>,
    own: Option<&'a ObjectRecord>,
    time: Option<&'a str>,
    names: Option<&'a Names<'a>>,
}

impl EvalCtx<'_> {
    fn operand(&self, op: &Operand) -> Result<Num, Violation> {
        match op {
            Operand::Const { value } => parse_const(value)
                .map(|(value, scale)| Num { value, scale })
                .ok_or_else(|| num_error("bad_model_constant", format!("bad literal {value:?}"))),
            Operand::Param { name } => self.params.get(name.as_str()).copied().ok_or_else(|| {
                num_error(
                    "missing_parameter",
                    format!("parameter {name:?} is not available"),
                )
            }),
            Operand::Attr {
                arc_variable,
                attribute,
            } => {
                let id = self
                    .bindings
                    .and_then(|b| b.get(arc_variable))
                    .and_then(|s| s.iter().next())
                    .ok_or_else(|| {
                        num_error(
                            "unbound_arc_variable",
                            format!("arc variable {arc_variable:?} is not bound"),
                        )
                    })?;
                let rec = self.state.objects.get(id).ok_or_else(|| {
                    num_error(
                        "unknown_object",
                        format!("object {:?} does not exist", shown(self.names, id)),
                    )
                })?;
                self.read(rec, attribute)
            }
            Operand::Own { attribute } => {
                let rec = self.own.ok_or_else(|| {
                    num_error("bad_model_constant", "no object under test".into())
                })?;
                self.read(rec, attribute)
            }
            Operand::EventTime => {
                let time = self.time.ok_or_else(|| {
                    num_error(
                        "missing_parameter",
                        "the event time is not available".into(),
                    )
                })?;
                let ns = crate::time::parse_timestamp(time).ok_or_else(|| {
                    num_error(
                        "malformed_event",
                        format!("event time {time:?} is not an RFC 3339 timestamp"),
                    )
                })?;
                Ok(Num {
                    value: crate::time::floor_ms(ns),
                    scale: 0,
                })
            }
            Operand::Id { .. } => Err(num_error(
                "bad_model_constant",
                "an id is not a number".into(),
            )),
        }
    }
    /// The id of the object of an arc variable, as references hold it.
    fn id(&self, arc_variable: &str) -> Option<String> {
        let id = self.bindings?.get(arc_variable)?.iter().next()?;
        Some(shown(self.names, id))
    }
    /// The id that a reference holds.
    fn reference(&self, e: &Expr) -> Option<&str> {
        let [Term {
            operand:
                Operand::Attr {
                    arc_variable,
                    attribute,
                },
            ..
        }] = &e.terms[..]
        else {
            return None;
        };
        let id = self.bindings?.get(arc_variable)?.iter().next()?;
        let rec = self.state.objects.get(id)?;
        let decl = self
            .model
            .object_type(&rec.object_type)?
            .attributes
            .iter()
            .find(|a| a.name == *attribute)?;
        if !decl.reference {
            return None;
        }
        rec.attributes.get(attribute)?.as_str()
    }
    fn read(&self, rec: &ObjectRecord, attribute: &str) -> Result<Num, Violation> {
        let decl = self
            .model
            .object_type(&rec.object_type)
            .and_then(|t| t.attributes.iter().find(|a| a.name == attribute))
            .ok_or_else(|| {
                num_error(
                    "attribute_corrupt",
                    format!("type {:?} has no attribute {attribute:?}", rec.object_type),
                )
            })?;
        stored_num(rec, decl, self.names)
    }
    fn eval(&self, e: &Expr) -> Result<Num, Violation> {
        let overflow = || num_error("arithmetic_overflow", "numeric overflow".into());
        let mut acc = Num { value: 0, scale: 0 };
        for term in &e.terms {
            let mut v = self.operand(&term.operand)?;
            if term.negative {
                v.value = v.value.checked_neg().ok_or_else(overflow)?;
            }
            let (a, b) = Num::align(acc, v).ok_or_else(overflow)?;
            acc = Num {
                value: a.value.checked_add(b.value).ok_or_else(overflow)?,
                scale: a.scale,
            };
        }
        Ok(acc)
    }
    fn holds(&self, l: &Expr, op: CmpOp, r: &Expr) -> Result<(bool, Num, Num), Violation> {
        let (a, b) = (self.eval(l)?, self.eval(r)?);
        let (x, y) = Num::align(a, b)
            .ok_or_else(|| num_error("arithmetic_overflow", "numeric overflow".into()))?;
        let ok = match op {
            CmpOp::Eq => x.value == y.value,
            CmpOp::Ne => x.value != y.value,
            CmpOp::Lt => x.value < y.value,
            CmpOp::Le => x.value <= y.value,
            CmpOp::Gt => x.value > y.value,
            CmpOp::Ge => x.value >= y.value,
        };
        Ok((ok, a, b))
    }
}

fn render_expr(e: &Expr) -> String {
    let mut out = String::new();
    for (i, t) in e.terms.iter().enumerate() {
        match (i, t.negative) {
            (0, false) => {}
            (0, true) => out.push('-'),
            (_, false) => out.push_str(" + "),
            (_, true) => out.push_str(" - "),
        }
        match &t.operand {
            Operand::Const { value } => out.push_str(value),
            Operand::Param { name } => out.push_str(name),
            Operand::Attr {
                arc_variable,
                attribute,
            } => out.push_str(&format!("{arc_variable}.{attribute}")),
            Operand::Own { attribute } => out.push_str(attribute),
            Operand::EventTime => out.push_str("event.time"),
            Operand::Id { arc_variable } => out.push_str(&format!("{arc_variable}.id")),
        }
    }
    out
}

impl<'m> Checker<'m> {
    pub fn new(model: &'m NormalizedModel) -> Result<Self, ContractError> {
        model.validate()?;
        Ok(Checker { model, names: None })
    }

    pub fn with_names(mut self, names: &'m Names<'m>) -> Self {
        self.names = Some(names);
        self
    }

    pub fn model(&self) -> &'m NormalizedModel {
        self.model
    }

    pub fn initial_state(&self) -> ExecutionState {
        ExecutionState::initial(self.model)
    }

    fn transition(&self, id: &str) -> Result<&'m TransitionDecl, Violation> {
        self.model.transition(id).ok_or_else(|| {
            net("unknown_transition", format!("unknown transition {id:?}"))
                .observe(json!(id))
                .expect(json!(self
                    .model
                    .transitions
                    .iter()
                    .map(|t| &t.id)
                    .collect::<Vec<_>>()))
        })
    }

    fn not_in(&self, state: &ExecutionState, places: &[&PlaceId], id: &ObjectId) -> Violation {
        let name = |p: &PlaceId| self.model.place(p).map_or(p.clone(), |p| p.state.clone());
        let needs: Vec<String> = places.iter().map(|p| name(p)).collect();
        let is = state.marking.iter().find(|(p, held)| {
            !self.model.place(p).is_some_and(|pl| pl.correlation) && held.contains(id)
        });
        let is = is.map(|(p, _)| name(p));
        let object = shown(self.names, id);
        net(
            "missing_token",
            format!(
                "{object} is {}, not {}",
                is.as_deref().unwrap_or("in no state"),
                needs.join(" or ")
            ),
        )
        .expect(json!(needs))
        .observe(json!({"object": object, "state": is}))
    }

    fn no_token(
        &self,
        state: &ExecutionState,
        places: &[&PlaceId],
        token: &[ObjectId],
    ) -> Violation {
        let there = |i: &&ObjectId| {
            let mut held = places.iter().filter_map(|p| state.marking.get(*p));
            held.any(|h| h.contains(i))
        };
        // If each object is there, they are in tokens of their own or with others.
        if let Some(away) = token.iter().find(|i| !there(i)) {
            return self.not_in(state, places, away);
        }
        let name = |p: &PlaceId| self.model.place(p).map_or(p.clone(), |p| p.state.clone());
        let ids: Vec<String> = token.iter().map(|i| shown(self.names, i)).collect();
        net(
            "missing_token",
            format!(
                "{} are not together in {}",
                ids.join(" and "),
                name(places[0])
            ),
        )
        .expect(json!([name(places[0])]))
        .observe(json!({"objects": ids}))
    }

    fn plan(
        &self,
        state: &ExecutionState,
        t: &TransitionDecl,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        time: Option<&str>,
    ) -> Result<Plan, Violation> {
        self.plan_step(state, t, bindings, data, time)
            .map_err(|v| v.of_step(&t.activity))
    }

    fn plan_step(
        &self,
        state: &ExecutionState,
        t: &TransitionDecl,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        time: Option<&str>,
    ) -> Result<Plan, Violation> {
        // An optional arc variable bound to no objects may be absent from a stored event.
        let mut filled = bindings.clone();
        for r in t.arc_variables.iter().filter(|r| r.min == 0) {
            filled.entry(r.name.clone()).or_default();
        }
        let bindings = &filled;
        let declared: BTreeSet<&str> = t.arc_variables.iter().map(|r| r.name.as_str()).collect();
        let given: BTreeSet<&str> = bindings.keys().map(String::as_str).collect();
        if declared != given {
            return Err(net(
                "binding_names",
                "the objects named are not those that the transition takes",
            )
            .expect(json!(declared))
            .observe(json!(given)));
        }
        for r in &t.arc_variables {
            let n = bindings[&r.name].len() as u64;
            if r.input == InputMode::WholePlace {
                let place = t.input_places(&r.name).next().expect("validated model");
                let held = state.marking.get(place);
                if held.map_or(0, Tokens::len) != n as usize
                    || !held
                        .into_iter()
                        .flatten()
                        .all(|id| bindings[&r.name].contains(id))
                {
                    return Err(net(
                        "incomplete_binding",
                        format!("{} must bind every token in {place}", r.name),
                    ));
                }
            }
            if n < u64::from(r.min) || n > u64::from(r.max) {
                return Err(net(
                    "binding_multiplicity",
                    format!("takes {} to {} of {}, not {n}", r.min, r.max, r.name),
                )
                .expect(json!({"min": r.min, "max": r.max}))
                .observe(json!(n)));
            }
        }
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for (arc_variable, set) in bindings {
            for id in set {
                if let Some(prev) = seen.insert(id, arc_variable) {
                    return Err(net(
                        "duplicate_binding",
                        format!(
                            "{} is named both as {prev} and as {arc_variable}",
                            shown(self.names, id)
                        ),
                    )
                    .expect(json!("each object appears in one arc variable")));
                }
            }
        }
        let mut create = Vec::new();
        for r in &t.arc_variables {
            for id in &bindings[&r.name] {
                if t.is_created(&r.name) {
                    if state.objects.contains_key(id) {
                        return Err(net(
                            "object_identity",
                            format!(
                                "there is a {} {} already",
                                r.object_type,
                                shown(self.names, id)
                            ),
                        )
                        .expect(json!("new globally unique ID"))
                        .observe(json!(shown(self.names, id))));
                    }
                    create.push((id.clone(), r.object_type.clone()));
                } else {
                    match state.objects.get(id) {
                        None => {
                            return Err(net(
                                "unknown_object",
                                format!("there is no {} {}", r.object_type, shown(self.names, id)),
                            )
                            .expect(json!("previously created object"))
                            .observe(json!(shown(self.names, id))))
                        }
                        Some(rec) if rec.object_type != r.object_type => {
                            return Err(net(
                                "object_type",
                                format!(
                                    "{} is a {}, not a {}",
                                    shown(self.names, id),
                                    rec.object_type,
                                    r.object_type
                                ),
                            )
                            .expect(json!(r.object_type))
                            .observe(json!(rec.object_type)))
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        let mut consume = Vec::new();
        let mut produce = Vec::new();
        for a in &t.arcs {
            let (tokens, any, preserve) = match &a.variables[..] {
                [v] => {
                    let r = t.arc_variable(v).expect("validated model");
                    let each = bindings[v].iter().map(|i| vec![i.clone()]);
                    (
                        each.collect::<Vec<_>>(),
                        r.input == InputMode::Any,
                        r.preserve,
                    )
                }
                all => {
                    // At most one variable in a correlation arc may be a `select` set; all others are scalar.
                    let sel_pos = all
                        .iter()
                        .position(|v| t.arc_variable(v).is_some_and(|r| r.select.is_some()));
                    let tokens = match sel_pos {
                        Some(pos) => bindings[&all[pos]]
                            .iter()
                            .map(|id| {
                                all.iter()
                                    .enumerate()
                                    .map(|(i, v)| {
                                        if i == pos {
                                            id.clone()
                                        } else {
                                            bindings[v]
                                                .iter()
                                                .next()
                                                .expect("scalar binding")
                                                .clone()
                                        }
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .collect(),
                        None => {
                            let ids = all.iter().flat_map(|v| bindings[v].iter().cloned());
                            vec![ids.collect()]
                        }
                    };
                    (tokens, false, false)
                }
            };
            if a.direction == ArcDirection::Output {
                produce.extend(tokens.into_iter().map(|t| (a.place.clone(), t)));
                continue;
            }
            let places: Vec<&PlaceId> = if any {
                t.input_places(&a.variables[0])
                    .filter(|p| !self.model.place(p).is_some_and(|pl| pl.correlation))
                    .collect()
            } else {
                vec![&a.place]
            };
            // The arcs of an `any` variable are alternatives, looked at once.
            if places[0] != &a.place {
                continue;
            }
            for token in tokens {
                let p = (places.iter())
                    .find(|p| state.marking.get(**p).is_some_and(|h| h.has(&token)))
                    .ok_or_else(|| self.no_token(state, &places, &token))?;
                if preserve {
                    produce.push(((*p).clone(), token.clone()));
                }
                consume.push(((*p).clone(), token));
            }
        }
        let has_on_leave_by = self
            .model
            .places
            .iter()
            .any(|p| p.on_leave_by.iter().any(|x| x == &t.id));
        if has_on_leave_by && time.is_none() {
            return Err(net(
                "missing_parameter",
                "the event time is needed to fire a timeout".to_string(),
            ));
        }
        if let Some(ts) = time {
            let ns = crate::time::parse_timestamp(ts).ok_or_else(|| {
                net(
                    "malformed_event",
                    format!("event time {ts:?} is not an RFC 3339 timestamp"),
                )
            })?;
            let event_ms = crate::time::floor_ms(ns);
            for a in &t.arcs {
                if a.direction == ArcDirection::Input {
                    let held = state.marking.get(&a.place);
                    let place = self.model.place(&a.place);
                    if let Some(p) = place {
                        if p.on_leave_by.iter().any(|x| x == &t.id) {
                            for id in a.variables.iter().flat_map(|v| &bindings[v]) {
                                if held.is_some_and(|h| h.contains(id)) {
                                    // The other objects of a token have no deadline of their own.
                                    let Some(due_ms) = self.leave_by(state, id)? else {
                                        continue;
                                    };
                                    if event_ms < due_ms {
                                        return Err(net(
                                            "deadline_not_due",
                                            format!(
                                                "the deadline of {} is {}, which is still to come",
                                                shown(self.names, id),
                                                crate::time::format_timestamp(due_ms as i64)
                                            ),
                                        )
                                        .expect(json!(crate::time::format_timestamp(due_ms as i64)))
                                        .observe(json!(ts)));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let attributes = self.plan_data(state, t, bindings, data, time)?;
        Ok(Plan {
            consume,
            produce,
            create,
            attributes,
        })
    }

    fn params<'t>(
        &self,
        t: &'t TransitionDecl,
        data: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<&'t str, Num>, Violation> {
        let mut params = BTreeMap::new();
        for p in &t.params {
            let v = data.get(&p.name).ok_or_else(|| {
                net("missing_parameter", format!("{} is missing", p.name))
                    .expect(json!({"attribute": p.name, "scale": p.scale}))
            })?;
            // A reference is an id, which no expression reads: only a `set` copies it.
            if p.reference {
                if !v.as_str().is_some_and(|s| !s.is_empty()) {
                    return Err(net(
                        "bad_parameter",
                        format!("{} has to be the id of an object", p.name),
                    )
                    .observe(v.clone()));
                }
                continue;
            }
            let n = parse_param(v, p.scale, p.boolean).map_err(|why| {
                net("bad_parameter", format!("{}: {why}", p.name)).observe(v.clone())
            })?;
            params.insert(p.name.as_str(), n);
        }
        Ok(params)
    }

    pub fn eval(
        &self,
        state: &ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        e: &Expr,
    ) -> Result<i128, Violation> {
        self.eval_at(state, transition_id, bindings, data, None, e)
    }

    /// Evaluate an expression with the event time of a prospective firing, in RFC 3339 form.
    pub fn eval_at(
        &self,
        state: &ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        time: Option<&str>,
        e: &Expr,
    ) -> Result<i128, Violation> {
        let t = self.transition(transition_id)?;
        let ctx = EvalCtx {
            state,
            model: self.model,
            bindings: Some(bindings),
            params: self.params(t, data)?,
            own: None,
            time,
            names: self.names,
        };
        Ok(ctx.eval(e)?.value)
    }

    pub fn eval_message(
        &self,
        fields: &BTreeMap<String, Value>,
        e: &Expr,
    ) -> Result<i128, Violation> {
        let mut params = BTreeMap::new();
        for (name, v) in fields.iter().filter(|(n, _)| {
            e.terms
                .iter()
                .any(|t| matches!(&t.operand, Operand::Param { name } if name == *n))
        }) {
            let n = match v {
                Value::Bool(b) => Num {
                    value: i128::from(*b),
                    scale: 0,
                },
                _ => parse_param(v, 0, false).map_err(|why| {
                    num_error("bad_parameter", format!("message field {name:?}: {why}"))
                })?,
            };
            params.insert(name.as_str(), n);
        }
        let state = ExecutionState::initial(self.model);
        let ctx = EvalCtx {
            state: &state,
            model: self.model,
            bindings: None,
            params,
            own: None,
            time: None,
            names: self.names,
        };
        Ok(ctx.eval(e)?.value)
    }

    /// Evaluate parameters, guards, updates and invariants for one firing.
    /// Guards and update right-hand sides read the pre-firing state.
    fn plan_data(
        &self,
        state: &ExecutionState,
        t: &TransitionDecl,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        time: Option<&str>,
    ) -> Result<BTreeMap<ObjectId, BTreeMap<String, Value>>, Violation> {
        let params = self.params(t, data)?;
        let mut out: BTreeMap<ObjectId, BTreeMap<String, Value>> = BTreeMap::new();
        // A created object has a prospective state even when its action has no
        // data guards or updates. Include every created binding so constant
        // invariants (and invariants over initialized attributes) are checked
        // before the object is committed.
        for arc_variable in t.arc_variables.iter().filter(|r| t.is_created(&r.name)) {
            for id in &bindings[&arc_variable.name] {
                out.entry(id.clone()).or_default();
            }
        }
        let has_select = t.arc_variables.iter().any(|r| r.select.is_some());
        if !has_select && t.guards.is_empty() && t.updates.is_empty() {
            for (id, changed) in &out {
                let ty = t
                    .arc_variables
                    .iter()
                    .find(|r| bindings[&r.name].contains(id))
                    .map(|r| r.object_type.clone())
                    .expect("created binding");
                let rec = ObjectRecord {
                    id: id.clone(),
                    object_type: ty,
                    attributes: changed.clone(),
                };
                self.check_object_invariants(state, &rec)?;
            }
            return Ok(out);
        }
        let ctx = EvalCtx {
            state,
            model: self.model,
            bindings: Some(bindings),
            params,
            own: None,
            time,
            names: self.names,
        };
        for r in &t.arc_variables {
            let Some(sel) = &r.select else {
                continue;
            };
            let filter_target = if let Some(filter) = &sel.filter {
                let target: Option<String> = match &filter.value.terms[..] {
                    [Term {
                        negative: false,
                        operand: Operand::Param { name },
                    }] => data.get(name).and_then(Value::as_str).map(str::to_owned),
                    [Term {
                        negative: false,
                        operand: Operand::Id { arc_variable },
                    }] => ctx.id(arc_variable),
                    [Term {
                        negative: false,
                        operand: Operand::Attr { .. },
                    }] => ctx.reference(&filter.value).map(str::to_owned),
                    _ => None,
                };
                let Some(target) = target else {
                    return Err(net(
                        "missing_parameter",
                        format!(
                            "the value {} for selecting {} is not available",
                            render_expr(&filter.value),
                            r.name
                        ),
                    ));
                };
                Some((filter.attribute.as_str(), target, &filter.value))
            } else {
                None
            };
            let unary_inputs: Vec<&PlaceId> = t
                .arcs
                .iter()
                .filter(|a| {
                    a.direction == ArcDirection::Input
                        && a.variables.len() == 1
                        && a.variables[0] == r.name
                        && !self.model.place(&a.place).is_some_and(|p| p.correlation)
                })
                .map(|a| &a.place)
                .collect();
            let corr_inputs: Vec<_> = t
                .arcs
                .iter()
                .filter(|a| {
                    a.direction == ArcDirection::Input
                        && a.variables.len() > 1
                        && self.model.place(&a.place).is_some_and(|p| p.correlation)
                })
                .filter_map(|a| {
                    let pos = a.variables.iter().position(|v| v == &r.name)?;
                    let keys: Vec<(usize, ObjectId)> = a
                        .variables
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != pos)
                        .filter_map(|(i, v)| Some((i, bindings[v].iter().next()?.clone())))
                        .collect();
                    Some((&a.place, pos, keys))
                })
                .collect();
            let mut expected: BTreeSet<ObjectId> = if !unary_inputs.is_empty() {
                unary_inputs
                    .iter()
                    .filter_map(|p| state.marking.get(*p))
                    .flatten()
                    .cloned()
                    .collect()
            } else if let Some((place, pos, keys)) = corr_inputs.first() {
                state
                    .marking
                    .get(*place)
                    .into_iter()
                    .flat_map(Tokens::tokens)
                    .filter(|tok| {
                        keys.iter()
                            .all(|(i, key)| tok.get(*i).is_some_and(|x| x == key))
                    })
                    .filter_map(|tok| tok.get(*pos).cloned())
                    .collect()
            } else {
                BTreeSet::new()
            };
            for (place, pos, keys) in &corr_inputs {
                let held = state.marking.get(*place);
                expected.retain(|id| {
                    let mut tok = vec![String::new(); keys.len() + 1];
                    tok[*pos] = id.clone();
                    for (i, key) in keys {
                        tok[*i] = key.clone();
                    }
                    held.is_some_and(|h| h.has(&tok))
                });
            }
            if let Some((attr, ref target, _)) = filter_target {
                expected.retain(|id| {
                    state
                        .objects
                        .get(id)
                        .and_then(|rec| rec.attributes.get(attr))
                        .and_then(Value::as_str)
                        == Some(target.as_str())
                });
            }
            let bound = &bindings[&r.name];
            if let Some(extra) = bound.iter().find(|id| !expected.contains(*id)) {
                let msg = match filter_target {
                    Some((attr, _, val)) => format!(
                        "{} bound to {} does not satisfy {}.{} == {}",
                        shown(self.names, extra),
                        r.name,
                        r.name,
                        attr,
                        render_expr(val)
                    ),
                    None => format!(
                        "{} bound to {} does not match all input places",
                        shown(self.names, extra),
                        r.name
                    ),
                };
                return Err(net("guard_failed", msg));
            }
            if bound.len() != expected.len() {
                return Err(net(
                    "incomplete_binding",
                    format!("{} must bind every matching token", r.name),
                ));
            }
        }
        for g in &t.guards {
            let (ok, l, r) = if let Some(v) = g.right.id_of() {
                let (held, id) = (ctx.reference(&g.left), ctx.id(v));
                let same = held.is_some() && held == id.as_deref();
                let text = |x: Option<&str>| x.unwrap_or("nothing").to_owned();
                (same == (g.op == CmpOp::Eq), text(held), text(id.as_deref()))
            } else if let (Some(left), Some(right)) =
                (ctx.reference(&g.left), ctx.reference(&g.right))
            {
                // Model validation permits only equality and inequality on references.
                (
                    (left == right) == (g.op == CmpOp::Eq),
                    left.to_owned(),
                    right.to_owned(),
                )
            } else {
                let (ok, l, r) = ctx.holds(&g.left, g.op, &g.right)?;
                (ok, l.render(), r.render())
            };
            if !ok {
                return Err(net(
                    "guard_failed",
                    format!(
                        "needs {} {} {}, and the two are {} and {}",
                        render_expr(&g.left),
                        g.op.symbol(),
                        render_expr(&g.right),
                        l,
                        r
                    ),
                )
                .expect(json!(format!(
                    "{} {} {}",
                    render_expr(&g.left),
                    g.op.symbol(),
                    render_expr(&g.right)
                )))
                .observe(json!({"left": l, "right": r})));
            }
        }
        let overflow = || net("arithmetic_overflow", "numeric overflow".to_string());
        for u in &t.updates {
            // `check_enabled`, which has no firing time, cannot plan updates that read it.
            if time.is_none()
                && u.value
                    .terms
                    .iter()
                    .any(|x| x.operand == Operand::EventTime)
            {
                continue;
            }
            let arc_variable = t.arc_variable(&u.arc_variable).expect("validated model");
            let ids = &bindings[&u.arc_variable];
            if ids.is_empty() {
                continue;
            }
            let decl = self
                .model
                .object_type(&arc_variable.object_type)
                .and_then(|ty| ty.attributes.iter().find(|a| a.name == u.attribute))
                .expect("validated model");
            if decl.reference {
                let value = u.value.terms.iter().find_map(|t| match &t.operand {
                    Operand::Param { name } => data.get(name).cloned(),
                    Operand::Id { arc_variable } => ctx.id(arc_variable).map(Value::String),
                    _ => None,
                });
                let value = value.ok_or_else(|| {
                    net(
                        "missing_parameter",
                        format!("the id for {} is missing", u.attribute),
                    )
                })?;
                for id in ids {
                    out.entry(id.clone())
                        .or_default()
                        .insert(u.attribute.clone(), value.clone());
                }
                continue;
            }
            let rhs = ctx
                .eval(&u.value)?
                .rescale(decl.scale)
                .ok_or_else(overflow)?;
            for id in ids {
                let new = match u.op {
                    UpdateOp::Set => rhs,
                    UpdateOp::Add | UpdateOp::Sub => {
                        let rec = state.objects.get(id).expect("existing arc variable");
                        let cur = stored_num(rec, decl, self.names)?;
                        let v = if u.op == UpdateOp::Add {
                            cur.value.checked_add(rhs.value)
                        } else {
                            cur.value.checked_sub(rhs.value)
                        };
                        Num {
                            value: v.ok_or_else(overflow)?,
                            scale: decl.scale,
                        }
                    }
                };
                let stored = if decl.boolean {
                    json!(new.value != 0)
                } else {
                    json!(new.render())
                };
                out.entry(id.clone())
                    .or_default()
                    .insert(u.attribute.clone(), stored);
            }
        }
        for (id, changed) in &out {
            let (ty, mut attrs) = match state.objects.get(id) {
                Some(rec) => (rec.object_type.clone(), rec.attributes.clone()),
                None => (
                    t.arc_variables
                        .iter()
                        .find(|r| bindings[&r.name].contains(id))
                        .map(|r| r.object_type.clone())
                        .expect("bound"),
                    BTreeMap::new(),
                ),
            };
            attrs.extend(changed.clone());
            let rec = ObjectRecord {
                id: id.clone(),
                object_type: ty,
                attributes: attrs,
            };
            self.check_object_invariants(state, &rec)?;
        }
        Ok(out)
    }

    fn check_object_invariants(
        &self,
        state: &ExecutionState,
        rec: &ObjectRecord,
    ) -> Result<(), Violation> {
        for inv in self
            .model
            .invariants
            .iter()
            .filter(|i| i.object_type == rec.object_type)
        {
            let ctx = EvalCtx {
                state,
                model: self.model,
                bindings: None,
                params: BTreeMap::new(),
                own: Some(rec),
                time: None,
                names: self.names,
            };
            let (ok, l, r) = ctx.holds(&inv.left, inv.op, &inv.right)?;
            if !ok {
                return Err(net(
                    "invariant_violated",
                    format!(
                        "invariant {:?} fails for {} {:?}: {} {} {}",
                        inv.name,
                        rec.object_type,
                        shown(self.names, &rec.id),
                        render_expr(&inv.left),
                        inv.op.symbol(),
                        render_expr(&inv.right)
                    ),
                )
                .expect(json!({"invariant": inv.name}))
                .observe(json!({"object": shown(self.names, &rec.id), "left": l.render(), "right": r.render()})));
            }
        }
        Ok(())
    }

    pub fn check_invariants(&self, state: &ExecutionState) -> Vec<Violation> {
        state
            .objects
            .values()
            .filter_map(|rec| self.check_object_invariants(state, rec).err())
            .collect()
    }

    pub fn leave_by(&self, state: &ExecutionState, id: &str) -> Result<Option<i128>, Violation> {
        let place = state
            .marking
            .iter()
            .find(|(p, held)| {
                !self.model.place(p).is_some_and(|pl| pl.correlation) && held.contains(id)
            })
            .and_then(|(p, held)| Some((self.model.place(p)?, held)))
            .filter(|(p, held)| {
                let mut tokens = held.tokens();
                p.place_type.len() == 1
                    || tokens.any(|t| t.get(p.leave_by_of).is_some_and(|x| x == id))
            })
            .map(|(p, _)| p);
        let (Some(e), Some(rec)) = (
            place.and_then(|p| p.leave_by.as_ref()),
            state.objects.get(id),
        ) else {
            return Ok(None);
        };
        let ctx = EvalCtx {
            state,
            model: self.model,
            bindings: None,
            params: BTreeMap::new(),
            own: Some(rec),
            time: None,
            names: self.names,
        };
        Ok(Some(ctx.eval(e)?.value))
    }

    pub fn check_enabled(
        &self,
        state: &ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
    ) -> Result<(), Violation> {
        self.check_enabled_with(state, transition_id, bindings, &BTreeMap::new())
    }

    /// Like [`Checker::check_enabled`] with the data parameters (event attributes)
    /// of the firing. `check_enabled` supplies none, so a transition that declares
    /// parameters is reported as `missing_parameter` there (fail closed).
    pub fn check_enabled_with(
        &self,
        state: &ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
    ) -> Result<(), Violation> {
        self.check_enabled_at(state, transition_id, bindings, data, None)
    }

    pub fn check_enabled_at(
        &self,
        state: &ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
        data: &BTreeMap<String, Value>,
        time: Option<&str>,
    ) -> Result<(), Violation> {
        let t = self.transition(transition_id)?;
        self.plan(state, t, bindings, data, time).map(|_| ())
    }

    fn apply(state: &mut ExecutionState, plan: Plan, event: Event) {
        for (p, token) in &plan.consume {
            if let Some(s) = state.marking.get_mut(p) {
                s.remove(token);
            }
        }
        for (p, token) in plan.produce {
            state.marking.entry(p).or_default().insert(token);
        }
        for (id, ty) in plan.create {
            state.objects.insert(
                id.clone(),
                ObjectRecord {
                    id,
                    object_type: ty,
                    attributes: BTreeMap::new(),
                },
            );
        }
        for (id, attrs) in plan.attributes {
            if let Some(rec) = state.objects.get_mut(&id) {
                rec.attributes.extend(attrs);
            }
        }
        state.events.push(event);
    }

    pub fn fire(
        &self,
        state: &mut ExecutionState,
        transition_id: &str,
        bindings: &Bindings,
        meta: &EventMeta,
    ) -> Result<Event, Violation> {
        let t = self.transition(transition_id)?;
        let time = meta.time.as_deref().unwrap_or(DEFAULT_TIME);
        let plan = self.plan(state, t, bindings, &meta.attributes, Some(time))?;
        let seq = state.events.len() as u64 + 1;
        let event = Event {
            id: meta.id.clone().unwrap_or_else(|| format!("e{seq}")),
            sequence: seq,
            activity: t.activity.clone(),
            objects: bindings.clone(),
            attributes: meta.attributes.clone(),
            time: meta
                .time
                .clone()
                .unwrap_or_else(|| DEFAULT_TIME.to_string()),
        };
        Self::apply(state, plan, event.clone());
        Ok(event)
    }

    pub fn fire_event(&self, state: &mut ExecutionState, event: &Event) -> Result<(), Violation> {
        let Some(t) = self.model.transition_by_activity(&event.activity) else {
            return Err(net(
                "unknown_activity",
                format!("unknown activity {:?}", event.activity),
            )
            .expect(json!(self
                .model
                .transitions
                .iter()
                .map(|t| &t.activity)
                .collect::<Vec<_>>()))
            .observe(json!(event.activity)));
        };
        if !valid_utc_timestamp(&event.time) {
            return Err(net(
                "malformed_event",
                format!(
                    "event {:?} time must be an ISO 8601 UTC timestamp",
                    event.id
                ),
            )
            .expect(json!("ISO 8601 UTC timestamp"))
            .observe(json!(event.time)));
        }
        let plan = self.plan(
            state,
            t,
            &event.objects,
            &event.attributes,
            Some(&event.time),
        )?;
        Self::apply(state, plan, event.clone());
        Ok(())
    }

    /// Completion rules: every object holds at least one token and all of its
    /// tokens are in terminal places. An extra terminal token never excuses a
    /// leftover non-terminal token. An empty registry yields no violations.
    pub fn check_completion(&self, state: &ExecutionState) -> Vec<Violation> {
        let comp = &self.model.completion;
        let mut held: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (place, objs) in &state.marking {
            if self.model.place(place).is_some_and(|p| p.correlation) {
                continue;
            }
            for o in objs {
                held.entry(o.as_str()).or_default().push(place.as_str());
            }
        }
        let mut leftover = BTreeMap::new();
        let mut no_token = Vec::new();
        for id in state.objects.keys() {
            let places = held.get(id.as_str()).cloned().unwrap_or_default();
            if places.is_empty() {
                no_token.push(id.clone());
                continue;
            }
            let allowed = |p: &str| comp.terminal_places.iter().any(|x| x == p);
            let bad: Vec<&str> = places.into_iter().filter(|p| !allowed(p)).collect();
            if !bad.is_empty() {
                leftover.insert(id.clone(), bad);
            }
        }
        if leftover.is_empty() && no_token.is_empty() {
            return Vec::new();
        }
        vec![net("incomplete",
            format!("run ended with {} object(s) with leftover non-terminal tokens and {} with no token",
                leftover.len(), no_token.len()))
            .expect(json!({"terminal_places": comp.terminal_places}))
            .observe(json!({"leftover": leftover, "no_token": no_token}))]
    }

    pub fn replay(&self, events: &[Event], opts: &ReplayOptions) -> ReplayReport {
        self.replay_from(self.initial_state(), events, opts)
    }

    pub fn replay_from(
        &self,
        mut state: ExecutionState,
        events: &[Event],
        opts: &ReplayOptions,
    ) -> ReplayReport {
        let base = state.events.len();
        let mut seen: BTreeSet<String> = state.events.iter().map(|e| e.id.clone()).collect();
        let mut violations = Vec::new();
        let mut replayed = 0;
        for (i, ev) in events.iter().enumerate() {
            let step = (|| {
                if ev.id.trim().is_empty() {
                    return Err(net("event_identity", "event id must be a nonempty string"));
                }
                if !seen.insert(ev.id.clone()) {
                    return Err(net(
                        "duplicate_event_id",
                        format!("event id {:?} was already used", ev.id),
                    ));
                }
                if opts.strict_sequence && ev.sequence != (base + i) as u64 + 1 {
                    return Err(net(
                        "event_sequence",
                        format!("event {:?} must have sequence {}", ev.id, base + i + 1),
                    )
                    .expect(json!(base + i + 1))
                    .observe(json!(ev.sequence)));
                }
                self.fire_event(&mut state, ev)
            })();
            match step {
                Ok(()) => replayed += 1,
                Err(v) => {
                    violations.push(v.at_event(ev));
                    break;
                }
            }
        }
        if violations.is_empty() && opts.require_complete {
            if events.is_empty() {
                // Anti-vacuity: an empty log is not evidence of a completed run.
                violations.push(
                    net("empty_log", "completion was required but no events were observed; an empty run proves nothing")
                        .expect(json!({"events": ">=1"}))
                        .observe(json!({"events": 0})),
                );
            }
            violations.extend(self.check_completion(&state));
        }
        ReplayReport {
            ok: violations.is_empty(),
            violations,
            replayed,
            state,
        }
    }
}

pub fn valid_utc_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        b.get(r.clone())
            .is_some_and(|x| x.iter().all(u8::is_ascii_digit))
    };
    let num = |r: std::ops::Range<usize>| {
        s.get(r)
            .and_then(|x| x.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    };
    if b.len() < 20
        || !(digits(0..4)
            && digits(5..7)
            && digits(8..10)
            && digits(11..13)
            && digits(14..16)
            && digits(17..19))
    {
        return false;
    }
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return false;
    }
    if !(1..=12).contains(&num(5..7))
        || !(1..=31).contains(&num(8..10))
        || num(11..13) > 23
        || num(14..16) > 59
        || num(17..19) > 59
    {
        return false;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return false;
        }
        rest = &frac[n..];
    }
    rest == "Z" || rest == "+00:00"
}
