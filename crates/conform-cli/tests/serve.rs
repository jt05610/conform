//! `conform serve`, called as its users call it: through generated gRPC clients, on a real Postgres.
#![allow(clippy::result_large_err)] // tonic's Status

mod common;
#[path = "common/server.rs"]
mod server;

use common::*;
use conform_test_client::conform::v1::history_client::HistoryClient;
use conform_test_client::conform::v1::{self as history, EventsRequest, GetRequest};
use conform_test_client::notify::{notify_client::NotifyClient, MarkSentRequest};
use conform_test_client::timeout::v1 as timeout;
use conform_test_client::todo::{self, todo_client::TodoClient};
use server::*;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tonic::transport::Channel;
use tonic::{Code, Response, Status};
use uuid::Uuid;

#[derive(Clone)]
struct Caller(tonic::transport::Channel);

type Answer<T> = Result<Response<T>, Status>;

impl Caller {
    fn to(server: &Server) -> Caller {
        Caller(server.channel())
    }

    fn todo(&self) -> TodoClient<tonic::transport::Channel> {
        TodoClient::new(self.0.clone())
    }

    fn person(&self, id: &str) -> Answer<todo::AddPersonResponse> {
        let person_id = id.into();
        run(self.todo().add_person(todo::AddPersonRequest { person_id }))
    }

    fn task(&self, id: &str) -> Answer<todo::AddTaskResponse> {
        self.task_of(id, "ann")
    }

    fn task_of(&self, id: &str, person: &str) -> Answer<todo::AddTaskResponse> {
        let (task_id, person_id) = (id.into(), person.into());
        run(self
            .todo()
            .add_task(todo::AddTaskRequest { task_id, person_id }))
    }

    fn start(&self, task: &str, person: &str) -> Answer<todo::StartResponse> {
        run(self.todo().start(start(task, person)))
    }

    fn finish(&self, task: &str, person: &str) -> Answer<todo::FinishResponse> {
        let (task_id, person_id) = (task.into(), person.into());
        run(self
            .todo()
            .finish(todo::FinishRequest { task_id, person_id }))
    }

