//! The calls: the commands of the model under their own names, and `conform.v1.History`.
use crate::database::{Database, Failure};
use crate::say;
use conform_engine::{Command, EngineError, LoggedEvent, Model, Related, Uuid, MAX_CALL, MAX_ID};
use prost_reflect::bytes::{Buf, BufMut};
use prost_reflect::prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, SerializeOptions};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{mpsc::SyncSender, Arc};
use std::task::{Context, Poll};
use std::time::Duration;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
use tonic::codegen::{http, Body, BoxFuture, Service, StdError};
use tonic::service::Routes;
use tonic::{Code, Request, Response, Status};

pub const EVENT_ID: &str = "conform-event-id";
const HISTORY: &str = "conform.v1.History";
const HISTORY_PROTO: &str = include_str!("../../../proto/conform/v1/history.proto");
const PAGE: i64 = 100;
const MAX_PAGE: i64 = 1000;
/// Where a page ends whatever the limit: clients take 4 MB if nobody tells them otherwise.
const PAGE_BYTES: usize = 3 << 20;

pub fn routes(model: Model, database: Database, wake: SyncSender<()>) -> Result<Routes, String> {
    let commands = model.commands().into_iter();
    let commands: HashMap<_, _> = commands.map(|c| (c.rpc.clone(), Arc::new(c))).collect();
    let history = history();
    let sets = [model.descriptor_set().to_vec(), history.encode_to_vec()];
    let services = commands.keys().filter_map(|rpc| rpc.split_once('/'));
    let mut services: Vec<&str> = services.map(|(service, _)| service).collect();
    services.push(HISTORY);
    services.sort();
    services.dedup();
    let mut reflection = tonic_reflection::server::Builder::configure();
    for set in &sets {
        reflection = reflection.register_encoded_file_descriptor_set(set);
    }
    for service in &services {
        reflection = reflection.with_service_name(*service);
    }
    let wrong = |e: tonic_reflection::server::Error| e.to_string();
    let routes = Routes::default().add_service(reflection.build_v1().map_err(wrong)?);
    let calls = Calls(Arc::new(Server {
        model,
        commands,
        history,
        database,
        wake,
    }));
    Ok(Routes::from(
        routes.into_axum_router().fallback_service(calls),
    ))
}

fn history() -> DescriptorPool {
    let file = protox_parse::parse("conform/v1/history.proto", HISTORY_PROTO);
    let mut pool = DescriptorPool::global();
    pool.add_file_descriptor_proto(file.expect("our own file"))
        .expect("our own file");
    pool
}

struct Server {
    model: Model,
    commands: HashMap<String, Arc<Command>>,
    history: DescriptorPool,
    database: Database,
    wake: SyncSender<()>,
}

impl Server {
    async fn answer(
        &self,
        rpc: &str,
        request: Request<Vec<u8>>,
    ) -> Result<Response<Vec<u8>>, Status> {
        if let Some(command) = self.commands.get(rpc) {
            return self.step(command, request).await;
        }
        let body = request.into_inner();
        match rpc.strip_prefix(HISTORY) {
            Some("/Get") => self.get(&body).await,
            Some("/Events") => self.events(&body).await,
            _ => Err(Status::unimplemented(
                (self.model.why_not_a_command(rpc))
                    .unwrap_or_else(|| format!("there is no rpc {rpc} here")),
            )),
        }
    }

    async fn step(
        &self,
        command: &Arc<Command>,
        request: Request<Vec<u8>>,
    ) -> Result<Response<Vec<u8>>, Status> {
        let id = request.metadata().get(EVENT_ID);
        let id = id.and_then(|id| Uuid::parse_str(id.to_str().ok()?).ok());
        let id = id.ok_or_else(|| Status::invalid_argument(format!("{EVENT_ID} is not a UUID")))?;
        self.decide(command.clone(), id, request.get_ref()).await
    }

    async fn decide(
        &self,
        command: Arc<Command>,
        id: Uuid,
        body: &[u8],
    ) -> Result<Response<Vec<u8>>, Status> {
        let pool = self.model.descriptors().pool();
        let request = decode(pool, &command.request, body)?;
        let response = command.response.clone();
        let wake = self.wake.clone();
        let work = move |engine: &mut conform_engine::Engine| {
            let (_, answer) = engine.call(&command, id, request.clone())?;
            // Full: the loop has not seen the last one yet.
            let _ = wake.try_send(());
            Ok(answer)
        };
        let answer = self.database.ask(work).await.map_err(status)?;
        encode(pool, &response, answer)
    }

    fn known(&self, object_type: &str) -> Result<(), Status> {
        let types = self.model.types();
        match types.contains(&object_type) {
            true => Ok(()),
            false => Err(Status::invalid_argument(format!(
                "type: the model has no `{object_type}`, only {}",
                types.join(", ")
            ))),
        }
    }

