//! The steps written as `input` and `output` places, and the places whose tokens are vectors of ids.

use super::*;
use crate::ir::PlaceIr;

/// A variable of a step, with the lifecycle places it is taken from and put into, plus any
/// correlation places it appears in. Of `"Job.QUEUED | Job.FAILED"` it is in one.
struct Variable {
    name: String,
    ty: usize,
    from: Vec<Vec<usize>>,
    to: Vec<Vec<usize>>,
    corr_in: usize,
    corr_out: usize,
}

/// The objects that a place holds: the type and the name of each, and the states of its type that say it is there.
struct Found {
    objects: Vec<(usize, String, Vec<usize>)>,
    /// The place, if it is a message.
    vector: Option<usize>,
}

/// An arc to or from a place of several objects: whether it is an input, the place, and its variables.
pub(super) type Vector = (bool, usize, Vec<String>);

impl<'a> Cx<'a> {
    pub(super) fn place_message(&self, pkg: &str, name: &str) -> Option<MessageDescriptor> {
        message_named(self.pool, pkg, name).filter(is_place)
    }

    /// The objects in the places of a step.
    pub(super) fn moved(&self, method: &MethodDescriptor) -> Vec<MessageDescriptor> {
        let pkg = method.parent_file().package_name().to_string();
        let places = step_option(method).map_or(vec![], |a| action_places(&a));
        let objects = places.iter().filter_map(|p| Some(p.rsplit_once('.')?.0));
        objects
            .filter_map(|o| message_named(self.pool, &pkg, o))
            .collect()
    }

    pub(super) fn vector_places(&mut self, ir: &mut Ir) {
        for m in self.pool.all_messages().filter(is_place) {
            let file = m.parent_file().index();
            let span = self.at(file, m.path(), &[NAME]);
            let pkg = m.package_name().to_string();
            let correlation = self
                .ext(&m.options(), "conform.message")
                .and_then(|o| Some(o.as_message()?.get_field_by_name("place")?.into_owned()))
                .and_then(|o| o.as_message()?.get_field_by_name("correlation")?.as_bool())
                .unwrap_or(false);
            let (mut types, mut variables) = (vec![], vec![]);
            for f in m.fields() {
                let at = self.at(file, f.path(), &[NAME]);
                let opt = self.ext_msg::<FieldOpt>(&f.options(), "conform.field", at);
                let reference = opt.unwrap_or_default().reference;
                let one = f.kind() == Kind::String
                    && !f.is_list()
                    && !f.field_descriptor_proto().proto3_optional();
                if !one || reference.is_empty() {
                    let text = format!(
                        "`{}.{}` has to be the id of one object: a string with (conform.field).reference",
                        m.name(),
                        f.name()
                    );
                    self.error("bad_place", at, text);
                    continue;
                }
                types.extend(self.object_type(ir, &pkg, &reference, at));
                variables.push(f.name().strip_suffix("_id").unwrap_or(f.name()).to_string());
            }
            if types.len() != m.fields().len() {
                continue; // reported
            }
            if correlation && types.len() != 2 {
                let text = format!(
                    "correlation place {} must hold pairs of two objects",
                    m.name()
                );
                self.error("bad_place", span, text);
                continue;
            }
            if types.len() < 2 {
                let text = format!("the place {} holds fewer than two objects", m.name());
                self.d.push(
                    Diagnostic::error("bad_place", span, text)
                        .hint("make it a state of the object"),
                );
                continue;
            }
            if !correlation {
                for &t in &BTreeSet::from_iter(types.iter().copied()) {
                    ir.types[t].states.push(StateIr {
                        name: m.name().to_string(),
                        span,
                        leave_by: None,
                        on_leave_by: vec![],
                        place: Some(ir.places.len()),
                    });
                }
            }
            ir.places.push(PlaceIr {
                name: m.name().to_string(),
                package: pkg,
                types,
                variables,
                correlation,
                span,
            });
        }
    }