    fn get(&self, r#type: &str, id: &str) -> Result<history::GetResponse, Status> {
        let (r#type, id) = (r#type.into(), id.into());
        let mut client = HistoryClient::new(self.0.clone());
        run(client.get(GetRequest { r#type, id })).map(Response::into_inner)
    }

    fn state(&self, r#type: &str, id: &str) -> String {
        self.get(r#type, id).unwrap().state
    }

    fn ask_events(&self, request: EventsRequest) -> Result<Vec<history::Event>, Status> {
        let mut client = HistoryClient::new(self.0.clone());
        run(client.events(request)).map(|r| r.into_inner().events)
    }

    fn events(&self) -> Vec<history::Event> {
        self.ask_events(EventsRequest::default()).unwrap()
    }

    fn notices(&self) -> Vec<String> {
        let all = EventsRequest {
            limit: 1000,
            ..Default::default()
        };
        let events = self.ask_events(all).unwrap().into_iter();
        let made = events.filter(|e| e.step == "AddNotice");
        made.map(|e| e.objects[0].id.clone()).collect()
    }
}

fn start(task: &str, person: &str) -> todo::StartRequest {
    let (task_id, person_id) = (task.into(), person.into());
    todo::StartRequest { task_id, person_id }
}

fn event_id<T>(response: &Response<T>) -> String {
    let id = response.metadata().get("conform-event-id").unwrap();
    id.to_str().unwrap().to_string()
}

fn steps(events: &[history::Event]) -> Vec<&str> {
    events.iter().map(|e| e.step.as_str()).collect()
}

fn app(name: &str) -> (TempDir, String, Server, Caller) {
    let dir = temp(name);
    let folder = todo_app(&dir.0);
    let dsn = database();
    let server = Server::start(&folder, &dsn);
    let caller = Caller::to(&server);
    caller.person("ann").unwrap();
    caller.task("milk").unwrap();
    (dir, dsn, server, caller)
}

#[test]
fn a_step_over_grpc() {
    let (_dir, _, server, caller) = app("step");
    let answer = caller.start("milk", "ann").unwrap();
    assert!(Uuid::parse_str(&event_id(&answer)).is_ok());
    assert_eq!(caller.state("Task", "milk"), "doing");
    assert_eq!(caller.state("Person", "ann"), "busy");
    let milk = caller.get("Task", "milk").unwrap();
    assert!(format!("{milk:?}").contains("ann"), "{milk:?}");
    let to = |path: &'static str| {
        let mut grpc = tonic::client::Grpc::new(server.channel());
        run(async {
            grpc.ready().await.unwrap();
            let codec = tonic_prost::ProstCodec::<(), ()>::default();
            let path = tonic::codegen::http::uri::PathAndQuery::from_static(path);
            grpc.unary(tonic::Request::new(()), path, codec).await
        })
    };
    let (code, text) = refusal(to("/notify.Notify/AddNotice"));
    assert_eq!(code, Code::Unimplemented);
    assert!(text.contains("todo.TaskFinished"), "{text}");
    let (code, _) = refusal(to("/todo.Todo/Nothing"));
    assert_eq!(code, Code::Unimplemented);
}

#[test]
fn reflection_describes_what_is_served() {
    use tonic_reflection::pb::v1::server_reflection_request::MessageRequest;
    use tonic_reflection::pb::v1::server_reflection_response::MessageResponse;
    use tonic_reflection::pb::v1::{
        server_reflection_client::ServerReflectionClient, ServerReflectionRequest,
    };
    let (_dir, _, server, _) = app("reflection");
    let ask = |request: MessageRequest| {
        let request = ServerReflectionRequest {
            host: String::new(),
            message_request: Some(request),
        };
        let mut client = ServerReflectionClient::new(server.channel());
        run(async {
            let requests = tonic::codegen::tokio_stream::iter([request]);
            let answers = client.server_reflection_info(requests).await.unwrap();
            let answer = answers.into_inner().message().await.unwrap().unwrap();
            answer.message_response.unwrap()
        })
    };
    let MessageResponse::ListServicesResponse(list) = ask(MessageRequest::ListServices("".into()))
    else {
        panic!("no list")
    };
    let mut names: Vec<_> = list.service.into_iter().map(|s| s.name).collect();
    names.sort();
    assert_eq!(names, ["conform.v1.History", "notify.Notify", "todo.Todo"]);
    for symbol in ["todo.Todo", "todo.StartRequest", "conform.v1.Event"] {
        let answer = ask(MessageRequest::FileContainingSymbol(symbol.into()));
        assert!(
            matches!(answer, MessageResponse::FileDescriptorResponse(_)),
            "{symbol}: {answer:?}"
        );
    }
}

#[test]
fn two_callers_one_winner() {
    let (_dir, _, server, caller) = app("race");
    let other = Caller::to(&server);
    for round in 0..50 {
        let person = format!("person {round}");
        let tasks = [format!("a {round}"), format!("b {round}")];
        caller.person(&person).unwrap();
        for task in &tasks {
            caller.task_of(task, &person).unwrap();
        }
        let (mut one, mut two) = (caller.todo(), other.todo());
        let (one, two) = run(async {
            tokio::join!(
                one.start(start(&tasks[0], &person)),
                two.start(start(&tasks[1], &person))
            )
        });
        assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
        let (states, lost) = match one.is_ok() {
            true => (["doing", "todo"], two),
            false => (["todo", "doing"], one),
        };
        let expected = format!("Start: {person} is busy, not free");
        assert_eq!(refusal(lost), (Code::FailedPrecondition, expected));
        assert_eq!([0, 1].map(|i| caller.state("Task", &tasks[i])), states);
    }
}

#[test]
fn refusal_names_objects_as_the_user_does() {
    let (_dir, _, _server, caller) = app("refusal");
    caller.start("milk", "ann").unwrap();
    caller.task("bread").unwrap();
    let said = |code: Code, text: &str| (code, text.to_string());
    assert_eq!(
        refusal(caller.start("bread", "ann")),
        said(Code::FailedPrecondition, "Start: ann is busy, not free")
    );
    assert_eq!(
        refusal(caller.start("eggs", "ann")),
        said(Code::NotFound, "Start: there is no Task eggs")
    );
    assert_eq!(
        refusal(caller.task("milk")),
        said(Code::AlreadyExists, "AddTask: there is a Task milk already")
    );
    for bad in [String::new(), "x".repeat(513), "a\0b".into()] {
        let (code, text) = refusal(caller.task(&bad));
        assert_eq!(code, Code::InvalidArgument, "{text}");
        assert!(text.contains("task_id"), "{text}");
    }
    let request = with_id("not a uuid", start("bread", "ann"));
    let (code, text) = refusal(run(caller.todo().start(request)));
    assert_eq!(code, Code::InvalidArgument, "{text}");
    let id = Uuid::new_v4().to_string();
    let request = with_id(&id, start("bread", "ann"));
    let status = run(caller.todo().start(request)).unwrap_err();
    assert_eq!(status.metadata().get("conform-event-id").unwrap(), &id);
}

/// The task holds the id of its person, so nobody can finish the task of another.
#[test]
fn nobody_finishes_the_task_of_another() {
    let (_dir, _, _server, caller) = app("another");
    caller.person("bob").unwrap();
    caller.task_of("bread", "bob").unwrap();
    caller.start("milk", "ann").unwrap();
    caller.start("bread", "bob").unwrap();
    let (code, text) = refusal(caller.finish("milk", "bob"));
    assert_eq!(code, Code::FailedPrecondition, "{text}");
    assert_eq!(caller.state("Task", "milk"), "doing");
    caller.finish("milk", "ann").unwrap();
}

#[test]
fn a_repeated_id_gets_the_first_answer() {
    let (_dir, _, _server, caller) = app("repeat");
    let id = Uuid::new_v4().to_string();
    let call = |request| run(caller.todo().start(with_id(&id, request)));
    let first = call(start("milk", "ann")).unwrap();
    let again = call(start("milk", "ann")).unwrap();
    assert_eq!(
        (event_id(&first), event_id(&again)),
        (id.clone(), id.clone())
    );
    let before = caller.events().len();
    let (code, text) = refusal(call(start("bread", "ann")));
    assert_eq!(code, Code::InvalidArgument, "{text}");
    let person = todo::AddPersonRequest {
        person_id: "bo".into(),
    };
    let (code, text) = refusal(run(caller.todo().add_person(with_id(&id, person))));
    assert_eq!(code, Code::InvalidArgument, "{text}");
    assert_eq!(caller.events().len(), before);
}

#[test]
fn history_has_every_step_in_order() {
    let (_dir, _, _server, caller) = app("history");
    let started = event_id(&caller.start("milk", "ann").unwrap());
    assert!(caller.start("milk", "ann").is_err());
    let events = caller.events();
    assert_eq!(steps(&events), ["AddPerson", "AddTask", "Start"]);
    let last = &events[2];
    assert_eq!(last.id, started);
    let objects = last.objects.iter();
    let objects: Vec<_> = objects
        .map(|o| (o.arc.as_str(), o.r#type.as_str(), o.id.as_str()))
        .collect();
    assert_eq!(
        objects,
        [("person", "Person", "ann"), ("task", "Task", "milk")]
    );
    let request = &last.request.as_ref().unwrap().fields;
    assert_eq!(
        request["task_id"].kind,
        Some(prost_types::value::Kind::StringValue("milk".into()))
    );
    assert!(last.time.is_some());

    let page = |after: &str, limit| {
        let after = after.to_string();
        let object = None;
        caller.ask_events(EventsRequest {
            after,
            object,
            limit,
        })
    };
    let first = page("", 1).unwrap();
    assert_eq!(steps(&first), ["AddPerson"]);
    assert_eq!(steps(&page(&first[0].id, 0).unwrap()), ["AddTask", "Start"]);
    assert_eq!(steps(&page(&started, 0).unwrap()), [""; 0]);
    let of_ann = EventsRequest {
        object: Some(history::Object {
            r#type: "Person".into(),
            id: "ann".into(),
        }),
        ..Default::default()
    };
    let of_ann = caller.ask_events(of_ann).unwrap();
    assert_eq!(steps(&of_ann), ["AddPerson", "Start"]);

    let unknown = Uuid::new_v4().to_string();
    for bad in [page("x", 0), page(&unknown, 0), page("", -1)] {
        assert_eq!(refusal(bad).0, Code::InvalidArgument);
    }
    assert_eq!(refusal(caller.get("Task", "eggs")).0, Code::NotFound);
    let (code, text) = refusal(caller.get("Chore", "milk"));
    assert_eq!(code, Code::InvalidArgument);
    assert!(text.contains("Task, Person"), "{text}");
}

#[test]
fn a_deadline_fires_by_itself() {
    let (_dir, _, server, mut orders) = orders("deadline");
    let caller = Caller::to(&server);
    let lead_time = Some(prost_types::Duration {
        seconds: 1,
        nanos: 0,
    });
    let placed = run(orders.place(timeout::PlaceRequest { lead_time })).unwrap();
    let order_id = placed.into_inner().order_id;
    let order = || timeout::OrderRequest {
        order_id: order_id.clone(),
    };
    run(orders.pay(order())).unwrap();
    assert_eq!(caller.state("Order", &order_id), "paid");
    until("the order expires", || {
        (caller.state("Order", &order_id) == "cancelled").then_some(())
    });
    let events = caller.events();
    assert_eq!(steps(&events), ["Place", "Pay", "Expire"]);
    let at = |i: usize| {
        let time = events[i].time.unwrap();
        time.seconds as f64 + f64::from(time.nanos) / 1e9
    };
    let took = at(2) - at(1);
    assert!(took >= 1.0, "{took} s");
    let (code, text) = refusal(run(orders.expire(order())));
    assert_eq!(code, Code::Unimplemented);
    assert!(text.contains("deadline"), "{text}");
}

#[test]
fn a_message_reaches_the_other_net() {
    let (_dir, _, server, caller) = app("message");
    caller.start("milk", "ann").unwrap();
    caller.finish("milk", "ann").unwrap();
    let notice = until("the notice is made", || caller.notices().pop());
    assert_eq!(caller.state("Notice", &notice), "waiting");
    let mut notify = NotifyClient::new(server.channel());
    let notice_id = notice.clone();
    run(notify.mark_sent(MarkSentRequest { notice_id })).unwrap();
    assert_eq!(caller.state("Notice", &notice), "sent");
}

#[test]
fn killed_between_step_and_message() {
    let (dir, dsn, mut server, caller) = app("killed");
    caller.start("milk", "ann").unwrap();
    // Nobody can create an object while this is held, so the step is recorded and its message waits.
    let mut other = connect(&dsn);
    let mut lock = other.transaction().unwrap();
    lock.batch_execute("LOCK TABLE object IN SHARE MODE")
        .unwrap();
    caller.finish("milk", "ann").unwrap();
    server.kill();
    lock.rollback().unwrap();
    let mut count = |sql: &str| -> i64 { other.query_one(sql, &[]).unwrap().get(0) };
    let notices = "SELECT count(*) FROM object WHERE type = 'Notice'";
    assert_eq!(count(notices), 0);
    assert_eq!(count("SELECT count(*) FROM incoming"), 1);

    let server = Server::start(&dir.0.join("app.conform"), &dsn);
    let caller = Caller::to(&server);
    until("the notice is made", || caller.notices().pop());
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(count(notices), 1);
    assert_eq!(count("SELECT count(*) FROM incoming"), 0);
    assert_eq!(caller.notices().len(), 1);
}

struct Postgres {
    dir: TempDir,
    process: Option<std::process::Child>,
}

impl Postgres {
    fn new() -> Postgres {
        // Short: the path of a socket has at most 103 bytes.
        let dir =
            TempDir(format!("/tmp/conform-{}", &Uuid::new_v4().simple().to_string()[..8]).into());
        std::fs::create_dir(&dir.0).unwrap();
        let template = std::env::var("CONFORM_POSTGRES_TEMPLATE").unwrap();
        let mut tar = std::process::Command::new("tar");
        let copied = tar.args(["-xf", &template, "-C"]).arg(&dir.0).status();
        assert!(copied.unwrap().success());
        let process = None;
        Postgres { dir, process }
    }

    fn start(&mut self) {
        let mut postgres = std::process::Command::new(std::env::var("CONFORM_POSTGRES").unwrap());
        postgres.arg("-D").arg(self.dir.0.join("data"));
        postgres.arg("-k").arg(&self.dir.0);
        self.process = Some(postgres.spawn().unwrap());
    }

    fn stop(&mut self) {
        let Some(mut process) = self.process.take() else {
            return;
        };
        // No `until`: a second panic in `drop` would hide the first.
        for _ in 0..600 {
            // Again and again: with_postgres.sh runs the test with SIGINT ignored, so one that comes before
            // Postgres has its handler is lost.
            signal("-INT", process.id());
            std::thread::sleep(Duration::from_millis(50));
            if process.try_wait().unwrap().is_some() {
                return;
            }
        }
        eprintln!("Postgres did not stop: killed");
        let _ = process.kill();
    }

    fn dsn(&self) -> String {
        let dir = self.dir.0.to_str().unwrap().replace('/', "%2F");
        format!("postgres://postgres@{dir}/postgres")
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn database_goes_away_and_returns() {
    let dir = temp("away");
    let folder = todo_app(&dir.0);
    let mut postgres = Postgres::new();
    let dsn = postgres.dsn();
    let server = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_secs(3));
            postgres.start();
        });
        Server::start(&folder, &dsn)
    });
    let log = server.log().into_iter();
    let waits: Vec<String> = log.filter(|l| l.contains("database")).collect();
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert!(waits[0].contains("up to a minute"), "{waits:?}");
    // It waits for nothing that will not change by itself.
    let began = std::time::Instant::now();
    let refused = Server::start_on(&folder, &format!("{dsn}2"), "127.0.0.1:0");
    let refused = refused.err().expect("no database, no server");
    assert!(
        refused[0].contains("cannot use the database"),
        "{refused:?}"
    );
    assert!(began.elapsed() < Duration::from_secs(50));
    let caller = Caller::to(&server);
    caller.person("ann").unwrap();
    postgres.stop();
    for _ in 0..10 {
        let (code, text) = refusal(caller.task("milk"));
        assert_eq!(code, Code::Unavailable, "{text}");
    }
    postgres.start();
    until("the server goes on", || match caller.task("milk") {
        Ok(_) => Some(()),
        Err(e) => {
            assert_eq!(e.code(), Code::Unavailable, "{e:?}");
            None
        }
    });
    caller.start("milk", "ann").unwrap();
    caller.finish("milk", "ann").unwrap();
    until("the notice is made", || caller.notices().pop());
}

#[test]
fn two_servers_share_a_database() {
    let (dir, dsn, one, caller) = app("two");
    let two = Server::start(&dir.0.join("app.conform"), &dsn);
    let callers = [caller, Caller::to(&two)];
    for i in 0..20 {
        let task = format!("task {i}");
        let (this, that) = (&callers[i % 2], &callers[1 - i % 2]);
        this.task(&task).unwrap();
        that.start(&task, "ann").unwrap();
        this.finish(&task, "ann").unwrap();
    }
    until("all notices are made", || {
        (callers[0].notices().len() >= 20).then_some(())
    });
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(callers[1].notices().len(), 20);
    for server in [&one, &two] {
        assert_eq!(server.log().len(), 1, "{:?}", server.log());
    }
}

#[test]
fn another_model_does_not_start() {
    let (dir, dsn, mut server, _) = app("another");
    let taken = Server::start_on(&dir.0.join("app.conform"), &dsn, &server.address);
    let taken = taken.err().expect("the address is taken");
    assert!(taken[0].contains("cannot listen on"), "{taken:?}");
    server.kill();
    let source = fixture("todo/todo.proto") + "\nmessage More {}\n";
    let other = proved(&dir.0, "todo", &[("todo.proto", &source)]);
    let refused = Server::start_on(&other, &dsn, "127.0.0.1:0");
    let refused = refused.err().expect("another model");
    assert!(refused[0].contains("conform migrate"), "{refused:?}");
    let server = Server::start(&dir.0.join("app.conform"), &dsn);
    assert_eq!(Caller::to(&server).events().len(), 2);
}

#[test]
fn a_migration_is_applied_at_start() {
    let dir = temp("migration");
    let old = fixture("todo/todo.proto");
    let new = edited(
        &old,
        &[("DONE = 3", "CLOSED = 3"), ("Task.DONE", "Task.CLOSED")],
    );
    let change = "type: { name: \"Task\" state: { from: \"done\" to: \"closed\" } }\n";
    for (name, text) in [
        ("todo.proto", &old),
        ("new.proto", &new),
        ("change.txtpb", &change.to_string()),
    ] {
        std::fs::write(dir.0.join(name), text).unwrap();
    }
    assert_eq!(conform(&dir.0, "prove todo.proto").code, 0);
    assert_eq!(
        conform(&dir.0, "migrate todo.conform new.proto change.txtpb").code,
        0
    );
    let dsn = database();
    let mut server = Server::start(&dir.0.join("todo.conform"), &dsn);
    let caller = Caller::to(&server);
    caller.person("ann").unwrap();
    caller.task("milk").unwrap();
    let id = Uuid::new_v4().to_string();
    run(caller.todo().start(with_id(&id, start("milk", "ann")))).unwrap();
    caller.finish("milk", "ann").unwrap();
    assert_eq!(caller.state("Task", "milk"), "done");
    server.kill();

    let folder = dir.0.join("new.conform");
    let server = Server::start(&folder, &dsn);
    let said = server.said("applied the migration").unwrap();
    assert!(said.contains("1 of 2 objects changed"), "{said}");
    let caller = Caller::to(&server);
    assert_eq!(caller.state("Task", "milk"), "closed");
    let milk = caller.get("Task", "milk").unwrap().attributes;
    assert!(format!("{milk:?}").contains("ann"), "{milk:?}");
    let last = caller.events().pop().unwrap();
    assert_eq!(last.step, "conform.migration");
    run(caller.todo().start(with_id(&id, start("milk", "ann")))).unwrap();
    let again = Server::start(&folder, &dsn);
    assert!(again.said("applied").is_none());
    let old = Server::start_on(&dir.0.join("todo.conform"), &dsn, "127.0.0.1:0");
    assert!(old.is_err());
}

#[test]
fn sigterm_finishes_open_calls() {
    let (_dir, dsn, mut server, caller) = app("sigterm");
    let mut other = connect(&dsn);
    let mut lock = other.transaction().unwrap();
    let locked = "SELECT pg_backend_pid() FROM object WHERE external_id = 'milk' FOR UPDATE";
    let holder: i32 = lock.query_one(locked, &[]).unwrap().get(0);
    let open = std::thread::spawn({
        let caller = caller.clone();
        move || caller.start("milk", "ann")
    });
    let mut watch = connect(&dsn);
    let waiting =
        "SELECT 1 FROM pg_stat_activity WHERE pg_blocking_pids(pid) @> ARRAY[$1::int] LIMIT 1";
    until("the call waits for the lock", || {
        watch.query_opt(waiting, &[&holder]).unwrap()
    });
    server.terminate();
    until("no new call is taken", || {
        std::net::TcpStream::connect(&server.address)
            .is_err()
            .then_some(())
    });
    assert!(!open.is_finished());
    lock.rollback().unwrap();
    open.join().unwrap().unwrap();
    assert!(server.ended().success());
}

#[test]
fn an_open_address_is_warned_of() {
    let dir = temp("open");
    let folder = todo_app(&dir.0);
    let server = Server::start_on(&folder, &database(), "0.0.0.0:0").unwrap();
    assert!(server.said("warning: ").is_some());
}

fn orders(
    name: &str,
) -> (
    TempDir,
    String,
    Server,
    timeout::orders_client::OrdersClient<Channel>,
) {
    let dir = temp(name);
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../conform-engine/tests/fixtures/timeout.proto"
    );
    let source = std::fs::read_to_string(path).unwrap();
    let folder = proved(&dir.0, "timeout", &[("timeout.proto", &source)]);
    let dsn = database();
    let server = Server::start(&folder, &dsn);
    let orders = timeout::orders_client::OrdersClient::new(server.channel());
    (dir, dsn, server, orders)
}

#[test]
fn a_server_with_an_old_model_waits_quietly() {
    let (_dir, dsn, server, mut orders) = orders("old");
    let lead_time = Some(prost_types::Duration {
        seconds: 1,
        nanos: 0,
    });
    let placed = run(orders.place(timeout::PlaceRequest { lead_time })).unwrap();
    let order_id = placed.into_inner().order_id;
    run(orders.pay(timeout::OrderRequest { order_id })).unwrap();
    let moved = "WITH other AS (INSERT INTO model (hash, descriptor_set, cel_json)
                                VALUES ('other', '', '') RETURNING id)
                 UPDATE log_head SET model_id = other.id FROM other";
    connect(&dsn).batch_execute(moved).unwrap();
    until("the log says why", || {
        (server.log().len() >= 3).then_some(())
    });
    std::thread::sleep(Duration::from_secs(3));
    let log = server.log();
    assert_eq!(log.len(), 3, "{log:#?}");
}

#[test]
fn an_early_answer_carries_the_id_too() {
    let (_dir, dsn, _server, caller) = app("early");
    let id = Uuid::new_v4().to_string();
    let known = |status: &Status| {
        let got = status.metadata().get("conform-event-id");
        assert_eq!(got.expect("the id"), &id, "{status:?}");
    };
    let person_id = "x".repeat(5 << 20);
    let long = with_id(&id, todo::AddPersonRequest { person_id });
    let status = run(caller.todo().add_person(long)).unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument, "{status:?}");
    assert!(status.message().contains("1048576 bytes"), "{status:?}");
    known(&status);

