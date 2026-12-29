//! The calls to the users' own services. A slow service must hold up neither the loop nor other calls, so each
//! service has its own threads.
use crate::database::Connection;
use crate::grpc::{Raw, EVENT_ID};
use crate::worker::{Said, WAIT};
use crate::{one_line, say};
use conform_engine::{Engine, EngineError, Model, ServiceCall, Uuid};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::metadata::{Ascii, MetadataKey, MetadataValue};
use tonic::transport::{Channel, Endpoint};
use tonic::Request;

const PARALLEL: usize = 16;
pub const ATTEMPT: Duration = Duration::from_secs(30);
/// How much longer Postgres keeps a call for a server that does not end its attempt.
const GRACE: Duration = Duration::from_secs(10);

pub struct Service {
    package: String,
    at: Endpoint,
}

pub fn parse(model: &Model, given: &[String]) -> Result<Vec<Service>, String> {
    let mut services: Vec<Service> = vec![];
    for text in given {
        let service = text.split_once('=').and_then(|(package, address)| {
            let at = Endpoint::from_shared(format!("http://{address}")).ok()?;
            let is_address = at.uri().authority()?.as_str() == address;
            let has_port = at.uri().port_u16().is_some() && !at.uri().host()?.is_empty();
            let package = package.to_string();
            (!package.is_empty() && is_address && has_port).then_some(Service { package, at })
        });
        let service = service.ok_or_else(|| {
            format!(
                "--service {text}: it has to be PACKAGE=HOST:PORT, such as notify=localhost:7500"
            )
        })?;
        let packages = model.packages();
        if !packages.contains(service.package.as_str()) {
            let packages: Vec<&str> = packages.into_iter().collect();
            return Err(format!(
                "--service {text}: the model has no net {}, only {}",
                service.package,
                packages.join(", ")
            ));
        }
        if services.iter().any(|s| s.package == service.package) {
            return Err(format!("--service {}: it is given twice", service.package));
        }
        services.push(service);
    }
    Ok(services)
}

pub fn name(engine: &mut Engine, services: &[Service]) -> Result<(), EngineError> {
    for Service { package, .. } in services {
        engine.name_service(package)?;
    }
    for named in engine.services()? {
        let (package, calls, unsent) = (named.package, named.waiting, named.unsent);
        if services.iter().all(|s| s.package != package) {
            say(&format!(
                "warning: {package} has a service, and this server does not call it. {} waiting, and each new transition adds one, until a server runs with --service {package}=HOST:PORT", count(calls, "call")
            ));
            continue;
        }
        if calls > 0 {
            say(&format!(
                "{} waiting for the service of {package}",
                count(calls, "call")
            ));
        }
        if unsent > 0 {
            say(&format!(
                "{} of {package} from before it had a service will not be sent to it",
                count(unsent, "transition")
            ));
        }
    }
    Ok(())
}