    /// The rules about what is in a place: of each object there, one that joins all that is said of it.
    pub(super) fn place_invariants(&mut self, names: &mut BTreeMap<String, Span>, ir: &mut Ir) {
        for p in 0..ir.places.len() {
            let place = ir.places[p].clone();
            let rules = (self.place_message(&place.package, &place.name))
                .and_then(|m| self.ext(&m.options(), "conform.message"))
                .and_then(|m| Some(m.as_message()?.get_field_by_name("place")?.into_owned()))
                .and_then(|m| Some(m.as_message()?.get_field_by_name("invariant")?.into_owned()));
            let Some(Value::List(rules)) = rules else {
                continue;
            };
            if place.correlation && !rules.is_empty() {
                self.error(
                    "bad_place",
                    place.span,
                    format!("correlation place {} cannot have `invariant`", place.name),
                );
                continue;
            }
            let element = match place.package.as_str() {
                "" => place.name.clone(),
                pkg => format!("{pkg}.{}", place.name),
            };
            // What holds of each variable, by its position in the place.
            let mut all: BTreeMap<usize, (Formula, Span)> = BTreeMap::new();
            for (i, rule) in rules.iter().enumerate() {
                let rule = rule.as_str().unwrap_or_default();
                let Some((c, span)) = self.cel(&element, "conform.place.invariant", i, rule) else {
                    continue;
                };
                let vars: Vec<(String, usize, usize)> = (place.variables.iter().cloned())
                    .zip(&place.types)
                    .enumerate()
                    .map(|(i, (name, &ty))| (name, i, ty))
                    .collect();
                let scope = Scope {
                    vars: vars.clone(),
                    ..Scope::new(ir)
                };
                let mut t = Tr::new(self.pool, &c.checked_expr, span, scope);
                let mut parts = vec![];
                t.conjuncts(t.root(), &mut parts);
                for part in parts {
                    let Some(formula) = t.formula(part) else {
                        continue; // reported
                    };
                    let mut read = BTreeSet::new();
                    formula_vars(&formula, &mut read);
                    let one = read.first().copied().filter(|_| read.len() == 1);
                    let alone = |&v: &usize| {
                        place.types.iter().filter(|&&t| t == place.types[v]).count() == 1
                    };
                    let Some(v) = one.filter(alone) else {
                        let text = format!(
                            "a part of the invariant of {} between `&&` has to read one object, which is the only one of its kind there",
                            place.name
                        );
                        self.error("bad_option", span, text);
                        continue;
                    };
                    // Once more, with that object as the one that the rule is about.
                    t.scope.vars = vec![(vars[v].0.clone(), 0, vars[v].2)];
                    let formula = t.formula(part);
                    t.scope.vars = vars.clone();
                    let Some(formula) = formula else { continue };
                    let formula = match all.remove(&v) {
                        Some((before, _)) => Formula::And(Box::new(before), Box::new(formula)),
                        None => formula,
                    };
                    all.insert(v, (formula, span));
                }
                self.d.append(&mut t.d);
            }
            let module = ir
                .modules
                .iter()
                .position(|m| m.package == place.package && m.kind == ModuleKind::Composite);
            let several = all.len() > 1;
            for (v, (formula, span)) in all {
                let ty = place.types[v];
                let state = ir.types[ty].states.iter().position(|s| s.place == Some(p));
                let Some(state) = state else { continue };
                let name = match several {
                    true => format!("{}_{}", place.name, place.variables[v]),
                    false => place.name.clone(),
                };
                if names.insert(name.clone(), span).is_some() {
                    let text = format!("another invariant has the name `{name}` of a place");
                    self.error("duplicate_name", span, text);
                    continue;
                }
                let here = Formula::InState { var: 0, ty, state };
                ir.model_invariants.push(ModelInvariantIr {
                    name,
                    module,
                    ty,
                    formula: Formula::Implies(Box::new(here), Box::new(formula)),
                    span,
                });
            }
        }
    }

