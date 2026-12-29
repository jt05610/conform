//! Modules: proto packages read as a tree (docs/model.md, "Parts and messages").

use super::*;
use crate::ir::{
    ChannelIr, CommandIr, EmitIr, Expr, IdSource, ModuleIr, ModuleKind, Operand, OutputIr, Plain,
    ReceiverIr, Term,
};
use prost_reflect::ServiceDescriptor;

struct Scan {
    package: String,
    span: Span,
    services: Vec<ServiceDescriptor>,
    /// Each message that the module sends, and the one of a part that it is.
    outputs: Vec<(MessageDescriptor, String)>,
    channels: Vec<(usize, usize, ChannelOpt)>,
}

struct Reach {
    action: HashMap<String, usize>,
    commands: Vec<Vec<CommandIr>>,
    output: HashMap<String, (usize, String)>,
}

fn scan_of<'s>(scans: &'s mut Vec<Scan>, package: &str, span: Span) -> &'s mut Scan {
    let i = scans
        .iter()
        .position(|s| s.package == package)
        .unwrap_or_else(|| {
            scans.push(Scan {
                package: package.to_string(),
                span,
                services: vec![],
                outputs: vec![],
                channels: vec![],
            });
            scans.len() - 1
        });
    &mut scans[i]
}

fn id_source(
    expr: &super::checked::Expr,
    a: &crate::ir::ActionIr,
    ir: &Ir,
) -> Option<(IdSource, usize)> {
    if let Some(f) = expr.request_field() {
        let arc = a
            .arc_variables
            .iter()
            .position(|r| r.field == f && (!r.created || r.supplied_by.is_some()));
        if let Some(ri) = arc {
            return Some((IdSource::Arc(ri), a.arc_variables[ri].ty));
        }
        let p = a.params.iter().find(|p| p.name == f)?;
        return Some((IdSource::Param(f.to_string()), p.reference?));
    }
    let (var, attribute) = expr.member()?;
    let ri = a
        .arc_variables
        .iter()
        .position(|r| r.name == var && !r.created)?;
    let target = ir.types[a.arc_variables[ri].ty]
        .attrs
        .iter()
        .find(|x| x.name == attribute)?
        .reference?;
    Some((
        IdSource::Attr {
            arc: ri,
            attribute: attribute.to_string(),
        },
        target,
    ))
}

/// Where the channel `i` of a file is.
pub(super) fn channel_path(f: &prost_reflect::FileDescriptor, i: usize) -> Vec<i32> {
    let file = ext_number(f.parent_pool(), "conform.file");
    vec![FILE_OPTIONS, file, 1, i as i32]
}

fn package_of(spec: &str) -> Option<&str> {
    let (service, _) = spec.split_once('/')?;
    service.rsplit_once('.').map(|(package, _)| package)
}

/// The service a composite's implicit commands are under: its first command service, and for a
/// composite without one, the name its package gives (`shop.v1` -> `Shop`).
fn command_service(sc: &Scan) -> String {
    if let Some(service) = sc.services.first() {
        return service.name().to_string();
    }
    let version = |p: &str| {
        p.strip_prefix('v')
            .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
    };
    let segment = sc
        .package
        .rsplit('.')
        .find(|p| !version(p))
        .unwrap_or(&sc.package);
    let mut chars = segment.chars();
    chars
        .next()
        .map(|c| c.to_ascii_uppercase())
        .into_iter()
        .chain(chars)
        .collect()
}

fn post_order(ir: &Ir, module: usize, seen: &mut Vec<usize>) {
    if !seen.contains(&module) {
        for &c in &ir.modules[module].children {
            post_order(ir, c, seen);
        }
        seen.push(module);
    }
}

impl<'a> Cx<'a> {
    pub(super) fn rpc(&self, spec: &str) -> Option<MethodDescriptor> {
        let (service, rpc) = spec.split_once('/')?;
        self.pool
            .get_service_by_name(service)?
            .methods()
            .find(|m| m.name() == rpc)
    }

    /// `shop.Shop.Plate` as `shop.Shop/Plate`.
    fn rpc_name(&mut self, spec: &str, span: Span) -> String {
        match spec.rsplit_once('.') {
            Some((service, rpc)) if !rpc.contains('/') => format!("{service}/{rpc}"),
            _ => {
                let text = format!("`{spec}` has to be `<package>.<Service>.<Rpc>`");
                self.error("bad_option", span, text);
                String::new()
            }
        }
    }