    let mut other = connect(&dsn);
    let mut lock = other.transaction().unwrap();
    let milk = "SELECT 1 FROM object WHERE external_id = 'milk' FOR UPDATE";
    lock.execute(milk, &[]).unwrap();
    let mut hurried = with_id(&id, start("milk", "ann"));
    hurried.set_timeout(Duration::from_secs(2));
    let status = run(caller.todo().start(hurried)).unwrap_err();
    assert_eq!(status.code(), Code::DeadlineExceeded, "{status:?}");
    assert!(status.message().contains("may be recorded"), "{status:?}");
    known(&status);
    lock.rollback().unwrap();
    run(caller.todo().start(with_id(&id, start("milk", "ann")))).unwrap();
    assert_eq!(steps(&caller.events()), ["AddPerson", "AddTask", "Start"]);
}

#[test]
fn an_id_that_is_too_long_is_not_looked_for() {
    let (_dir, _dsn, _server, caller) = app("long-id");
    let id = "x".repeat(20_000);
    let of = EventsRequest {
        object: Some(history::Object {
            r#type: "Task".into(),
            id: id.clone(),
        }),
        ..Default::default()
    };
    for refused in [
        refusal(caller.task(&id)),
        refusal(caller.start(&id, "ann")),
        refusal(caller.get("Task", &id)),
        refusal(caller.get(&id, "milk")),
        refusal(caller.ask_events(of)),
    ] {
        assert_eq!(refused.0, Code::InvalidArgument);
        assert!(refused.1.contains("20000 bytes"), "{}", refused.1);
    }
}

