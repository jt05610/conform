//! Model migrations, static half: the syntax tree of a `.migration` file and `resolve_migration`, which checks it
//! against the old and new model and produces the total [`MigrationIr`](conform_core::migration::MigrationIr).

use crate::diag::{has_errors, Diagnostic, Span};
use crate::ir::{Ir, TimeIr, TimeKind, TypeIr};
use conform_core::contracts::parse_decimal;
pub use conform_core::migration::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct Ident {
    pub text: String,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct MigrationAst {
    pub head: Span,
    pub span: Span,
    pub types: Vec<TypeBlock>,
}

#[derive(Clone, Debug)]
pub struct TypeBlock {
    pub span: Span,
    pub name: Ident,
    pub states: Vec<StateMap>,
    pub fields: Vec<FieldRule>,
    pub drops: Vec<Ident>,
}

#[derive(Clone, Debug)]
pub struct StateMap {
    pub span: Span,
    pub from: Ident,
    pub to: Ident,
}

#[derive(Clone, Debug)]
pub struct FieldRule {
    pub span: Span,
    pub name: Ident,
    pub expr: MigExprAst,
    pub bool_value: Option<BoolValue>,
    pub time_value: Option<TimeValue>,
}

#[derive(Clone, Debug)]
pub struct MigExprAst {
    pub span: Span,
    pub terms: Vec<MigTermAst>,
}

#[derive(Clone, Debug)]
pub struct MigTermAst {
    pub span: Span,
    pub negative: bool,
    pub coefficient: Option<(String, Span)>,
    pub attribute: Option<Ident>,
}

pub type MessageFields = BTreeMap<String, Vec<(String, String)>>;

pub struct ModelSide<'a> {
    pub ir: &'a Ir,
    pub hash: String,
    pub messages: &'a MessageFields,
}

#[derive(Debug)]
pub struct Resolved {
    pub ir: MigrationIr,
    pub warnings: Vec<Diagnostic>,
}