    /// `to` with a request that has every field of the message `from` with the same name. tools/celcheck writes the same text.
    fn receiver(&mut self, from: &str, to: &str, index: usize, span: Span) -> ReceiverOpt {
        let rpc = self.rpc_name(to, span);
        let message = self.pool.get_message_by_name(from);
        let request = message.zip(self.rpc(&rpc)).map(|(message, method)| {
            let input = method.input();
            let same = (input.fields()).filter(|f| message.get_field_by_name(f.name()).is_some());
            let set: Vec<String> = same.map(|f| format!("{0}: {0}", f.name())).collect();
            format!(".{}{{{}}}", input.full_name(), set.join(", "))
        });
        ReceiverOpt {
            rpc,
            request: request.unwrap_or_default(),
            index,
        }
    }

    fn forward_to(&mut self, method: &MethodDescriptor) -> Option<(String, Span)> {
        let forward = self.method_option(method).forward;
        if forward.is_empty() {
            return None;
        }
        let path = [METHOD_OPTIONS, ext_number(self.pool, "conform.method"), 2];
        let span = self.at(method.parent_file().index(), method.path(), &path);
        Some((self.rpc_name(&forward, span), span))
    }

    pub(super) fn emits(
        &mut self,
        method: &MethodDescriptor,
        opt: &ActionOpt,
        a: &mut ActionIr,
        ir: &Ir,
    ) {
        let pool = self.pool;
        let pkg = method.parent_file().package_name().to_string();
        for (i, src) in opt.emit.iter().enumerate() {
            let Some((ce, literal, span)) =
                self.literal(method.full_name(), "conform.action.emit", i, src)
            else {
                continue;
            };
            let msg = pool
                .get_message_by_name(&literal.message_name)
                .filter(|msg| msg.package_name() == pkg && self.sent.contains(msg.full_name()));
            let Some(msg) = msg else {
                self.error(
                    "unknown_output",
                    span,
                    format!(
                        "action {} emits `{}`, which is not a message of package {pkg} that can be sent",
                        a.name, literal.message_name
                    ),
                );
                continue;
            };
            if a.emits.iter().any(|x| x.message == msg.full_name()) {
                self.error(
                    "duplicate_name",
                    span,
                    format!("action {} emits `{}` twice", a.name, literal.message_name),
                );
            }
            let scales = self.scales(&msg, &a.name);
            let mut set = vec![];
            let mut ids = vec![];
            let mut plain = vec![];
            let scope = Scope {
                arc_variables: &a.arc_variables,
                params: &a.params,
                request: a.request.as_deref().unwrap_or_default(),
                ..Scope::new(ir)
            };
            let mut t = Tr::new(pool, ce, span, scope);
            let refused: Vec<String> = msg
                .fields()
                .filter_map(|f| Some(format!("`{}` ({})", f.name(), not_carried(&f)?)))
                .collect();
            if !refused.is_empty() {
                let text = format!(
                    "`emit` cannot carry {} of {}: a message an action emits has only singular text, reference, integer and bool fields, outside a oneof; such data belongs to the services, or carry an id instead",
                    refused.join(", "),
                    msg.full_name()
                );
                self.error("cel_type", span, text);
            }
            // A field left out would be empty for whoever reads the message.
            let missing: Vec<String> = msg
                .fields()
                .filter(|f| not_carried(f).is_none())
                .filter(|f| !literal.fields().any(|(name, _)| name == f.name()))
                .map(|f| format!("`{}`", f.name()))
                .collect();
            if !missing.is_empty() {
                let text = format!(
                    "`emit` of {} leaves out {}: set every field, and write a zero value out",
                    msg.full_name(),
                    missing.join(", ")
                );
                self.error("unset_message_field", span, text);
            }
            for (name, expr) in literal.fields() {
                let Some(field) = msg
                    .get_field_by_name(name)
                    .filter(|f| not_carried(f).is_none())
                else {
                    continue;
                };
                if let Some(target) = self.field_reference(&field, ir) {
                    let Some(target) = target else { continue };
                    match id_source(expr, a, ir) {
                        Some((source, ty)) if ty == target => {
                            if let Some(f) = expr.request_field() {
                                plain.push((name.to_string(), Plain::Request(f.to_string())));
                            } else if let IdSource::Attr { arc, attribute } = &source {
                                plain.push((
                                    name.to_string(),
                                    Plain::Attr {
                                        arc: a.arc_variables[*arc].name.clone(),
                                        attribute: attribute.clone(),
                                    },
                                ));
                            }
                            ids.push((name.to_string(), source));
                        }
                        _ => {
                            self.error("cel_type", span, format!(
                                "emitted field `{name}` holds ids of {}: set it from `request.<f>`, where `f` is the id of a {} that the transition moves or a request field with (conform.field).reference = \"{}\", or from `<object>.<field>`, which is a reference to {}",
                                ir.types[target].name, ir.types[target].name, ir.types[target].name, ir.types[target].name
                            ));
                        }
                    }
                } else if self.fields[msg.full_name()].iter().any(|f| f == name) {
                    let scale = scales.get(name).copied().unwrap_or(0);
                    set.extend(
                        t.value(expr, Some((name, scale)))
                            .map(|v| (name.to_string(), v)),
                    );
                } else {
                    plain.extend(t.plain(expr).map(|v| (name.to_string(), v)));
                }
            }
            self.d.append(&mut t.d);
            a.emits.push(EmitIr {
                message: msg.full_name().to_string(),
                set,
                ids,
                plain,
            });
        }
    }