    async fn get(&self, body: &[u8]) -> Result<Response<Vec<u8>>, Status> {
        let asked = decode(&self.history, "conform.v1.GetRequest", body)?;
        let (object_type, id) = object(&asked)?;
        self.known(&object_type)?;
        let missing = format!("there is no {object_type} {id}");
        let found = (self.database)
            .ask(move |engine| engine.get_related(&object_type, &id))
            .await
            .map_err(status)?
            .ok_or_else(|| Status::not_found(missing))?;
        encode(&self.history, "conform.v1.GetResponse", related(&found))
    }

    async fn events(&self, body: &[u8]) -> Result<Response<Vec<u8>>, Status> {
        let asked = decode(&self.history, "conform.v1.EventsRequest", body)?;
        let after = match asked["after"].as_str().unwrap_or_default() {
            "" => None,
            id => Some(
                Uuid::parse_str(id)
                    .map_err(|_| Status::invalid_argument("after: it is not a UUID"))?,
            ),
        };
        let of = match asked.get("object") {
            None => None,
            Some(o) => Some(object(o)?),
        };
        if let Some((object_type, _)) = &of {
            self.known(object_type)?;
        }
        let limit = match asked["limit"].as_i64().unwrap_or(0) {
            0 => PAGE,
            n if n < 0 => return Err(Status::invalid_argument("limit: it is below 0")),
            n => n.min(MAX_PAGE),
        };
        let events = self.database.ask(move |engine| {
            let of = of.as_ref().map(|(ty, id)| (ty.as_str(), id.as_str()));
            engine.history(after, of, limit, PAGE_BYTES)
        });
        let events = events.await.map_err(|e| match e {
            Failure::Engine(EngineError::BadValue { reason, .. }) => {
                Status::invalid_argument(format!("after: {reason}"))
            }
            e => status(e),
        })?;
        let events: Vec<Value> = events.iter().map(event).collect();
        let answer = json!({ "events": events });
        encode(&self.history, "conform.v1.EventsResponse", answer)
    }
}

fn object(v: &Value) -> Result<(String, String), Status> {
    let text = |field: &str| match v[field].as_str() {
        None | Some("") => Err(Status::invalid_argument(format!("{field}: it is empty"))),
        // Postgres would not take it, and no object has one.
        Some(s) if s.contains('\0') => Err(Status::invalid_argument(format!(
            "{field}: a text cannot hold the character U+0000"
        ))),
        Some(s) if s.len() > MAX_ID => Err(Status::invalid_argument(format!(
            "{field}: it has {} bytes, and {MAX_ID} is the most",
            s.len()
        ))),
        Some(s) => Ok(s.to_string()),
    };
    Ok((text("type")?, text("id")?))
}

fn related(found: &Related) -> Value {
    let relations = found.relations.iter().map(|l| {
        json!({
            "name": l.relation, "type": l.object_type, "id": l.id,
            "incoming": !l.outgoing, "qualifier": l.qualifier,
        })
    });
    json!({
        "type": found.object.object_type,
        "id": found.object.id,
        "state": found.object.state,
        "attributes": exact(&found.object.attributes),
        "relations": relations.collect::<Vec<_>>(),
    })
}

fn event(e: &LoggedEvent) -> Value {
    let objects = e.bindings.iter().flat_map(|(arc, ids)| {
        let ids = ids.iter();
        ids.map(move |id| json!({"arc": arc, "type": e.types[arc], "id": id}))
    });
    json!({
        "id": e.uuid.to_string(),
        "step": e.transition,
        "time": e.time,
        "objects": objects.collect::<Vec<_>>(),
        "request": exact(&e.request),
    })
}

/// `v` for a `google.protobuf.Struct`, whose numbers are doubles: an integer that a double may not
/// hold becomes text.
fn exact(v: &Value) -> Value {
    match v {
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), exact(v))).collect(),
        Value::Array(a) => a.iter().map(exact).collect(),
        Value::Number(n) if !n.is_f64() => {
            let fits = n.as_i64().is_some_and(|n| n.unsigned_abs() <= 1 << 53);
            match fits {
                true => v.clone(),
                false => json!(n.to_string()),
            }
        }
        _ => v.clone(),
    }
}

fn message(pool: &DescriptorPool, name: &str) -> MessageDescriptor {
    pool.get_message_by_name(name)
        .expect("a checked model has the messages of its rpcs")
}

fn decode(pool: &DescriptorPool, name: &str, body: &[u8]) -> Result<Value, Status> {
    let bad = |e: &dyn std::fmt::Display| Status::invalid_argument(format!("not a {name}: {e}"));
    let request = DynamicMessage::decode(message(pool, name), body).map_err(|e| bad(&e))?;
    let names = SerializeOptions::new().use_proto_field_name(true);
    request
        .serialize_with_options(serde_json::value::Serializer, &names)
        .map_err(|e| bad(&e))
}

fn encode(pool: &DescriptorPool, name: &str, answer: Value) -> Result<Response<Vec<u8>>, Status> {
    match DynamicMessage::deserialize(message(pool, name), answer) {
        Ok(answer) => Ok(Response::new(answer.encode_to_vec())),
        Err(e) => Err(internal(&format!("cannot write a {name}: {e}"))),
    }
}