fn count(n: i64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

pub struct Calls(Vec<SyncSender<()>>);

impl Calls {
    pub fn look(&self) {
        // Full: somebody is about to look anyway.
        self.0.iter().for_each(|wake| {
            let _ = wake.try_send(());
        });
    }
}

/// Starts the threads for each service, whose attempts end after `limit`. The threads end with the process: a call
/// that is cut off is made again.
pub fn start(
    services: Vec<Service>,
    database: &str,
    model: &Model,
    limit: Duration,
) -> Result<Calls, String> {
    let runtime = Arc::new(Runtime::new().map_err(|e| e.to_string())?);
    let calls = services.into_iter().map(|service| {
        let (wake, woken) = sync_channel(1);
        let line = Arc::new(Line {
            service,
            limit,
            woken: Mutex::new(woken),
            wake: wake.clone(),
            said: Mutex::default(),
            trouble: Mutex::default(),
            runtime: runtime.clone(),
        });
        for _ in 0..PARALLEL {
            let (line, database, model) = (line.clone(), database.to_string(), model.clone());
            std::thread::spawn(move || line.run(&database, &model));
        }
        wake
    });
    Ok(Calls(calls.collect()))
}

struct Line {
    service: Service,
    limit: Duration,
    /// Who has this looks for a call, and waits if there is none. The others are busy or stand in line.
    woken: Mutex<Receiver<()>>,
    wake: SyncSender<()>,
    said: Mutex<Said>,
    trouble: Mutex<Trouble>,
    runtime: Arc<Runtime>,
}

#[derive(Default)]
struct Trouble {
    /// The last error of each, by event.
    /// shortcut: keeps a call that another server made; matters when many servers share a service that fails for long.
    calls: HashMap<Uuid, String>,
    told: bool,
}

impl Line {
    fn run(&self, database: &str, model: &Model) {
        let mut connection = None;
        let channel = RefCell::new(None);
        loop {
            let looking = Cell::new(Some(self.woken.lock().unwrap()));
            let opened = match connection.take() {
                Some(open) => Ok(open),
                // Only as many connections as there were calls at the same time.
                None => Connection::open(database, model).map_err(crate::database::Failure::Engine),
            };
            let done = opened.and_then(|open| {
                connection.insert(open).run(|engine| {
                    engine.deliver(&self.service.package, self.limit + GRACE, |call| {
                        drop(looking.take());
                        self.attempt(call, &mut channel.borrow_mut())
                    })
                })
            });
            if self.said.lock().unwrap().result("calls", done) == Some(true) {
                // A call that waited for this one can be made now.
                let _ = self.wake.try_send(());
                continue;
            }
            match looking.take() {
                Some(woken) => drop(woken.recv_timeout(WAIT)),
                None => std::thread::sleep(WAIT),
            }
        }
    }

    fn name(&self) -> String {
        let Service { package, at } = &self.service;
        let address = at.uri().authority().map_or("", |a| a.as_str());
        format!("{package} at {address}")
    }

    fn attempt(&self, call: &ServiceCall, channel: &mut Option<Channel>) -> Result<(), String> {
        let (name, began) = (self.name(), Instant::now());
        let done = self.runtime.block_on(async {
            let channel = channel.get_or_insert_with(|| self.service.at.connect_lazy());
            let sent = send(channel.clone(), call, self.limit, &name);
            let sent = tokio::time::timeout(self.limit, sent);
            // tonic, here and in the service, has clocks for the same limit. Whichever is first, it means the same.
            match sent.await {
                Ok(done) if done.is_ok() || began.elapsed() < self.limit => done,
                _ => Err(format!("{name} did not answer in {:?}", self.limit)),
            }
        });
        let mut trouble = self.trouble.lock().unwrap();
        let Err(error) = done else {
            if trouble.calls.remove(&call.event).is_some() && std::mem::take(&mut trouble.told) {
                say(&format!("{} takes calls again", self.service.package));
            }
            return Ok(());
        };
        // The other end may be gone without a word: do not trust this connection again.
        *channel = None;
        let error = one_line(&error);
        if trouble.calls.insert(call.event, error.clone()).as_ref() != Some(&error) {
            trouble.told = true;
            say(&format!(
                "{} of {}: {error}; next try in {} s, later ones up to 60 s apart",
                call.step,
                call.objects,
                call.pause().as_secs()
            ));
        }
        Err(error)
    }
}

async fn send(
    channel: Channel,
    call: &ServiceCall,
    limit: Duration,
    name: &str,
) -> Result<(), String> {
    let ascii = |text: &str| -> Result<MetadataValue<Ascii>, String> {
        text.parse().map_err(|_| format!("not ASCII: {text}"))
    };
    let mut request = Request::new(call.request.clone());
    request.set_timeout(limit);
    let metadata = request.metadata_mut();
    metadata.insert(EVENT_ID, ascii(&call.event.to_string())?);
    metadata.insert("conform-event-time", ascii(&call.time)?);
    for (field, ids) in &call.made {
        let key = format!("conform-new-{}", field.to_lowercase());
        let key = MetadataKey::from_bytes(key.as_bytes()).map_err(|e| e.to_string())?;
        for id in ids {
            metadata.append(key.clone(), ascii(id)?);
        }
    }
    let path: PathAndQuery = (format!("/{}", call.rpc).parse()).map_err(|_| "a bad rpc name")?;
    // Only the status counts, so a response of any size will do.
    let mut service = tonic::client::Grpc::new(channel).max_decoding_message_size(usize::MAX);
    let no_way = |e: &(dyn Error + 'static)| format!("cannot reach {name}: {}", cause(e));
    service.ready().await.map_err(|e| no_way(&e))?;
    let answer = service.unary(request, path, Raw).await;
    // An error that has a cause was made here, and any other came from the service.
    let refused = |s: tonic::Status| match s.source() {
        Some(e) => no_way(e),
        None => {
            let package = name.split(' ').next().unwrap_or_default();
            format!("{package} answered {:?}: {}", s.code(), s.message())
        }
    };
    let metadata = match &answer {
        Ok(response) => response.metadata(),
        Err(status) => status.metadata(),
    };
    // Conform knows the id, and says OK without anybody having done the work.
    if metadata.contains_key(EVENT_ID) {
        return Err(format!("{name} is a Conform server, not the service"));
    }
    answer.map(drop).map_err(refused)
}

fn cause(e: &(dyn Error + 'static)) -> String {
    let mut e = e;
    while let Some(below) = e.source() {
        e = below;
    }
    match e.downcast_ref::<std::io::Error>() {
        Some(io) if io.raw_os_error().is_some() => io.kind().to_string(),
        _ => e.to_string(),
    }
}