fn list(names: &[&str]) -> String {
    names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn resolve_migration(
    ast: &MigrationAst,
    old: &ModelSide,
    new: &ModelSide,
) -> Result<Resolved, Vec<Diagnostic>> {
    let mut d: Vec<Diagnostic> = vec![];
    let head = ast.head;

    let mut blocks: BTreeMap<&str, &TypeBlock> = BTreeMap::new();
    for b in &ast.types {
        let n = b.name.text.as_str();
        let (in_old, in_new) = (
            old.ir.type_index(n).is_some(),
            new.ir.type_index(n).is_some(),
        );
        if !in_old || !in_new {
            let (which, hint) = match (in_old, in_new) {
                (false, false) => ("either model", "check the spelling"),
                (false, true) => (
                    "the old model",
                    "a type only the new model has needs no block: it has no objects yet",
                ),
                _ => (
                    "the new model",
                    "a type missing from the new model is reported as `type_removed`",
                ),
            };
            d.push(
                Diagnostic::error(
                    "unknown_type",
                    b.name.span,
                    format!("type `{n}` is not in {which}"),
                )
                .hint(hint),
            );
            continue;
        }
        if let Some(prev) = blocks.insert(n, b) {
            d.push(
                Diagnostic::error(
                    "duplicate_type_block",
                    b.name.span,
                    format!("a second block for type `{n}`"),
                )
                .related("first block", prev.name.span)
                .hint("merge the two blocks"),
            );
        }
    }

    let mut types = vec![];
    let mut warnings = vec![];
    for ot in &old.ir.types {
        let Some(ni) = new.ir.type_index(&ot.name) else {
            d.push(
                Diagnostic::error("type_removed", head, format!("type `{}` of the old model is not in the new model", ot.name))
                    .hint("removing a type is not supported in this version: keep the type in the new model"),
            );
            continue;
        };
        let nt = &new.ir.types[ni];
        let tm = type_migration(
            ot,
            nt,
            blocks.get(ot.name.as_str()).copied(),
            head,
            old,
            new,
            &mut d,
            &mut warnings,
        );
        types.push(tm);
    }

    let new_types = new
        .ir
        .types
        .iter()
        .filter(|t| old.ir.type_index(&t.name).is_none())
        .map(|t| t.name.clone())
        .collect();

    if has_errors(&d) {
        d.sort_by_key(|x| (x.span.line, x.span.col));
        return Err(d);
    }
    let ir = MigrationIr {
        from_hash: old.hash.clone(),
        to_hash: new.hash.clone(),
        mapping_hash: String::new(),
        types,
        new_types,
    }
    .seal();
    warnings.sort_by_key(|x| (x.span.line, x.span.col));
    Ok(Resolved { ir, warnings })
}

#[allow(clippy::too_many_arguments)]
fn type_migration(
    ot: &TypeIr,
    nt: &TypeIr,
    block: Option<&TypeBlock>,
    head: Span,
    old: &ModelSide,
    new: &ModelSide,
    d: &mut Vec<Diagnostic>,
    warnings: &mut Vec<Diagnostic>,
) -> TypeMigration {
    let at = block.map_or(head, |b| b.name.span);
    let empty = TypeBlock {
        span: head,
        name: Ident {
            text: ot.name.clone(),
            span: head,
        },
        states: vec![],
        fields: vec![],
        drops: vec![],
    };
    let b = block.unwrap_or(&empty);
    let add = |line: String| match block {
        Some(_) => format!("add `{line}` to the block of type {}", ot.name),
        None => format!("add `type {{ name: \"{}\" {line} }}`", ot.name),
    };
    let field =
        |name: &str, value: &str| add(format!("field {{ name: \"{name}\" value: \"{value}\" }}"));

    let mut explicit: BTreeMap<&str, &StateMap> = BTreeMap::new();
    for s in &b.states {
        let (a, z) = (s.from.text.as_str(), s.to.text.as_str());
        let ok_from = ot.states.iter().any(|x| x.name == a);
        let ok_to = nt.states.iter().any(|x| x.name == z);
        if !ok_from {
            let names: Vec<&str> = ot.states.iter().map(|x| x.name.as_str()).collect();
            d.push(
                Diagnostic::error(
                    "unknown_old_state",
                    s.from.span,
                    format!("`{a}` is not a state of `{}` in the old model", ot.name),
                )
                .hint(format!("old states: {}", list(&names))),
            );
        }
        if !ok_to {
            let names: Vec<&str> = nt.states.iter().map(|x| x.name.as_str()).collect();
            d.push(
                Diagnostic::error(
                    "unknown_new_state",
                    s.to.span,
                    format!("`{z}` is not a state of `{}` in the new model", ot.name),
                )
                .hint(format!("new states: {}", list(&names))),
            );
        }
        if ok_from {
            if let Some(prev) = explicit.insert(a, s) {
                d.push(
                    Diagnostic::error(
                        "duplicate_state_mapping",
                        s.from.span,
                        format!("old state `{a}` is mapped twice"),
                    )
                    .related("first mapping", prev.span)
                    .hint("an old state maps to exactly one new state"),
                );
            }
        }
    }
    let mut states = vec![];
    for (i, os) in ot.states.iter().enumerate() {
        let (to, span) = match explicit.get(os.name.as_str()) {
            Some(s) => (nt.states.iter().position(|x| x.name == s.to.text), s.span),
            None => (nt.states.iter().position(|x| x.name == os.name), at),
        };
        let Some(j) = to else {
            if !explicit.contains_key(os.name.as_str()) {
                let names: Vec<&str> = nt.states.iter().map(|x| x.name.as_str()).collect();
                // Most likely it has a new name: a state that the old model lacks, terminal if this one is.
                let likely = (0..names.len()).min_by_key(|&j| {
                    let kept = ot.states.iter().any(|x| x.name == names[j]);
                    let ends = nt.terminal.contains(&j) == ot.terminal.contains(&i);
                    (kept, !ends)
                });
                let line = format!(
                    "state {{ from: \"{}\" to: \"{}\" }}",
                    os.name,
                    likely.map_or("", |j| names[j])
                );
                d.push(
                    Diagnostic::error(
                        "unmapped_state",
                        at,
                        format!(
                            "old state `{}.{}` has no counterpart in the new model",
                            ot.name, os.name
                        ),
                    )
                    .hint(format!(
                        "{}, or name another of the new states: {}",
                        add(line),
                        list(&names)
                    )),
                );
            }
            continue;
        };
        let revives = ot.terminal.contains(&i) && !nt.terminal.contains(&j);
        if revives {
            warnings.push(Diagnostic::warning("revives_terminal", span, format!("terminal state `{}.{}` maps to non-terminal `{}`: finished objects come back to life", ot.name, os.name, nt.states[j].name)).hint("intended? the verifier and reports list revived states"));
        }
        states.push(StateMapping {
            from: os.name.clone(),
            from_index: i,
            to: nt.states[j].name.clone(),
            to_index: j,
            revives,
        });
    }

    let mut rules: BTreeMap<&str, &FieldRule> = BTreeMap::new();
    for r in &b.fields {
        let n = r.name.text.as_str();
        if !nt.attr_names().any(|a| a == n) {
            let names: Vec<&str> = nt.attr_names().collect();
            d.push(
                Diagnostic::error(
                    "unknown_new_attribute",
                    r.name.span,
                    format!(
                        "`{n}` is not a modelled attribute of `{}` in the new model",
                        nt.name
                    ),
                )
                .hint(format!("modelled attributes: {}", list(&names))),
            );
        }
        if let Some(prev) = rules.insert(n, r) {
            d.push(
                Diagnostic::error(
                    "duplicate_field_rule",
                    r.name.span,
                    format!("field `{n}` is given twice"),
                )
                .related("first", prev.span),
            );
        }
    }
    let fields_of = |m: &ModelSide, t: &TypeIr| -> Vec<(String, String)> {
        t.message
            .as_ref()
            .and_then(|n| m.messages.get(n))
            .cloned()
            .unwrap_or_default()
    };
    let (of, nf) = (fields_of(old, ot), fields_of(new, nt));
    let mut attributes = vec![];
    let mut reads: BTreeSet<String> = BTreeSet::new();
    let mut references = vec![];
    for a in &nt.attrs {
        let Some(target) = a.reference else { continue };
        let to = &new.ir.types[target].name;
        let before = ot.attrs.iter().find(|o| o.name == a.name);
        if before
            .and_then(|o| o.reference)
            .map(|t| &old.ir.types[t].name)
            != Some(to)
        {
            d.push(
                Diagnostic::error(
                    "reference_changed",
                    at,
                    format!(
                        "`{}.{}` refers to {to} in the new model, and the old model has no such reference: the stored objects would name none",
                        nt.name, a.name
                    ),
                )
                .hint("a reference is never empty: put a new one into a new type of object"),
            );
            continue;
        }
        references.push(a.name.clone());
    }
    for na in nt.attrs.iter().filter(|a| a.reference.is_none()) {
        if na.boolean {
            let (value, span) = match rules.get(na.name.as_str()) {
                Some(r) => (r.bool_value.clone(), r.name.span),
                None => (
                    ot.attrs
                        .iter()
                        .find(|a| a.name == na.name && a.boolean)
                        .map(|a| BoolValue::Old {
                            name: a.name.clone(),
                            negated: false,
                        }),
                    at,
                ),
            };
            let Some(value) = value else {
                if !rules.contains_key(na.name.as_str()) {
                    d.push(
                        Diagnostic::error(
                            "attribute_needs_rule",
                            at,
                            format!(
                                "new attribute `{}.{}` has no bool counterpart in the old model",
                                nt.name, na.name
                            ),
                        )
                        .hint(format!("{}, or another value", field(&na.name, "false"))),
                    );
                }
                continue;
            };
            if let BoolValue::Old { name, .. } = &value {
                if !ot.attrs.iter().any(|a| &a.name == name && a.boolean) {
                    d.push(Diagnostic::error(
                        "unknown_old_attribute",
                        span,
                        format!(
                            "`{name}` is not a modelled bool attribute of `{}` in the old model",
                            ot.name
                        ),
                    ));
                    continue;
                }
                reads.insert(name.clone());
            }
            attributes.push(AttributeMigration {
                name: na.name.clone(),
                scale: 0,
                expr: LinearExpr { terms: vec![] },
                bool_value: Some(value),
            });
            continue;
        }
        let expr = if let Some(r) = rules.get(na.name.as_str()) {
            explicit_expr(r, ot, d)
        } else {
            match old_source(ot, &na.name) {
                Some(_) if ot.attrs.iter().any(|x| x.name == na.name && x.boolean) => {
                    d.push(
                        Diagnostic::error(
                            "attribute_kind_changed",
                            at,
                            format!(
                                "`{}.{}` is a bool in the old model and an integer in the new",
                                nt.name, na.name
                            ),
                        )
                        .hint("a bool and an integer are never converted; add a new attribute"),
                    );
                    None
                }
                Some(oa) if oa.scale == na.scale => Some(LinearExpr {
                    terms: vec![LinearTerm {
                        negative: false,
                        coefficient: "1".into(),
                        coefficient_scale: 0,
                        attribute: Some(oa),
                    }],
                }),
                Some(oa) => {
                    let hint = if na.scale > oa.scale {
                        let times = format!("1{}", "0".repeat((na.scale - oa.scale) as usize));
                        let old = format!("old.{}", na.name);
                        format!(
                            "{}, which keeps the value; `{old}` alone keeps the stored integer, so that the value is {times} times smaller",
                            field(&na.name, &format!("{old} * {times}"))
                        )
                    } else {
                        "a smaller scale cannot represent every old value exactly: keep the old scale".to_string()
                    };
                    d.push(
                        Diagnostic::error(
                            "attribute_scale_changed",
                            at,
                            format!(
                                "`{}.{}` has scale {} in the old model and {} in the new",
                                nt.name, na.name, oa.scale, na.scale
                            ),
                        )
                        .hint(hint),
                    );
                    None
                }
                None => {
                    d.push(
                        Diagnostic::error(
                            "attribute_needs_rule",
                            at,
                            format!(
                                "new attribute `{}.{}` has no counterpart in the old model",
                                nt.name, na.name
                            ),
                        )
                        .hint(format!("{}, or another value", field(&na.name, "0"))),
                    );
                    None
                }
            }
        };
        if let Some(expr) = expr {
            reads.extend(
                expr.terms
                    .iter()
                    .filter_map(|t| t.attribute.as_ref().map(|a| a.name.clone())),
            );
            attributes.push(AttributeMigration {
                name: na.name.clone(),
                scale: na.scale,
                expr,
                bool_value: None,
            });
        }
    }

    let mut times = vec![];
    for time in &nt.times {
        let n = time.name.as_str();
        let same = |x: &&TimeIr| x.kind == time.kind;
        let value = match rules.get(n) {
            Some(r) => match &r.time_value {
                Some(TimeValue::EventTime) if time.kind == TimeKind::Timestamp => {
                    Some(TimeValue::EventTime)
                }
                Some(TimeValue::Old(name)) => {
                    let old = ot.times.iter().find(|x| &x.name == name);
                    old.filter(same).map(|x| TimeValue::Old(x.name.clone()))
                }
                _ => None,
            },
            None => {
                let old = ot.times.iter().find(|x| x.name == n);
                old.filter(same).map(|x| TimeValue::Old(x.name.clone()))
            }
        };
        let Some(value) = value else {
            if !rules.contains_key(n) && ot.times.iter().any(|x| x.name == n) {
                continue; // of another kind: `payload_type_changed`
            }
            let (code, message) = match rules.get(n) {
                Some(_) => ("bad_time_value", "has a value that is not of its kind"),
                None => (
                    "attribute_needs_rule",
                    "has no counterpart in the old model",
                ),
            };
            let mut can: Vec<String> = (time.kind == TimeKind::Timestamp)
                .then(|| "event.time".to_string())
                .into_iter()
                .collect();
            let old = ot.times.iter().filter(same);
            can.extend(old.map(|x| format!("old.{}", x.name)));
            let hint = match can.split_first() {
                None => "the old model has no duration to take it from: write a constant such as `duration(\"1h\")` in the rule that reads it".to_string(),
                Some((first, [])) => field(n, first),
                Some((first, more)) => {
                    let more: Vec<&str> = more.iter().map(String::as_str).collect();
                    format!("{}, or another value: {}", field(n, first), list(&more))
                }
            };
            d.push(
                Diagnostic::error(code, at, format!("time field `{}.{n}` {message}", nt.name))
                    .hint(hint),
            );
            continue;
        };
        if let TimeValue::Old(name) = &value {
            reads.insert(name.clone());
        }
        times.push(TimeMigration {
            name: n.to_string(),
            value,
        });
    }

    let mut dropped = BTreeSet::new();
    for dr in &b.drops {
        let n = dr.text.as_str();
        if !of.iter().any(|(f, _)| f == n) {
            d.push(
                Diagnostic::error(
                    "drop_unknown_field",
                    dr.span,
                    format!("`{n}` is not a field of the old `{}` message", ot.name),
                )
                .hint("`drop_field` acknowledges a field of the old message"),
            );
        } else if nf.iter().any(|(f, _)| f == n) {
            d.push(
                Diagnostic::error(
                    "drop_field_kept",
                    dr.span,
                    format!("field `{n}` still exists in the new `{}` message", nt.name),
                )
                .hint("remove its `drop_field` line; the field carries over"),
            );
        } else if !dropped.insert(n.to_string()) {
            d.push(Diagnostic::error(
                "duplicate_drop_field",
                dr.span,
                format!("`drop_field: \"{n}\"` is given twice"),
            ));
        }
    }
    let mut missing = vec![];
    for (f, ty) in &of {
        match nf.iter().find(|(g, _)| g == f) {
            Some((_, nty)) if nty != ty => d.push(Diagnostic::error("payload_type_changed", at, format!("field `{f}` of `{}` is `{ty}` in the old message and `{nty}` in the new", ot.name)).hint("changing a field's protobuf type is not supported in this version: add a new field instead and drop the old one")),
            Some(_) => {}
            None if reads.contains(f) || dropped.contains(f) => {}
            None => missing.push(f.as_str()),
        }
    }
    if !missing.is_empty() {
        let lines: Vec<String> = missing
            .iter()
            .map(|f| format!("drop_field: \"{f}\""))
            .collect();
        d.push(
            Diagnostic::error(
                "missing_drop_field",
                at,
                format!(
                    "`{}` fields missing from the new message would be discarded: {}",
                    ot.name,
                    list(&missing)
                ),
            )
            .hint(format!("to agree to that, {}", add(lines.join(" ")))),
        );
    }

    TypeMigration {
        name: ot.name.clone(),
        states,
        attributes,
        times,
        references,
        dropped_fields: dropped.into_iter().collect(),
    }
}

fn explicit_expr(r: &FieldRule, ot: &TypeIr, d: &mut Vec<Diagnostic>) -> Option<LinearExpr> {
    let mut terms = vec![];
    let mut ok = true;
    for t in &r.expr.terms {
        // The textproto front end writes each coefficient as a decimal of the target's scale.
        let (coefficient, cs) = match &t.coefficient {
            Some((text, _)) => (
                text.clone(),
                parse_decimal(text).expect("a decimal coefficient").1,
            ),
            None => ("1".to_string(), 0),
        };
        let attribute = match &t.attribute {
            Some(a) => match old_source(ot, &a.text) {
                Some(_) if ot.attrs.iter().any(|x| x.name == a.text && x.boolean) => {
                    d.push(
                        Diagnostic::error(
                            "cel_type",
                            a.span,
                            format!(
                                "`{}` is a bool and an integer attribute reads only integers",
                                a.text
                            ),
                        )
                        .hint("a bool attribute takes `true`, `false`, `old.flag` or `!old.flag`"),
                    );
                    ok = false;
                    continue;
                }
                Some(oa) => Some(oa),
                None => {
                    let names: Vec<&str> = ot.attrs.iter().map(|x| x.name.as_str()).collect();
                    d.push(
                        Diagnostic::error(
                            "unknown_old_attribute",
                            a.span,
                            format!(
                                "`{}` is not a modelled attribute of `{}` in the old model",
                                a.text, ot.name
                            ),
                        )
                        .hint(format!(
                            "modelled attributes: {}",
                            if names.is_empty() {
                                "none".to_string()
                            } else {
                                list(&names)
                            }
                        )),
                    );
                    ok = false;
                    continue;
                }
            },
            None => None,
        };
        terms.push(LinearTerm {
            negative: t.negative,
            coefficient,
            coefficient_scale: cs,
            attribute,
        });
    }
    ok.then_some(LinearExpr { terms })
}

/// What an expression can read of the old object: an attribute that a rule of the old model names.
/// The engine stores nothing else.
fn old_source(ot: &TypeIr, name: &str) -> Option<OldAttribute> {
    let a = ot.attrs.iter().find(|a| a.name == name)?;
    Some(OldAttribute {
        name: a.name.clone(),
        scale: a.scale,
    })
}