    /// The arcs that the places in `input` and `output` say, one for each object. `None` if a place is wrong, which is
    /// then reported.
    pub(super) fn places_to_arcs(
        &mut self,
        method: &MethodDescriptor,
        opt: &ActionOpt,
        ir: &Ir,
        span: Span,
    ) -> Option<(Vec<ArcVariableIr>, Vec<Vector>)> {
        let pkg = method.parent_file().package_name().to_string();
        let said = self.d.len();
        let mut vars: Vec<Variable> = vec![];
        let mut vectors: Vec<Vector> = vec![];
        let sides = [(true, &opt.input), (false, &opt.output)];
        for (input, text) in sides.iter().flat_map(|(i, l)| l.iter().map(|t| (*i, t))) {
            let Some(found) = self.one_of(text, &pkg, ir, span) else {
                continue;
            };
            let is_corr = found.vector.is_some_and(|p| ir.places[p].correlation);
            if let Some(place) = found.vector {
                let names = found.objects.iter().map(|o| o.1.clone()).collect();
                vectors.push((input, place, names));
            }
            for (ty, name, states) in found.objects {
                if ["event", "request"].contains(&name.as_str()) {
                    let text = format!("`{name}` has a meaning of its own in expressions");
                    self.d.push(
                        Diagnostic::error("bad_place", span, text)
                            .hint("give the object another name, as in \"Oven.FREE(first)\""),
                    );
                    continue;
                }
                let i = match vars.iter().position(|v| v.name == name) {
                    Some(i) if vars[i].ty != ty => {
                        let (a, b) = (&ir.types[vars[i].ty].name, &ir.types[ty].name);
                        let text = format!("`{name}` stands for a {a} and for a {b}");
                        self.error("bad_place", span, text);
                        continue;
                    }
                    Some(i) => i,
                    None => {
                        vars.push(Variable {
                            name,
                            ty,
                            from: vec![],
                            to: vec![],
                            corr_in: 0,
                            corr_out: 0,
                        });
                        vars.len() - 1
                    }
                };
                if is_corr {
                    if input {
                        vars[i].corr_in += 1;
                    } else {
                        vars[i].corr_out += 1;
                    }
                } else {
                    let side = if input {
                        &mut vars[i].from
                    } else {
                        &mut vars[i].to
                    };
                    side.push(states);
                }
            }
        }
        let names = |ty: usize, states: &[usize]| -> String {
            let name = |&s: &usize| match &ir.types[ty].states[s] {
                s if s.place.is_some() => s.name.clone(),
                s => s.name.to_uppercase(),
            };
            states.iter().map(name).collect::<Vec<_>>().join(" or ")
        };
        // Each lifecycle object is in exactly one token before the step, unless it is new, and in exactly one after it.
        for v in vars.iter().filter(|v| {
            (!v.from.is_empty() || !v.to.is_empty()) && (v.from.len() > 1 || v.to.len() != 1)
        }) {
            let all = |side: &[Vec<usize>]| {
                let places: Vec<String> = side.iter().map(|p| names(v.ty, p)).collect();
                places.join(" and ")
            };
            let (from, to) = (all(&v.from), all(&v.to));
            let text = match v.to.len() {
                0 => format!(
                    "takes `{}` from {from} and does not put it anywhere",
                    v.name
                ),
                1 => format!("takes `{}` from {from} at the same time", v.name),
                _ => format!("puts `{}` into {to} at the same time", v.name),
            };
            let text = format!("rpc {} {text}", method.name());
            self.d.push(Diagnostic::error("not_conserved", span, text).hint(
                "an object is in one place before firing and in one after it; two objects of one kind need names, as in \"Oven.FREE(first)\"",
            ));
        }
        let mut arcs = vec![];
        for name in &opt.all {
            if !vars.iter().any(|v| &v.name == name) {
                self.error("bad_arc", span, format!("unknown variable `{name}` in all"));
            }
        }
        let mut seen_select = BTreeSet::new();
        for sel in &opt.select {
            if !vars.iter().any(|v| v.name == sel.var) {
                self.error(
                    "bad_arc",
                    span,
                    format!("unknown variable `{}` in select", sel.var),
                );
            } else if !seen_select.insert(sel.var.as_str()) {
                self.error(
                    "bad_arc",
                    span,
                    format!("variable `{}` appears twice in select", sel.var),
                );
            }
            if opt.all.iter().any(|n| n == &sel.var) {
                self.error(
                    "bad_arc",
                    span,
                    format!(
                        "variable `{}` cannot be in both `all` and `select`",
                        sel.var
                    ),
                );
            }
        }
        for (_, place, vnames) in &vectors {
            if ir.places[*place].correlation {
                let sel_count = vnames
                    .iter()
                    .filter(|n| opt.select.iter().any(|s| &s.var == *n))
                    .count();
                if sel_count > 1 {
                    self.error(
                        "bad_arc",
                        span,
                        format!(
                            "correlation place {} may bind at most one select variable per arc",
                            ir.places[*place].name
                        ),
                    );
                }
            }
        }
        for v in vars {
            let created = v.from.is_empty() && !v.to.is_empty();
            let field = format!("{}_id", v.name);
            let whole_place = opt.all.contains(&v.name);
            let select_opt = opt.select.iter().find(|s| s.var == v.name);
            let selected = select_opt.is_some();
            let id = method.input().get_field_by_name(&field);
            let repeated = !whole_place && !selected && id.as_ref().is_some_and(|f| f.is_list());
            let supplied =
                !whole_place && !selected && self.id_field(method, &field, created, span);
            if whole_place
                && (id.is_some()
                    || v.from.first().map(Vec::len) != Some(1)
                    || v.corr_in > 0
                    || v.corr_out > 0)
            {
                self.error(
                    "bad_arc",
                    span,
                    format!("all needs one unary input place and no request field `{field}`"),
                );
            }
            let in_exclusive_vector = vectors
                .iter()
                .any(|(_, p, names)| !ir.places[*p].correlation && names.contains(&v.name));
            let in_corr_vector = vectors
                .iter()
                .any(|(_, p, names)| ir.places[*p].correlation && names.contains(&v.name));
            if (whole_place || repeated)
                && (created || opt.spontaneous || in_exclusive_vector || in_corr_vector)
            {
                self.error(
                    "bad_arc",
                    span,
                    "a variable arc needs an existing object in a unary place and a caller"
                        .to_string(),
                );
            }
            if selected {
                if id.is_some() {
                    self.error(
                        "bad_arc",
                        span,
                        format!("select needs no request field `{field}`"),
                    );
                }
                if created || in_exclusive_vector {
                    self.error(
                        "bad_arc",
                        span,
                        "select needs an existing object in a unary or correlation place"
                            .to_string(),
                    );
                }
                if v.from.is_empty() && v.corr_in == 0 {
                    self.error(
                        "bad_arc",
                        span,
                        format!("select variable `{}` needs an input place", v.name),
                    );
                } else if select_opt.is_some_and(|s| s.where_.is_empty()) && v.corr_in == 0 {
                    self.error(
                        "bad_arc",
                        span,
                        format!(
                            "select `{}` needs `where` or a correlation input place",
                            v.name
                        ),
                    );
                }
            }
            let inputs = v.from.first().cloned().unwrap_or_default();
            let to = v.to.first().cloned().unwrap_or_default();
            // To one of several places is only back to where it was.
            let back = to.len() > 1;
            if back && BTreeSet::from_iter(&inputs) != BTreeSet::from_iter(&to) {
                let text = format!(
                    "rpc {} puts `{}` into {}, and nothing says which",
                    method.name(),
                    v.name,
                    names(v.ty, &to)
                );
                self.d.push(Diagnostic::error("bad_place", span, text).hint(
                    "write one place; the same text as in `input` puts the object back where it was",
                ));
            }
            arcs.push(ArcVariableIr {
                name: v.name,
                ty: v.ty,
                whole_place,
                select: selected.then_some(SelectIr { filter: None, span }),
                min: u32::from(!(repeated || selected)),
                max: if whole_place || repeated || selected {
                    u32::MAX
                } else {
                    1
                },
                created,
                supplied_by: (created && supplied).then(|| field.clone()),
                field,
                bind: None,
                inputs,
                output: to.first().copied().filter(|_| !back),
                span,
                output_span: Some(span),
            });
        }
        (self.d.len() == said).then_some((arcs, vectors))
    }

