//! `conform serve --service`: the calls to the users' own services, which are real gRPC servers here.
#![allow(clippy::result_large_err)] // tonic's Status

mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;

use common::*;
use conform_engine::Model;
use conform_server::deliver;
use conform_test_client::conform::v1::history_client::HistoryClient;
use conform_test_client::conform::v1::{Event, EventsRequest};
use conform_test_client::notify::{self, notify_server};
use conform_test_client::timeout::v1::{self as timeout, orders_client, orders_server};
use conform_test_client::todo::{self, todo_client::TodoClient, todo_server};
use server::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tonic::codegen::BoxFuture;
use tonic::transport::server::TcpIncoming;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};
use uuid::Uuid;

#[derive(Clone, Debug)]
struct Arrival {
    rpc: &'static str,
    id: String,
    time: String,
    made: BTreeMap<String, Vec<String>>,
    request: String,
}

enum Said {
    Arrived(Arrival),
    Accepted(String),
}

type Rule = dyn Fn(Arrival, usize) -> BoxFuture<(), Status> + Send + Sync;

#[derive(Clone)]
struct Service {
    said: Arc<Mutex<Vec<Said>>>,
    rule: Arc<Rule>,
}

impl Service {
    fn new(rule: impl Fn(Arrival, usize) -> BoxFuture<(), Status> + Send + Sync + 'static) -> Self {
        Service {
            said: Arc::default(),
            rule: Arc::new(rule),
        }
    }

    fn willing() -> Service {
        Service::new(|_, _| Box::pin(async { Ok(()) }))
    }

    fn moody() -> Service {
        Service::new(|call, seen| {
            let dice = Uuid::parse_str(&call.id).unwrap().into_bytes();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(u64::from(dice[15] % 16))).await;
                match dice[seen % 6] < 32 {
                    true => Err(Status::internal("a bad day")),
                    false => Ok(()),
                }
            })
        })
    }

    fn serve_on(&self, address: &str) -> String {
        run(async {
            let listener = tokio::net::TcpListener::bind(address).await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let served = tonic::transport::Server::builder()
                .add_service(todo_server::TodoServer::new(self.clone()))
                .add_service(notify_server::NotifyServer::new(self.clone()))
                .add_service(orders_server::OrdersServer::new(self.clone()))
                .serve_with_incoming(TcpIncoming::from(listener));
            tokio::spawn(served);
            address
        })
    }

    fn serve(&self) -> String {
        self.serve_on("127.0.0.1:0")
    }

    async fn take<T: Debug, R: Default>(
        &self,
        rpc: &'static str,
        request: Request<T>,
    ) -> Result<Response<R>, Status> {
        let metadata = request.metadata();
        let text = |name: &str| metadata.get(name).unwrap().to_str().unwrap().to_string();
        let mut made: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (key, value) in metadata.clone().into_headers().iter() {
            if let Some(field) = key.as_str().strip_prefix("conform-new-") {
                let ids = made.entry(field.to_string()).or_default();
                ids.push(value.to_str().unwrap().to_string());
            }
        }
        let call = Arrival {
            rpc,
            id: text("conform-event-id"),
            time: text("conform-event-time"),
            made,
            request: format!("{:?}", request.get_ref()),
        };
        let seen = self.arrivals().iter().filter(|a| a.id == call.id).count();
        self.said.lock().unwrap().push(Said::Arrived(call.clone()));
        let id = call.id.clone();
        (self.rule)(call, seen).await?;
        self.said.lock().unwrap().push(Said::Accepted(id));
        Ok(Response::new(R::default()))
    }

    fn arrivals(&self) -> Vec<Arrival> {
        let said = self.said.lock().unwrap();
        let arrived = said.iter().filter_map(|s| match s {
            Said::Arrived(a) => Some(a.clone()),
            Said::Accepted(_) => None,
        });
        arrived.collect()
    }

    fn rpcs(&self) -> Vec<&'static str> {
        self.arrivals().iter().map(|a| a.rpc).collect()
    }

    fn got(&self, rpc: &str) -> Arrival {
        until(&format!("{rpc} arrives"), || {
            self.arrivals().into_iter().find(|a| a.rpc == rpc)
        })
    }
}

