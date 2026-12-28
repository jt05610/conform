//! A running `conform serve`, and the generated clients to call it.
use super::common::{command, fixture, proto};
use serde_json::{json, Value};
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tonic::transport::Channel;
use tonic::{Request, Status};

static RUNTIME: LazyLock<tokio::runtime::Runtime> =
    LazyLock::new(|| tokio::runtime::Runtime::new().unwrap());

/// The longest that a test waits for anything. A busy machine is slow, and Bazel ends a test after 300 s without
/// saying where it was.
pub const LIMIT: Duration = Duration::from_secs(100);

pub fn run<F: Future>(call: F) -> F::Output {
    let answer = RUNTIME.block_on(async { tokio::time::timeout(LIMIT, call).await });
    answer.expect("the call has an answer")
}

pub fn spawn<F>(call: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future<Output: Send> + Send + 'static,
{
    RUNTIME.spawn(call)
}

pub fn until<T>(what: &str, mut ask: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(answer) = ask() {
            return answer;
        }
        assert!(Instant::now() < end, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The folder `name` that `conform prove` would write for these sources, with a certificate made by hand:
/// these tests are about the server, and a proof takes a minute.
pub fn proved(dir: &Path, name: &str, srcs: &[(&str, &str)]) -> PathBuf {
    let (set, cel) = proto::compile_srcs(name, srcs);
    let ir = conform_proto::front::compile(&set, &cel)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir;
    let hash = conform_proto::model_hash(&set, &cel);
    let theorem = |t: conform_lean::LeanTheoremSpec| json!({"name": t.lean_name, "status": {"kind": "proved"}, "axioms": ["propext"]});
    let theorems = conform_lean::expected_theorems(&ir).unwrap();
    let theorems: Vec<Value> = theorems.into_iter().map(theorem).collect();
    let leaf = |m: &&conform_proto::ir::ModuleIr| m.kind == conform_proto::ir::ModuleKind::Leaf;
    let leaves = ir.modules.iter().filter(leaf);
    let leaves: serde_json::Map<String, Value> = leaves
        .map(|m| (m.package.clone(), json!("a leaf")))
        .collect();
    let whole = leaves.len() > 1;
    let certificate = json!({
        "model_hash": hash,
        "status": if whole { "compositionally_proved" } else { "proved" },
        "weakened": [],
        "structural": {"ok": true},
        "leaf_certificates": leaves,
        "theorems": theorems,
    });
    let folder = dir.join(format!("{name}.conform"));
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("model.pb"), set).unwrap();
    std::fs::write(folder.join("model.cel.json"), cel).unwrap();
    std::fs::write(folder.join("certificate.json"), certificate.to_string()).unwrap();
    folder
}

pub fn todo_app(dir: &Path) -> PathBuf {
    let files = ["todo.proto", "notify.proto", "app.proto"];
    let srcs = files.map(|f| (f, fixture(&format!("todo/{f}"))));
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, s.as_str())).collect();
    proved(dir, "app", &srcs)
}

pub fn database() -> String {
    let dsn = std::env::var("CONFORM_ENGINE_PG_DSN").expect("the test's own Postgres");
    let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
    connect(&dsn)
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .unwrap();
    format!("{dsn}?options=-c%20search_path%3D{schema}")
}

pub fn connect(dsn: &str) -> postgres::Client {
    postgres::Client::connect(dsn, postgres::NoTls).unwrap()
}

pub struct Server {
    child: Child,
    pub address: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Server {
    pub fn start(folder: &Path, dsn: &str) -> Server {
        Server::start_on(folder, dsn, "127.0.0.1:0").unwrap_or_else(|e| panic!("{e:#?}"))
    }

    pub fn start_on(folder: &Path, dsn: &str, listen: &str) -> Result<Server, Vec<String>> {
        Server::start_with(folder, dsn, listen, &[])
    }

    pub fn start_with(
        folder: &Path,
        dsn: &str,
        listen: &str,
        services: &[&str],
    ) -> Result<Server, Vec<String>> {
        let mut command = command(folder.parent().unwrap(), "serve");
        command.arg(folder).args(["--db", dsn, "--listen", listen]);
        for service in services {
            command.args(["--service", service]);
        }
        let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
        let log = Arc::new(Mutex::new(vec![]));
        let (lines, said) = (
            BufReader::new(child.stderr.take().unwrap()).lines(),
            log.clone(),
        );
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                println!("{line}");
                said.lock().unwrap().push(line);
            }
        });
        let mut server = Server {
            child,
            address: String::new(),
            log,
        };
        let started = until("the server starts", || {
            let ended = server.child.try_wait().unwrap();
            let line = server.said("serving on ");
            line.map(Ok).or(ended.map(Err))
        });
        match started {
            Ok(line) => {
                server.address = line.rsplit(' ').next().unwrap().to_string();
                Ok(server)
            }
            Err(status) => {
                assert_eq!(status.code(), Some(2));
                until("it says why", || server.said("error: "));
                Err(server.log())
            }
        }
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn said(&self, text: &str) -> Option<String> {
        self.log().into_iter().find(|line| line.contains(text))
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn terminate(&self) {
        signal("-TERM", self.child.id());
    }

    pub fn ended(&mut self) -> ExitStatus {
        until("the server ends", || self.child.try_wait().unwrap())
    }

    pub fn channel(&self) -> Channel {
        let at = Channel::from_shared(format!("http://{}", self.address)).unwrap();
        run(async { at.connect_lazy() })
    }
}

pub fn signal(signal: &str, process: u32) {
    let process = process.to_string();
    let sent = Command::new("kill").args([signal, &process]).status();
    assert!(sent.unwrap().success());
}

pub fn with_id<T>(id: &str, message: T) -> Request<T> {
    let mut request = Request::new(message);
    let metadata = request.metadata_mut();
    metadata.insert("conform-event-id", id.parse().unwrap());
    request
}

pub fn refusal<T: std::fmt::Debug>(answer: Result<T, Status>) -> (tonic::Code, String) {
    let status = answer.unwrap_err();
    (status.code(), status.message().to_string())
}