#[test]
fn the_connection_of_a_client_that_is_gone_is_closed() {
    use std::io::{Read as _, Write as _};
    let (_dir, _dsn, server, _caller) = app("gone");
    let mut gone = std::net::TcpStream::connect(&server.address).unwrap();
    // The start of HTTP/2 with empty settings, and then never an answer to a ping.
    gone.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
        .unwrap();
    gone.set_read_timeout(Some(LIMIT)).unwrap();
    let mut said = vec![];
    let end = gone.read_to_end(&mut said);
    assert!(!end.is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock));
}

/// Passes bytes to Postgres and back, until it is told to stop: then it keeps the connections and
/// says nothing.
struct Proxy {
    address: std::net::SocketAddr,
    silent: Arc<AtomicBool>,
}

impl Proxy {
    fn to(socket: std::path::PathBuf) -> Proxy {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let silent = Arc::new(AtomicBool::new(false));
        let quiet = silent.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let client = client.unwrap();
                let Ok(server) = std::os::unix::net::UnixStream::connect(&socket) else {
                    continue;
                };
                let (c, s) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let (q1, q2) = (quiet.clone(), quiet.clone());
                std::thread::spawn(move || Proxy::pass(c, server, &q1));
                std::thread::spawn(move || Proxy::pass(s, client, &q2));
            }
        });
        Proxy { address, silent }
    }

    fn pass(mut from: impl Read, mut to: impl Write, silent: &AtomicBool) {
        let mut bytes = [0; 8192];
        while let Ok(n @ 1..) = from.read(&mut bytes) {
            while silent.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            if to.write_all(&bytes[..n]).is_err() {
                return;
            }
        }
    }
}