macro_rules! service {
    ($of:path, $($rpc:ident: $request:ty => $response:ty = $name:literal;)*) => {
        #[tonic::async_trait]
        impl $of for Service {
            $(async fn $rpc(&self, r: Request<$request>) -> Result<Response<$response>, Status> {
                self.take($name, r).await
            })*
        }
    };
}

service! { todo_server::Todo,
    add_person: todo::AddPersonRequest => todo::AddPersonResponse = "AddPerson";
    add_task: todo::AddTaskRequest => todo::AddTaskResponse = "AddTask";
    start: todo::StartRequest => todo::StartResponse = "Start";
    finish: todo::FinishRequest => todo::FinishResponse = "Finish";
    leave: todo::LeaveRequest => todo::LeaveResponse = "Leave";
}

service! { notify_server::Notify,
    add_notice: notify::AddNoticeRequest => notify::AddNoticeResponse = "AddNotice";
    mark_sent: notify::MarkSentRequest => notify::MarkSentResponse = "MarkSent";
}

service! { orders_server::Orders,
    place: timeout::PlaceRequest => timeout::PlaceResponse = "Place";
    pay: timeout::OrderRequest => timeout::OrderResponse = "Pay";
    reschedule: timeout::RescheduleRequest => timeout::OrderResponse = "Reschedule";
    hold: timeout::OrderRequest => timeout::OrderResponse = "Hold";
    resume: timeout::OrderRequest => timeout::OrderResponse = "Resume";
    ship: timeout::OrderRequest => timeout::OrderResponse = "Ship";
    expire: timeout::OrderRequest => timeout::OrderResponse = "Expire";
}

fn nobody() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

struct App {
    _dir: TempDir,
    folder: PathBuf,
    dsn: String,
}

impl App {
    fn todo(name: &str) -> App {
        let dir = temp(name);
        let folder = todo_app(&dir.0);
        let dsn = database();
        App {
            _dir: dir,
            folder,
            dsn,
        }
    }

    fn orders(name: &str) -> App {
        let dir = temp(name);
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../conform-engine/tests/fixtures/timeout.proto"
        );
        let source = std::fs::read_to_string(path).unwrap();
        let folder = proved(&dir.0, "timeout", &[("timeout.proto", &source)]);
        let dsn = database();
        App {
            _dir: dir,
            folder,
            dsn,
        }
    }

    fn try_serve(&self, services: &[&str]) -> Result<Server, Vec<String>> {
        Server::start_with(&self.folder, &self.dsn, "127.0.0.1:0", services)
    }

    fn serve(&self, services: &[(&str, &str)]) -> (Server, Caller) {
        let services = services.iter().map(|(net, at)| format!("{net}={at}"));
        let services: Vec<String> = services.collect();
        let services: Vec<&str> = services.iter().map(String::as_str).collect();
        let server = self.try_serve(&services);
        let server = server.unwrap_or_else(|e| panic!("{e:#?}"));
        let caller = Caller(server.channel());
        (server, caller)
    }

    fn deliver(&self, service: &str, limit: Duration) -> deliver::Calls {
        let f = files(&self.folder);
        let certificate = std::str::from_utf8(&f["certificate.json"]).unwrap();
        let model = Model::load_verified(&f["model.pb"], &f["model.cel.json"], certificate);
        let model = model.unwrap();
        let services = deliver::parse(&model, &[service.to_string()]).unwrap();
        deliver::start(services, &self.dsn, &model, limit).unwrap()
    }

    fn calls(&self) -> i64 {
        let mut c = connect(&self.dsn);
        let row = c.query_one("SELECT count(*) FROM call", &[]).unwrap();
        row.get(0)
    }

    fn all_delivered(&self) {
        until("every call is answered", || {
            (self.calls() == 0).then_some(())
        });
    }
}

