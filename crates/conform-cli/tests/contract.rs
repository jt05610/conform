//! The model is the contract: the calls are made from its descriptor set, and what the server answers is compared with
//! what `conform-core`'s checker says beside it.
#![allow(clippy::result_large_err)] // tonic's Status

mod common;
#[path = "common/server.rs"]
mod server;

use common::*;
use conform_core::checker::{Checker, EventMeta};
use conform_core::contracts::{Bindings, ExecutionState, TimeKind};
use conform_core::time;
use conform_engine::Command;
use conform_proto::ir::{ActionIr, ArcVariableIr, TypeIr};
use conform_test_client::conform::v1::history_client::HistoryClient;
use conform_test_client::conform::v1::{self as history, EventsRequest, GetRequest};
use prost_reflect::bytes::{Buf, BufMut};
use prost_reflect::prost::Message;
use prost_reflect::{DynamicMessage, FieldDescriptor, Kind, ReflectMessage, Value as Field};
use serde_json::{json, Value};
use server::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use tonic::transport::Channel;
use tonic::{Code, Response, Status};
use uuid::Uuid;

const ROUNDS: usize = 6;
const CHOICES: usize = 12;
const LEAST: usize = 5;

type Verdict = Result<(), (Code, Option<String>)>;

struct Contract {
    compiled: conform_proto::Compiled,
    engine: conform_engine::Model,
    channel: Channel,
    state: ExecutionState,
    last: String,
    made: Vec<String>,
    next: usize,
    seen: BTreeMap<String, BTreeMap<i32, usize>>,
}

fn shown(id: &str) -> String {
    id.split_once('/').map_or(id, |(_, id)| id).to_string()
}

fn action<'a>(ir: &'a conform_proto::ir::Ir, step: &str) -> &'a ActionIr {
    let mut actions = ir.actions.iter();
    actions.find(|a| a.activity == step).unwrap()
}

fn arc_of<'a>(action: &'a ActionIr, field: &str) -> Option<&'a ArcVariableIr> {
    action.arc_variables.iter().find(|a| match a.created {
        true => a.supplied_by.as_deref() == Some(field),
        false => a.field == field,
    })
}

fn to_ms(text: &str, kind: TimeKind) -> Option<i128> {
    let ns = match kind {
        TimeKind::Timestamp => time::parse_timestamp(text),
        TimeKind::Duration => time::parse_duration(text),
    };
    time::exact_ms(ns?)
}

fn decimal(v: &Value, scale: u8) -> Value {
    let Some(n) = v.as_i64().filter(|_| scale > 0) else {
        return v.clone();
    };
    let (sign, scale) = (if n < 0 { "-" } else { "" }, usize::from(scale));
    let digits = format!("{:0>1$}", n.unsigned_abs(), scale + 1);
    let (whole, part) = digits.split_at(digits.len() - scale);
    json!(format!("{sign}{whole}.{part}"))
}

fn as_text(v: &Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64().filter(|_| n.is_f64()) {
            Some(n) => json!(format!("{n}")),
            None => json!(n.to_string()),
        },
        Value::Array(a) => a.iter().map(as_text).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), as_text(v))).collect(),
        v => v.clone(),
    }
}

fn from_struct(s: &prost_types::Struct) -> Value {
    use prost_types::value::Kind::*;
    fn value(v: &prost_types::Value) -> Value {
        match v.kind.as_ref().unwrap() {
            NullValue(_) => Value::Null,
            NumberValue(n) => json!(n),
            StringValue(s) => json!(s),
            BoolValue(b) => json!(b),
            StructValue(s) => from_struct(s),
            ListValue(l) => l.values.iter().map(value).collect(),
        }
    }
    let fields = s.fields.iter();
    fields.map(|(k, v)| (k.clone(), value(v))).collect()
}