    fn leave_after(&mut self, site: &str, c: &ChannelOpt, span: Span, ir: &Ir) -> Option<i64> {
        if c.leave_by.is_empty() != c.on_leave_by.is_empty() {
            let text = format!(
                "channel from `{}`: `leave_by` and `on_leave_by` go together: when the message has waited long enough, and who takes it then",
                c.from
            );
            self.error("bad_option", span, text);
            return None;
        }
        if c.leave_by.is_empty() {
            return None;
        }
        let (ce, span) = self.cel(site, "conform.channel.leave_by", 0, &c.leave_by)?;
        let mut t = Tr::new(self.pool, &ce.checked_expr, span, Scope::new(ir));
        let value = t.value(t.root(), None);
        self.d.append(&mut t.d);
        let after: Option<i128> = value?
            .terms
            .iter()
            .map(|t| {
                let n = match &t.operand {
                    Operand::EventTime => 0,
                    Operand::Const { value } => value.parse::<i128>().ok()?,
                    _ => return None,
                };
                Some(if t.negative { -n } else { n })
            })
            .sum();
        let after = after
            .and_then(|ms| i64::try_from(ms).ok())
            .filter(|ms| *ms > 0);
        if after.is_none() {
            let text = format!(
                "`leave_by` of the channel from `{}` is not later than the sending of the message",
                c.from
            );
            self.error("bad_option", span, text);
        }
        after
    }