/// The reason goes to the log and not to the caller, who cannot do anything with it.
fn internal(reason: &str) -> Status {
    say(&format!("internal error: {reason}"));
    Status::internal("an error in the server; its log says more")
}

fn status(failure: Failure) -> Status {
    let error = match failure {
        Failure::Engine(e) => e,
        Failure::NoDatabase(e) => {
            say(&format!("no database: {e}"));
            return Status::unavailable("the database cannot be reached; try again");
        }
        Failure::Busy => {
            return Status::unavailable("too many calls wait for the database; try again later")
        }
        Failure::Panic(e) => return internal(&e),
    };
    let code = match &error {
        EngineError::Rejected(v) => match v.kind.as_str() {
            "unknown_object" => Code::NotFound,
            "duplicate_object" => Code::AlreadyExists,
            "bad_parameter"
            | "binding_multiplicity"
            | "duplicate_binding"
            | "malformed_event"
            | "missing_parameter"
            | "object_identity" => Code::InvalidArgument,
            _ => Code::FailedPrecondition,
        },
        EngineError::BadValue { .. }
        | EngineError::BadBinding(_)
        | EngineError::EventIdReused { .. }
        | EngineError::Proto(_) => Code::InvalidArgument,
        EngineError::ModelMismatch { .. } => return Status::unavailable(
            "the database has another version of the model now: start this server with that one",
        ),
        _ => return internal(&error.to_string()),
    };
    Status::new(code, error.to_string())
}

#[derive(Clone)]
struct Calls(Arc<Server>);

impl<B> Service<http::Request<B>> for Calls
where
    B: Body + Send + 'static,
    B::Error: Into<StdError> + Send + 'static,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: http::Request<B>) -> Self::Future {
        let call = Call {
            server: self.0.clone(),
            rpc: request.uri().path().trim_start_matches('/').to_string(),
        };
        // Here and not in `Call`, which a request that cannot be read never reaches.
        let id = call.server.commands.contains_key(&call.rpc).then(|| {
            let new = || (Uuid::new_v4().to_string().parse()).expect("a UUID is ASCII");
            let id = request.headers_mut().entry(EVENT_ID);
            id.or_insert_with(new).clone()
        });
        let time = time_left(request.headers()).unwrap_or(Duration::MAX);
        Box::pin(async move {
            let mut grpc = tonic::server::Grpc::new(Raw).max_decoding_message_size(MAX_CALL);
            let answer = tokio::time::timeout(time, grpc.unary(call, request)).await;
            let mut answer = answer.unwrap_or_else(|_| {
                let text = match &id {
                    Some(_) => format!("the time of the call is over, and the transition may be recorded or not: repeat the call with the same {EVENT_ID}"),
                    None => "the time of the call is over".into(),
                };
                Status::deadline_exceeded(text).into_http()
            });
            let status = Status::from_header_map(answer.headers());
            if status.is_some_and(|s| s.code() == Code::OutOfRange) {
                let text = format!("the request is too long: {MAX_CALL} bytes are the most");
                answer = Status::invalid_argument(text).into_http();
            }
            if let Some(id) = id {
                answer.headers_mut().insert(EVENT_ID, id);
            }
            Ok(answer)
        })
    }
}

/// How long the caller waits for an answer, less the time to send it: tonic ends the call at the full time
/// itself, without the id.
fn time_left(headers: &http::HeaderMap) -> Option<Duration> {
    let text = headers.get("grpc-timeout")?.to_str().ok()?;
    let (number, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let one = match unit {
        "H" => Duration::from_secs(3600),
        "M" => Duration::from_secs(60),
        "S" => Duration::from_secs(1),
        "m" => Duration::from_millis(1),
        "u" => Duration::from_micros(1),
        "n" => Duration::from_nanos(1),
        _ => return None,
    };
    let time = one.checked_mul(number.parse().ok()?)?;
    Some(time - (time / 10).min(Duration::from_millis(100)))
}

struct Call {
    server: Arc<Server>,
    rpc: String,
}

impl tonic::server::UnaryService<Vec<u8>> for Call {
    type Response = Vec<u8>;
    type Future = BoxFuture<Response<Vec<u8>>, Status>;

    fn call(&mut self, request: Request<Vec<u8>>) -> Self::Future {
        let (server, rpc) = (self.server.clone(), self.rpc.clone());
        Box::pin(async move { server.answer(&rpc, request).await })
    }
}

#[derive(Clone, Copy)]
pub struct Raw;

impl Codec for Raw {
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

impl Encoder for Raw {
    type Item = Vec<u8>;
    type Error = Status;

    fn encode(&mut self, item: Vec<u8>, to: &mut EncodeBuf<'_>) -> Result<(), Status> {
        to.put_slice(&item);
        Ok(())
    }
}

impl Decoder for Raw {
    type Item = Vec<u8>;
    type Error = Status;

    fn decode(&mut self, from: &mut DecodeBuf<'_>) -> Result<Option<Vec<u8>>, Status> {
        let mut bytes = vec![0; from.remaining()];
        from.copy_to_slice(&mut bytes);
        Ok(Some(bytes))
    }
}