#[derive(Clone)]
struct Caller(Channel);

impl Caller {
    fn todo(&self) -> TodoClient<Channel> {
        TodoClient::new(self.0.clone())
    }

    fn person(&self, id: &str) {
        let person_id = id.into();
        run(self.todo().add_person(todo::AddPersonRequest { person_id })).unwrap();
    }

    fn task(&self, id: &str) {
        self.task_of(id, "ann");
    }

    fn task_of(&self, id: &str, person: &str) {
        let (task_id, person_id) = (id.into(), person.into());
        run(self
            .todo()
            .add_task(todo::AddTaskRequest { task_id, person_id }))
        .unwrap();
    }

    fn start(&self, task: &str, person: &str) -> String {
        let (task_id, person_id) = (task.into(), person.into());
        let request = todo::StartRequest { task_id, person_id };
        let answer = run(self.todo().start(request)).unwrap();
        let id = answer.metadata().get("conform-event-id").unwrap();
        id.to_str().unwrap().to_string()
    }

    fn finish(&self, task: &str, person: &str) {
        let (task_id, person_id) = (task.into(), person.into());
        let request = todo::FinishRequest { task_id, person_id };
        run(self.todo().finish(request)).unwrap();
    }

    fn leave(&self, person: &str) {
        let person_id = person.into();
        run(self.todo().leave(todo::LeaveRequest { person_id })).unwrap();
    }

    fn events(&self) -> Vec<Event> {
        let mut client = HistoryClient::new(self.0.clone());
        let limit = 1000;
        let all = EventsRequest {
            limit,
            ..Default::default()
        };
        run(client.events(all)).unwrap().into_inner().events
    }

    fn event(&self, step: &str) -> Event {
        until(&format!("{step} is recorded"), || {
            self.events().into_iter().find(|e| e.step == step)
        })
    }