    pub(super) fn modules(
        &mut self,
        services: &[ServiceDescriptor],
        composites: &HashSet<String>,
        objects: &[Object],
        action_of: &HashMap<String, usize>,
        ir: &mut Ir,
    ) {
        let pool = self.pool;
        let mut scans: Vec<Scan> = vec![];
        for s in services {
            let span = self.at(s.parent_file().index(), s.path(), &[NAME]);
            scan_of(&mut scans, s.package_name(), span)
                .services
                .push(s.clone());
        }
        for m in pool.all_messages() {
            let from = self.message_option(&m).from;
            if from.is_empty() && !self.sent.contains(m.full_name()) {
                continue;
            }
            let name = self.at(m.parent_file().index(), m.path(), &[NAME]);
            if !from.is_empty() && !composites.contains(m.package_name()) {
                let text = format!(
                    "only a composite republishes: {} is not a composite",
                    m.package_name()
                );
                self.error("bad_option", name, text);
            }
            scan_of(&mut scans, m.package_name(), name)
                .outputs
                .push((m, from));
        }
        for f in pool.files() {
            let channels = read_option::<FileOpt>(self.ext(&f.options(), "conform.file")).channel;
            if channels.is_empty() {
                continue;
            }
            let span = self.at(f.index(), &[], &channel_path(&f, 0));
            if !composites.contains(f.package_name()) {
                let text = format!(
                    "only a composite wires channels: {} is not a composite",
                    f.package_name()
                );
                self.error("bad_option", span, text);
                continue;
            }
            for (i, w) in channels.into_iter().enumerate() {
                let span = self.at(f.index(), &[], &channel_path(&f, i));
                let mut receivers = |l: &[String]| -> Vec<ReceiverOpt> {
                    l.iter()
                        .enumerate()
                        .map(|(j, to)| self.receiver(&w.from, to, j, span))
                        .collect()
                };
                let to = receivers(&w.to);
                let late = receivers(&w.on_leave_by);
                let channels = if w.fan_out {
                    if w.to.is_empty() {
                        self.error(
                            "bad_option",
                            span,
                            format!("fan-out channel from `{}` has no receiver (`to`)", w.from),
                        );
                    }
                    if !w.leave_by.is_empty() || !w.on_leave_by.is_empty() {
                        self.error(
                            "bad_option",
                            span,
                            format!(
                                "fan-out channel from `{}` cannot use `leave_by` or `on_leave_by`",
                                w.from
                            ),
                        );
                    }
                    to.into_iter()
                        .map(|r| ChannelOpt {
                            to: vec![r],
                            on_leave_by: vec![],
                            from: w.from.clone(),
                            leave_by: String::new(),
                            fan_out: true,
                        })
                        .collect::<Vec<_>>()
                } else {
                    vec![ChannelOpt {
                        to,
                        on_leave_by: late,
                        from: w.from.clone(),
                        leave_by: w.leave_by.clone(),
                        fan_out: false,
                    }]
                };
                scan_of(&mut scans, f.package_name(), span)
                    .channels
                    .extend(channels.into_iter().map(|c| (f.index(), i, c)));
            }
        }
        // A part may have objects only, which the steps of a composite move.
        for o in objects {
            let span = self.at(o.m.parent_file().index(), o.m.path(), &[NAME]);
            scan_of(&mut scans, o.m.package_name(), span);
        }
        ir.modules = scans
            .iter()
            .map(|sc| ModuleIr {
                package: sc.package.clone(),
                kind: if composites.contains(&sc.package) {
                    ModuleKind::Composite
                } else {
                    ModuleKind::Leaf
                },
                children: vec![],
                types: vec![],
                actions: vec![],
                commands: vec![],
                outputs: sc
                    .outputs
                    .iter()
                    .map(|(m, from)| OutputIr {
                        message: m.full_name().to_string(),
                        from: (!from.is_empty()).then(|| from.clone()),
                    })
                    .collect(),
            })
            .collect();
        let module_of = |ir: &Ir, pkg: &str| ir.modules.iter().position(|m| m.package == pkg);
        for o in objects {
            if let Some(m) = module_of(ir, o.m.package_name()) {
                ir.modules[m].types.push(o.ty);
            }
        }
        for s in services {
            for m in s.methods() {
                if let Some(&a) = action_of.get(m.full_name()) {
                    let module = module_of(ir, s.package_name()).expect("a service is a module");
                    ir.modules[module].actions.push(a);
                }
            }
        }
        let mut parent: Vec<Option<usize>> = vec![None; scans.len()];
        for (i, sc) in scans.iter().enumerate() {
            if ir.modules[i].kind != ModuleKind::Composite {
                continue;
            }
            // A command of a composite need not be an rpc of it (an implicit one), so its package
            // is read from the text.
            let mut specs: Vec<String> = vec![];
            let mut moved: Vec<String> = vec![];
            for m in sc.services.iter().flat_map(|s| s.methods()) {
                specs.extend(self.forward_to(&m).map(|(to, _)| to));
                moved.extend(self.moved(&m).iter().map(|o| o.package_name().to_string()));
            }
            specs.extend(
                sc.channels
                    .iter()
                    .flat_map(|(_, _, c)| c.receivers().map(|(.., r)| r.rpc.clone())),
            );
            let mut named: Vec<String> = specs
                .iter()
                .filter_map(|spec| {
                    let package = package_of(spec)?;
                    (self.rpc(spec).is_some() || composites.contains(package))
                        .then(|| package.to_string())
                })
                .collect();
            named.append(&mut moved);
            for p in ir.places.iter().filter(|p| p.package == sc.package) {
                let messages = p
                    .types
                    .iter()
                    .filter_map(|&t| ir.types[t].message.as_deref());
                named.extend(
                    messages
                        .filter_map(|m| pool.get_message_by_name(m))
                        .map(|m| m.package_name().to_string()),
                );
            }
            for (_, _, c) in &sc.channels {
                named.extend(
                    pool.get_message_by_name(&c.from)
                        .map(|m| m.package_name().to_string()),
                );
            }
            for (_, from) in &sc.outputs {
                named.extend(
                    pool.get_message_by_name(from)
                        .map(|m| m.package_name().to_string()),
                );
            }
            let named: Vec<usize> = named
                .iter()
                .filter_map(|p| module_of(ir, p))
                .filter(|&c| c != i)
                .collect();
            for c in named {
                if ir.modules[i].children.contains(&c) {
                    continue;
                }
                ir.modules[i].children.push(c);
                match parent[c].replace(i) {
                    Some(first) if first != i => {
                        let text = format!(
                            "module {} is below both {} and {}: a module appears once in the tree",
                            scans[c].package, scans[first].package, sc.package
                        );
                        self.error("duplicate_name", sc.span, text);
                    }
                    _ => {}
                }
            }
        }
        let mut reach = Reach {
            action: action_of.clone(),
            commands: vec![vec![]; scans.len()],
            output: scans
                .iter()
                .enumerate()
                .filter(|(i, _)| ir.modules[*i].kind == ModuleKind::Leaf)
                .flat_map(|(i, s)| {
                    s.outputs.iter().map(move |(m, _)| {
                        (m.full_name().to_string(), (i, m.full_name().to_string()))
                    })
                })
                .collect(),
        };
        let mut timeouts: HashSet<String> = HashSet::new();
        for o in objects {
            let pkg = o.m.package_name();
            if composites.contains(pkg) {
                continue;
            }
            let Some(field) = &o.state else {
                continue;
            };
            let Kind::Enum(e) = field.kind() else {
                continue;
            };
            for v in e.values().filter(|v| v.number() != 0) {
                for spec in self.deadline(&v.options()).1 {
                    for s in services.iter().filter(|s| s.package_name() == pkg) {
                        for m in s.methods() {
                            let short = format!("{}.{}", s.name(), m.name());
                            if spec == short || spec == m.full_name() {
                                timeouts.insert(m.full_name().to_string());
                            }
                        }
                    }
                }
            }
        }
        for m in pool.all_messages().filter(places::is_place) {
            for step in self.deadline(&m.options()).1 {
                timeouts.insert(format!("{}.{step}", m.package_name()));
            }
        }
        for (i, sc) in scans.iter().enumerate() {
            if ir.modules[i].kind != ModuleKind::Leaf {
                continue;
            }
            for m in sc.services.iter().flat_map(|s| s.methods()) {
                let Some(&action) = action_of.get(m.full_name()) else {
                    continue;
                };
                if ir.actions[action].spontaneous || timeouts.contains(m.full_name()) {
                    continue;
                }
                reach.commands[i].push(CommandIr {
                    id: format!("{}/{}", m.parent_service().full_name(), m.name()),
                    rpc: format!("{}.{}", m.parent_service().name(), m.name()),
                    request: m.input().full_name().to_string(),
                    response: m.output().full_name().to_string(),
                    action,
                });
            }
        }
        let mut order = vec![];
        for i in 0..scans.len() {
            post_order(ir, i, &mut order);
        }
        for i in order {
            if ir.modules[i].kind == ModuleKind::Composite {
                self.composite(i, &scans, &timeouts, &mut reach, ir);
            }
        }
        for (i, sc) in scans.iter().enumerate() {
            if ir.modules[i].kind != ModuleKind::Leaf
                || sc.services.iter().flat_map(|s| s.methods()).any(|method| {
                    self.errored.iter().any(|site| {
                        site.option == "conform.action.emit" && site.element == method.full_name()
                    })
                })
            {
                continue;
            }
            for (m, _) in &sc.outputs {
                if !ir
                    .actions
                    .iter()
                    .any(|a| a.emits.iter().any(|e| e.message == m.full_name()))
                {
                    let span = self.at(m.parent_file().index(), m.path(), &[NAME]);
                    let text = format!("output {} is never emitted by an action", m.full_name());
                    self.error("output_unused", span, text);
                }
            }
        }
    }

