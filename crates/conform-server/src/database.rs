//! The connections: the engine blocks, so each connection has a thread of its own.
use crate::say;
use conform_engine::{Engine, EngineError, Model};
use postgres::error::SqlState;
use std::error::Error as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const THREADS: usize = 8;
/// How many calls wait. With a database that does not answer there would be ever more of them.
const WAITING: usize = 256;
const TRIES: usize = 5;

#[derive(Debug)]
pub enum Failure {
    Engine(EngineError),
    NoDatabase(String),
    Busy,
    Panic(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Failure::Engine(e) => e.fmt(f),
            Failure::NoDatabase(e) => write!(f, "no database: {e}"),
            Failure::Busy => write!(f, "too many calls wait"),
            Failure::Panic(e) => write!(f, "panic: {e}"),
        }
    }
}

pub struct Connection {
    engine: Engine,
    address: String,
    lost: bool,
}

impl Connection {
    pub fn open(address: &str, model: &Model) -> Result<Connection, EngineError> {
        Ok(Connection {
            engine: Engine::connect(address, model.clone())?,
            address: address.to_string(),
            lost: false,
        })
    }

    /// Does `work`, and does it again if the connection was lost under it: a step that was recorded
    /// before the loss is then found by its event id.
    pub fn run<T>(
        &mut self,
        work: impl Fn(&mut Engine) -> Result<T, EngineError>,
    ) -> Result<T, Failure> {
        let mut tries = 0;
        loop {
            tries += 1;
            if self.lost || self.engine.is_closed() {
                let connected = self.engine.reconnect(&self.address);
                connected.map_err(|e| Failure::NoDatabase(e.to_string()))?;
                self.lost = false;
            }
            let done = catch_unwind(AssertUnwindSafe(|| work(&mut self.engine)));
            let error = match done {
                Ok(Ok(value)) => return Ok(value),
                Ok(Err(error)) => error,
                Err(panic) => {
                    self.lost = true;
                    let text = panic.downcast_ref::<String>().cloned();
                    let text = text.or(panic.downcast_ref::<&str>().map(|s| s.to_string()));
                    return Err(Failure::Panic(text.unwrap_or_default()));
                }
            };
            let EngineError::Db(e) = &error else {
                return Err(Failure::Engine(error));
            };
            self.lost = is_lost(e);
            let again = self.lost
                || e.code().is_some_and(|c| {
                    *c == SqlState::T_R_DEADLOCK_DETECTED
                        || *c == SqlState::T_R_SERIALIZATION_FAILURE
                });
            if !again || tries == TRIES {
                return Err(match self.lost {
                    true => Failure::NoDatabase(error.to_string()),
                    false => Failure::Engine(error),
                });
            }
        }
    }
}

pub fn is_lost(e: &postgres::Error) -> bool {
    let by_server = |c: &SqlState| {
        let shutdown = [
            SqlState::ADMIN_SHUTDOWN,
            SqlState::CRASH_SHUTDOWN,
            SqlState::CANNOT_CONNECT_NOW,
        ];
        c.code().starts_with("08") || shutdown.contains(c)
    };
    let broken = |e: &(dyn std::error::Error + 'static)| e.is::<std::io::Error>();
    e.is_closed() || e.code().is_some_and(by_server) || e.source().is_some_and(broken)
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

pub struct Database {
    jobs: mpsc::SyncSender<Job>,
    refused: Mutex<Option<Instant>>,
}

impl Database {
    pub fn open(address: &str, model: &Model) -> Result<Database, EngineError> {
        let (jobs, waiting) = mpsc::sync_channel::<Job>(WAITING);
        let waiting = Arc::new(Mutex::new(waiting));
        for _ in 0..THREADS {
            let mut connection = Connection::open(address, model)?;
            let waiting = waiting.clone();
            std::thread::spawn(move || loop {
                // The lock is free again before the job starts.
                let job = waiting.lock().unwrap().recv();
                let Ok(job) = job else { return };
                job(&mut connection);
            });
        }
        Ok(Database {
            jobs,
            refused: Mutex::default(),
        })
    }

    fn busy(&self) -> Failure {
        let last = self.refused.lock().unwrap().replace(Instant::now());
        if last.is_none_or(|last| last.elapsed() > Duration::from_secs(60)) {
            say(&format!(
                "{WAITING} calls wait for the database, and more are refused"
            ));
        }
        Failure::Busy
    }

    /// Does `work` on one of the threads. It is not begun if the caller is gone by then.
    pub async fn ask<T: Send + 'static>(
        &self,
        work: impl Fn(&mut Engine) -> Result<T, EngineError> + Send + 'static,
    ) -> Result<T, Failure> {
        let (answer, answered) = oneshot::channel();
        let job: Job = Box::new(move |connection| {
            if !answer.is_closed() {
                let _ = answer.send(connection.run(work));
            }
        });
        // The threads outlive the server, so it can only be full.
        self.jobs.try_send(job).map_err(|_| self.busy())?;
        answered.await.expect("a job always answers")
    }
}