    /// Whether the request has the field with the id of an object. Conform makes the id of a new object if the response
    /// has the field.
    fn id_field(
        &mut self,
        method: &MethodDescriptor,
        name: &str,
        created: bool,
        span: Span,
    ) -> bool {
        let (request, response) = (method.input(), method.output());
        let given = request.get_field_by_name(name);
        let made = response.get_field_by_name(name).filter(|_| created);
        let supplied = given.is_some();
        if given.is_some() && made.is_some() {
            let text = format!(
                "both {} and {} have `{name}`",
                request.name(),
                response.name()
            );
            self.d.push(Diagnostic::error("bad_arc", span, text).hint(
                "keep it in the request if the caller chooses the id, or in the response if Conform makes it",
            ));
        }
        match given.or(made) {
            None => {
                let text = format!("{} has no field `{name}`", request.name());
                self.d.push(
                    Diagnostic::error("bad_arc", span, text).hint(
                        "a request names each object that the transition takes: add the field",
                    ),
                );
            }
            Some(f) => {
                let optional = f.field_descriptor_proto().proto3_optional();
                if f.kind() != Kind::String || (created && f.is_list()) || f.is_map() || optional {
                    let text = format!("field `{name}` has to hold the id of one object");
                    self.d.push(
                        Diagnostic::error("bad_arc", span, text)
                            .hint("make it a `string`, without `optional` or `repeated`"),
                    );
                }
            }
        }
        supplied
    }