#[test]
fn a_silent_database_does_not_pile_up_calls() {
    let dir = temp("silent");
    let folder = todo_app(&dir.0);
    let mut postgres = Postgres::new();
    postgres.start();
    let direct = postgres.dsn();
    until("Postgres starts", || {
        postgres::Client::connect(&direct, postgres::NoTls)
            .ok()
            .map(drop)
    });
    let proxy = Proxy::to(postgres.dir.0.join(".s.PGSQL.5432"));
    let dsn = format!("postgres://postgres@{}/postgres", proxy.address);
    let server = Server::start(&folder, &dsn);
    let caller = Caller::to(&server);
    caller.person("ann").unwrap();
    proxy.silent.store(true, Ordering::SeqCst);
    let answers: Vec<_> = (0..4)
        .flat_map(|connection| {
            let caller = Caller::to(&server);
            (0..100).map(move |i| {
                let mut todo = caller.todo();
                let (task_id, person_id) = (format!("{connection} {i}"), "ann".into());
                let request = todo::AddTaskRequest { task_id, person_id };
                spawn(async move { todo.add_task(request).await })
            })
        })
        .collect();
    let refused = || answers.iter().filter(|a| a.is_finished()).count();
    until("some calls are refused", || {
        (refused() >= 100).then_some(())
    });
    // Not each one is: a thread may take its first call from the queue only now, and then one more can wait.
    let mut late = 0;
    let (code, text) = until("a call is refused at once", || {
        late += 1;
        let (mut todo, task_id) = (caller.todo(), format!("late {late}"));
        let person_id = "ann".into();
        let request = todo::AddTaskRequest { task_id, person_id };
        let answer = async move { todo.add_task(request).await };
        run(async { tokio::time::timeout(Duration::from_secs(2), answer).await })
            .ok()
            .map(refusal)
    });
    assert_eq!(code, Code::Unavailable, "{text}");
    assert!(text.contains("too many calls"), "{text}");
    let log = server.log().into_iter();
    let lines: Vec<String> = log.filter(|l| l.contains("256 calls wait")).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");

    proxy.silent.store(false, Ordering::SeqCst);
    let answers = answers.into_iter().map(|a| run(a).unwrap());
    let (taken, refused): (Vec<_>, Vec<_>) = answers.partition(Result::is_ok);
    assert!(taken.len() >= 200, "{} {}", taken.len(), refused.len());
    for refused in refused {
        assert_eq!(refused.unwrap_err().code(), Code::Unavailable);
    }
    caller.task("milk").unwrap();
}

#[test]
fn only_a_proved_model_is_served() {
    let dir = temp("unproved");
    let folder = todo_app(&dir.0);
    let file = folder.join("certificate.json");
    let good = std::fs::read_to_string(&file).unwrap();
    let refused = |certificate: &serde_json::Value| {
        std::fs::write(&file, certificate.to_string()).unwrap();
        let refused = Server::start_on(&folder, &database(), "127.0.0.1:0");
        refused.err().expect("it does not start").join("\n")
    };
    let mut certificate: serde_json::Value = serde_json::from_str(&good).unwrap();
    certificate["status"] = "failed".into();
    let said = refused(&certificate);
    assert!(said.contains("not verified"), "{said}");

    let source = fixture("todo/todo.proto");
    let other = proved(&dir.0, "todo", &[("todo.proto", &source)]);
    let other = std::fs::read_to_string(other.join("certificate.json")).unwrap();
    let said = refused(&serde_json::from_str(&other).unwrap());
    assert!(said.contains("hash"), "{said}");
}