impl Contract {
    fn data(&self, a: &ActionIr, request: &Value) -> Result<BTreeMap<String, Value>, String> {
        let mut data = BTreeMap::new();
        for p in &a.params {
            data.insert(p.name.clone(), decimal(&request[&p.name], p.scale));
        }
        for t in &a.time_params {
            if let Some(text) = request[&t.name].as_str() {
                let ms = to_ms(text, t.kind).ok_or(t.name.clone())?;
                data.insert(t.name.clone(), json!(ms.to_string()));
            }
        }
        Ok(data)
    }

    fn json(&self, request: &DynamicMessage) -> Option<Value> {
        let json = serde_json::to_value(request).ok()?;
        let name = request.descriptor().full_name().to_string();
        let descriptors = self.engine.descriptors();
        descriptors.canonical_json(&name, &json).ok()
    }

    fn bindings(&self, a: &ActionIr, request: &Value) -> Result<Bindings, String> {
        let mut bindings = Bindings::new();
        for arc in &a.arc_variables {
            let ty = &self.compiled.ir.types[arc.ty].name;
            if arc.created && arc.supplied_by.is_none() {
                let new = (0..arc.min).map(|_| format!("{ty}/(new)"));
                bindings.insert(arc.name.clone(), new.collect());
                continue;
            }
            let field = arc.supplied_by.as_ref().unwrap_or(&arc.field);
            let ids: Vec<&str> = match &request[field] {
                Value::Array(ids) => ids.iter().filter_map(Value::as_str).collect(),
                Value::String(id) if !id.is_empty() => vec![id],
                _ => vec![],
            };
            let distinct: BTreeSet<&str> = ids.iter().copied().collect();
            let count = arc.min as usize..=arc.max as usize;
            let wrong = |id: &str| id.is_empty() || id.len() > 512;
            if distinct.len() < ids.len()
                || !count.contains(&ids.len())
                || ids.iter().any(|id| wrong(id))
            {
                return Err(field.clone());
            }
            let ids = ids.iter().map(|id| format!("{ty}/{id}"));
            bindings.insert(arc.name.clone(), ids.collect());
        }
        Ok(bindings)
    }