    /// The place that `text` names, or the states of one object that it chooses from.
    fn one_of(&mut self, text: &str, pkg: &str, ir: &Ir, span: Span) -> Option<Found> {
        let mut all: Vec<Found> = vec![];
        for one in text.split('|') {
            let (place, names) = place_and_names(one.trim());
            let mut found = match self.place_message(pkg, place) {
                Some(m) => self.vector_place(&m, pkg, ir, span),
                None => self.state_place(place, pkg, ir, span),
            }?;
            if let Some(names) = names {
                let count = found.objects.len();
                if names.len() != count || names.iter().any(String::is_empty) {
                    let text = format!("`{}` has to name {count} variables", one.trim());
                    self.error("bad_place", span, text);
                    return None;
                }
                for (object, name) in found.objects.iter_mut().zip(names) {
                    object.1 = name;
                }
            }
            all.push(found);
        }
        let mut first = all.remove(0);
        for other in all {
            let [(ty, name, states)] = &mut first.objects[..] else {
                return self.not_one_object(text, span);
            };
            let [(other_ty, other_name, state)] = &other.objects[..] else {
                return self.not_one_object(text, span);
            };
            if (&*ty, &*name) != (other_ty, other_name) || states.contains(&state[0]) {
                return self.not_one_object(text, span);
            }
            states.push(state[0]);
        }
        Some(first)
    }

    fn not_one_object(&mut self, text: &str, span: Span) -> Option<Found> {
        let text = format!("`{text}` has to be different states of the same object");
        self.error("bad_place", span, text);
        None
    }

    fn vector_place(
        &mut self,
        m: &MessageDescriptor,
        pkg: &str,
        ir: &Ir,
        span: Span,
    ) -> Option<Found> {
        if m.package_name() != pkg {
            let text = format!("{} is a place of another package", m.full_name());
            self.error("foreign_object", span, text);
            return None;
        }
        // One that is not there is reported already.
        let i = (ir.places.iter()).position(|p| p.name == m.name() && p.package == pkg)?;
        let p = &ir.places[i];
        let objects = if p.correlation {
            p.types
                .iter()
                .zip(&p.variables)
                .map(|(&ty, name)| (ty, name.clone(), vec![]))
                .collect()
        } else {
            let there = |ty: usize| ir.types[ty].states.iter().position(|s| s.place == Some(i));
            (p.types.iter().zip(&p.variables))
                .map(|(&ty, name)| Some((ty, name.clone(), vec![there(ty)?])))
                .collect::<Option<_>>()?
        };
        Some(Found {
            objects,
            vector: Some(i),
        })
    }

