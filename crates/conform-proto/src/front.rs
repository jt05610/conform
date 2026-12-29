//! The front end: a descriptor set (`protoc --include_imports --include_source_info`) whose `.proto` uses the options
//! of `proto/conform/options.proto` becomes the [`Ir`], with every check reported as a [`Diagnostic`].

mod checked;
mod migration;
mod modules;
mod places;

pub use migration::check_migration;

use crate::diag::{net_is_whole, Diagnostic, Span};
use crate::ir::*;
use crate::Descriptors;
use crate::{is_integer, Analysis};
use checked::{Checked, Report, Scope, Site, Tr};
use prost_reflect::{
    DescriptorPool, DynamicMessage, FieldDescriptor, Kind, MessageDescriptor, MethodDescriptor,
    ReflectMessage, Value,
};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Deserialize, Default)]
#[serde(default)]
struct ActionOpt {
    all: Vec<String>,
    select: Vec<SelectOpt>,
    guard: Vec<String>,
    activity: String,
    emit: Vec<String>,
    spontaneous: bool,
    input: Vec<String>,
    output: Vec<String>,
    set: Vec<SetOpt>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SelectOpt {
    var: String,
    #[serde(rename = "where")]
    where_: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SetOpt {
    field: String,
    to: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MethodOpt {
    action: Option<ActionOpt>,
    forward: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ValueOpt {
    terminal: bool,
    interface: bool,
}

/// Of a state or a place.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct DeadlineOpt {
    leave_by: String,
    on_leave_by: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FieldOpt {
    reference: String,
}

/// A channel, with the request that each receiver gets.
struct ChannelOpt {
    from: String,
    to: Vec<ReceiverOpt>,
    leave_by: String,
    fan_out: bool,
    on_leave_by: Vec<ReceiverOpt>,
}

impl ChannelOpt {
    fn receivers(&self) -> impl Iterator<Item = (&'static str, usize, bool, &ReceiverOpt)> {
        self.to
            .iter()
            .map(|r| ("conform.channel.request", r.index, false, r))
            .chain(
                self.on_leave_by
                    .iter()
                    .map(|r| ("conform.channel.on_leave_by.request", r.index, true, r)),
            )
    }
}

struct ReceiverOpt {
    rpc: String,
    request: String,
    index: usize,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileOpt {
    channel: Vec<WireOpt>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct WireOpt {
    from: String,
    to: Vec<String>,
    leave_by: String,
    on_leave_by: Vec<String>,
    fan_out: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MessageOpt {
    invariant: Vec<String>,
    from: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Rule {
    id: String,
    expression: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct MessageRules {
    cel: Vec<Rule>,
    cel_expression: Vec<String>,
    oneof: Vec<OneofRule>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OneofRule {
    fields: Vec<String>,
}

// Field numbers of the `options` field in the descriptor protos (descriptor.proto).
const MESSAGE_OPTIONS: i32 = 7;
const FIELD_OPTIONS: i32 = 8;
const FILE_OPTIONS: i32 = 8;
const METHOD_OPTIONS: i32 = 4;
const ENUM_VALUE_OPTIONS: i32 = 3;
const NAME: i32 = 1;

pub fn analyze(descriptor_set: &[u8], cel_json: &[u8]) -> Analysis {
    let failed = |code, e: String| Analysis {
        ir: None,
        diagnostics: vec![Diagnostic::error(code, Span::default(), e)],
        files: vec![],
    };
    let ds = match Descriptors::from_descriptor_set(descriptor_set) {
        Ok(ds) => ds,
        Err(e) => return failed("bad_descriptor_set", e.to_string()),
    };
    let report: Report = match serde_json::from_slice(cel_json) {
        Ok(r) => r,
        Err(e) => return failed("bad_cel_json", format!("cannot read model.cel.json: {e}")),
    };
    let checked: HashMap<Site, Checked> = report
        .checked
        .into_iter()
        .map(|c| (c.site.clone(), c))
        .collect();
    let errored: HashSet<Site> = report.errors.iter().map(|e| e.site.clone()).collect();
    let fields = with_references(ds.pool(), ds.attribute_fields());
    let mut cx = Cx::new(ds.pool(), &checked, &errored, &fields);
    for e in &report.errors {
        let span = cx.site_span(&e.site);
        cx.error(
            "cel_type",
            span,
            format!(
                "{} (expression line {}, col {})",
                e.message, e.line, e.column
            ),
        );
    }
    let mut ir = cx.model();
    if let Some(ir) = ir.as_mut().filter(|_| net_is_whole(&cx.d)) {
        keep_used(ir, &mut cx.d);
        initialized(ir, &mut cx.d);
        created_at_an_end(ir, &mut cx.d);
        cx.unset_fields(ir);
    }
    let mut d = cx.d;
    d.sort_by_key(|x| (x.span.file, x.span.line, x.span.col, x.severity));
    Analysis {
        ir: ir.filter(|_| net_is_whole(&d)),
        diagnostics: d,
        files: ds.pool().files().map(|f| f.name().to_string()).collect(),
    }
}

pub fn compile(descriptor_set: &[u8], cel_json: &[u8]) -> Result<crate::Compiled, Box<Analysis>> {
    crate::lowered(analyze(descriptor_set, cel_json))
}

/// The object whose id a field holds.
fn reference_name(pool: &DescriptorPool, f: &FieldDescriptor) -> Option<String> {
    let field = option(pool, &f.options(), "conform.field")?;
    let name = field.as_message()?.get_field_by_name("reference")?;
    (name.as_str().filter(|n| !n.is_empty())).map(str::to_string)
}

fn with_references(
    pool: &DescriptorPool,
    mut fields: BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, Vec<String>> {
    for m in pool.all_messages() {
        let listed = fields.entry(m.full_name().to_string()).or_default();
        let mut all: Vec<(u32, String)> = m
            .fields()
            .filter(|f| {
                listed.iter().any(|n| n == f.name())
                    || (f.kind() == Kind::String
                        && !f.is_list()
                        && reference_name(pool, f).is_some())
            })
            .map(|f| (f.number(), f.name().to_string()))
            .collect();
        all.sort();
        *listed = all.into_iter().map(|(_, n)| n).collect();
    }
    fields
}

/// Keep only the attributes and data parameters the model reads or sets: every integer field of
/// an object or request is a candidate, but the net holds only the ones it uses.
fn keep_used(ir: &mut Ir, d: &mut Vec<Diagnostic>) {
    let mut attrs: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut params: BTreeSet<(usize, String)> = BTreeSet::new();
    let own = |e: &Expr, ty: usize, attrs: &mut BTreeSet<_>| {
        for t in &e.terms {
            if let Operand::Own { attribute } = &t.operand {
                attrs.insert((ty, attribute.clone()));
            }
        }
    };
    for inv in &ir.invariants {
        own(&inv.left, inv.ty, &mut attrs);
        own(&inv.right, inv.ty, &mut attrs);
    }
    for mi in &ir.model_invariants {
        formula_attrs(&mi.formula, &mut attrs);
    }
    for (ti, t) in ir.types.iter().enumerate() {
        for e in t.states.iter().filter_map(|s| s.leave_by.as_ref()) {
            own(e, ti, &mut attrs);
        }
    }
    for (ai, a) in ir.actions.iter().enumerate() {
        let exprs = a
            .guards
            .iter()
            .flat_map(|g| [&g.left, &g.right])
            .chain(a.updates.iter().chain(&a.time_updates).map(|u| &u.value))
            .chain(
                a.arc_variables
                    .iter()
                    .filter_map(|r| Some(&r.select.as_ref()?.filter.as_ref()?.value)),
            )
            .chain(a.emits.iter().flat_map(|e| e.set.iter().map(|(_, v)| v)));
        for r in &a.arc_variables {
            if let Some(f) = r.select.as_ref().and_then(|s| s.filter.as_ref()) {
                attrs.insert((r.ty, f.attribute.clone()));
            }
        }
        for e in exprs {
            for t in &e.terms {
                match &t.operand {
                    Operand::Attr {
                        arc_variable,
                        attribute,
                    } => {
                        if let Some(r) = a.arc_variables.iter().find(|r| &r.name == arc_variable) {
                            attrs.insert((r.ty, attribute.clone()));
                        }
                    }
                    Operand::Param { name } => {
                        params.insert((ai, name.clone()));
                    }
                    _ => {}
                }
            }
        }
        for u in a.updates.iter().chain(&a.time_updates) {
            attrs.insert((a.arc_variables[u.arc_variable].ty, u.attribute.clone()));
        }
        for (_, source) in a.emits.iter().flat_map(|e| &e.ids) {
            match source {
                IdSource::Arc(_) => {}
                IdSource::Attr { arc, attribute } => {
                    attrs.insert((a.arc_variables[*arc].ty, attribute.clone()));
                }
                IdSource::Param(name) => {
                    params.insert((ai, name.clone()));
                }
            }
        }
    }
    // A wired rpc is called with the message alone: each parameter it reads is set by its receiver.
    for r in ir.channels.iter().flat_map(|c| &c.receivers) {
        for (ai, name) in params.iter().filter(|(ai, _)| *ai == r.to) {
            if !r.map.iter().any(|(n, _)| n == name) {
                d.push(Diagnostic::error(
                    "unset_message_field",
                    ir.actions[*ai].span,
                    format!(
                        "`{}` reads request field `{name}`, which its channel receiver does not set",
                        ir.actions[*ai].name
                    ),
                ));
            }
        }
    }
    for r in ir.channels.iter().flat_map(|c| &c.receivers) {
        params.extend(r.map.iter().map(|(name, _)| (r.to, name.clone())));
    }
    for (ti, t) in ir.types.iter_mut().enumerate() {
        t.attrs.retain(|x| attrs.contains(&(ti, x.name.clone())));
        t.times.retain(|x| attrs.contains(&(ti, x.name.clone())));
    }
    for (ai, a) in ir.actions.iter_mut().enumerate() {
        a.params.retain(|x| params.contains(&(ai, x.name.clone())));
        a.time_params
            .retain(|x| params.contains(&(ai, x.name.clone())));
    }
    for (ai, a) in ir.actions.iter().enumerate() {
        if a.spontaneous {
            spontaneous(a, d);
            continue;
        }
        if !ir.is_timeout(ai) {
            continue;
        }
        if !a.params.is_empty() || !a.time_params.is_empty() {
            d.push(Diagnostic::error(
                "bad_option",
                a.span,
                format!(
                    "timeout action `{}` reads a request parameter, which the clock does not supply",
                    a.name
                ),
            ));
        }
        let Some(arc) = a.arc_variables.first() else {
            continue;
        };
        for e in &a.emits {
            for (_, plain) in &e.plain {
                if let Plain::Request(f) = plain {
                    if f != &arc.field {
                        d.push(Diagnostic::error(
                            "bad_option",
                            a.span,
                            format!(
                                "timeout action `{}` emits `request.{f}`, which the clock does not supply (only `request.{}` is populated)",
                                a.name, arc.field
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// The engine supplies a spontaneous action with one object per scalar arc, select sets from the marking, and new ids.
fn spontaneous(a: &ActionIr, d: &mut Vec<Diagnostic>) {
    let mut refuse = |what: String| {
        let text = format!("spontaneous action `{}` {what}", a.name);
        d.push(Diagnostic::error("bad_option", a.span, text));
    };
    if !a.params.is_empty() || !a.time_params.is_empty() {
        refuse("reads a request parameter, which the engine does not supply".into());
    }
    for r in &a.arc_variables {
        if r.select.is_none() && (r.min != 1 || r.max != 1) {
            refuse(format!(
                "binds a set of objects to `{}`; each non-select arc must bind exactly one",
                r.name
            ));
        }
    }
    let consumes_scalar_state = a
        .arc_variables
        .iter()
        .any(|r| !r.created && r.select.is_none() && !r.inputs.is_empty());
    let consumes_scalar_corr = a.vectors.iter().any(|v| {
        v.input
            && v.variables
                .iter()
                .all(|&ri| a.arc_variables[ri].select.is_none())
    });
    if !consumes_scalar_state && !consumes_scalar_corr {
        refuse("consumes no existing object, so it would fire forever".into());
    }
    let supplied = |f: &String| {
        (a.arc_variables.iter()).any(|r| r.supplied_by.as_ref().unwrap_or(&r.field) == f)
    };
    for (_, plain) in a.emits.iter().flat_map(|e| &e.plain) {
        if let Plain::Request(f) = plain {
            if !supplied(f) {
                refuse(format!(
                    "emits `request.{f}`, which the engine does not supply"
                ));
            }
        }
    }
}

fn formula_attrs(f: &Formula, attrs: &mut BTreeSet<(usize, String)>) {
    match f {
        Formula::Not(a) => formula_attrs(a, attrs),
        Formula::And(a, b) | Formula::Or(a, b) | Formula::Implies(a, b) => {
            formula_attrs(a, attrs);
            formula_attrs(b, attrs);
        }
        Formula::Quant { body, .. } => formula_attrs(body, attrs),
        Formula::Cmp { left, right, .. } => {
            for t in left.iter().chain(right) {
                if let FOperand::Attr { ty, attribute, .. } = &t.operand {
                    attrs.insert((*ty, attribute.clone()));
                }
            }
        }
        _ => {}
    }
}

fn initialized(ir: &Ir, d: &mut Vec<Diagnostic>) {
    for a in &ir.actions {
        for (ri, r) in a
            .arc_variables
            .iter()
            .enumerate()
            .filter(|(_, r)| r.created)
        {
            let ty = &ir.types[r.ty];
            for at in ty
                .attrs
                .iter()
                .map(|x| &x.name)
                .chain(ty.times.iter().map(|x| &x.name))
            {
                if !a
                    .updates
                    .iter()
                    .chain(&a.time_updates)
                    .any(|u| u.arc_variable == ri && &u.attribute == at)
                {
                    d.push(
                        Diagnostic::error(
                            "attribute_uninitialized",
                            r.span,
                            format!(
                                "`{}` is created but attribute `{}` is never set",
                                r.name, at
                            ),
                        )
                        .hint(format!(
                            "add set: {{ field: \"{}.{}\" to: \"...\" }} to the action",
                            r.name, at
                        )),
                    );
                }
            }
        }
    }
}

/// A move whose `from` was forgotten makes a new object, and nothing else would tell.
fn created_at_an_end(ir: &Ir, d: &mut Vec<Diagnostic>) {
    for a in &ir.actions {
        for r in &a.arc_variables {
            let ty = &ir.types[r.ty];
            let Some(end) = r.output.filter(|_| r.created_at_an_end(ty)) else {
                continue;
            };
            d.push(
                Diagnostic::error(
                    "created_at_an_end",
                    r.span,
                    format!(
                        "{} makes a new {} that is `{}` from the start, which is an end",
                        a.name, ty.name, ty.states[end].name
                    ),
                )
                .hint("if the transition moves an object that exists, add `from`; a new object starts in a state that it can leave"),
            );
        }
    }
}

fn states_hint(t: &TypeIr) -> String {
    let names: Vec<&str> = t.states.iter().map(|s| s.name.as_str()).collect();
    format!("states of {}: {}", t.name, names.join(", "))
}

fn unknown_type(name: &str, span: Span, ir: &Ir) -> Diagnostic {
    let names: Vec<&str> = ir.types.iter().map(|t| t.name.as_str()).collect();
    Diagnostic::error(
        "unknown_type",
        span,
        format!("type `{name}` is not declared"),
    )
    .hint(format!("declared types: {}", names.join(", ")))
}

fn unknown_state(state: &str, ty: &TypeIr, span: Span) -> Diagnostic {
    Diagnostic::error(
        "unknown_state",
        span,
        format!("`{state}` is not a state of {}", ty.name),
    )
    .hint(states_hint(ty))
}

pub(crate) fn unknown_field(field: &str, ty: &TypeIr, span: Span) -> Diagnostic {
    Diagnostic::error(
        "unknown_field",
        span,
        format!(
            "`{field}` is not an attribute of {}: it has to be an integer field of protobuf message {}",
            ty.name,
            ty.message.as_deref().unwrap_or_default()
        ),
    )
}

struct Cx<'a> {
    pool: &'a DescriptorPool,
    locs: Vec<HashMap<Vec<i32>, [i32; 4]>>,
    d: Vec<Diagnostic>,
    checked: &'a HashMap<Site, Checked>,
    errored: &'a HashSet<Site>,
    fields: &'a BTreeMap<String, Vec<String>>,
    /// The full names of the object messages.
    objects: HashSet<String>,
    sent: HashSet<String>,
}

struct Object {
    m: MessageDescriptor,
    ty: usize,
    state: Option<FieldDescriptor>,
}

impl<'a> Cx<'a> {
    fn new(
        pool: &'a DescriptorPool,
        checked: &'a HashMap<Site, Checked>,
        errored: &'a HashSet<Site>,
        fields: &'a BTreeMap<String, Vec<String>>,
    ) -> Self {
        let locs = pool
            .files()
            .map(|f| {
                let mut m = HashMap::new();
                for l in f
                    .file_descriptor_proto()
                    .source_code_info
                    .iter()
                    .flat_map(|i| &i.location)
                {
                    let s = match l.span[..] {
                        [a, b, c, d] => [a, b, c, d],
                        [a, b, d] => [a, b, a, d],
                        _ => continue,
                    };
                    m.entry(l.path.clone()).or_insert(s);
                }
                m
            })
            .collect();
        let objects = object_messages(pool);
        Cx {
            pool,
            locs,
            d: vec![],
            checked,
            errored,
            fields,
            sent: sent_messages(pool, &objects),
            objects,
        }
    }

    fn site_span(&self, site: &Site) -> Span {
        let pool = self.pool;
        let i = site.index as i32;
        if let Some(m) = pool
            .services()
            .flat_map(|s| s.methods().collect::<Vec<_>>())
            .find(|m| m.full_name() == site.element)
        {
            let mut tail = action_path(pool);
            match site.option.as_str() {
                "conform.action.guard" => tail.extend([3, i]),
                "conform.action.set" => tail.extend([4, i]),
                "conform.action.select" => tail.extend([9, i]),
                _ => {}
            }
            return self.at(m.parent_file().index(), m.path(), &tail);
        }
        if let Some((file, i)) = site.element.rsplit_once('#') {
            let i = i.parse().unwrap_or(0);
            let Some(f) = pool.get_file_by_name(file) else {
                return Span::default();
            };
            let tail = modules::channel_path(&f, i);
            return self.at(f.index(), &[], &tail);
        }
        if site.option == "conform.leave_by" || site.option == "conform.place.invariant" {
            return pool
                .get_message_by_name(&site.element)
                .and_then(|m| {
                    if places::is_place(&m) {
                        let tail = [MESSAGE_OPTIONS, ext_number(pool, "conform.message"), 1];
                        return Some(self.at(m.parent_file().index(), m.path(), &tail));
                    }
                    let Kind::Enum(e) = m.get_field_by_name(STATE)?.kind() else {
                        return None;
                    };
                    let v = e.get_value(i)?;
                    let tail = [ENUM_VALUE_OPTIONS, ext_number(pool, "conform.state")];
                    Some(self.at(e.parent_file().index(), v.path(), &tail))
                })
                .unwrap_or_default();
        }
        let Some(m) = pool.get_message_by_name(&site.element) else {
            return Span::default();
        };
        let tail = match site.option.as_str() {
            "conform.message.invariant" => {
                vec![MESSAGE_OPTIONS, ext_number(pool, "conform.message"), 2, i]
            }
            o => {
                let field = if o.ends_with("cel_expression") { 5 } else { 3 };
                let ext = ext_number(pool, "buf.validate.message");
                vec![MESSAGE_OPTIONS, ext, field, i]
            }
        };
        self.at(m.parent_file().index(), m.path(), &tail)
    }

    fn cel(
        &mut self,
        element: &str,
        option: &str,
        index: usize,
        src: &str,
    ) -> Option<(&'a Checked, Span)> {
        let site = Site {
            element: element.to_string(),
            option: option.to_string(),
            index,
        };
        let span = self.site_span(&site);
        if self.errored.contains(&site) {
            if option != "conform.action.emit" {
                self.unsigned_reads(element, src);
            }
            return None;
        }
        match self.checked.get(&site) {
            Some(c) if c.expression == src => Some((c, span)),
            _ => {
                self.d.push(
                    Diagnostic::error(
                        "cel_unchecked",
                        span,
                        format!("`{src}` is not in model.cel.json, or was checked as other text"),
                    )
                    .hint("the files of the model do not belong together: run `conform prove` on its .proto file again"),
                );
                None
            }
        }
    }

    fn unsigned_reads(&mut self, element: &str, src: &str) {
        let mut methods = self
            .pool
            .services()
            .flat_map(|s| s.methods().collect::<Vec<_>>());
        let Some(rpc) = methods.find(|m| m.full_name() == element) else {
            return;
        };
        let names = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
        for f in rpc.input().fields().filter(|f| is_unsigned(f.kind())) {
            let read = format!("request.{}", f.name());
            if src.split(|c| !names(c)).any(|word| word == read) {
                self.unsigned(&f);
            }
        }
    }

    fn unsigned(&mut self, f: &FieldDescriptor) {
        let span = self.at(f.parent_file().index(), f.path(), &[NAME]);
        let said = |d: &Diagnostic| d.code == "unsigned_field" && d.span == span;
        if self.d.iter().any(said) {
            return;
        }
        let kind = format!("{:?}", f.kind()).to_lowercase();
        let text = format!(
            "`{}.{}` is an unsigned integer ({kind}), which rules and transitions cannot read or set",
            f.parent_message().name(),
            f.name()
        );
        self.d
            .push(Diagnostic::error("unsigned_field", span, text).hint("make it an int64"));
    }

    fn literal(
        &mut self,
        element: &str,
        option: &str,
        index: usize,
        src: &str,
    ) -> Option<(&'a checked::CheckedExpr, &'a checked::MessageLiteral, Span)> {
        let (c, span) = self.cel(element, option, index, src)?;
        let expr = &c.checked_expr;
        match expr.literal() {
            Some(literal) => Some((expr, literal, span)),
            None => {
                self.error(
                    "cel_unsupported",
                    span,
                    "checked CEL expression is not a message literal",
                );
                None
            }
        }
    }

    fn span(&self, file: usize, path: &[i32]) -> Span {
        let mut p = path;
        loop {
            if let Some(&[l, c, el, ec]) = self.locs[file].get(p) {
                return Span {
                    line: l as u32 + 1,
                    col: c as u32 + 1,
                    end_line: el as u32 + 1,
                    end_col: ec as u32 + 1,
                    start: 0,
                    end: 0,
                    file: file as u32,
                };
            }
            if p.is_empty() {
                return Span {
                    file: file as u32,
                    ..Span::default()
                };
            }
            p = &p[..p.len() - 1];
        }
    }

    fn at(&self, file: usize, path: &[i32], tail: &[i32]) -> Span {
        self.span(file, &[path, tail].concat())
    }

    fn error(&mut self, code: &'static str, span: Span, msg: impl Into<String>) {
        self.d.push(Diagnostic::error(code, span, msg));
    }

    fn ext(&self, options: &DynamicMessage, name: &str) -> Option<Value> {
        option(self.pool, options, name)
    }

    fn ext_msg<T: DeserializeOwned>(
        &mut self,
        options: &DynamicMessage,
        name: &str,
        span: Span,
    ) -> Option<T> {
        let Value::Message(m) = self.ext(options, name)? else {
            return None;
        };
        let decoded = serde_json::to_value(&m).and_then(serde_json::from_value);
        match decoded {
            Ok(t) => Some(t),
            Err(e) => {
                self.error(
                    "bad_option",
                    span,
                    format!("cannot read ({name}): {e}; is proto/conform/options.proto current?"),
                );
                None
            }
        }
    }

    fn object_message(&self, pkg: &str, name: &str) -> Option<MessageDescriptor> {
        message_named(self.pool, pkg, name).filter(|m| self.objects.contains(m.full_name()))
    }

    fn object_type(&mut self, ir: &Ir, pkg: &str, name: &str, span: Span) -> Option<usize> {
        let msg = self.object_message(pkg, name);
        let ty = msg.as_ref().and_then(|m| {
            ir.types
                .iter()
                .position(|t| t.message.as_deref() == Some(m.full_name()))
        });
        if ty.is_none() {
            self.d.push(self.no_object(pkg, name, span, ir));
        }
        ty
    }

    fn no_object(&self, pkg: &str, name: &str, span: Span, ir: &Ir) -> Diagnostic {
        if let Some(m) = message_named(self.pool, pkg, name) {
            return Diagnostic::error(
                "unknown_type",
                span,
                format!(
                    "no transition moves {}, so it is not a kind of object",
                    m.name()
                ),
            )
            .hint("add the transition that makes one");
        }
        let elsewhere = ir.types.iter().filter(|t| t.name == name);
        match elsewhere.filter_map(|t| t.message.as_deref()).next() {
            Some(full) => {
                unknown_type(name, span, ir).hint(format!("write its full name, `{full}`"))
            }
            None => unknown_type(name, span, ir),
        }
    }

    fn message_option(&self, m: &MessageDescriptor) -> MessageOpt {
        read_option(self.ext(&m.options(), "conform.message"))
    }

    fn method_option(&self, m: &MethodDescriptor) -> MethodOpt {
        read_option(self.ext(&m.options(), "conform.method"))
    }

    /// Rules on a message that is no object would be left out without a word.
    fn rules_without_an_object(&mut self) {
        let pool = self.pool;
        for m in pool.all_messages() {
            if self.objects.contains(m.full_name()) || self.message_option(&m).invariant.is_empty()
            {
                continue;
            }
            let span = self.at(m.parent_file().index(), m.path(), &[NAME]);
            let text = format!(
                "no transition moves {}, so its rule would not be checked",
                m.name()
            );
            self.d.push(
                Diagnostic::error("rule_without_object", span, text)
                    .hint("add the transition that makes one, or remove the rule"),
            );
        }
        let states: HashSet<String> = pool
            .all_messages()
            .filter(|m| self.objects.contains(m.full_name()))
            .filter_map(|m| {
                m.get_field_by_name(STATE)?
                    .kind()
                    .as_enum()
                    .map(|e| e.full_name().to_string())
            })
            .collect();
        for e in pool.all_enums().filter(|e| !states.contains(e.full_name())) {
            if !(e.values()).any(|v| self.ext(&v.options(), "conform.state").is_some()) {
                continue;
            }
            let span = self.at(e.parent_file().index(), e.path(), &[NAME]);
            let text = format!(
                "{} has a value with (conform.state), but no object has it as its `state`",
                e.name()
            );
            self.d
                .push(Diagnostic::error("rule_without_object", span, text).hint(
                "give it to the `state` field of a message that a transition moves, or remove the option",
            ));
        }
    }

    fn model(&mut self) -> Option<Ir> {
        let pool = self.pool;
        let services: Vec<_> = pool.services().filter(is_command_service).collect();
        let Some(service) = services.first() else {
            self.error(
                "no_command_service",
                Span::default(),
                "no rpc has option (conform.method), so the files hold no model",
            );
            return None;
        };
        let first = self.at(service.parent_file().index(), service.path(), &[NAME]);
        // `protoc` puts a file after the ones it imports, so the last one is the model's own.
        let root = pool.files().last().map(|f| f.package_name().to_string());
        let mut ir = Ir {
            domain: root.unwrap_or_default(),
            span: first,
            types: vec![],
            relations: vec![],
            actions: vec![],
            invariants: vec![],
            model_invariants: vec![],
            modules: vec![],
            channels: vec![],
            places: vec![],
        };
        let mut objects = vec![];
        for m in pool.all_messages() {
            self.object(&m, &mut ir, &mut objects);
        }
        self.rules_without_an_object();
        self.references(&objects, &mut ir);
        self.vector_places(&mut ir);
        let places = self.places(&ir);
        let composites = self.composites(&services);
        let mut action_of = HashMap::new();
        for method in services.iter().flat_map(|s| s.methods()) {
            // The rpcs of a composite are no steps, except those with arcs of their own.
            if composites.contains(method.parent_file().package_name())
                && (self.method_option(&method).action.is_none())
            {
                continue;
            }
            let n = ir.actions.len();
            self.action(&method, &places, &mut ir);
            if ir.actions.len() > n {
                action_of.insert(method.full_name().to_string(), n);
            }
        }
        self.activities(&ir);
        self.modules(&services, &composites, &objects, &action_of, &mut ir);
        let mut names = BTreeMap::new();
        for o in &objects {
            self.invariants(o, &mut names, &mut ir);
        }
        self.deadlines(&objects, &mut ir);
        self.place_invariants(&mut names, &mut ir);
        self.check_timeout_actions(&ir);
        self.check_terminal_states(&ir);
        Some(ir)
    }

    /// The packages that are composites (their rpcs are not actions): those whose command service
    /// has a forwarding rpc, those with a step that moves objects of other packages, and those with no action
    /// that wire a channel or republish an output.
    fn composites(&self, services: &[prost_reflect::ServiceDescriptor]) -> HashSet<String> {
        let mut composites = HashSet::new();
        for m in services.iter().flat_map(|s| s.methods()) {
            if !self.method_option(&m).forward.is_empty() {
                composites.insert(m.parent_file().package_name().to_string());
            }
            let own = m.parent_file().package_name().to_string();
            if self.moved(&m).iter().any(|o| o.package_name() != own) {
                composites.insert(own);
            }
        }
        let steps =
            |s: &&prost_reflect::ServiceDescriptor| s.methods().any(|m| step_option(&m).is_some());
        let leaves: HashSet<String> = (services.iter().filter(steps))
            .map(|s| s.package_name().to_string())
            .collect();
        let wiring = self
            .pool
            .files()
            .filter(|f| self.ext(&f.options(), "conform.file").is_some())
            .map(|f| f.package_name().to_string());
        let republishing = self
            .pool
            .all_messages()
            .filter(|m| !self.message_option(m).from.is_empty())
            .map(|m| m.package_name().to_string());
        composites.extend(
            wiring
                .chain(republishing)
                .filter(|package| !leaves.contains(package)),
        );
        composites
    }

    fn object(&mut self, m: &MessageDescriptor, ir: &mut Ir, objects: &mut Vec<Object>) {
        let f = m.parent_file().index();
        if !self.objects.contains(m.full_name()) {
            return;
        }
        let span = self.at(f, m.path(), &[NAME]);
        if let Some(prev) = ir.type_index(m.name()) {
            self.d.push(
                Diagnostic::error(
                    "duplicate_name",
                    span,
                    format!("type `{}` is declared twice", m.name()),
                )
                .related("first declared here", ir.types[prev].span)
                .hint("rename one of the object messages"),
            );
            return;
        }
        for f in m.fields().filter(|f| is_unsigned(f.kind())) {
            self.unsigned(&f);
        }
        let scales = self.scales(m, m.name());
        let mut ty = TypeIr {
            name: m.name().to_string(),
            span,
            states: vec![],
            terminal: vec![],
            attrs: self.fields[m.full_name()]
                .iter()
                .filter(|f| time_kind_of(m, f).is_none())
                .map(|f| AttrIr {
                    name: f.clone(),
                    scale: scales.get(f).copied().unwrap_or(0),
                    boolean: is_bool(m, f),
                    reference: None,
                    span,
                })
                .collect(),
            times: time_irs(m, &self.fields[m.full_name()], span),
            message: Some(m.full_name().to_string()),
            terminal_spans: vec![],
        };
        let state = m.get_field_by_name(STATE);
        if let Some(field) = &state {
            self.states(m, field, &mut ty);
        }
        if ty.states.is_empty() {
            self.d.push(
                Diagnostic::error(
                    "no_states",
                    span,
                    format!("{} declares no states", m.name()),
                )
                .hint("give it an enum field named `state`; value 0 is not a state"),
            );
        }
        objects.push(Object {
            m: m.clone(),
            ty: ir.types.len(),
            state,
        });
        ir.types.push(ty);
    }

    /// Every field of an object the model creates, its lifecycle aside, is set by an arc. An object
    /// nothing here creates keeps what another model or a migration gave it.
    fn unset_fields(&mut self, ir: &Ir) {
        let set: HashSet<(usize, &str)> = ir
            .actions
            .iter()
            .flat_map(|a| {
                (a.updates.iter().chain(&a.time_updates))
                    .map(|u| (a.arc_variables[u.arc_variable].ty, u.attribute.as_str()))
            })
            .collect();
        // A modelled attribute that a creation leaves out is `attribute_uninitialized` already.
        let created: HashSet<usize> = ir
            .actions
            .iter()
            .flat_map(|a| a.arc_variables.iter().filter(|r| r.created).map(|r| r.ty))
            .collect();
        for m in self.pool.all_messages() {
            if !self.objects.contains(m.full_name()) {
                continue;
            }
            let Some(ty) = ir.type_index(m.name()).filter(|ty| created.contains(ty)) else {
                continue;
            };
            for f in m.fields() {
                let reported = ir.types[ty].attrs.iter().any(|a| a.name == f.name())
                    || ir.types[ty].times.iter().any(|t| t.name == f.name());
                if f.name() == STATE || reported || set.contains(&(ty, f.name())) {
                    continue;
                }
                let span = self.at(f.parent_file().index(), f.path(), &[NAME]);
                let text = format!(
                    "no action sets `{}.{}`, so it would always be empty: remove it, and keep such data in the service's own database",
                    m.name(),
                    f.name()
                );
                self.error("unset_field", span, text);
            }
        }
    }

    fn field_reference(&mut self, f: &FieldDescriptor, ir: &Ir) -> Option<Option<usize>> {
        let name = reference_name(self.pool, f)?;
        let span = self.at(
            f.parent_file().index(),
            f.path(),
            &[FIELD_OPTIONS, ext_number(self.pool, "conform.field")],
        );
        if f.kind() != Kind::String || f.is_list() || f.is_map() {
            let msg = format!(
                "a reference is on `{}`, which is not a string field",
                f.name()
            );
            self.error("bad_option", span, msg);
            return Some(None);
        }
        Some(self.object_type(ir, f.parent_message().package_name(), &name, span))
    }

    fn references(&mut self, objects: &[Object], ir: &mut Ir) {
        for o in objects {
            for ai in 0..ir.types[o.ty].attrs.len() {
                let name = ir.types[o.ty].attrs[ai].name.clone();
                let Some(f) = o.m.get_field_by_name(&name) else {
                    continue;
                };
                if let Some(target) = self.field_reference(&f, ir) {
                    ir.types[o.ty].attrs[ai].reference = target;
                }
            }
        }
    }

    fn scales(&mut self, m: &MessageDescriptor, owner: &str) -> BTreeMap<String, u8> {
        let mut scales = BTreeMap::new();
        for field in m.fields() {
            let Some(n) = decimal(self.pool, &field) else {
                continue;
            };
            let span = self.at(
                field.parent_file().index(),
                field.path(),
                &[FIELD_OPTIONS, ext_number(self.pool, "conform.field")],
            );
            let max = conform_core::contracts::MAX_SCALE;
            if n > u32::from(max) {
                self.error(
                    "bad_option",
                    span,
                    format!("`decimal` is {n}, and {max} is the most"),
                );
            } else if !is_integer(field.kind())
                || !self.fields[m.full_name()].iter().any(|f| f == field.name())
            {
                let name_span = self.at(field.parent_file().index(), field.path(), &[NAME]);
                self.d.push(
                    Diagnostic::error(
                        "unknown_field",
                        name_span,
                        format!(
                            "`{}` cannot carry a scale on {owner}: it has to be an integer field of protobuf message {}",
                            field.name(),
                            m.full_name()
                        ),
                    )
                    .hint("only signed integer fields (int32, int64, sint32, ...) can hold a fixed-point decimal"),
                );
            } else {
                scales.insert(field.name().to_string(), n as u8);
            }
        }
        scales
    }

    fn states(&mut self, m: &MessageDescriptor, field: &FieldDescriptor, ty: &mut TypeIr) {
        let f = m.parent_file().index();
        let field_span = self.at(f, field.path(), &[NAME]);
        let Kind::Enum(e) = field.kind() else {
            self.error(
                "bad_option",
                field_span,
                format!("state field `{}` must be an enum", field.name()),
            );
            return;
        };
        if field.is_list() {
            self.error(
                "bad_option",
                field_span,
                format!("state field `{}` must not be repeated", field.name()),
            );
            return;
        }
        let ef = e.parent_file().index();
        let prefix = format!("{}_", screaming_snake(e.name()));
        // The names of an enum inside the message stand by themselves.
        let nested = e.parent_message().as_ref() == Some(m);
        for v in e.values().filter(|v| v.number() != 0) {
            let span = self.at(ef, v.path(), &[NAME]);
            let bare = nested.then(|| v.name());
            let Some(rest) = v.name().strip_prefix(&prefix).or(bare) else {
                self.error(
                    "bad_option",
                    span,
                    format!("state value `{}` does not start with `{prefix}`", v.name()),
                );
                continue;
            };
            let state = ty.states.len();
            let opt = self
                .ext_msg::<ValueOpt>(&v.options(), "conform.state", span)
                .unwrap_or_default();
            if opt.terminal {
                ty.terminal.push(state);
                ty.terminal_spans.push(span);
            }
            ty.states.push(StateIr {
                name: rest.to_lowercase(),
                span,
                leave_by: None,
                on_leave_by: vec![],
                place: None,
            });
        }
    }

    fn places(&mut self, ir: &Ir) -> BTreeSet<String> {
        let mut places: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for (ti, t) in ir.types.iter().enumerate() {
            let alone = t
                .states
                .iter()
                .enumerate()
                .filter(|(_, s)| s.place.is_none());
            for (si, s) in alone {
                let id = place_id(&t.name, &s.name);
                if let Some(&(pt, ps)) = places.get(&id) {
                    self.d.push(
                        Diagnostic::error(
                            "place_id_collision",
                            s.span,
                            format!(
                                "state {}.{} and {}.{} both map to place id `{id}`",
                                t.name, s.name, ir.types[pt].name, ir.types[pt].states[ps].name
                            ),
                        )
                        .hint("rename one of the states"),
                    );
                } else {
                    places.insert(id, (ti, si));
                }
            }
        }
        let mut ids: BTreeSet<String> = places.into_keys().collect();
        for p in &ir.places {
            if !ids.insert(p.name.clone()) {
                let text = format!("two places have the id `{}`", p.name);
                self.d
                    .push(Diagnostic::error("place_id_collision", p.span, text).hint("rename one"));
            }
        }
        ids
    }

    /// `(conform.message).invariant` and `(buf.validate.message).cel` rules of an object. A protovalidate
    /// `oneof` rule is ignored when it names no integer field and not the states field (the net
    /// never sees those fields), and rejected otherwise. A comparison of the object's own
    /// attributes is enforced on every firing; any other rule is a model invariant (verified).
    fn invariants(&mut self, o: &Object, names: &mut BTreeMap<String, Span>, ir: &mut Ir) {
        let m = &o.m;
        let f = m.parent_file().index();
        let mut rules: Vec<(&str, Rule)> = vec![];
        let own_rules = self.message_option(m).invariant;
        let several = own_rules.len() > 1;
        for (i, expression) in own_rules.into_iter().enumerate() {
            let id = match several {
                true => format!("{}_{}", m.name(), i + 1),
                false => m.name().to_string(),
            };
            rules.push(("conform.message.invariant", Rule { id, expression }));
        }
        let span = self.at(
            f,
            m.path(),
            &[
                MESSAGE_OPTIONS,
                ext_number(self.pool, "buf.validate.message"),
            ],
        );
        let pv: MessageRules = self
            .ext_msg(&m.options(), "buf.validate.message", span)
            .unwrap_or_default();
        rules.extend(pv.cel.into_iter().map(|r| ("buf.validate.message.cel", r)));
        if !pv.cel_expression.is_empty() {
            self.d.push(
                Diagnostic::error(
                    "bad_option",
                    span,
                    format!(
                        "a (buf.validate.message).cel_expression rule of {} has no id to name its invariant",
                        m.name()
                    ),
                )
                .hint("write it as (buf.validate.message).cel = { id: \"...\" expression: \"...\" }"),
            );
        }
        for one in &pv.oneof {
            let read = one.fields.iter().find(|n| {
                m.get_field_by_name(n).is_some_and(|x| {
                    o.state.as_ref() == Some(&x)
                        || (!x.is_list() && (x.kind() == Kind::Bool || is_integer(x.kind())))
                })
            });
            if let Some(n) = read {
                self.error(
                    "not_supported",
                    span,
                    format!(
                        "(buf.validate.message).oneof of {} constrains `{n}`, which the net reads but does not hold to the rule",
                        m.name()
                    ),
                );
            }
        }
        let mut index: HashMap<&str, usize> = HashMap::new();
        for (option, r) in rules {
            let i = index.entry(option).or_default();
            let at = *i;
            *i += 1;
            let Some((c, span)) = self.cel(m.full_name(), option, at, &r.expression) else {
                continue;
            };
            if r.id.is_empty() {
                let msg = format!("an invariant of {} needs an `id`", m.name());
                self.error("bad_option", span, msg);
                continue;
            }
            if let Some(&prev) = names.get(&r.id) {
                self.d.push(
                    Diagnostic::error(
                        "duplicate_name",
                        span,
                        format!("invariant `{}` is declared twice", r.id),
                    )
                    .related("first declared here", prev),
                );
                continue;
            }
            names.insert(r.id.clone(), span);
            let scope = Scope {
                vars: vec![("this".to_string(), 0, o.ty)],
                ..Scope::new(ir)
            };
            let mut t = Tr::new(self.pool, &c.checked_expr, span, scope);
            let formula = t.formula(t.root());
            self.d.append(&mut t.d);
            match formula {
                Some(Formula::Cmp { left, op, right }) if option != "conform.message.invariant" => {
                    ir.invariants.push(InvariantIr {
                        name: r.id,
                        ty: o.ty,
                        left: own(left),
                        op,
                        right: own(right),
                        span,
                    })
                }
                Some(formula) => ir.model_invariants.push(ModelInvariantIr {
                    name: r.id,
                    module: None,
                    ty: o.ty,
                    formula,
                    span,
                }),
                None => {}
            }
        }
    }

    /// The deadline that a state or a place has.
    fn deadline(&self, options: &DynamicMessage) -> (String, Vec<String>) {
        let option = match self.ext(options, "conform.state") {
            None => self
                .ext(options, "conform.message")
                .and_then(|m| Some(m.as_message()?.get_field_by_name("place")?.into_owned())),
            state => state,
        };
        let opt: DeadlineOpt = read_option(option);
        (opt.leave_by, opt.on_leave_by)
    }

    fn deadlines(&mut self, objects: &[Object], ir: &mut Ir) {
        for o in objects {
            let Some(Kind::Enum(e)) = o.state.as_ref().map(|f| f.kind()) else {
                continue;
            };
            for (si, v) in e.values().filter(|v| v.number() != 0).enumerate() {
                let (leave_by, steps) = self.deadline(&v.options());
                let span = self.at(e.parent_file().index(), v.path(), &[ENUM_VALUE_OPTIONS]);
                let what = format!("state `{}`", v.name());
                if si >= ir.types[o.ty].states.len() || leave_by.is_empty() && steps.is_empty() {
                    continue;
                }
                if ir.types[o.ty].terminal.contains(&si) {
                    let text = format!("{what} is terminal, so no object leaves it");
                    self.error("bad_option", span, text);
                    continue;
                }
                let this = vec![("this".to_string(), 0, o.ty)];
                let site = (o.m.full_name(), v.number() as usize);
                let pkg = o.m.package_name();
                self.timed(&what, span, site, pkg, (leave_by, steps), this, |_| si, ir);
            }
        }
        for p in 0..ir.places.len() {
            let place = ir.places[p].clone();
            let Some(m) = self.place_message(&place.package, &place.name) else {
                continue;
            };
            let deadline = self.deadline(&m.options());
            if deadline.0.is_empty() && deadline.1.is_empty() {
                continue;
            }
            if place.correlation {
                self.error(
                    "bad_place",
                    place.span,
                    format!(
                        "correlation place `{}` cannot have `leave_by` or `on_leave_by`",
                        place.name
                    ),
                );
                continue;
            }
            let what = format!("place `{}`", place.name);
            let names = place.variables.iter().cloned().zip(place.types.iter());
            let vars = names.enumerate().map(|(i, (n, &t))| (n, i, t)).collect();
            let states: Vec<usize> = (ir.types.iter())
                .map(|t| t.states.iter().position(|s| s.place == Some(p)))
                .map(Option::unwrap_or_default)
                .collect();
            let site = (m.full_name(), 0);
            let state = |ty: usize| states[ty];
            self.timed(
                &what,
                place.span,
                site,
                &place.package,
                deadline,
                vars,
                state,
                ir,
            );
        }
    }

    /// Gives the state that `state` names, of the object that the time reads, its deadline.
    #[allow(clippy::too_many_arguments)]
    fn timed(
        &mut self,
        what: &str,
        span: Span,
        site: (&str, usize),
        pkg: &str,
        (leave_by, steps): (String, Vec<String>),
        vars: Vec<(String, usize, usize)>,
        state: impl Fn(usize) -> usize,
        ir: &mut Ir,
    ) {
        if leave_by.is_empty() {
            let text = format!("{what} has `on_leave_by` without `leave_by`");
            self.error("bad_option", span, text);
            return;
        }
        let Some((c, at)) = self.cel(site.0, "conform.leave_by", site.1, &leave_by) else {
            return;
        };
        let scope = Scope {
            vars: vars.clone(),
            ..Scope::new(ir)
        };
        let mut t = Tr::new(self.pool, &c.checked_expr, at, scope);
        let found = t.own_value(t.root());
        self.d.append(&mut t.d);
        let Some((var, leave_by)) = found else { return };
        let ty = vars[var].2;
        if vars.iter().filter(|v| v.2 == ty).count() > 1 {
            let name = &ir.types[ty].name;
            let text = format!("{what} has a deadline from one {name} and holds more than one");
            self.error("bad_option", span, text);
            return;
        }
        let si = state(ty);
        ir.types[ty].states[si].leave_by = Some(leave_by);
        let actions = ir.modules.iter().filter(|m| m.package == pkg);
        let actions: Vec<usize> = actions.flat_map(|m| m.actions.clone()).collect();
        for step in steps {
            let named = |&&ai: &&usize| ir.actions[ai].name == step;
            let Some(&ai) = actions.iter().find(named) else {
                let text = format!("`on_leave_by` of {what} names `{step}`, which is not an action of package `{pkg}`");
                self.error("unknown_rpc", span, text);
                continue;
            };
            if ir.types[ty].states[si].on_leave_by.contains(&ai) {
                let text = format!("`on_leave_by` of {what} lists `{step}` twice");
                self.error("duplicate_name", span, text);
                continue;
            }
            // The clock knows the ids in the token that has to leave, and no others.
            let a = &ir.actions[ai];
            let mut token = a.arc_variables.iter().map(|r| r.ty).collect::<Vec<_>>();
            let mut wanted: Vec<usize> = vars.iter().map(|v| v.2).collect();
            token.sort();
            wanted.sort();
            let r = a
                .arc_variables
                .iter()
                .find(|r| !r.created && r.ty == ty && r.inputs.contains(&si));
            let Some(r) =
                r.filter(|_| token == wanted && a.arc_variables.iter().all(|v| v.max == 1))
            else {
                let text = format!(
                    "`{step}` in `on_leave_by` of {what} has to take what is in it, and nothing else that the clock does not know"
                );
                self.error("bad_option", span, text);
                continue;
            };
            if r.output.unwrap_or(si) == si && a.time_updates.is_empty() {
                let text = format!(
                    "`{step}` in `on_leave_by` of {what} stays there without setting a time, so it would fire forever at the same deadline"
                );
                self.error("bad_option", span, text);
                continue;
            }
            ir.types[ty].states[si].on_leave_by.push(ai);
        }
    }

    /// Every input state of a timeout action must list that action in `on_leave_by`, so that an
    /// action cannot be half-caller, half-timeout.
    fn check_timeout_actions(&mut self, ir: &Ir) {
        for (ai, a) in ir.actions.iter().enumerate() {
            let Some(r) = ir.due_variable(ai) else {
                continue;
            };
            if a.spontaneous {
                let text = format!(
                    "action `{}` is spontaneous and also in `on_leave_by`",
                    a.name
                );
                self.error("bad_option", a.span, text);
            }
            let r = &a.arc_variables[r];
            let states = r.inputs.iter().map(|&s| &ir.types[r.ty].states[s]);
            for s in states.filter(|s| !s.on_leave_by.contains(&ai)) {
                let text = format!(
                    "timeout action `{}` takes from `{}`, which does not list it in `on_leave_by`; a transition belongs to a caller or to the clock",
                    a.name, s.name
                );
                self.error("bad_option", a.span, text);
            }
        }
    }

    fn check_terminal_states(&mut self, ir: &Ir) {
        for a in &ir.actions {
            for r in &a.arc_variables {
                let Some(to) = r.output else {
                    continue;
                };
                let ty = &ir.types[r.ty];
                for &from in &r.inputs {
                    if !r.leaves_terminal(ty, from) {
                        continue;
                    }
                    let (from, to) = (&ty.states[from].name, &ty.states[to].name);
                    self.d.push(
                        Diagnostic::error(
                            "leaves_terminal",
                            r.span,
                            format!(
                                "action `{}` moves `{}` ({}) out of terminal state `{from}` to `{to}`",
                                a.name, r.name, ty.name
                            ),
                        )
                        .hint(format!(
                            "take `{from}` out of `input`, or remove `terminal` from the state"
                        )),
                    );
                }
            }
        }
    }

    fn action(&mut self, method: &MethodDescriptor, places: &BTreeSet<String>, ir: &mut Ir) {
        let pool = self.pool;
        let f = method.parent_file().index();
        let name = format!("{}.{}", method.parent_service().name(), method.name());
        let span = self.at(f, method.path(), &[NAME]);
        let opt_span = self.at(f, method.path(), &action_path(pool));
        let opt = self
            .ext_msg::<MethodOpt>(&method.options(), "conform.method", opt_span)
            .and_then(|m| m.action);
        let Some(opt) = opt else {
            let text = format!(
                "rpc {} of the command service has no (conform.method).action",
                method.name()
            );
            self.d.push(Diagnostic::error("rpc_without_action", span, text).hint(
                "add `option (conform.method).action = { input: ... output: ... };`, or move the rpc to another service",
            ));
            return;
        };
        let (input, output) = (method.input(), method.output());
        if input == output {
            self.error(
                "bad_arc",
                span,
                format!(
                    "rpc {} uses {} as both request and response; give each its own message",
                    method.name(),
                    input.name()
                ),
            );
            return;
        }
        if places.contains(&name) {
            self.d.push(
                Diagnostic::error(
                    "id_collision",
                    span,
                    format!("action `{name}` collides with a place id"),
                )
                .hint("rename the rpc"),
            );
        }
        let mut a = ActionIr {
            name,
            activity: if opt.activity.is_empty() {
                method.name().to_string()
            } else {
                opt.activity.clone()
            },
            span,
            arc_variables: vec![],
            ops: vec![],
            requires: vec![],
            params: vec![],
            time_params: vec![],
            request: Some(input.full_name().to_string()),
            result: Some(output.full_name().to_string()),
            guards: vec![],
            updates: vec![],
            time_updates: vec![],
            emits: vec![],
            spontaneous: opt.spontaneous,
            vectors: vec![],
        };
        let Some((arcs, vectors)) = self.places_to_arcs(method, &opt, ir, opt_span) else {
            return;
        };
        a.arc_variables = arcs;
        if a.arc_variables.is_empty() {
            let text = format!("action {} takes and makes no objects", a.name);
            self.d.push(
                Diagnostic::error("no_arc_variables", span, text)
                    .hint("add an `input` or an `output`"),
            );
        }
        for (input, place, names) in vectors {
            let at = |n: &String| a.arc_variables.iter().position(|r| &r.name == n);
            if let Some(variables) = names.iter().map(at).collect() {
                a.vectors.push(VectorArcIr {
                    input,
                    place,
                    variables,
                });
            }
        }
        let created = a.arc_variables.iter().filter(|r| r.created);
        let filled = created.map(|r| r.field.clone()).collect();
        self.unfilled_response(method, &filled);
        let scales = self.scales(&input, &a.name);
        a.time_params = time_irs(&input, &self.fields[input.full_name()], span);
        for f in self.fields[input.full_name()]
            .iter()
            .filter(|f| time_kind_of(&input, f).is_none())
        {
            if a.params.iter().any(|p| &p.name == f) || a.arc_variables.iter().any(|r| &r.name == f)
            {
                self.d.push(
                    Diagnostic::error(
                        "duplicate_name",
                        span,
                        format!(
                            "`{f}` is already an arc variable or data parameter of action {}",
                            a.name
                        ),
                    )
                    .hint("data parameters share the namespace of arc variables; rename the field or the arc variable"),
                );
                continue;
            }
            let reference = match input
                .get_field_by_name(f)
                .and_then(|x| self.field_reference(&x, ir))
            {
                Some(None) => continue, // reported
                Some(t) => t,
                None => None,
            };
            a.params.push(ParamIr {
                name: f.clone(),
                scale: scales.get(f).copied().unwrap_or(0),
                boolean: is_bool(&input, f),
                reference,
                span,
            });
        }
        self.selects(method, &opt.select, &mut a, ir);
        self.sets(method, &opt.set, &mut a, ir);
        self.cel_action(method, &opt, &mut a, ir);
        self.emits(method, &opt, &mut a, ir);
        ir.actions.push(a);
    }

    fn selects(
        &mut self,
        method: &MethodDescriptor,
        selects: &[SelectOpt],
        a: &mut ActionIr,
        ir: &Ir,
    ) {
        for (i, sel) in selects.iter().enumerate() {
            if sel.where_.is_empty() {
                continue;
            }
            let Some(ri) = a.arc_variables.iter().position(|r| r.name == sel.var) else {
                continue;
            };
            let Some((c, span)) =
                self.cel(method.full_name(), "conform.action.select", i, &sel.where_)
            else {
                continue;
            };
            let scope = Scope {
                arc_variables: &a.arc_variables,
                params: &a.params,
                time_params: &a.time_params,
                request: a.request.as_deref().unwrap_or_default(),
                ..Scope::new(ir)
            };
            let mut t = Tr::new(self.pool, &c.checked_expr, span, scope);
            let filter = t.select_filter(&sel.var);
            self.d.append(&mut t.d);
            if let (Some(f), Some(s)) = (filter, a.arc_variables[ri].select.as_mut()) {
                s.filter = Some(f);
            }
        }
    }

    /// Activity names are how the log tells actions apart, so two actions may not share one.
    fn activities(&mut self, ir: &Ir) {
        let mut seen: HashMap<&str, &ActionIr> = HashMap::new();
        for a in &ir.actions {
            if let Some(first) = seen.insert(&a.activity, a) {
                self.d.push(
                    Diagnostic::error(
                        "duplicate_name",
                        a.span,
                        format!(
                            "actions {} and {} have the same activity name `{}`",
                            first.name, a.name, a.activity
                        ),
                    )
                    .related("first action", first.span)
                    .hint("set `activity` in one of them"),
                );
            }
        }
    }

    /// Guards of an action. The `&&` operands of a guard compare data, or a state, which narrows the places that the
    /// object is taken from.
    fn cel_action(
        &mut self,
        method: &MethodDescriptor,
        opt: &ActionOpt,
        a: &mut ActionIr,
        ir: &Ir,
    ) {
        let pool = self.pool;
        let vars: Vec<_> = a
            .arc_variables
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.created)
            .map(|(ri, r)| (r.name.clone(), ri, r.ty))
            .collect();
        for (i, g) in opt.guard.iter().enumerate() {
            let Some((c, span)) = self.cel(method.full_name(), "conform.action.guard", i, g) else {
                continue;
            };
            let scope = Scope {
                arc_variables: &a.arc_variables,
                params: &a.params,
                request: a.request.as_deref().unwrap_or_default(),
                vars: vars.clone(),
                ..Scope::new(ir)
            };
            let mut t = Tr::new(pool, &c.checked_expr, span, scope);
            let mut parts = vec![];
            t.conjuncts(t.root(), &mut parts);
            let mut states = vec![];
            for p in parts {
                match t.guard(p) {
                    Some(g) => a.guards.extend(g),
                    None => {
                        let formula = t.formula(p);
                        let state = formula.as_ref().map(state_check);
                        if state == Some(None) {
                            t.unsupported("this condition of a guard");
                        }
                        states.extend(state.flatten());
                    }
                }
            }
            self.d.append(&mut t.d);
            for (ri, si, holds) in states {
                let r = &mut a.arc_variables[ri];
                r.inputs.retain(|&x| (x == si) == holds);
                if r.inputs.is_empty() {
                    let ty = &ir.types[r.ty];
                    self.d.push(
                        Diagnostic::error(
                            "bad_guard",
                            span,
                            format!(
                                "arc variable `{}` is never taken {} state `{}`, so action {} never fires",
                                r.name,
                                if holds { "from" } else { "from a state other than" },
                                ty.states[si].name,
                                a.name
                            ),
                        )
                        .hint("a state guard narrows the states in `input`; write the state there"),
                    );
                }
            }
        }
    }

    /// The new values of fields.
    fn sets(&mut self, method: &MethodDescriptor, sets: &[SetOpt], a: &mut ActionIr, ir: &Ir) {
        for (i, set) in sets.iter().enumerate() {
            let site = Site {
                element: method.full_name().to_string(),
                option: "conform.action.set".into(),
                index: i,
            };
            let span = self.site_span(&site);
            let parts = set.field.split_once('.');
            let known = parts.and_then(|(var, name)| {
                let ri = a.arc_variables.iter().position(|r| r.name == var)?;
                Some((ri, name))
            });
            let Some((ri, name)) = known else {
                let text = format!("`{}` is not a field of an object of {}", set.field, a.name);
                self.d.push(Diagnostic::error("bad_set", span, text).hint(
                    "write the name of the object in the action and its field: \"job.tries\"",
                ));
                continue;
            };
            let ty = &ir.types[a.arc_variables[ri].ty];
            if name == STATE {
                let text = "`output` says the state of an object after the action, not `set`";
                self.error("bad_set", span, text);
                continue;
            }
            if !ty.has_attr(name) {
                self.d.push(unknown_field(name, ty, span));
                continue;
            }
            let mut before = a.updates.iter().chain(&a.time_updates);
            if before.any(|u| u.arc_variable == ri && u.attribute == name) {
                self.error("bad_set", span, format!("`{}` is set twice", set.field));
                continue;
            }
            let Some((c, span)) = self.cel(method.full_name(), "conform.action.set", i, &set.to)
            else {
                continue;
            };
            let scope = Scope {
                arc_variables: &a.arc_variables,
                params: &a.params,
                time_params: &a.time_params,
                request: a.request.as_deref().unwrap_or_default(),
                ..Scope::new(ir)
            };
            let mut t = Tr::new(self.pool, &c.checked_expr, span, scope);
            let root = t.root();
            let update = self.update(&mut t, a, ri, name, root, span, ir);
            self.d.append(&mut t.d);
            match update {
                Some((true, update)) => a.time_updates.push(update),
                Some((false, update)) => a.updates.push(update),
                None => {}
            }
        }
    }

    /// The new value `expr` of a field of the arc variable `ri`, and whether it is a time.
    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        t: &mut Tr,
        a: &ActionIr,
        ri: usize,
        name: &str,
        expr: &checked::Expr,
        span: Span,
        ir: &Ir,
    ) -> Option<(bool, UpdateIr)> {
        let var = &a.arc_variables[ri].name;
        let ty = &ir.types[a.arc_variables[ri].ty];
        let time = ty.times.iter().any(|x| x.name == name);
        let decl = ty.attrs.iter().find(|x| x.name == name);
        if decl.is_none() && !time {
            self.error(
                "cel_type",
                span,
                format!("`{name}` is not a modelled attribute of {}", ty.name),
            );
            return None;
        }
        let (scale, reference) = decl.map_or((0, None), |d| (d.scale, d.reference));
        let (op, value) = if let Some(target) = reference {
            let field = expr.request_field().filter(|f| {
                a.params
                    .iter()
                    .any(|p| p.name == *f && p.reference == Some(target))
            });
            // A field with the id of an object of the step stands for that object, also for one that the step creates.
            let named = expr.request_field().and_then(|f| {
                a.arc_variables
                    .iter()
                    .find(|r| r.field == f && (!r.created || r.supplied_by.is_some()))
            });
            let own = t.own_id(expr).or(named).filter(|of| of.ty == target);
            let operand = if let Some(of) = own {
                Operand::Id {
                    arc_variable: of.name.clone(),
                }
            } else if let Some(field) = field {
                Operand::Param {
                    name: field.to_string(),
                }
            } else {
                self.error("cel_type", span, format!(
                    "`{var}.{name}` is a reference to {}: set it to the id of one that the action moves, or from a request field with (conform.field).reference = \"{}\"",
                    ir.types[target].name, ir.types[target].name
                ));
                return None;
            };
            let terms = vec![Term {
                negative: false,
                operand,
            }];
            (UpdateOp::Set, Expr { terms })
        } else {
            t.update(expr, var, name, scale)?
        };
        Some((
            time,
            UpdateIr {
                arc_variable: ri,
                attribute: name.to_string(),
                op,
                value,
                span,
            },
        ))
    }

    /// Conform answers a call itself, and knows only the ids of the objects that the step created.
    fn unfilled_response(&mut self, method: &MethodDescriptor, filled: &BTreeSet<String>) {
        let output = method.output();
        for field in output.fields().filter(|f| !filled.contains(f.name())) {
            let span = self.at(output.parent_file().index(), field.path(), &[NAME]);
            self.d.push(
                Diagnostic::error(
                    "unfilled_response",
                    span,
                    format!(
                        "Conform cannot fill `{}` in the answer to {}: the transition makes no object with its id there",
                        field.name(),
                        method.name()
                    ),
                )
                .hint("remove the field: an answer holds only the ids of created objects, and other data belongs to your own service"),
            );
        }
    }
}

fn state_check(f: &Formula) -> Option<(usize, usize, bool)> {
    match f {
        Formula::InState { var, state, .. } => Some((*var, *state, true)),
        Formula::Not(inner) => match **inner {
            Formula::InState { var, state, .. } => Some((var, state, false)),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn own(terms: Vec<FTerm>) -> Expr {
    Expr {
        terms: terms
            .into_iter()
            .map(|t| Term {
                negative: t.negative,
                operand: match t.operand {
                    FOperand::Const(value) => Operand::Const { value },
                    FOperand::Attr { attribute, .. } => Operand::Own { attribute },
                },
            })
            .collect(),
    }
}

fn is_bool(m: &MessageDescriptor, field: &str) -> bool {
    m.get_field_by_name(field)
        .is_some_and(|f| f.kind() == Kind::Bool)
}

fn time_kind_of(m: &MessageDescriptor, field: &str) -> Option<TimeKind> {
    m.get_field_by_name(field)
        .and_then(|f| crate::time_kind(&f))
}

fn time_irs(m: &MessageDescriptor, fields: &[String], span: Span) -> Vec<TimeIr> {
    fields
        .iter()
        .filter_map(|f| {
            Some(TimeIr {
                name: f.clone(),
                kind: time_kind_of(m, f)?,
                span,
            })
        })
        .collect()
}

fn is_unsigned(k: Kind) -> bool {
    matches!(
        k,
        Kind::Uint32 | Kind::Uint64 | Kind::Fixed32 | Kind::Fixed64
    )
}

fn ext_number(pool: &DescriptorPool, name: &str) -> i32 {
    pool.get_extension_by_name(name)
        .map_or(0, |e| e.number() as i32)
}

/// The enum field of an object that holds its state.
const STATE: &str = "state";

fn message_named(pool: &DescriptorPool, pkg: &str, name: &str) -> Option<MessageDescriptor> {
    pool.get_message_by_name(&format!("{pkg}.{name}"))
        .or_else(|| pool.get_message_by_name(name))
}

fn option(pool: &DescriptorPool, options: &DynamicMessage, name: &str) -> Option<Value> {
    let ext = pool.get_extension_by_name(name)?;
    // The options for a message and for a state have the same number, and `has_extension` goes by the number.
    let here = ext.containing_message().full_name() == options.descriptor().full_name();
    (here && options.has_extension(&ext)).then(|| options.get_extension(&ext).into_owned())
}

/// A message is an object if a step moves it or a field refers to it.
fn object_messages(pool: &DescriptorPool) -> HashSet<String> {
    let mut objects = HashSet::new();
    for field in pool
        .all_messages()
        .flat_map(|m| m.fields().collect::<Vec<_>>())
    {
        let package = field.parent_message().package_name().to_string();
        let object = reference_name(pool, &field).and_then(|to| message_named(pool, &package, &to));
        objects.extend(object.map(|m| m.full_name().to_string()));
    }
    for method in pool
        .services()
        .flat_map(|s| s.methods().collect::<Vec<_>>())
    {
        let Some(action) = step_option(&method) else {
            continue;
        };
        for place in action_places(&action) {
            if let Some((object, _)) = place.rsplit_once('.') {
                let package = method.input().package_name().to_string();
                let object = message_named(pool, &package, object);
                objects.extend(object.map(|m| m.full_name().to_string()));
            }
        }
    }
    objects
}

/// The option that makes the rpc a step.
fn step_option(method: &MethodDescriptor) -> Option<DynamicMessage> {
    let pool = method.parent_pool();
    let Some(Value::Message(m)) = option(pool, &method.options(), "conform.method") else {
        return None;
    };
    (m.has_field_by_name("action"))
        .then(|| m.get_field_by_name("action")?.as_message().cloned())
        .flatten()
}

fn action_path(pool: &DescriptorPool) -> Vec<i32> {
    vec![METHOD_OPTIONS, ext_number(pool, "conform.method"), 1]
}

/// The places in `input` and `output`, without the names of the variables.
fn action_places(action: &DynamicMessage) -> Vec<String> {
    let mut all = vec![];
    for name in ["input", "output"] {
        let list = action.get_field_by_name(name);
        let list = list.iter().filter_map(|l| l.as_list()).flatten();
        let places = list.filter_map(|p| p.as_str()).flat_map(|p| p.split('|'));
        all.extend(places.map(|p| place_and_names(p.trim()).0.to_string()));
    }
    all
}

/// `Baking(first, oven)` is the place `Baking` with the variables `first` and `oven`.
fn place_and_names(text: &str) -> (&str, Option<Vec<String>>) {
    let names = |s: &str| s.split(',').map(|n| n.trim().to_string()).collect();
    match text.strip_suffix(')').and_then(|t| t.split_once('(')) {
        Some((place, inner)) => (place.trim(), Some(names(inner))),
        None => (text.trim(), None),
    }
}

/// What cannot be read is reported where the option is read with its place in the file.
fn read_option<T: serde::de::DeserializeOwned + Default>(option: Option<Value>) -> T {
    let Some(Value::Message(m)) = option else {
        return T::default();
    };
    (serde_json::to_value(&m).and_then(serde_json::from_value)).unwrap_or_default()
}

/// The scale of a field.
fn decimal(pool: &DescriptorPool, f: &FieldDescriptor) -> Option<u32> {
    let field = option(pool, &f.options(), "conform.field")?;
    let scale = field.as_message()?.get_field_by_name("decimal")?.as_u32()?;
    (scale > 0).then_some(scale)
}

/// The messages that a step sends with `emit`. An object or a place is none.
fn sent_messages(pool: &DescriptorPool, objects: &HashSet<String>) -> HashSet<String> {
    let mut sent = HashSet::new();
    for method in pool
        .services()
        .flat_map(|s| s.methods().collect::<Vec<_>>())
    {
        let list =
            step_option(&method).and_then(|a| Some(a.get_field_by_name("emit")?.into_owned()));
        for text in list.iter().filter_map(|l| l.as_list()).flatten() {
            let name = text
                .as_str()
                .and_then(|t| t.split_once('{'))
                .map(|t| t.0.trim());
            let package = method.parent_file().package_name().to_string();
            let message =
                name.and_then(|n| message_named(pool, &package, n.trim_start_matches('.')));
            sent.extend(
                message
                    .filter(|m| !objects.contains(m.full_name()) && !places::is_place(m))
                    .map(|m| m.full_name().to_string()),
            );
        }
    }
    sent
}

fn is_command_service(service: &prost_reflect::ServiceDescriptor) -> bool {
    let pool = service.parent_pool();
    (service.methods()).any(|m| option(pool, &m.options(), "conform.method").is_some())
}

fn screaming_snake(name: &str) -> String {
    let mut s = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            s.push('_');
        }
        s.extend(c.to_uppercase());
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn screaming_snake() {
        assert_eq!(super::screaming_snake("JobState"), "JOB_STATE");
        assert_eq!(super::screaming_snake("X"), "X");
    }
}