    fn verdict(&self, state: &ExecutionState, a: &ActionIr, request: &DynamicMessage) -> Verdict {
        let malformed = |field: Option<String>| (Code::InvalidArgument, field);
        let request = self.json(request).ok_or(malformed(None))?;
        if request.to_string().contains("\\u0000") {
            return Err(malformed(None));
        }
        let bindings = self.bindings(a, &request);
        let bindings = bindings.map_err(|_| malformed(None))?;
        let data = self.data(a, &request).map_err(|_| malformed(None))?;
        let names = |id: &str| shown(id);
        let checker = Checker::new(&self.compiled.model).unwrap();
        let checker = checker.with_names(&names);
        // Of several objects that are wrong, the server may name another one.
        let several = bindings.values().any(|ids| ids.len() > 1);
        let refused = |v: conform_core::contracts::Violation| {
            let code = match v.kind.as_str() {
                "unknown_object" => Code::NotFound,
                "object_identity" => Code::AlreadyExists,
                "missing_parameter" => return malformed(None),
                "bad_parameter" if v.message.ends_with("has to be the id of an object") => {
                    return malformed(None)
                }
                _ => Code::FailedPrecondition,
            };
            (code, (!several).then(|| v.to_string()))
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = time::format_timestamp(now.unwrap().as_millis() as i64);
        let meta = EventMeta {
            time: Some(now),
            attributes: data,
            ..Default::default()
        };
        let fire = |bindings: &Bindings| {
            let mut after = state.clone();
            let fired = checker.fire(&mut after, &a.name, bindings, &meta);
            fired.map(|_| after).map_err(refused)
        };
        let after = match fire(&bindings) {
            // The server looks last whether the new ids are free: with others it could still be refused.
            Err(taken @ (Code::AlreadyExists, _)) => {
                let mut free = bindings.clone();
                for arc in a.arc_variables.iter().filter(|arc| arc.created) {
                    let ids = free.get_mut(&arc.name).unwrap();
                    *ids = ids.iter().map(|id| format!("{id} (free)")).collect();
                }
                fire(&free)?;
                return Err(taken);
            }
            after => after?,
        };
        let touched: BTreeSet<String> = bindings.values().flatten().cloned().collect();
        for id in &touched {
            let rec = &after.objects[id];
            let ty = self.type_of(&rec.object_type);
            for attr in ty.attrs.iter().filter(|a| a.reference.is_none()) {
                let units = units(ty, &attr.name, &rec.attributes[&attr.name]);
                if i64::try_from(units).is_err() {
                    return Err((Code::FailedPrecondition, None));
                }
            }
            for t in &ty.times {
                let ms = rec.attributes.get(&t.name).map(|v| units(ty, &t.name, v));
                if ms.is_some_and(|ms| ms.unsigned_abs() > 315_576_000_000_000) {
                    return Err((Code::FailedPrecondition, None));
                }
            }
        }
        Ok(())
    }

    fn type_of(&self, name: &str) -> &TypeIr {
        let mut types = self.compiled.ir.types.iter();
        types.find(|t| t.name == name).unwrap()
    }

    fn call(
        &self,
        command: &Command,
        id: &str,
        body: Vec<u8>,
    ) -> Result<Response<Vec<u8>>, Status> {
        let path = format!("/{}", command.rpc).parse().unwrap();
        let mut grpc = tonic::client::Grpc::new(self.channel.clone());
        run(async {
            grpc.ready().await.unwrap();
            grpc.unary(with_id(id, body), path, Raw).await
        })
    }

    fn new_events(&mut self) -> Vec<history::Event> {
        let mut client = HistoryClient::new(self.channel.clone());
        let mut all = vec![];
        loop {
            let after = self.last.clone();
            let request = EventsRequest {
                after,
                ..Default::default()
            };
            let page = run(client.events(request)).unwrap().into_inner().events;
            let Some(last) = page.last() else {
                return all;
            };
            self.last = last.id.clone();
            all.extend(page);
        }
    }

    fn follow(&mut self, event: &history::Event) {
        let a = action(&self.compiled.ir, &event.step);
        let mut bindings = Bindings::new();
        for arc in &a.arc_variables {
            bindings.insert(arc.name.clone(), Default::default());
        }
        for o in &event.objects {
            let id = format!("{}/{}", o.r#type, o.id);
            bindings.get_mut(&o.arc).unwrap().insert(id);
        }
        fn integers(v: &Value) -> Value {
            match v {
                Value::Number(n) => json!(n.as_f64().unwrap() as i64),
                v => v.clone(),
            }
        }
        let request = from_struct(event.request.as_ref().unwrap());
        let mut request: Value = request
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), integers(v)))
            .collect();
        for p in a.params.iter().filter(|p| p.reference.is_none()) {
            if let Some(n) = request[&p.name].as_str() {
                request[&p.name] = json!(n.parse::<i64>().unwrap());
            }
        }
        let at = event.time.unwrap();
        let time = time::format_timestamp(at.seconds * 1000 + i64::from(at.nanos) / 1_000_000);
        let meta = EventMeta {
            id: Some(event.id.clone()),
            time: Some(time),
            attributes: self.data(a, &request).unwrap(),
        };
        let names = |id: &str| shown(id);
        let checker = Checker::new(&self.compiled.model)
            .unwrap()
            .with_names(&names);
        let taken = checker.fire(&mut self.state, &a.name, &bindings, &meta);
        taken.unwrap_or_else(|v| panic!("recorded, but not allowed: {v}\n{event:#?}"));
        let named = bindings.values().flatten();
        let new = named.filter(|id| !self.made.contains(id)).cloned();
        let new: Vec<String> = new.collect();
        self.made.extend(new);
    }

    fn compare(&mut self, objects: &BTreeSet<String>) {
        loop {
            let got: Vec<_> = objects.iter().map(|id| self.get(id)).collect();
            let events = self.new_events();
            if events.is_empty() {
                for (id, got) in objects.iter().zip(got) {
                    self.compare_one(id, got);
                }
                return;
            }
            events.iter().for_each(|e| self.follow(e));
        }
    }

    fn get(&self, id: &str) -> Option<history::GetResponse> {
        let (r#type, id) = id.split_once('/').unwrap();
        let (r#type, id) = (r#type.to_string(), id.to_string());
        let mut client = HistoryClient::new(self.channel.clone());
        match run(client.get(GetRequest { r#type, id })) {
            Ok(got) => Some(got.into_inner()),
            Err(e) if e.code() == Code::NotFound => None,
            Err(e) => panic!("{e:?}"),
        }
    }

    fn compare_one(&self, id: &str, got: Option<history::GetResponse>) {
        let Some(rec) = self.state.objects.get(id) else {
            assert_eq!(got, None);
            return;
        };
        let got = got.unwrap_or_else(|| panic!("{id} is not there"));
        let mut places = self.state.marking.iter();
        let (place, _) = places.find(|(_, ids)| ids.contains(id)).unwrap();
        let place = self.compiled.model.place(place).unwrap();
        assert_eq!(got.state, place.state, "{id}");
        let ty = self.type_of(&rec.object_type);
        let attributes = from_struct(got.attributes.as_ref().unwrap());
        for (name, v) in &rec.attributes {
            let stored = stored_units(ty, name, &attributes[name]);
            assert_eq!(stored, units(ty, name, v), "{id}.{name}");
        }
        let tokens = self.compiled.ir.places.iter().flat_map(|p| {
            let held = self.state.marking.get(&p.name).into_iter();
            held.flat_map(|t| t.tokens()).map(move |t| (p, t))
        });
        let want: BTreeSet<_> = tokens
            .flat_map(|(p, t)| {
                let others = t.iter().zip(&p.variables).skip(1);
                others.flat_map(|(other, variable)| {
                    let edge = |with: &String, incoming| {
                        (p.name.clone(), with.clone(), incoming, variable.clone())
                    };
                    [
                        (t[0].clone(), edge(other, false)),
                        (other.clone(), edge(&t[0], true)),
                    ]
                })
            })
            .filter(|(of, _)| of == id)
            .map(|(_, link)| link)
            .collect();
        let got = got.relations.into_iter();
        let got = got.map(|r| {
            (
                r.name,
                format!("{}/{}", r.r#type, r.id),
                r.incoming,
                r.qualifier,
            )
        });
        assert_eq!(got.collect::<BTreeSet<_>>(), want, "{id}");
    }

    fn check(&mut self, command: &Command, request: &DynamicMessage) -> bool {
        let ir = self.compiled.ir.clone();
        let a = action(&ir, &command.step);
        for e in self.new_events() {
            self.follow(&e);
        }
        let id = Uuid::new_v4().to_string();
        let mut verdicts = vec![self.verdict(&self.state, a, request)];
        let body = request.encode_to_vec();
        let answer = self.call(command, &id, body.clone());
        let metadata = match &answer {
            Ok(r) => r.metadata(),
            Err(e) => e.metadata(),
        };
        assert_eq!(metadata.get("conform-event-id").unwrap(), id.as_str());
        let mut own = None;
        for e in self.new_events() {
            if e.id == id {
                own = Some(e.clone());
            } else if own.is_none() {
                self.follow(&e);
                verdicts.push(self.verdict(&self.state, a, request));
                continue;
            }
            self.follow(&e);
        }
        let told: Verdict = match &answer {
            Ok(_) => Ok(()),
            Err(e) => Err((e.code(), Some(e.message().to_string()))),
        };
        let agrees = |v: &Verdict| match (v, &told) {
            (Err((want, None)), Err((got, _))) => want == got,
            (want, got) => want == got,
        };
        let what = format!(
            "{} {request}\nsaid {told:?}\nnot  {verdicts:?}",
            command.rpc
        );
        match told {
            Ok(()) => assert!(agrees(verdicts.last().unwrap()), "{what}"),
            Err(_) => assert!(verdicts.iter().any(agrees), "{what}"),
        }
        assert_eq!(own.is_some(), told.is_ok(), "{what}");
        let code = told.as_ref().err().map_or(Code::Ok, |(code, _)| *code);
        let seen = self.seen.entry(command.rpc.clone()).or_default();
        *seen.entry(code as i32).or_default() += 1;
        if let Err((_, Some(text))) = &told {
            for no in [
                "Task/",
                "Stock/",
                "Order/",
                "Book/",
                "Loan/",
                "SQLSTATE",
                ".rs:",
                "panicked",
                "(unknown)",
            ] {
                assert!(!text.contains(no), "{text}");
            }
            assert!(!text.is_empty());
        }

        let json = self.json(request);
        let bound = json
            .as_ref()
            .and_then(|r| self.bindings(a, r).ok());
        let bound = bound.unwrap_or_default();
        let mut objects: BTreeSet<String> = bound.values().flatten().cloned().collect();
        objects.retain(|id| !id.ends_with("/(new)") && !id.contains('\0'));
        if let (Ok(answer), Some(own)) = (&answer, &own) {
            let named = own.objects.iter().map(|o| format!("{}/{}", o.r#type, o.id));
            objects.extend(named);
            let recorded = from_struct(own.request.as_ref().unwrap());
            assert_eq!(as_text(&recorded), as_text(&json.unwrap()));
            self.check_response(command, a, answer.get_ref(), own);
            self.repeat(command, request, &id, answer.get_ref());
        }
        self.compare(&objects);
        answer.is_ok()
    }

    fn check_response(&self, command: &Command, a: &ActionIr, body: &[u8], own: &history::Event) {
        let pool = self.engine.descriptors().pool();
        let response = pool.get_message_by_name(&command.response).unwrap();
        let response = DynamicMessage::decode(response, body).unwrap();
        let response = serde_json::to_value(response).unwrap();
        let made = a.arc_variables.iter();
        let made = made.filter(|arc| arc.created && arc.supplied_by.is_none());
        let ids: BTreeSet<String> = made
            .flat_map(|arc| own.objects.iter().filter(|o| o.arc == arc.name))
            .map(|o| o.id.clone())
            .collect();
        let told = response.as_object().unwrap().values();
        let told: BTreeSet<String> = told.map(|v| v.as_str().unwrap().to_string()).collect();
        assert_eq!(told, ids);
    }

    fn repeat(&mut self, command: &Command, request: &DynamicMessage, id: &str, first: &[u8]) {
        let again = self.call(command, id, request.encode_to_vec()).unwrap();
        assert_eq!(again.get_ref(), first);
        let commands = self.engine.commands();
        let another = commands.iter().find(|c| c.step != command.step).unwrap();
        let message = request.descriptor();
        let without = message.fields().map(|field| {
            let mut other = request.clone();
            other.clear_field(&field);
            (command, other)
        });
        let nothing = DynamicMessage::new(message.clone());
        let calls = without.chain([(another, nothing)]);
        for (command, other) in calls {
            if command != another && self.json(&other) == self.json(request) {
                continue;
            }
            let body = other.encode_to_vec();
            let refused = self.call(command, id, body).unwrap_err();
            assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
        }
    }

    fn new_id(&mut self) -> String {
        self.next += 1;
        let odd = ["", " two  words", "/a/b", "'; --", "\"%s\\", "ä漢🦀", "\n"];
        format!("{}{}", self.next, odd[self.next % odd.len()])
    }

    fn values(&mut self, a: &ActionIr, field: &FieldDescriptor) -> (Vec<Field>, Vec<Field>) {
        let (good, bad) = self.one(a, field);
        if !field.is_list() {
            return (good, bad);
        }
        let list = |v: &[&Field]| Field::List(v.iter().copied().cloned().collect());
        let new: Vec<Field> = (0..4).map(|_| Field::String(self.new_id())).collect();
        let mut wrong = vec![list(&[]), list(&new.iter().collect::<Vec<_>>())];
        wrong.extend(good.first().map(|v| list(&[v, v])));
        for v in &bad {
            wrong.push(list(&[v]));
            wrong.extend(good.first().map(|first| list(&[first, v])));
        }
        let mut right: Vec<Field> = good.iter().map(|v| list(&[v])).collect();
        right.extend(good.windows(2).map(|two| list(&[&two[0], &two[1]])));
        if arc_of(a, field.name()).is_some_and(|arc| arc.created) {
            right.push(list(&new[..2].iter().collect::<Vec<_>>()));
        }
        (right, wrong)
    }

    /// In each state the first object of a type, and the last two.
    fn there(&self, ty: &str) -> Vec<Field> {
        let there = self.state.marking.values().flat_map(|ids| {
            let mut ids: Vec<&String> = ids.iter().collect();
            ids.sort_by_key(|id| self.made.iter().position(|made| made == *id));
            let ids: Vec<&str> = ids
                .iter()
                .filter_map(|id| id.strip_prefix(&format!("{ty}/")))
                .collect();
            let last = ids.len().saturating_sub(2).max(1);
            let first = ids.first().copied();
            first.into_iter().chain(ids.into_iter().skip(last))
        });
        there.map(|id| Field::String(id.to_string())).collect()
    }

    fn one(&mut self, a: &ActionIr, field: &FieldDescriptor) -> (Vec<Field>, Vec<Field>) {
        let text = |s: &str| Field::String(s.to_string());
        if let Some(arc) = arc_of(a, field.name()) {
            let ty = self.compiled.ir.types[arc.ty].name.clone();
            let new = self.new_id();
            let new = text(&new);
            let there = self.there(&ty);
            let mut bad = vec![text(""), text("nul\0"), text(&"x".repeat(513))];
            return if arc.created {
                bad.extend(there.into_iter().take(2));
                bad.push(text(&format!("{:x>512}", self.next)));
                (vec![new], bad)
            } else {
                let mut other = self.made.iter();
                let other = other.find(|id| {
                    !self
                        .state
                        .objects
                        .contains_key(&format!("{ty}/{}", shown(id)))
                });
                bad.extend(other.map(|id| text(&shown(id))));
                bad.push(new);
                (there, bad)
            };
        }
        let span = |ty: &prost_reflect::MessageDescriptor, seconds: i64, nanos: i32| {
            let mut m = DynamicMessage::new(ty.clone());
            m.set_field_by_name("seconds", Field::I64(seconds));
            m.set_field_by_name("nanos", Field::I32(nanos));
            Field::Message(m)
        };
        match field.kind() {
            Kind::Bool => ([true, false].map(Field::Bool).into(), vec![]),
            Kind::String => (
                match a
                    .params
                    .iter()
                    .find(|p| p.name == field.name())
                    .and_then(|p| p.reference)
                {
                    Some(ty) => self.there(&self.compiled.ir.types[ty].name),
                    None => vec![text("text")],
                },
                vec![text(""), text("nul\0"), text("\u{202e}\n")],
            ),
            Kind::Int64 => {
                let bad = [i64::MIN, i64::MIN + 1, -1, 0, i64::MAX - 1, i64::MAX];
                let good = [1, 1_500_000, (1 << 53) + 1];
                (good.map(Field::I64).into(), bad.map(Field::I64).into())
            }
            Kind::Message(ty) if ty.full_name() == "google.protobuf.Duration" => (
                vec![span(&ty, 3600, 0), span(&ty, 7200, 0)],
                vec![
                    span(&ty, 0, 250_000_000),
                    span(&ty, 0, 0),
                    span(&ty, -5, 0),
                    span(&ty, 1, 1),
                    span(&ty, 1, -1),
                    span(&ty, 315_576_000_000, 0),
                    span(&ty, i64::MAX, 0),
                ],
            ),
            kind => panic!("a fixture has a field of the kind {kind:?}: say what its values are"),
        }
    }

    fn round(&mut self, command: &Command) {
        let ir = self.compiled.ir.clone();
        let a = action(&ir, &command.step);
        let pool = self.engine.descriptors().pool();
        let message = pool.get_message_by_name(&command.request).unwrap();
        let fields: Vec<FieldDescriptor> = message.fields().collect();
        let values: Vec<_> = fields.iter().map(|f| self.values(a, f)).collect();
        let mut choices = vec![DynamicMessage::new(message.clone())];
        for (field, (good, _)) in fields.iter().zip(&values) {
            let with = |m: &DynamicMessage, v: &Field| {
                let mut m = m.clone();
                m.set_field(field, v.clone());
                m
            };
            if !good.is_empty() {
                choices = (choices.iter())
                    .flat_map(|m| good.iter().map(move |v| with(m, v)))
                    .collect();
            }
        }
        let allowed = |c: &Contract, m: &DynamicMessage| c.verdict(&c.state, a, m).is_ok();
        let base = choices.iter().find(|m| allowed(self, m));
        let base = base.or(choices.first()).unwrap().clone();
        for (field, (_, bad)) in fields.iter().zip(&values) {
            for v in bad {
                let mut m = base.clone();
                m.set_field(field, v.clone());
                self.check(command, &m);
            }
            let mut m = base.clone();
            m.clear_field(field);
            self.check(command, &m);
        }
        let garbage = self.call(command, &Uuid::new_v4().to_string(), vec![0xff; 3]);
        assert_eq!(garbage.unwrap_err().code(), Code::InvalidArgument);
        self.check(command, &base);
        let step = choices.len().div_ceil(CHOICES);
        for m in choices.iter().step_by(step) {
            self.check(command, m);
        }
    }
}

fn units(ty: &TypeIr, name: &str, v: &Value) -> i128 {
    if ty
        .attrs
        .iter()
        .any(|a| a.name == name && a.reference.is_some())
    {
        return 0;
    }
    match v {
        Value::Bool(b) => i128::from(*b),
        Value::String(s) => s.replace('.', "").parse().unwrap(),
        v => v.as_i64().unwrap().into(),
    }
}

fn stored_units(ty: &TypeIr, name: &str, v: &Value) -> i128 {
    if let Some(t) = ty.times.iter().find(|t| t.name == name) {
        return to_ms(v.as_str().unwrap(), t.kind).unwrap();
    }
    match v {
        Value::Number(n) => n.as_f64().unwrap() as i128,
        v => units(ty, name, v),
    }
}

struct Raw;

impl tonic::codec::Codec for Raw {
    type Encode = Vec<u8>;
    type Decode = Vec<u8>;
    type Encoder = Raw;
    type Decoder = Raw;
    fn encoder(&mut self) -> Raw {
        Raw
    }
    fn decoder(&mut self) -> Raw {
        Raw
    }
}

impl tonic::codec::Encoder for Raw {
    type Item = Vec<u8>;
    type Error = Status;
    fn encode(&mut self, m: Vec<u8>, to: &mut tonic::codec::EncodeBuf<'_>) -> Result<(), Status> {
        to.put_slice(&m);
        Ok(())
    }
}

impl tonic::codec::Decoder for Raw {
    type Item = Vec<u8>;
    type Error = Status;
    fn decode(
        &mut self,
        from: &mut tonic::codec::DecodeBuf<'_>,
    ) -> Result<Option<Vec<u8>>, Status> {
        Ok(Some(from.copy_to_bytes(from.remaining()).to_vec()))
    }
}

fn serve(folder: &Path, dsn: &str) -> (Server, Contract) {
    let read = |name: &str| std::fs::read(folder.join(name)).unwrap();
    let (set, cel) = (read("model.pb"), read("model.cel.json"));
    let certificate = String::from_utf8(read("certificate.json")).unwrap();
    let engine = conform_engine::Model::load_verified(&set, &cel, &certificate).unwrap();
    let compiled = conform_proto::front::compile(&set, &cel);
    let compiled = compiled.unwrap_or_else(|a| panic!("{:#?}", a.diagnostics));
    let server = Server::start(folder, dsn);
    let contract = Contract {
        state: ExecutionState::initial(&compiled.model),
        compiled,
        engine,
        channel: server.channel(),
        last: String::new(),
        made: vec![],
        next: 0,
        seen: BTreeMap::new(),
    };
    (server, contract)
}

fn does_what_the_model_says(dir: &TempDir, folder: &Path) {
    let dsn = database();
    let (server, mut contract) = serve(folder, &dsn);
    let engine = contract.engine.clone();
    let commands = engine.commands();
    for _ in 0..ROUNDS {
        for command in &commands {
            contract.round(command);
        }
    }
    let all = contract.state.objects.keys().cloned().collect();
    contract.compare(&all);
    println!("{}: {:?}", dir.0.display(), contract.seen);
    for command in &commands {
        let seen = &contract.seen[&command.rpc];
        for code in [Code::Ok, Code::InvalidArgument] {
            let times = seen.get(&(code as i32)).copied().unwrap_or(0);
            assert!(times >= LEAST, "{}: {seen:?}", command.rpc);
        }
    }
    assert_eq!(server.log().len(), 1, "{:?}", server.log());
    drop(server);
    let mut engine = conform_engine::Engine::connect(&dsn, engine).unwrap();
    let replay = engine.replay().unwrap();
    assert!(
        replay.ok(),
        "{:?} {:?}",
        replay.violations,
        replay.mismatches
    );
    assert_eq!(replay.events, contract.state.events.len());
}

fn engine_fixture(dir: &TempDir, name: &str) -> PathBuf {
    let file = format!("{name}.proto");
    let path = format!(
        "{}/../conform-engine/tests/fixtures/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    let source = std::fs::read_to_string(path).unwrap();
    proved(&dir.0, name, &[(&file, &source)])
}

#[test]
fn the_server_does_what_the_model_says() {
    let dir = temp("contract-todo");
    does_what_the_model_says(&dir, &todo_app(&dir.0));
}

#[test]
fn the_server_does_what_the_model_says_about_time() {
    let dir = temp("contract-timeout");
    does_what_the_model_says(&dir, &engine_fixture(&dir, "timeout"));
}

#[test]
fn the_server_does_what_the_model_says_about_numbers() {
    let dir = temp("contract-ledger");
    does_what_the_model_says(&dir, &engine_fixture(&dir, "ledger"));
}

#[test]
fn a_page_of_the_history_fits_a_standard_client() {
    let dir = temp("contract-pages");
    let (_server, mut contract) = serve(&engine_fixture(&dir, "ledger"), &database());
    let commands = contract.engine.commands();
    let open = commands.iter().find(|c| c.step == "OpenStock").unwrap();
    let request = |key: usize| {
        let pool = contract.engine.descriptors().pool();
        let message = pool.get_message_by_name(&open.request).unwrap();
        let mut request = DynamicMessage::new(message);
        request.set_field_by_name("key", Field::String("x".repeat(key)));
        request.encode_to_vec()
    };
    let call = |key| contract.call(open, &Uuid::new_v4().to_string(), request(key));
    for _ in 0..7 {
        call(1_000_000).unwrap();
    }
    // Small enough to be read, but too big for the log with what comes on top.
    let refused = call((1 << 20) - 50).unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
    assert!(refused.message().contains("1048576 bytes"), "{refused:?}");
    assert_eq!(contract.new_events().len(), 7);
}