    fn state_place(&mut self, place: &str, pkg: &str, ir: &Ir, span: Span) -> Option<Found> {
        let Some((object, state)) = place.rsplit_once('.') else {
            let text = format!("there is no place `{place}`");
            self.d.push(Diagnostic::error("unknown_place", span, text).hint(
                "write a state, such as \"Pizza.TOPPED\", or a message with (conform.message).place",
            ));
            return None;
        };
        let ty = self.object_type(ir, pkg, object, span)?;
        let t = &ir.types[ty];
        let message = message_named(self.pool, pkg, object)?;
        let value = message
            .get_field_by_name(STATE)
            .and_then(|f| f.kind().as_enum().cloned())
            .and_then(|e| {
                let name = state.to_lowercase();
                let known = |s: &StateIr| s.place.is_none() && s.name == name;
                let known = state == state.to_uppercase() && t.states.iter().any(known);
                let long = format!("{}_{state}", screaming_snake(e.name()));
                let mut values = e.values();
                values.find(|v| known && (v.name() == state || v.name() == long))
            });
        let Some(value) = value else {
            self.d.push(unknown_state(state, t, span));
            return None;
        };
        if message.package_name() != pkg {
            let opt = self.ext_msg::<ValueOpt>(&value.options(), "conform.state", span);
            if !opt.unwrap_or_default().interface {
                let text = format!("{place} is a place inside {}", message.package_name());
                self.d
                    .push(Diagnostic::error("not_an_interface", span, text).hint(
                    "write [(conform.state).interface = true] after the state if others may use it",
                ));
                return None;
            }
            let own = ir.types.iter().filter_map(|t| t.message.as_deref());
            let own = own.filter_map(|m| self.pool.get_message_by_name(m));
            if let Some(o) = own.into_iter().find(|m| m.package_name() == pkg) {
                let text = format!(
                    "a transition of {pkg} moves {}, an object of another package, but {pkg} has the object {} of its own",
                    message.full_name(),
                    o.name()
                );
                self.d.push(
                    Diagnostic::error("foreign_object", span, text)
                        .hint("put the transition into a package above both"),
                );
                return None;
            }
        }
        let name = screaming_snake(message.name()).to_lowercase();
        let state = state.to_lowercase();
        let known = |s: &StateIr| s.place.is_none() && s.name == state;
        let state = t.states.iter().position(known)?;
        Some(Found {
            objects: vec![(ty, name, vec![state])],
            vector: None,
        })
    }
}

/// The variables that a formula without quantifiers reads.
fn formula_vars(f: &Formula, out: &mut BTreeSet<usize>) {
    match f {
        Formula::Not(a) => formula_vars(a, out),
        Formula::And(a, b) | Formula::Or(a, b) | Formula::Implies(a, b) => {
            formula_vars(a, out);
            formula_vars(b, out);
        }
        Formula::InState { var, .. } => out.extend([*var]),
        Formula::Cmp { left, right, .. } => {
            out.extend(left.iter().chain(right).filter_map(|t| match &t.operand {
                FOperand::Attr { var, .. } => Some(*var),
                FOperand::Const(_) => None,
            }));
        }
        // The language of a place knows no relations.
        Formula::Quant { .. } => {}
    }
}

pub(super) fn is_place(m: &MessageDescriptor) -> bool {
    let option = option(m.parent_pool(), &m.options(), "conform.message");
    matches!(option, Some(Value::Message(o)) if o.has_field_by_name("place"))
}
