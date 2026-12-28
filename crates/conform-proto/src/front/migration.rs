//! A `.migration.txtpb` file: a `conform.Migration` textproto (proto/conform/options.proto) becomes the migration
//! syntax tree that [`resolve_migration`] checks against the old and new model, as for a `.migration` file.

use super::checked::{decimal_text, Report, Scope, Site, Tr};
use crate::diag::{has_errors, Diagnostic, Span};
use crate::ir::TypeIr;
use crate::migration::{
    resolve_migration, FieldRule, Ident, MigExprAst, MigTermAst, MigrationAst, ModelSide, Resolved,
    StateMap, TimeValue, TypeBlock,
};
use crate::Descriptors;
use prost_reflect::DynamicMessage;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MigrationTxt {
    r#type: Vec<TypeTxt>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct TypeTxt {
    name: String,
    state: Vec<StateTxt>,
    field: Vec<FieldTxt>,
    drop_field: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StateTxt {
    from: String,
    to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FieldTxt {
    name: String,
    value: String,
}

const FIELD: &str = "conform.migration.field";

pub fn check_migration(
    txtpb: &str,
    old_descriptor_set: &[u8],
    cel_json: &[u8],
    old: &ModelSide,
    new: &ModelSide,
) -> Result<Resolved, Vec<Diagnostic>> {
    let fail = |code, msg: String| vec![Diagnostic::error(code, Span::default(), msg)];
    let ds = Descriptors::from_descriptor_set(old_descriptor_set)
        .map_err(|e| fail("bad_descriptor_set", e.to_string()))?;
    let pool = ds.pool();
    let desc = pool
        .get_message_by_name("conform.Migration")
        .ok_or_else(|| {
            fail(
                "bad_descriptor_set",
                "the old model's descriptor set lacks conform/options.proto".into(),
            )
        })?;
    let msg = DynamicMessage::parse_text_format(desc, txtpb).map_err(|e| {
        fail(
            "syntax_error",
            format!("not a conform.Migration textproto: {e}"),
        )
    })?;
    let mig: MigrationTxt = serde_json::to_value(&msg)
        .and_then(serde_json::from_value)
        .map_err(|e| {
            fail(
                "syntax_error",
                format!("cannot read the conform.Migration: {e}"),
            )
        })?;
    let report: Report = serde_json::from_slice(cel_json).map_err(|e| {
        fail(
            "bad_cel_json",
            format!("cannot read the migration's cel.json: {e}"),
        )
    })?;
    // The first entry of a site: a repeated type block repeats its sites.
    let mut checked: HashMap<&Site, _> = HashMap::new();
    for c in &report.checked {
        checked.entry(&c.site).or_insert(c);
    }

    let at = Span::default();
    let ident = |text: &str| Ident {
        text: text.to_string(),
        span: at,
    };
    let mut d = vec![];
    let mut types = vec![];
    let mut seen = std::collections::HashSet::new();
    for t in &mig.r#type {
        // A second block for a type shares its sites: resolve_migration reports it.
        let first = seen.insert(t.name.as_str());
        let ot = old
            .ir
            .type_index(&t.name)
            .map(|i| &old.ir.types[i])
            .filter(|_| first);
        let nt = new.ir.type_index(&t.name).map(|i| &new.ir.types[i]);
        let mut fields = vec![];
        for (index, f) in t.field.iter().enumerate() {
            let site = Site {
                element: t.name.clone(),
                option: FIELD.to_string(),
                index,
            };
            let what = format!("the value of field `{}` of type {}", f.name, t.name);
            let mut terms = vec![];
            let mut bool_value = None;
            let mut time_value = None;
            // A type the old model lacks has no `old`: resolve_migration reports `unknown_type`.
            if let Some(ot) = ot {
                if let Some(e) = report.errors.iter().find(|e| e.site == site) {
                    d.push(Diagnostic::error(
                        "cel_type",
                        at,
                        format!(
                            "{what}: {} (expression line {}, col {})",
                            e.message, e.line, e.column
                        ),
                    ));
                } else if let Some(c) = checked.get(&site).filter(|c| c.expression == f.value) {
                    let mut tr = Tr::new(pool, &c.checked_expr, at, Scope::default());
                    let is_bool = nt
                        .and_then(|t| t.attrs.iter().find(|a| a.name == f.name))
                        .is_some_and(|a| a.boolean);
                    let is_time = nt.is_some_and(|t| t.times.iter().any(|x| x.name == f.name));
                    let sums = if is_time {
                        time_value = match tr.root().member() {
                            Some(("event", "time")) => Some(TimeValue::EventTime),
                            Some(("old", name)) => Some(TimeValue::Old(name.to_string())),
                            _ => None,
                        };
                        vec![]
                    } else if is_bool {
                        bool_value = tr.bool_value(tr.root());
                        vec![]
                    } else {
                        tr.linear(tr.root()).unwrap_or_default()
                    };
                    d.append(&mut tr.d);
                    let ns = scale(nt, &f.name);
                    for (k, attr) in sums {
                        let digits = match &attr {
                            Some(a) => match ns.checked_sub(scale(Some(ot), a)) {
                                Some(e) => e,
                                None => {
                                    d.push(Diagnostic::error("scale_decreased", at, format!("{what}: `{a}` keeps more fractional digits than `{}`; a migration multiplies stored integers and cannot divide", f.name)).hint("keep the old scale or a larger one"));
                                    continue;
                                }
                            },
                            None => ns,
                        };
                        terms.push(MigTermAst {
                            span: at,
                            negative: k < 0,
                            coefficient: Some((decimal_text(k.unsigned_abs(), digits), at)),
                            attribute: attr.as_deref().map(ident),
                        });
                    }
                } else {
                    d.push(
                        Diagnostic::error(
                            "cel_unchecked",
                            at,
                            format!("{what}: `{}` is not in the migration's cel.json, or was checked as other text", f.value),
                        )
                        .hint("run `conform migrate` again, which checks the file against the old model"),
                    );
                }
            }
            fields.push(FieldRule {
                span: at,
                name: ident(&f.name),
                expr: MigExprAst { span: at, terms },
                bool_value,
                time_value,
            });
        }
        types.push(TypeBlock {
            span: at,
            name: ident(&t.name),
            states: t
                .state
                .iter()
                .map(|s| StateMap {
                    span: at,
                    from: ident(&s.from),
                    to: ident(&s.to),
                })
                .collect(),
            fields,
            drops: t.drop_field.iter().map(|f| ident(f)).collect(),
        });
    }
    if has_errors(&d) {
        return Err(d);
    }
    let ast = MigrationAst {
        head: at,
        span: at,
        types,
    };
    resolve_migration(&ast, old, new)
}

fn scale(t: Option<&TypeIr>, name: &str) -> u8 {
    t.and_then(|t| t.attrs.iter().find(|a| a.name == name))
        .map_or(0, |a| a.scale)
}