    fn assert_order(&self, service: &Service) {
        let mut last: HashMap<(String, String), String> = HashMap::new();
        let mut before: HashMap<String, Vec<String>> = HashMap::new();
        for e in self.events() {
            if e.objects.iter().any(|o| o.r#type == "Notice") {
                continue;
            }
            let earlier = e
                .objects
                .into_iter()
                .filter_map(|o| last.insert((o.r#type, o.id), e.id.clone()));
            before.insert(e.id.clone(), earlier.collect());
        }
        let mut accepted = HashSet::new();
        for said in service.said.lock().unwrap().iter() {
            match said {
                Said::Arrived(a) => {
                    for earlier in &before[&a.id] {
                        assert!(accepted.contains(earlier), "too early: {a:?}");
                    }
                }
                Said::Accepted(id) => {
                    accepted.insert(id.clone());
                }
            }
        }
        assert_eq!(accepted, before.into_keys().collect());
    }
}

#[test]
fn the_service_gets_the_step() {
    let app = App::todo("gets");
    let service = Service::willing();
    let (_server, caller) = app.serve(&[("todo", &service.serve())]);
    caller.person("ann");
    caller.task("milk");
    let id = caller.start("milk", "ann");
    let got = service.got("Start");
    assert_eq!(got.id, id);
    let request = todo::StartRequest {
        task_id: "milk".into(),
        person_id: "ann".into(),
    };
    assert_eq!(got.request, format!("{request:?}"));
    assert_eq!(got.made, BTreeMap::new());
    let time: prost_types::Timestamp = got.time.parse().unwrap();
    assert_eq!(Some(time), caller.event("Start").time);
    caller.finish("milk", "ann");
    caller.event("AddNotice");
    app.all_delivered();
    let mut rpcs = service.rpcs();
    rpcs.sort();
    assert_eq!(rpcs, ["AddPerson", "AddTask", "Finish", "Start"]);
}

#[test]
fn every_cause_is_delivered() {
    let app = App::todo("causes");
    let service = Service::willing();
    let address = service.serve();
    let (_server, caller) = app.serve(&[("todo", &address), ("notify", &address)]);
    caller.person("ann");
    caller.task("milk");
    caller.start("milk", "ann");
    caller.finish("milk", "ann");
    let got = service.got("AddNotice");
    assert_eq!(got.id, caller.event("AddNotice").id);
    assert!(got.request.contains("milk"), "{got:?}");

    let app = App::orders("causes-deadline");
    let (server, caller) = app.serve(&[("timeout.v1", &address)]);
    let order_id = place(&server, 1);
    let mut orders = orders_client::OrdersClient::new(server.channel());
    let order = timeout::OrderRequest { order_id };
    run(orders.pay(order.clone())).unwrap();
    let got = service.got("Expire");
    assert_eq!(got.id, caller.event("Expire").id);
    assert_eq!(got.request, format!("{order:?}"));
}

fn place(server: &Server, seconds: i64) -> String {
    let lead_time = Some(prost_types::Duration { seconds, nanos: 0 });
    let mut orders = orders_client::OrdersClient::new(server.channel());
    let placed = run(orders.place(timeout::PlaceRequest { lead_time }));
    placed.unwrap().into_inner().order_id
}

#[test]
fn ids_made_by_conform_are_sent() {
    let service = Service::willing();
    let address = service.serve();
    let app = App::orders("ids");
    let (server, _) = app.serve(&[("timeout.v1", &address)]);
    let order_id = place(&server, 100);
    let made = BTreeMap::from([("order_id".to_string(), vec![order_id])]);
    assert_eq!(service.got("Place").made, made);

    let app = App::todo("ids-message");
    let (_server, caller) = app.serve(&[("notify", &address)]);
    caller.person("ann");
    caller.task("milk");
    caller.start("milk", "ann");
    caller.finish("milk", "ann");
    let notice = caller.event("AddNotice").objects[0].id.clone();
    let made = BTreeMap::from([("notice_id".to_string(), vec![notice])]);
    assert_eq!(service.got("AddNotice").made, made);
}

#[test]
fn a_service_that_was_down_gets_it_later() {
    let app = App::todo("down");
    let address = nobody();
    let (mut server, caller) = app.serve(&[("todo", &address)]);
    caller.person("ann");
    caller.task("milk");
    caller.start("milk", "ann");
    let line = until("the log names the call", || server.said("AddPerson"));
    let why = format!("cannot reach todo at {address}: connection refused; next try in 1 s");
    assert!(line.contains("AddPerson of Person ann: "), "{line}");
    assert!(line.contains(&why), "{line}");
    let calls = |server: &Server| server.said("waiting for the service of todo");
    assert_eq!(calls(&server), None);
    std::thread::sleep(Duration::from_millis(3500));
    let lines = server.log().into_iter().filter(|l| l.contains("AddPerson"));
    assert_eq!(lines.count(), 1);
    assert_eq!(app.calls(), 3);

    server.kill();
    let (server, caller) = app.serve(&[("todo", &address)]);
    assert!(calls(&server).unwrap().contains(" 3 calls"));
    until("the log names the call again", || server.said("AddPerson"));

    let service = Service::willing();
    service.serve_on(&address);
    app.all_delivered();
    caller.assert_order(&service);
    let again = |l: &String| l.contains("todo takes calls again");
    assert_eq!(server.log().iter().filter(|l| again(l)).count(), 1);
}

#[test]
fn killed_before_the_call() {
    let app = App::todo("killed-before");
    let address = nobody();
    let (mut server, caller) = app.serve(&[("todo", &address)]);
    caller.person("ann");
    let id = caller.event("AddPerson").id;
    server.kill();
    let service = Service::willing();
    service.serve_on(&address);
    let (_server, _) = app.serve(&[("todo", &address)]);
    app.all_delivered();
    let got = service.arrivals();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, id);
}

#[test]
fn killed_after_the_call_repeats_the_same_id() {
    let app = App::todo("killed-after");
    let service = Service::new(|_, seen| {
        Box::pin(async move {
            match seen {
                0 => std::future::pending().await,
                _ => Ok(()),
            }
        })
    });
    let address = service.serve();
    let (mut server, caller) = app.serve(&[("todo", &address)]);
    caller.person("ann");
    let id = caller.event("AddPerson").id;
    service.got("AddPerson");
    server.kill();
    let (_server, _) = app.serve(&[("todo", &address)]);
    app.all_delivered();
    let ids: Vec<String> = service.arrivals().into_iter().map(|a| a.id).collect();
    assert_eq!(ids, [id.clone(), id]);
}

fn waiting(name: &str) -> (App, Server, Caller) {
    let app = App::todo(name);
    let (mut named, _) = app.serve(&[("todo", &nobody())]);
    named.kill();
    let (server, caller) = app.serve(&[]);
    (app, server, caller)
}

#[test]
fn an_attempt_has_an_end() {
    let (app, _server, caller) = waiting("end");
    caller.person("ann");
    let service = Service::new(|_, seen| {
        Box::pin(async move {
            match seen {
                0 => std::future::pending().await,
                _ => Ok(()),
            }
        })
    });
    let began = Instant::now();
    let limit = Duration::from_millis(500);
    let _calls = app.deliver(&format!("todo={}", service.serve()), limit);
    until("it is made again", || {
        (service.arrivals().len() == 2).then_some(())
    });
    assert!(began.elapsed() >= limit + Duration::from_secs(1));
    app.all_delivered();
}

#[test]
fn a_service_that_does_not_answer_is_not_unreachable() {
    let (app, _server, caller) = waiting("slow");
    caller.person("ann");
    let service = Service::new(|_, _| Box::pin(std::future::pending()));
    let at = service.serve();
    let limit = Duration::from_millis(50);
    let _calls = app.deliver(&format!("todo={at}"), limit);
    // More than one attempt: three clocks have the same limit, and any can be first.
    let error = "SELECT error FROM call WHERE attempts >= $1";
    for attempts in 1..=3 {
        let row = until("it is tried again", || {
            connect(&app.dsn).query_opt(error, &[&attempts]).unwrap()
        });
        let want = format!("todo at {at} did not answer in 50ms");
        assert_eq!(row.get::<_, String>(0), want);
    }
}

#[test]
fn calls_that_hang_do_not_starve_the_others() {
    let (app, _server, caller) = waiting("hang");
    (0..48).for_each(|i| caller.task(&format!("hangs {i}")));
    caller.person("ann");
    let service = Service::new(|call, _| {
        Box::pin(async move {
            match call.request.contains("hangs") {
                true => std::future::pending().await,
                false => Ok(()),
            }
        })
    });
    let at = format!("todo={}", service.serve());
    let _calls = app.deliver(&at, Duration::from_millis(1500));
    service.got("AddPerson");
    let before = service.arrivals().into_iter();
    let before = before.take_while(|a| a.rpc != "AddPerson").map(|a| a.id);
    let mut before: Vec<String> = before.collect();
    let arrived = before.len();
    before.sort();
    before.dedup();
    assert_eq!(arrived, before.len(), "one came twice before ann came once");
}

#[test]
fn an_address_of_conform_itself_is_no_service() {
    let (app, _, _) = waiting("itself");
    let (itself, _) = app.serve(&[]);
    let (server, caller) = app.serve(&[("todo", &itself.address)]);
    caller.person("ann");
    let line = until("the log says so", || server.said("AddPerson"));
    assert!(line.contains("a Conform server"), "{line}");
    assert_eq!(app.calls(), 1);
}

struct Talker;

#[tonic::async_trait]
impl notify_server::Notify for Talker {
    async fn add_notice(
        &self,
        _: Request<notify::AddNoticeRequest>,
    ) -> Result<Response<notify::AddNoticeResponse>, Status> {
        let notice_id = "x".repeat(5 << 20);
        Ok(Response::new(notify::AddNoticeResponse { notice_id }))
    }

    async fn mark_sent(
        &self,
        _: Request<notify::MarkSentRequest>,
    ) -> Result<Response<notify::MarkSentResponse>, Status> {
        Ok(Response::new(notify::MarkSentResponse::default()))
    }
}

#[test]
fn a_large_response_ends_the_call_too() {
    let app = App::todo("large");
    let address = run(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let service = notify_server::NotifyServer::new(Talker);
        let served = tonic::transport::Server::builder().add_service(service);
        tokio::spawn(served.serve_with_incoming(TcpIncoming::from(listener)));
        address
    });
    let (server, caller) = app.serve(&[("notify", &address)]);
    caller.person("ann");
    caller.task("milk");
    caller.start("milk", "ann");
    caller.finish("milk", "ann");
    caller.event("AddNotice");
    app.all_delivered();
    assert_eq!(server.said("next try"), None);
}

fn work(callers: &[Caller], rounds: usize) {
    let mut turn = callers.iter().cycle();
    let mut next = || turn.next().unwrap();
    let people: Vec<String> = (0..10).map(|p| format!("person {p}")).collect();
    people.iter().for_each(|p| next().person(p));
    for round in 0..rounds {
        for person in &people {
            let task = format!("task {round} of {person}");
            next().task_of(&task, person);
            next().start(&task, person);
            next().finish(&task, person);
        }
    }
    people.iter().for_each(|p| next().leave(p));
}

#[test]
fn one_object_in_order() {
    let app = App::todo("order");
    let service = Service::moody();
    let (_server, caller) = app.serve(&[("todo", &service.serve())]);
    work(std::slice::from_ref(&caller), 6);
    app.all_delivered();
    caller.assert_order(&service);
    assert!(service.arrivals().len() > 200, "none failed");
}

#[test]
fn two_servers_do_not_break_the_order() {
    let app = App::todo("order-two");
    let service = Service::moody();
    let address = service.serve();
    let (_one, one) = app.serve(&[("todo", &address)]);
    let (mut two, other) = app.serve(&[("todo", &address)]);
    work(&[one.clone(), other], 3);
    two.kill();
    app.all_delivered();
    one.assert_order(&service);
}

#[test]
fn a_stuck_object_blocks_only_itself() {
    let app = App::todo("stuck");
    let service = Service::new(|call, _| {
        Box::pin(async move {
            match call.request.contains("milk") {
                true => std::future::pending().await,
                false => Ok(()),
            }
        })
    });
    let (_server, caller) = app.serve(&[("todo", &service.serve())]);
    caller.person("ann");
    caller.task("milk");
    service.got("AddTask");
    let began = Instant::now();
    caller.start("milk", "ann");
    caller.person("bo");
    caller.task_of("bread", "bo");
    caller.start("bread", "bo");
    caller.finish("bread", "bo");
    service.got("Finish");
    caller.event("AddNotice");
    let took = began.elapsed();
    assert!(took < Duration::from_secs(25), "{took:?}");
    let starts = service.arrivals().into_iter().filter(|a| a.rpc == "Start");
    let starts: Vec<String> = starts.map(|a| a.request).collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(starts[0].contains("bread"), "{starts:?}");
    until("the calls for milk are left", || {
        (app.calls() == 2).then_some(())
    });
}

#[test]
fn unimplemented_is_not_success() {
    let app = App::todo("unimplemented");
    let service = Service::new(|_, seen| {
        Box::pin(async move {
            match seen {
                0 => Err(Status::unimplemented("not written yet")),
                _ => Ok(()),
            }
        })
    });
    let (server, caller) = app.serve(&[("todo", &service.serve())]);
    caller.person("ann");
    app.all_delivered();
    let arrivals = service.arrivals();
    assert_eq!(arrivals.len(), 2);
    assert_eq!(arrivals[0].id, arrivals[1].id);
    let line = until("the log says so", || server.said("not written yet"));
    let why =
        "AddPerson of Person ann: todo answered Unimplemented: not written yet; next try in 1 s";
    assert!(line.contains(why), "{line}");
}

#[test]
fn the_service_reports_back() {
    let app = App::todo("reports");
    let conform: Arc<OnceLock<Caller>> = Arc::default();
    let service = Service::new({
        let conform = conform.clone();
        move |call, _| {
            let conform = conform.clone();
            Box::pin(async move {
                if call.rpc == "Start" {
                    let (task_id, person_id) = ("milk".into(), "ann".into());
                    let done = todo::FinishRequest { task_id, person_id };
                    conform.get().unwrap().todo().finish(done).await?;
                }
                Ok(())
            })
        }
    });
    let (_server, caller) = app.serve(&[("todo", &service.serve())]);
    let _ = conform.set(caller.clone());
    caller.person("ann");
    caller.task("milk");
    let began = Instant::now();
    caller.start("milk", "ann");
    app.all_delivered();
    let took = began.elapsed();
    assert!(took < Duration::from_secs(25), "{took:?}");
    assert_eq!(service.rpcs()[2..], ["Start", "Finish"]);
    caller.assert_order(&service);
}

#[test]
fn an_unknown_service_does_not_start() {
    let app = App::todo("unknown");
    let refused = |services: &[&str]| {
        let refused = app.try_serve(services).err().expect("it does not start");
        refused.join("\n")
    };
    let said = refused(&["todos=localhost:7500"]);
    assert!(said.contains("notify, todo"), "{said}");
    let said = refused(&["app=localhost:7500"]);
    assert!(said.contains("notify, todo"), "{said}");
    for bad in ["todo", "todo=", "todo=localhost", "todo=http://a:1", "=a:1"] {
        let said = refused(&[bad]);
        assert!(said.contains("PACKAGE=HOST:PORT"), "{bad}: {said}");
    }
    let said = refused(&["todo=localhost:1", "todo=localhost:2"]);
    assert!(said.contains("twice"), "{said}");
}

#[test]
fn steps_from_before_the_service_are_counted_and_not_sent() {
    let app = App::todo("before");
    let (mut server, caller) = app.serve(&[]);
    caller.person("ann");
    caller.task("milk");
    server.kill();
    let service = Service::willing();
    let address = service.serve();
    let (mut server, caller) = app.serve(&[("todo", &address)]);
    let line = server
        .said("2 transitions of todo")
        .expect("a line about them");
    assert!(line.contains("not be sent"), "{line}");
    caller.start("milk", "ann");
    app.all_delivered();
    assert_eq!(service.rpcs(), ["Start"]);
    server.kill();
    let (server, _) = app.serve(&[("todo", &address)]);
    assert_eq!(server.said("not be sent"), Some(line));
}

#[test]
fn one_is_not_many() {
    let app = App::todo("one");
    let (mut server, caller) = app.serve(&[]);
    caller.person("ann");
    server.kill();
    let (server, _) = app.serve(&[("todo", &nobody())]);
    server.said("1 transition of todo").expect("one step");
}

#[test]
fn a_server_that_does_not_name_the_service_keeps_its_calls() {
    let app = App::todo("unnamed");
    let service = Service::willing();
    let address = service.serve();
    let (_old, early) = app.serve(&[]);
    let (mut named, _) = app.serve(&[("todo", &address)]);
    early.person("ann");
    service.got("AddPerson");
    app.all_delivered();
    named.kill();
    let (unnamed, caller) = app.serve(&[]);
    let line = unnamed.said("todo").expect("a line about it");
    assert!(line.contains("--service todo=HOST:PORT"), "{line}");
    caller.task("milk");
    early.task("bread");
    assert_eq!(app.calls(), 2);
    let (_named, _) = app.serve(&[("todo", &address)]);
    app.all_delivered();
    assert_eq!(service.arrivals().len(), 3);
}
