//! `model.cel.json` (tools/celcheck): each CEL expression's cel-spec `CheckedExpr` (protojson), translated into the
//! IR's guards, updates and formulas through cel-go's overload ids. celcheck has already type-checked every expression
//! and kept it to the subset below, so a form outside it is a stale or foreign report, reported as `cel_unsupported`.

use crate::diag::{Diagnostic, Span};
use crate::ir::{
    ArcVariableIr, CmpOp, Expr as ExprIr, FOperand, FTerm, Formula, GuardIr, Ir, Operand, ParamIr,
    Plain, Term, TimeIr, TypeIr,
};
use conform_core::migration::BoolValue;
use prost_reflect::DescriptorPool;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Report {
    pub checked: Vec<Checked>,
    pub errors: Vec<CelError>,
}

#[derive(Deserialize, Default, Clone, PartialEq, Eq, Hash, Debug)]
#[serde(default)]
pub struct Site {
    pub element: String,
    pub option: String,
    pub index: usize,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Checked {
    pub site: Site,
    pub expression: String,
    pub checked_expr: CheckedExpr,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CelError {
    pub site: Site,
    pub line: u32,
    pub column: u32,
    pub message: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct CheckedExpr {
    reference_map: HashMap<String, Reference>,
    type_map: HashMap<String, serde_json::Value>,
    expr: Expr,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Reference {
    name: String,
    overload_id: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Expr {
    id: String,
    const_expr: Option<Constant>,
    ident_expr: Option<Ident_>,
    select_expr: Option<Box<Select>>,
    call_expr: Option<Call>,
    struct_expr: Option<MessageLiteral>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct MessageLiteral {
    pub message_name: String,
    entries: Vec<MessageField>,
}

impl MessageLiteral {
    pub fn fields(&self) -> impl Iterator<Item = (&str, &Expr)> {
        self.entries
            .iter()
            .map(|f| (f.field_key.as_str(), &f.value))
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MessageField {
    field_key: String,
    value: Expr,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Constant {
    int64_value: Option<String>,
    bool_value: Option<bool>,
    string_value: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Ident_ {
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Select {
    operand: Expr,
    field: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Call {
    function: String,
    args: Vec<Expr>,
}

impl CheckedExpr {
    pub fn literal(&self) -> Option<&MessageLiteral> {
        self.expr.struct_expr.as_ref()
    }
}

impl Expr {
    pub fn bare_name(&self) -> Option<&str> {
        self.ident_expr.as_ref().map(|i| i.name.as_str())
    }

    pub fn member(&self) -> Option<(&str, &str)> {
        let s = self.select_expr.as_ref()?;
        Some((
            s.operand.ident_expr.as_ref()?.name.as_str(),
            s.field.as_str(),
        ))
    }

    pub fn request_field(&self) -> Option<&str> {
        let s = self.select_expr.as_ref()?;
        (s.operand.ident_expr.as_ref()?.name == "request").then_some(s.field.as_str())
    }
}

#[derive(Default)]
pub struct Scope<'a> {
    pub types: &'a [TypeIr],
    pub arc_variables: &'a [ArcVariableIr],
    pub params: &'a [ParamIr],
    pub time_params: &'a [TimeIr],
    pub request: &'a str,
    pub message: &'a str,
    pub vars: Vec<(String, usize, usize)>,
}

impl<'a> Scope<'a> {
    pub fn new(ir: &'a Ir) -> Self {
        Scope {
            types: &ir.types,
            ..Scope::default()
        }
    }
}

pub struct Tr<'a> {
    pool: &'a DescriptorPool,
    ce: &'a CheckedExpr,
    span: Span,
    pub scope: Scope<'a>,
    pub d: Vec<Diagnostic>,
}

enum Sum {
    Attr {
        root: String,
        field: String,
        scale: u8,
    },
    Lit(u128),
    Bool(bool),
    EventTime,
}

type Sums = Vec<(bool, Sum)>;

impl<'a> Tr<'a> {
    pub fn new(
        pool: &'a DescriptorPool,
        ce: &'a CheckedExpr,
        span: Span,
        scope: Scope<'a>,
    ) -> Self {
        Tr {
            pool,
            ce,
            span,
            scope,
            d: vec![],
        }
    }

    pub fn root(&self) -> &'a Expr {
        &self.ce.expr
    }

    pub fn unsupported(&mut self, what: &str) {
        self.d.push(
            Diagnostic::error(
                "cel_unsupported",
                self.span,
                format!("{what} has no net form"),
            )
            .hint("docs/model.md lists the CEL that a model can use"),
        );
    }

    fn overload(&self, e: &Expr) -> &'a str {
        match self.ce.reference_map.get(&e.id) {
            Some(r) if r.overload_id.len() == 1 => &r.overload_id[0],
            _ => "",
        }
    }

    fn ty(&self, e: &Expr) -> Option<&'a serde_json::Value> {
        self.ce.type_map.get(&e.id)
    }

    fn is_int(&self, e: &Expr) -> bool {
        self.ty(e).and_then(|t| t.get("primitive")) == Some(&"INT64".into())
    }

    fn is_bool(&self, e: &Expr) -> bool {
        self.ty(e).and_then(|t| t.get("primitive")) == Some(&"BOOL".into())
    }

    fn is_time(&self, e: &Expr) -> bool {
        self.ty(e).is_some_and(|t| {
            t.get("wellKnown")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| kind == "TIMESTAMP" || kind == "DURATION")
                || self.message_type(e).is_some_and(|name| {
                    name == "google.protobuf.Timestamp" || name == "google.protobuf.Duration"
                })
        })
    }

    fn is_num(&self, e: &Expr) -> bool {
        self.is_int(e) || self.is_bool(e)
    }

    fn is_flag(&self, e: &Expr) -> bool {
        e.select_expr.is_some() && self.is_bool(e)
    }

    fn message_type(&self, e: &Expr) -> Option<&'a str> {
        self.ty(e)?.get("messageType")?.as_str()
    }

    fn scale(&self, msg: &str, field: &str) -> u8 {
        let Some(f) = self
            .pool
            .get_message_by_name(msg)
            .and_then(|m| m.get_field_by_name(field))
        else {
            return 0;
        };
        super::decimal(self.pool, &f).map_or(0, |n| n.min(u8::MAX as u32) as u8)
    }

    pub fn conjuncts<'e>(&self, e: &'e Expr, out: &mut Vec<&'e Expr>) {
        self.chain(e, "logical_and", out)
    }

    fn chain<'e>(&self, e: &'e Expr, id: &str, out: &mut Vec<&'e Expr>) {
        match &e.call_expr {
            Some(c) if self.overload(e) == id => {
                for a in &c.args {
                    self.chain(a, id, out);
                }
            }
            _ => out.push(e),
        }
    }

    /// `x` in `x.id`, the id of an object that the action moves.
    pub fn own_id(&self, e: &Expr) -> Option<&'a ArcVariableIr> {
        let s = e.select_expr.as_ref().filter(|s| s.field == "id")?;
        let message = self
            .pool
            .get_message_by_name(self.message_type(&s.operand)?)?;
        let name = &s.operand.ident_expr.as_ref()?.name;
        let arc = self.scope.arc_variables.iter().find(|r| &r.name == name)?;
        (message.get_field_by_name("id").is_none()).then_some(arc)
    }

    /// `job.owner_id == owner.id`, in either order. `None` for another comparison.
    fn same_id(&mut self, e: &Expr) -> Option<Option<GuardIr>> {
        let op = match self.overload(e) {
            "equals" => CmpOp::Eq,
            "not_equals" => CmpOp::Ne,
            _ => return None,
        };
        let [l, r] = &e.call_expr.as_ref()?.args[..] else {
            return None;
        };
        let (reference, of) = match (self.own_id(l), self.own_id(r)) {
            (None, Some(of)) => (l, of),
            (Some(of), None) => (r, of),
            (None, None) => {
                // References can join two moved objects without taking the object they both name.
                // CEL sees these fields as strings; the model's reference declarations give them
                // the stronger type needed to decide whether equality is meaningful.
                let (Some(left), Some(right)) = (self.reference_field(l), self.reference_field(r))
                else {
                    return None;
                };
                if left.2 != right.2 {
                    self.d.push(Diagnostic::error(
                        "cel_type",
                        self.span,
                        format!(
                            "`{}.{}` refers to {}, and `{}.{}` refers to {}",
                            left.0.name,
                            left.1,
                            self.scope.types[left.2].name,
                            right.0.name,
                            right.1,
                            self.scope.types[right.2].name,
                        ),
                    ));
                    return Some(None);
                }
                let side = |(arc, field, _): (&ArcVariableIr, &str, usize)| ExprIr {
                    terms: vec![Term {
                        negative: false,
                        operand: Operand::Attr {
                            arc_variable: arc.name.clone(),
                            attribute: field.to_string(),
                        },
                    }],
                };
                return Some(Some(GuardIr {
                    left: side(left),
                    op,
                    right: side(right),
                    time: false,
                    span: self.span,
                }));
            }
            _ => return None,
        };
        let s = reference.select_expr.as_ref()?;
        let name = &s.operand.ident_expr.as_ref()?.name;
        let arc = self.scope.arc_variables.iter().find(|r| &r.name == name)?;
        let attr = (self.scope.types[arc.ty].attrs.iter()).find(|a| a.name == s.field);
        let target = attr.and_then(|a| a.reference)?;
        if target != of.ty {
            let text = format!(
                "`{name}.{}` is the id of a {}, and `{}` is a {}",
                s.field, self.scope.types[target].name, of.name, self.scope.types[of.ty].name
            );
            self.d.push(Diagnostic::error("cel_type", self.span, text));
            return Some(None);
        }
        let side = |operand| ExprIr {
            terms: vec![Term {
                negative: false,
                operand,
            }],
        };
        Some(Some(GuardIr {
            left: side(Operand::Attr {
                arc_variable: name.clone(),
                attribute: s.field.clone(),
            }),
            op,
            right: side(Operand::Id {
                arc_variable: of.name.clone(),
            }),
            time: false,
            span: self.span,
        }))
    }

    /// A reference field on an object moved by the action, together with the kind it names.
    pub fn reference_field(&self, e: &Expr) -> Option<(&'a ArcVariableIr, &'a str, usize)> {
        let s = e.select_expr.as_ref()?;
        let name = &s.operand.ident_expr.as_ref()?.name;
        let arc = self.scope.arc_variables.iter().find(|r| &r.name == name)?;
        let attr = self.scope.types[arc.ty]
            .attrs
            .iter()
            .find(|a| a.name == s.field)?;
        Some((arc, attr.name.as_str(), attr.reference?))
    }

    /// Reference equality for `select.where`: `<var>.<ref_attr> == <rhs>` (in either order).
    pub fn select_filter(&mut self, var: &str) -> Option<crate::ir::SelectFilterIr> {
        let e = self.root();
        if self.overload(e) != "equals" {
            self.unsupported("a `select` condition other than `==`");
            return None;
        }
        let [l, r] = &e.call_expr.as_ref()?.args[..] else {
            self.unsupported("this `select` condition");
            return None;
        };
        let (left_ref, right_ref) = (self.reference_field(l), self.reference_field(r));
        let ((arc, attr, target), other) = match (left_ref, right_ref) {
            (Some(a), Some(b)) if a.0.name == var && b.0.name == var => {
                self.d.push(Diagnostic::error(
                    "bad_arc",
                    self.span,
                    format!("`select` for `{var}` must compare `{var}` with a scalar object or request field"),
                ));
                return None;
            }
            (Some(a), _) if a.0.name == var => (a, r),
            (_, Some(b)) if b.0.name == var => (b, l),
            _ => {
                self.d.push(Diagnostic::error(
                    "bad_arc",
                    self.span,
                    format!("`select` for `{var}` must compare a reference field of `{var}`, like `{var}.order_id == request.order_id`"),
                ));
                return None;
            }
        };
        let _ = arc;
        let operand = if let Some(of) = self.own_id(other) {
            if of.name == var || of.created || of.min != 1 || of.max != 1 {
                self.d.push(Diagnostic::error(
                    "bad_arc",
                    self.span,
                    format!(
                        "`{}.id` in `select` must be an existing scalar arc variable",
                        of.name
                    ),
                ));
                return None;
            }
            if of.ty != target {
                self.d.push(Diagnostic::error(
                    "cel_type",
                    self.span,
                    format!(
                        "`{var}.{attr}` is the id of a {}, and `{}` is a {}",
                        self.scope.types[target].name, of.name, self.scope.types[of.ty].name
                    ),
                ));
                return None;
            }
            Operand::Id {
                arc_variable: of.name.clone(),
            }
        } else if let Some((other_arc, other_attr, other_target)) = self.reference_field(other) {
            if other_arc.name == var
                || other_arc.created
                || other_arc.min != 1
                || other_arc.max != 1
            {
                self.d.push(Diagnostic::error(
                    "bad_arc",
                    self.span,
                    format!(
                        "`{}.{other_attr}` in `select` must be an existing scalar arc variable",
                        other_arc.name
                    ),
                ));
                return None;
            }
            if other_target != target {
                self.d.push(Diagnostic::error(
                    "cel_type",
                    self.span,
                    format!(
                        "`{var}.{attr}` refers to {}, and `{}.{other_attr}` refers to {}",
                        self.scope.types[target].name,
                        other_arc.name,
                        self.scope.types[other_target].name,
                    ),
                ));
                return None;
            }
            Operand::Attr {
                arc_variable: other_arc.name.clone(),
                attribute: other_attr.to_string(),
            }
        } else if let Some(field) = other.request_field() {
            if let Some(of) = self
                .scope
                .arc_variables
                .iter()
                .find(|r| r.field == field && !r.created && r.min == 1 && r.max == 1)
            {
                if of.ty != target {
                    self.d.push(Diagnostic::error(
                        "cel_type",
                        self.span,
                        format!(
                            "`{var}.{attr}` is the id of a {}, and `request.{field}` names a {}",
                            self.scope.types[target].name, self.scope.types[of.ty].name
                        ),
                    ));
                    return None;
                }
                Operand::Id {
                    arc_variable: of.name.clone(),
                }
            } else if let Some(p) = self.scope.params.iter().find(|p| p.name == field) {
                if p.reference != Some(target) {
                    self.d.push(Diagnostic::error(
                        "cel_type",
                        self.span,
                        format!(
                            "`request.{field}` must have (conform.field).reference = \"{}\"",
                            self.scope.types[target].name
                        ),
                    ));
                    return None;
                }
                Operand::Param {
                    name: field.to_string(),
                }
            } else {
                self.d.push(Diagnostic::error(
                    "cel_type",
                    self.span,
                    format!(
                        "`request.{field}` must have (conform.field).reference = \"{}\"",
                        self.scope.types[target].name
                    ),
                ));
                return None;
            }
        } else {
            self.d.push(Diagnostic::error(
                "cel_type",
                self.span,
                format!(
                    "`{var}.{attr}` must be compared with a request reference, a scalar object's `.id`, or a scalar object's reference field"
                ),
            ));
            return None;
        };
        Some(crate::ir::SelectFilterIr {
            attribute: attr.to_string(),
            value: ExprIr {
                terms: vec![Term {
                    negative: false,
                    operand,
                }],
            },
            span: self.span,
        })
    }

    pub fn guard(&mut self, e: &Expr) -> Option<Option<GuardIr>> {
        if let Some(same) = self.same_id(e) {
            return Some(same);
        }
        let not = e
            .call_expr
            .as_ref()
            .filter(|_| self.overload(e) == "logical_not");
        let flag = match not.map(|c| &c.args[..]) {
            Some([x]) if self.is_flag(x) => Some((x, false)),
            Some(_) => None,
            None if self.is_flag(e) => Some((e, true)),
            None => None,
        };
        let (op, ls, rs, scale, time) = if let Some((x, v)) = flag {
            let mut ls = vec![];
            if !self.sum(x, false, &mut ls) {
                return Some(None);
            }
            (CmpOp::Eq, ls, vec![(false, Sum::Bool(v))], 0, false)
        } else {
            let c = e.call_expr.as_ref()?;
            let op = cmp_op(self.overload(e))?;
            let [l, r] = &c.args[..] else { return None };
            if !((self.is_num(l) && self.is_num(r)) || (self.is_time(l) && self.is_time(r))) {
                return None;
            }
            // CEL types an enum as an integer: `x.state == S` is a state check.
            if self.is_state(l, r) {
                return None;
            }
            let Some((ls, rs, scale)) = self.compare(l, r) else {
                return Some(None);
            };
            (op, ls, rs, scale, self.is_time(l) && self.is_time(r))
        };
        let (left, right) = (self.expr(ls, scale), self.expr(rs, scale));
        Some(left.zip(right).map(|(left, right)| GuardIr {
            left,
            op,
            right,
            time,
            span: self.span,
        }))
    }

    fn compare(&mut self, l: &Expr, r: &Expr) -> Option<(Sums, Sums, u8)> {
        let (mut ls, mut rs) = (vec![], vec![]);
        let ok = self.sum(l, false, &mut ls) & self.sum(r, false, &mut rs);
        if !ok {
            return None;
        }
        let scale = self.one_scale(ls.iter().chain(&rs), None)?;
        Some((ls, rs, scale))
    }

    pub fn plain(&mut self, e: &Expr) -> Option<Plain> {
        let request = e.select_expr.as_ref().filter(|s| {
            s.operand
                .ident_expr
                .as_ref()
                .is_some_and(|i| i.name == "request")
        });
        match (
            request,
            e.const_expr.as_ref().and_then(|k| k.string_value.clone()),
        ) {
            (Some(s), _) => Some(Plain::Request(s.field.clone())),
            (None, Some(t)) => Some(Plain::Text(t)),
            _ => {
                self.unsupported(
                    "an emitted id or text value other than `request.field` or a string literal",
                );
                None
            }
        }
    }

    pub fn update(
        &mut self,
        e: &Expr,
        arc: &str,
        field: &str,
        scale: u8,
    ) -> Option<(crate::ir::UpdateOp, ExprIr)> {
        use crate::ir::UpdateOp;
        let relative = e.call_expr.as_ref().and_then(|call| {
            let [left, right] = &call.args[..] else {
                return None;
            };
            if left.member() != Some((arc, field)) {
                return None;
            }
            let op = match self.overload(e) {
                "add_int64" => UpdateOp::Add,
                "subtract_int64" => UpdateOp::Sub,
                _ => return None,
            };
            Some((op, right))
        });
        let (op, value) = relative.unwrap_or((UpdateOp::Set, e));
        self.value(value, Some((field, scale)))
            .map(|value| (op, value))
    }

    pub fn value(&mut self, e: &Expr, target: Option<(&str, u8)>) -> Option<ExprIr> {
        let mut s = vec![];
        if !self.sum(e, false, &mut s) {
            return None;
        }
        let scale = self.one_scale(s.iter(), target)?;
        self.expr(s, scale)
    }

    /// A value from the fields of one object, and which of `scope.vars` that is.
    pub fn own_value(&mut self, e: &Expr) -> Option<(usize, ExprIr)> {
        let mut s = vec![];
        if !self.sum(e, false, &mut s) {
            return None;
        }
        let terms = self.fterms(s, 0)?;
        let vars = terms.iter().filter_map(|t| match &t.operand {
            FOperand::Attr { var, .. } => Some(*var),
            FOperand::Const(_) => None,
        });
        let vars = std::collections::BTreeSet::from_iter(vars);
        if vars.len() > 1 {
            self.unsupported("a deadline that reads the fields of two objects");
            return None;
        }
        let var = vars.first().copied().unwrap_or(0);
        Some((var, super::own(terms)))
    }

    fn one_scale<'s>(
        &mut self,
        sums: impl Iterator<Item = &'s (bool, Sum)>,
        target: Option<(&str, u8)>,
    ) -> Option<u8> {
        let mut seen: Option<(String, u8)> = target.map(|(n, s)| (n.to_string(), s));
        for (_, s) in sums {
            let Sum::Attr { root, field, scale } = s else {
                continue;
            };
            match &seen {
                Some((first, fs)) if fs != scale => {
                    let msg = format!(
                        "`{first}` keeps {fs} fractional digits but `{root}.{field}` keeps {scale}; CEL reads stored integers, so one expression has one scale"
                    );
                    self.d.push(
                        Diagnostic::error("scale_mismatch", self.span, msg)
                            .hint("give the fields the same (conform.field).decimal"),
                    );
                    return None;
                }
                Some(_) => {}
                None => seen = Some((format!("{root}.{field}"), *scale)),
            }
        }
        Some(seen.map_or(0, |s| s.1))
    }

    fn expr(&mut self, sums: Sums, scale: u8) -> Option<ExprIr> {
        let mut terms = vec![];
        let mut ok = true;
        for (negative, s) in sums {
            let operand = match s {
                Sum::Lit(n) => Some(Operand::Const {
                    value: decimal_text(n, scale),
                }),
                Sum::Bool(b) => Some(Operand::Const {
                    value: b.to_string(),
                }),
                Sum::EventTime => Some(Operand::EventTime),
                Sum::Attr { root, field, .. } if root.is_empty() => {
                    Some(Operand::Param { name: field })
                }
                Sum::Attr { root, field, .. } if root == "request" => {
                    if self.scope.params.iter().any(|p| p.name == field)
                        || self.scope.time_params.iter().any(|p| p.name == field)
                    {
                        Some(Operand::Param { name: field })
                    } else {
                        let msg = format!(
                            "`{field}` is not a parameter: it has to be an integer field of protobuf message {}",
                            self.scope.request
                        );
                        self.d
                            .push(Diagnostic::error("unknown_field", self.span, msg));
                        None
                    }
                }
                Sum::Attr { root, field, .. } => {
                    let arc_variable = self.scope.arc_variables.iter().find(|r| r.name == root);
                    let ty = &self.scope.types[arc_variable?.ty];
                    if ty.has_attr(&field) {
                        Some(Operand::Attr {
                            arc_variable: root,
                            attribute: field,
                        })
                    } else {
                        self.d.push(super::unknown_field(&field, ty, self.span));
                        None
                    }
                }
            };
            match operand {
                Some(operand) => terms.push(Term { negative, operand }),
                None => ok = false,
            }
        }
        ok.then_some(ExprIr { terms })
    }

    fn fterms(&mut self, sums: Sums, scale: u8) -> Option<Vec<FTerm>> {
        let mut terms = vec![];
        let mut ok = true;
        for (negative, s) in sums {
            let operand = match s {
                Sum::Lit(n) => Some(FOperand::Const(decimal_text(n, scale))),
                Sum::Bool(b) => Some(FOperand::Const(b.to_string())),
                Sum::EventTime => {
                    self.unsupported("`event.time` outside a `set`");
                    None
                }
                Sum::Attr { root, field, .. } => self.var_root(&root).and_then(|(var, ty)| {
                    let t = &self.scope.types[ty];
                    if t.has_attr(&field) {
                        Some(FOperand::Attr {
                            var,
                            ty,
                            attribute: field,
                        })
                    } else {
                        self.d.push(super::unknown_field(&field, t, self.span));
                        None
                    }
                }),
            };
            match operand {
                Some(operand) => terms.push(FTerm { negative, operand }),
                None => ok = false,
            }
        }
        ok.then_some(terms)
    }

    fn sum(&mut self, e: &Expr, neg: bool, out: &mut Sums) -> bool {
        if let Some(k) = &e.const_expr {
            let Some(n) = k
                .int64_value
                .as_deref()
                .and_then(|v| v.parse::<i128>().ok())
            else {
                if let Some(b) = k.bool_value {
                    out.push((neg, Sum::Bool(b)));
                    return true;
                }
                self.unsupported("a literal that is not an integer or a bool");
                return false;
            };
            out.push((neg != (n < 0), Sum::Lit(n.unsigned_abs())));
            return true;
        }
        if let Some(s) = &e.select_expr {
            let on = |name: &str| {
                s.operand
                    .ident_expr
                    .as_ref()
                    .is_some_and(|i| i.name == name)
            };
            if on("event") && s.field == "time" {
                out.push((neg, Sum::EventTime));
                return true;
            }
            let (Some(root), Some(msg)) =
                (s.operand.ident_expr.as_ref(), self.message_type(&s.operand))
            else {
                self.unsupported("a field read that is not `x.field`");
                return false;
            };
            out.push((
                neg,
                Sum::Attr {
                    root: root.name.clone(),
                    field: s.field.clone(),
                    scale: self.scale(msg, &s.field),
                },
            ));
            return true;
        }
        if let (Some(i), false) = (&e.ident_expr, self.scope.message.is_empty()) {
            out.push((
                neg,
                Sum::Attr {
                    root: String::new(),
                    field: i.name.clone(),
                    scale: self.scale(self.scope.message, &i.name),
                },
            ));
            return true;
        }
        let Some(c) = &e.call_expr else {
            self.unsupported("this operand");
            return false;
        };
        match (self.overload(e), &c.args[..]) {
            ("add_int64", [a, b]) => self.sum(a, neg, out) & self.sum(b, neg, out),
            ("subtract_int64", [a, b]) => self.sum(a, neg, out) & self.sum(b, !neg, out),
            ("negate_int64", [a]) => self.sum(a, !neg, out),
            (
                "add_timestamp_duration" | "add_duration_timestamp" | "add_duration_duration",
                [a, b],
            ) => self.sum(a, neg, out) & self.sum(b, neg, out),
            ("subtract_timestamp_duration" | "subtract_duration_duration", [a, b]) => {
                self.sum(a, neg, out) & self.sum(b, !neg, out)
            }
            // The search of `prove` keeps the order of two times, and not how far apart they are.
            ("subtract_timestamp_timestamp", _) => {
                self.d.push(Diagnostic::error(
                    "cel_unsupported",
                    self.span,
                    "a time is a timestamp plus or minus durations, and not the difference of two times",
                ));
                false
            }
            ("string_to_duration", [lit]) => {
                let ms = lit
                    .const_expr
                    .as_ref()
                    .and_then(|k| k.string_value.as_deref())
                    .and_then(conform_core::time::parse_duration)
                    .and_then(conform_core::time::exact_ms);
                match ms {
                    Some(ms) => {
                        out.push((neg != (ms < 0), Sum::Lit(ms.unsigned_abs())));
                        true
                    }
                    None => {
                        self.unsupported("a duration that is not a whole number of milliseconds");
                        false
                    }
                }
            }
            _ => {
                self.unsupported(&format!("`{}`", c.function));
                false
            }
        }
    }

    /// A migration's field value: signed summands `k * old.f` (`Some(f)`) or `k`, with `*` by a
    /// literal multiplied through (`(old.a + 1) * 3` is `3 * old.a + 3`).
    pub fn linear(&mut self, e: &Expr) -> Option<Vec<(i128, Option<String>)>> {
        let mut out = vec![];
        self.linear_into(e, 1, &mut out).then_some(out)
    }

    fn scaled(&mut self, k: i128, n: i128) -> Option<i128> {
        let v = k
            .checked_mul(n)
            .filter(|v| v.unsigned_abs() <= i64::MAX as u128);
        if v.is_none() {
            self.d.push(Diagnostic::error(
                "coefficient_overflow",
                self.span,
                format!("the coefficient {k} * {n} does not fit an int64"),
            ));
        }
        v
    }

    pub fn bool_value(&mut self, e: &Expr) -> Option<BoolValue> {
        let old = |e: &Expr| {
            let s = e.select_expr.as_ref()?;
            s.operand
                .ident_expr
                .as_ref()
                .is_some_and(|i| i.name == "old")
                .then(|| s.field.clone())
        };
        if let Some(b) = e.const_expr.as_ref().and_then(|c| c.bool_value) {
            return Some(BoolValue::Const(b));
        }
        if let Some(name) = old(e) {
            return Some(BoolValue::Old {
                name,
                negated: false,
            });
        }
        if let (Some(c), "logical_not") = (&e.call_expr, self.overload(e)) {
            if let Some(name) = c.args.first().and_then(old) {
                return Some(BoolValue::Old {
                    name,
                    negated: true,
                });
            }
        }
        self.unsupported("this operand");
        None
    }

    fn linear_into(&mut self, e: &Expr, k: i128, out: &mut Vec<(i128, Option<String>)>) -> bool {
        let lit = |e: &Expr| {
            e.const_expr
                .as_ref()?
                .int64_value
                .as_deref()?
                .parse::<i128>()
                .ok()
        };
        if let Some(n) = lit(e) {
            return self.scaled(k, n).map(|v| out.push((v, None))).is_some();
        }
        if let Some(s) = &e.select_expr {
            if s.operand
                .ident_expr
                .as_ref()
                .is_some_and(|i| i.name == "old")
            {
                out.push((k, Some(s.field.clone())));
                return true;
            }
        }
        let Some(c) = &e.call_expr else {
            self.unsupported("this operand");
            return false;
        };
        match (self.overload(e), &c.args[..]) {
            ("add_int64", [a, b]) => self.linear_into(a, k, out) & self.linear_into(b, k, out),
            ("subtract_int64", [a, b]) => {
                self.linear_into(a, k, out) & self.linear_into(b, -k, out)
            }
            ("negate_int64", [a]) => self.linear_into(a, -k, out),
            ("multiply_int64", [a, b]) => match (lit(a), lit(b)) {
                (Some(n), None) => self
                    .scaled(k, n)
                    .is_some_and(|k| self.linear_into(b, k, out)),
                (None, Some(n)) => self
                    .scaled(k, n)
                    .is_some_and(|k| self.linear_into(a, k, out)),
                _ => {
                    self.unsupported("a product without exactly one integer literal");
                    false
                }
            },
            _ => {
                self.unsupported(&format!("`{}`", c.function));
                false
            }
        }
    }

    fn var_root(&mut self, name: &str) -> Option<(usize, usize)> {
        let found = self
            .scope
            .vars
            .iter()
            .rev()
            .find(|(n, _, _)| n == name)
            .map(|(_, id, ty)| (*id, *ty));
        if found.is_some() {
            return found;
        }
        let names: Vec<&str> = self.scope.vars.iter().map(|(n, _, _)| n.as_str()).collect();
        let d = Diagnostic::error(
            "unknown_variable",
            self.span,
            format!("`{name}` is not an object here"),
        )
        .hint(format!("objects here: {}", names.join(", ")));
        self.d.push(d);
        None
    }

    pub fn formula(&mut self, e: &Expr) -> Option<Formula> {
        if self.is_flag(e) {
            let mut ls = vec![];
            if !self.sum(e, false, &mut ls) {
                return None;
            }
            let rs = vec![(false, Sum::Bool(true))];
            let (left, right) = (self.fterms(ls, 0), self.fterms(rs, 0));
            return Some(Formula::Cmp {
                left: left?,
                op: CmpOp::Eq,
                right: right?,
            });
        }
        let Some(c) = &e.call_expr else {
            self.unsupported("a condition that is not a call");
            return None;
        };
        let args = &c.args[..];
        match (self.overload(e), args) {
            ("logical_and", _) | ("logical_or", _) => {
                let id = self.overload(e);
                let mut parts = vec![];
                self.chain(e, id, &mut parts);
                if id == "logical_or"
                    && parts.len() == 2
                    && self.overload(parts[0]) == "logical_not"
                {
                    let a = &parts[0].call_expr.as_ref()?.args[0];
                    let (a, b) = (self.formula(a), self.formula(parts[1]));
                    return Some(Formula::Implies(Box::new(a?), Box::new(b?)));
                }
                let fs: Vec<_> = parts.into_iter().map(|p| self.formula(p)).collect();
                let mut fs = fs.into_iter().collect::<Option<Vec<_>>>()?.into_iter();
                let first = fs.next()?;
                Some(fs.fold(first, |l, r| {
                    if id == "logical_and" {
                        Formula::And(Box::new(l), Box::new(r))
                    } else {
                        Formula::Or(Box::new(l), Box::new(r))
                    }
                }))
            }
            ("logical_not", [a]) => Some(Formula::Not(Box::new(self.formula(a)?))),
            (id @ ("equals" | "not_equals"), [l, r]) if !self.is_num(l) || self.is_state(l, r) => {
                let f = match self.in_state(l, r).or_else(|| self.in_state(r, l)) {
                    Some(f) => f?,
                    None => {
                        self.unsupported("a comparison of values other than integers and states");
                        return None;
                    }
                };
                Some(match id {
                    "not_equals" => Formula::Not(Box::new(f)),
                    _ => f,
                })
            }
            (id, [l, r]) if cmp_op(id).is_some() => self.cmp(l, cmp_op(id)?, r),
            _ => {
                self.unsupported(&format!("`{}`", c.function));
                None
            }
        }
    }

    fn cmp(&mut self, l: &Expr, op: CmpOp, r: &Expr) -> Option<Formula> {
        let (ls, rs, scale) = self.compare(l, r)?;
        let (left, right) = (self.fterms(ls, scale), self.fterms(rs, scale));
        Some(Formula::Cmp {
            left: left?,
            op,
            right: right?,
        })
    }

    fn is_state(&self, l: &Expr, r: &Expr) -> bool {
        self.state_enum(l).is_some() || self.state_enum(r).is_some()
    }

    fn state_enum(&self, e: &Expr) -> Option<prost_reflect::EnumDescriptor> {
        let s = e.select_expr.as_ref()?;
        let m = self
            .pool
            .get_message_by_name(self.message_type(&s.operand)?)?;
        let f = m.get_field_by_name(&s.field)?;
        let object = self
            .scope
            .types
            .iter()
            .any(|t| t.message.as_deref() == Some(m.full_name()));
        match f.kind() {
            prost_reflect::Kind::Enum(en) if object && f.name() == super::STATE => Some(en),
            _ => None,
        }
    }

    fn in_state(&mut self, st: &Expr, v: &Expr) -> Option<Option<Formula>> {
        let en = self.state_enum(st)?;
        let operand = &st.select_expr.as_ref()?.operand;
        let value = self.ce.reference_map.get(&v.id).map(|r| r.name.as_str());
        let state = value
            .and_then(|n| n.strip_prefix(&format!("{}.", en.full_name())))
            .map(|n| {
                let prefix = format!("{}_", super::screaming_snake(en.name()));
                n.strip_prefix(&prefix).unwrap_or(n).to_lowercase()
            });
        let Some(state) = state else {
            self.unsupported("a `state` compared with something other than its enum value");
            return Some(None);
        };
        let Some(name) = operand.bare_name() else {
            self.unsupported("the state of something that is not an object");
            return Some(None);
        };
        let Some((var, ty)) = self.var_root(name) else {
            return Some(None);
        };
        let Some(si) = self.scope.types[ty]
            .states
            .iter()
            .position(|s| s.name == state)
        else {
            self.unsupported(&format!("state `{state}`"));
            return Some(None);
        };
        Some(Some(Formula::InState { var, ty, state: si }))
    }
}

fn cmp_op(id: &str) -> Option<CmpOp> {
    Some(match id {
        "equals" => CmpOp::Eq,
        "not_equals" => CmpOp::Ne,
        "less_int64" | "less_timestamp" | "less_duration" => CmpOp::Lt,
        "less_equals_int64" | "less_equals_timestamp" | "less_equals_duration" => CmpOp::Le,
        "greater_int64" | "greater_timestamp" | "greater_duration" => CmpOp::Gt,
        "greater_equals_int64" | "greater_equals_timestamp" | "greater_equals_duration" => {
            CmpOp::Ge
        }
        _ => return None,
    })
}

pub(super) fn decimal_text(n: u128, scale: u8) -> String {
    let p = 10u128.pow(scale.into());
    let (int, frac) = (n / p, n % p);
    if frac == 0 {
        return int.to_string();
    }
    let f = format!("{frac:0width$}", width = scale as usize);
    format!("{int}.{}", f.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decimal_text() {
        use super::decimal_text as t;
        assert_eq!(
            [t(0, 6), t(1500, 3), t(10, 1), t(5, 2), t(7, 0)],
            ["0", "1.5", "1", "0.05", "7"]
        );
    }
}
