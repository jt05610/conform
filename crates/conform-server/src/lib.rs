//! `conform serve`: a proved model as a gRPC server on a Postgres database.

#![allow(clippy::result_large_err)] // EngineError carries a Violation by value

mod database;
pub mod deliver;
mod grpc;
mod worker;

use conform_engine::{Engine, EngineError, Model, Uuid};
use database::{Connection, Database};
use std::io::Write as _;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::signal::unix::{signal, SignalKind};
use tonic::codegen::StdError;
use tonic::service::Routes;
use tonic::transport::server::TcpIncoming;

const FINISH: Duration = Duration::from_secs(10);

/// How often a client that says nothing is asked whether it is there. It has 20 seconds to answer.
const PING: Duration = Duration::from_secs(30);

pub struct Folder {
    pub descriptor_set: Vec<u8>,
    pub cel: Vec<u8>,
    pub certificate: String,
    pub migration: Option<String>,
}

const PATIENCE: Duration = Duration::from_secs(60);

pub fn serve(
    folder: &Folder,
    database: &str,
    listen: &str,
    services: &[String],
) -> Result<(), String> {
    let model = Model::load_verified(&folder.descriptor_set, &folder.cel, &folder.certificate);
    let model = model.map_err(|e| e.to_string())?;
    let services = deliver::parse(&model, services)?;
    let on = |e: std::io::Error| format!("cannot listen on {listen}: {e}");
    // Before the database is touched: the address may be taken by the server this one should replace.
    let listener = std::net::TcpListener::bind(listen).map_err(on)?;
    listener.set_nonblocking(true).map_err(on)?;

    let no_database = |e: EngineError| format!("cannot use the database: {e}");
    let mut engine = connect(database, &model).map_err(no_database)?;
    prepare(&mut engine, folder)?;
    deliver::name(&mut engine, &services).map_err(no_database)?;
    drop(engine);
    let calls = deliver::start(services, database, &model, deliver::ATTEMPT)?;
    let connection = Connection::open(database, &model).map_err(no_database)?;
    let database = Database::open(database, &model).map_err(no_database)?;
    let (wake, woken) = sync_channel(1);
    let routes = grpc::routes(model, database, wake)?;
    std::thread::spawn(move || worker::run(connection, woken, || calls.look()));

    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let done = runtime.block_on(run(listener, routes));
    runtime.shutdown_background();
    done.map_err(|e| e.to_string())
}

async fn run(listener: std::net::TcpListener, routes: Routes) -> Result<(), StdError> {
    let (mut term, mut int) = (
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
    );
    let listener = TcpListener::from_std(listener)?;
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        say(&format!(
            "warning: {address} can be reached from other machines, and this server asks nobody who they are. Keep it on a private network or behind a proxy."
        ));
    }
    say(&format!("serving on {address}"));
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let stopped = async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        say("stopping");
        let _ = stop.send(true);
    };
    // Without a question now and then, the connection of a client that is gone stays for ever.
    let mut server = tonic::transport::Server::builder().http2_keepalive_interval(Some(PING));
    let served = (server.add_routes(routes)).serve_with_incoming_shutdown(
        TcpIncoming::from(listener).with_nodelay(Some(true)),
        stopped,
    );
    let late = async {
        let _ = stopping.wait_for(|stopping| *stopping).await;
        tokio::time::sleep(FINISH).await;
    };
    tokio::select! {
        served = served => Ok(served?),
        () = late => {
            say("some calls did not finish in time");
            Ok(())
        }
    }
}

/// Waits for a database that is not there yet. Any other trouble would stay.
fn connect(database: &str, model: &Model) -> Result<Engine, EngineError> {
    let mut since = None;
    loop {
        match Engine::connect(database, model.clone()) {
            Err(EngineError::Db(e)) if database::is_lost(&e) => {
                let since = since.get_or_insert_with(|| {
                    say("the database does not accept connections; waiting up to a minute for it");
                    Instant::now()
                });
                if since.elapsed() > PATIENCE {
                    return Err(EngineError::Db(e));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            result => return result,
        }
    }
}

fn prepare(engine: &mut Engine, folder: &Folder) -> Result<(), String> {
    let text = |e: EngineError| escaped(&e.to_string());
    engine.migrate().map_err(text)?;
    let ours = engine.model().hash().to_string();
    let head = engine.head_model_hash().map_err(text)?;
    let Some(head) = head.filter(|head| *head != ours) else {
        return Ok(());
    };
    let other = format!(
        "the database has the transitions of another model ({head}), and this one is {ours}"
    );
    let Some(migration) = &folder.migration else {
        return Err(format!(
            "{other}. Prove the change with `conform migrate` and serve the folder it writes."
        ));
    };
    let change: serde_json::Value = serde_json::from_str(migration).unwrap_or_default();
    if change["from_hash"] != head {
        return Err(format!(
            "{other}. The migration.json in the folder is from {}: serve the models in their order.",
            change["from_hash"]
        ));
    }
    let done = (engine.apply_migration_file(Uuid::new_v4(), migration)).map_err(text)?;
    say(&format!(
        "applied the migration to this model: {} of {} objects changed",
        done.objects_changed, done.objects_examined
    ));
    Ok(())
}

/// One line in the log. Nobody reading it is no reason to stop.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "conform: {}", one_line(line));
}

fn one_line(text: &str) -> String {
    escaped(text).chars().take(1000).collect()
}

/// Part of `text` can come from a caller, a service or the database: it must not start a line of its own or
/// change the terminal. And Postgres takes no U+0000.
fn escaped(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c.is_control() {
            true => out.extend(c.escape_default()),
            false => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_no_control_characters_and_an_end() {
        assert_eq!(one_line("a\nb\0\u{1b}[2Jé"), "a\\nb\\u{0}\\u{1b}[2Jé");
        assert_eq!(one_line(&"é".repeat(5000)).chars().count(), 1000);
    }
}