    fn composite(
        &mut self,
        mi: usize,
        scans: &[Scan],
        timeouts: &HashSet<String>,
        reach: &mut Reach,
        ir: &mut Ir,
    ) {
        let pool = self.pool;
        let sc = &scans[mi];
        let children = ir.modules[mi].children.clone();
        let (mut forwarded, mut wired, mut consumed, mut republished) = (
            HashSet::<String>::new(),
            HashSet::<String>::new(),
            HashSet::<String>::new(),
            HashSet::<String>::new(),
        );
        let mut commands: Vec<(CommandIr, String, Span)> = vec![];
        for method in sc.services.iter().flat_map(|s| s.methods()) {
            let span = self.at(method.parent_file().index(), method.path(), &[NAME]);
            if self.method_option(&method).action.is_some() {
                // A step of the composite itself. One with an error is not in `reach`.
                if let Some(&action) = reach.action.get(method.full_name()) {
                    let command = CommandIr {
                        id: format!("{}/{}", method.parent_service().full_name(), method.name()),
                        rpc: ir.actions[action].name.clone(),
                        request: method.input().full_name().to_string(),
                        response: method.output().full_name().to_string(),
                        action,
                    };
                    if !ir.actions[action].spontaneous && !timeouts.contains(method.full_name()) {
                        commands.push((command, sc.package.clone(), span));
                    }
                }
                continue;
            }
            let Some((to, opt_span)) = self.forward_to(&method) else {
                let text = format!(
                    "rpc {} of composite {} has no (conform.method).forward",
                    method.name(),
                    sc.package
                );
                self.error("rpc_without_action", span, text);
                continue;
            };
            let target = package_of(&to)
                .filter(|p| children.iter().any(|&c| ir.modules[c].package == *p))
                .and_then(|_| match self.rpc(&to) {
                    Some(t) => Some((
                        t.input().full_name().to_string(),
                        t.output().full_name().to_string(),
                    )),
                    None => children
                        .iter()
                        .flat_map(|&c| &reach.commands[c])
                        .find(|c| c.id == to)
                        .map(|c| (c.request.clone(), c.response.clone())),
                });
            let Some((request, response)) = target else {
                let text = format!("`{to}` is not an rpc of a module below {}", sc.package);
                self.error("unknown_rpc", opt_span, text);
                continue;
            };
            let target = to.replace('/', ".");
            if !forwarded.insert(target.clone()) {
                let text = format!("`{to}` is forwarded by two rpcs of {}", sc.package);
                self.error("duplicate_name", opt_span, text);
                continue;
            }
            if method.input().full_name() != request || method.output().full_name() != response {
                let text = format!(
                    "rpc {} takes {} and returns {}, but its target {to} takes {request} and returns {response}",
                    method.name(),
                    method.input().full_name(),
                    method.output().full_name(),
                );
                self.error("forward_type_mismatch", span, text);
            } else if let Some(&action) = reach.action.get(&target) {
                let origin = package_of(&to).unwrap_or_default().to_string();
                let command = CommandIr {
                    id: format!("{}/{}", method.parent_service().full_name(), method.name()),
                    rpc: format!("{}.{}", method.parent_service().name(), method.name()),
                    request,
                    response,
                    action,
                };
                commands.push((command, origin, span));
            }
        }
        for (msg, from) in &sc.outputs {
            let f = msg.parent_file().index();
            let span = self.at(
                f,
                msg.path(),
                &[MESSAGE_OPTIONS, ext_number(pool, "conform.message"), 3],
            );
            if from.is_empty() && self.sent.contains(msg.full_name()) {
                let text = format!(
                    "a transition of the composite {} sends {}: only a transition of a part can send a message",
                    sc.package,
                    msg.full_name()
                );
                self.error("bad_option", span, text);
                continue;
            }
            let origin = reach
                .output
                .get(from)
                .filter(|(m, _)| children.contains(m))
                .cloned();
            let Some(origin) = origin else {
                let text = format!(
                    "`{}` is not an output of a module below {}",
                    from, sc.package
                );
                self.error("unknown_output", span, text);
                continue;
            };
            // Republishing is a rename, not a payload transformation. In particular, an
            // external adapter must be able to decode the emitted payload as the root output.
            let source = pool
                .get_message_by_name(&origin.1)
                .expect("a resolved output has a message descriptor");
            let same_fields = msg.fields().count() == source.fields().count()
                && msg.fields().all(|field| {
                    source.get_field_by_name(field.name()).is_some_and(|other| {
                        field.number() == other.number()
                            && field.json_name() == other.json_name()
                            && field.kind() == other.kind()
                            && field.cardinality() == other.cardinality()
                            && field.is_map() == other.is_map()
                    })
                });
            let same_references = same_fields
                && msg.fields().all(|field| {
                    let other = source
                        .get_field_by_name(field.name())
                        .expect("the field shape was checked");
                    self.field_reference(&field, ir) == self.field_reference(&other, ir)
                });
            if !same_fields || !same_references {
                self.error(
                    "bad_option",
                    span,
                    format!(
                        "republished output `{}` must have the same fields as `{}`",
                        msg.full_name(),
                        source.full_name()
                    ),
                );
            }
            republished.insert(from.clone());
            reach
                .output
                .insert(msg.full_name().to_string(), (mi, origin.1));
        }
        for (file, i, c) in &sc.channels {
            let descriptor = pool.files().nth(*file).expect("a channel is in a file");
            let span = self.at(*file, &[], &channel_path(&descriptor, *i));
            let origin = reach
                .output
                .get(&c.from)
                .filter(|(m, _)| children.contains(m))
                .cloned();
            if origin.is_none() {
                let text = format!(
                    "`{}` is not an output of a module below {}",
                    c.from, sc.package
                );
                self.error("unknown_output", span, text);
            }
            if c.to.is_empty() && !c.fan_out {
                let text = format!("channel from `{}` has no receiver (`to`)", c.from);
                self.error("bad_option", span, text);
            }
            let site = format!("{}#{i}", descriptor.name());
            let mut receivers: Vec<ReceiverIr> = vec![];
            let leave_after_ms = self.leave_after(&site, c, span, ir);
            for (option, j, late, r) in c.receivers() {
                let target = self.rpc(&r.rpc).filter(|t| {
                    children
                        .iter()
                        .any(|&m| ir.modules[m].package == t.parent_file().package_name())
                });
                let Some(target) = target else {
                    let implicit = children
                        .iter()
                        .find(|&&m| reach.commands[m].iter().any(|c| c.id == r.rpc));
                    if let Some(&child) = implicit {
                        let child = &ir.modules[child].package;
                        let text = format!(
                            "receiver `{}` is an implicit command of composite {child}: declare the forward, an rpc of {child} with (conform.method).forward, to wire it",
                            r.rpc
                        );
                        self.error("implicit_receiver", span, text);
                    } else {
                        let text =
                            format!("`{}` is not an rpc of a module below {}", r.rpc, sc.package);
                        self.error("unknown_rpc", span, text);
                    }
                    continue;
                };
                if !wired.insert(target.full_name().to_string()) {
                    let text = format!("`{}` is wired by two channels", r.rpc);
                    self.error("duplicate_name", span, text);
                }
                // A target that did not become an action was reported where it is declared.
                let (Some((_, message)), Some(&to)) =
                    (&origin, reach.action.get(target.full_name()))
                else {
                    continue;
                };
                let mut map: Vec<(String, Expr)> = vec![];
                let mut arcs: Vec<(usize, String)> = vec![];
                let Some((ce, literal, span)) = self.literal(&site, option, j, &r.request) else {
                    continue;
                };
                let action = &ir.actions[to];
                // The message can never be taken without the id of each object that the receiver takes. Conform makes the
                // id of a new one, unless the request gives it.
                for arc in &action.arc_variables {
                    if arc.select.is_some() {
                        continue;
                    }
                    if arc.max > 1 {
                        self.error(
                            "bad_arc",
                            span,
                            "a channel receiver requires scalar arc variables".to_string(),
                        );
                        continue;
                    }
                    if arc.created && arc.supplied_by.is_none()
                        || literal.fields().any(|(name, _)| name == arc.field)
                    {
                        continue;
                    }
                    let what = if arc.created {
                        "creates an object with"
                    } else {
                        "takes an object by"
                    };
                    let text = format!(
                        "receiver `{}` {what} the id in `{}`, which this channel does not set",
                        r.rpc, arc.field
                    );
                    self.error("bad_option", span, text);
                }
                for (name, expr) in literal.fields() {
                    let arc = action
                        .arc_variables
                        .iter()
                        .position(|r| r.field == name && (!r.created || r.supplied_by.is_some()));
                    let param = action.params.iter().find(|p| p.name == name);
                    let id_type = match (arc, param) {
                        (Some(ri), _) => Some(action.arc_variables[ri].ty),
                        (None, Some(p)) => p.reference,
                        _ => None,
                    };
                    if let Some(want) = id_type {
                        let got = expr
                            .bare_name()
                            .and_then(|f| pool.get_message_by_name(message)?.get_field_by_name(f))
                            .and_then(|fd| self.field_reference(&fd, ir));
                        match (got, arc, param) {
                            // A bad reference option was reported where it is declared.
                            (Some(None), ..) => {}
                            (Some(Some(got)), Some(ri), _) if got == want => {
                                arcs.push((ri, expr.bare_name().expect("a bare name").to_string()));
                            }
                            (Some(Some(got)), None, Some(p)) if got == want => map.push((
                                p.name.clone(),
                                Expr {
                                    terms: vec![Term {
                                        negative: false,
                                        operand: Operand::Param {
                                            name: expr
                                                .bare_name()
                                                .expect("a bare name")
                                                .to_string(),
                                        },
                                    }],
                                },
                            )),
                            _ => {
                                let text = format!(
                                    "`{}` takes ids of {}: map it from a field of the message with (conform.field).reference = \"{}\"",
                                    name, ir.types[want].name, ir.types[want].name
                                );
                                self.error("cel_type", span, text);
                            }
                        }
                        continue;
                    }
                    let Some(param) = param else {
                        let text = if target
                            .input()
                            .get_field_by_name(name)
                            .is_some_and(|f| f.kind() == Kind::String)
                        {
                            format!("`{name}` is text, which a channel does not deliver: carry an id with (conform.field).reference, and let the service look the text up")
                        } else {
                            format!(
                                "a channel does not deliver `{name}`: only ids, signed integers and bools"
                            )
                        };
                        self.error("bad_option", span, text);
                        continue;
                    };
                    let scope = Scope {
                        message,
                        ..Scope::new(ir)
                    };
                    let mut t = Tr::new(pool, ce, span, scope);
                    let value = t.value(expr, Some((name, param.scale)));
                    self.d.append(&mut t.d);
                    map.extend(value.map(|v| (name.to_string(), v)));
                }
                receivers.push(ReceiverIr {
                    to,
                    map,
                    arcs,
                    late,
                });
            }
            if let Some(first) = receivers.first() {
                let leaf = ir.action_leaf(first.to);
                if let Some(other) = receivers
                    .iter()
                    .map(|r| ir.action_leaf(r.to))
                    .find(|&other| other != leaf)
                {
                    self.error("bad_option", span, format!(
                        "a channel's receivers must be in one part; this channel reaches `{leaf}` and `{other}`"
                    ));
                }
            }
            let Some((_, message)) = origin else {
                continue;
            };
            consumed.insert(c.from.clone());
            ir.channels.push(ChannelIr {
                module: mi,
                message,
                receivers,
                leave_after_ms,
            });
        }
        for &child in &children {
            for method in scans[child].services.iter().flat_map(|s| s.methods()) {
                if (self.ext(&method.options(), "conform.method")).is_none() {
                    continue;
                }
                let span = self.at(method.parent_file().index(), method.path(), &[NAME]);
                let id = format!("{}.{}", method.parent_service().name(), method.name());
                let is_wired = wired.contains(method.full_name());
                let is_forwarded = forwarded.contains(method.full_name());
                let spontaneous = (reach.action.get(method.full_name()))
                    .is_some_and(|&a| ir.actions[a].spontaneous);
                if spontaneous || timeouts.contains(method.full_name()) {
                    let what = if spontaneous {
                        "spontaneous"
                    } else {
                        "a timeout action in `on_leave_by`"
                    };
                    if is_wired {
                        let text = format!(
                            "rpc {id} is {what} and cannot also be wired by a channel of {}",
                            sc.package
                        );
                        self.error("bad_option", span, text);
                    }
                    if is_forwarded {
                        let text = format!(
                            "rpc {id} is {what} and cannot be forwarded by {}",
                            sc.package
                        );
                        self.error("wired_and_forwarded", span, text);
                    }
                    continue;
                }
                if is_wired && is_forwarded {
                    let text = format!(
                        "rpc {id} is wired by a channel and also forwarded by {}",
                        sc.package
                    );
                    self.error("wired_and_forwarded", span, text);
                }
            }
            for (m, _) in &scans[child].outputs {
                let name = m.full_name();
                if !consumed.contains(name) && !republished.contains(name) {
                    let span = self.at(m.parent_file().index(), m.path(), &[NAME]);
                    let text = format!(
                        "output {name} is neither consumed by a channel nor republished by {}",
                        sc.package
                    );
                    self.error("output_unused", span, text);
                }
            }
        }
        let service = command_service(sc);
        for &child in &children {
            for c in &reach.commands[child] {
                let target = c.id.replace('/', ".");
                if wired.contains(&target) || forwarded.contains(&target) {
                    continue;
                }
                let name = c.name();
                let command = CommandIr {
                    id: format!("{}.{service}/{name}", sc.package),
                    rpc: format!("{service}.{name}"),
                    ..c.clone()
                };
                commands.push((command, ir.modules[child].package.clone(), sc.span));
            }
        }
        let mut names: HashMap<&str, &str> = HashMap::new();
        for (command, origin, span) in &commands {
            if let Some(first) = names.insert(command.name(), origin) {
                let text = format!(
                    "composite {} has two commands `{}`, from its children {first} and {origin}: rename one with an rpc with (conform.method).forward",
                    sc.package,
                    command.name()
                );
                self.error("duplicate_name", *span, text);
            }
        }
        for (command, ..) in &commands {
            reach
                .action
                .insert(command.id.replace('/', "."), command.action);
        }
        reach.commands[mi] = commands.into_iter().map(|(c, ..)| c).collect();
        ir.modules[mi].commands = reach.commands[mi].clone();
    }
}

/// What a field is, when an `emit` cannot carry it: only singular text, integers and bools outside a
/// oneof have a form. A proto3 `optional` field is in a oneof only on the wire.
fn not_carried(f: &FieldDescriptor) -> Option<String> {
    let optional = f.field_descriptor_proto().proto3_optional();
    Some(if f.is_map() {
        "a map".into()
    } else if f.is_list() {
        "repeated".into()
    } else if f.containing_oneof().is_some() && !optional {
        "in a oneof".into()
    } else {
        match f.kind() {
            Kind::Message(m) => m.full_name().into(),
            Kind::Enum(e) => format!("enum {}", e.full_name()),
            k @ (Kind::Float | Kind::Double | Kind::Bytes) => format!("{k:?}").to_lowercase(),
            _ => return None,
        }
    })
}
