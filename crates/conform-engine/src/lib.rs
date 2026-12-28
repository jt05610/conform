//! Executes conform models (protobuf with conform options and CEL) against Postgres; with an append-only OCEL 2.0 log
//! and a transactional inbox.
#![allow(clippy::result_large_err)] // Rejected carries a Violation by value
mod commands;
mod deliver;
mod fire;
mod migrate;
mod model;
mod read;
mod receive;
mod replay;
mod scaled;
mod schema;
mod spontaneous;
mod store;
mod tick;
mod tokens;
mod waiting;

pub use commands::{Command, MAX_CALL};
pub use conform_proto::model_hash;
pub use deliver::{NamedService, ServiceCall};
pub use fire::{FireOutcome, FireRequest, MAX_ID};
pub use migrate::MigrationSummary;
pub use model::{Model, PERMITTED_AXIOMS};
pub use read::{Link, LoggedEvent, Related};
pub use receive::{FaultyMessage, ReceiveOutcome};
pub use replay::ReplayOutcome;
pub use store::StoredObject;
pub use tick::TickOutcome;
pub use uuid::Uuid;

use conform_core::contracts::Violation;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("model does not compile: {}", .0.join("; "))]
    Model(Vec<String>),
    #[error("unsupported by the engine: {0}")]
    Unsupported(String),
    #[error(transparent)]
    Proto(#[from] conform_proto::ProtoError),
    #[error("database error: {}", db_text(.0))]
    Db(#[from] postgres::Error),
    #[error("{0}")]
    Rejected(Violation),
    #[error("the event id {uuid} belongs to another call, which recorded {step}")]
    EventIdReused { uuid: uuid::Uuid, step: String },
    #[error("the engine did not behave as the model was proved to: {0}")]
    NotAsProved(String),
    #[error("unknown transition `{0}`")]
    UnknownTransition(String),
    #[error("bad binding: {0}")]
    BadBinding(String),
    #[error("model is not verified: {0}")]
    Unverified(String),
    #[error("bad value for `{field}`: {reason}")]
    BadValue { field: String, reason: String },
    #[error("batch: {0}")]
    Batch(String),
    #[error("the log's current model is {head} but this engine runs {engine}: a verified migration from the head model is required before this model can write")]
    ModelMismatch { head: String, engine: String },
    #[error("migration does not resolve: {}", .0.join("; "))]
    MigrationInvalid(Vec<String>),
    #[error("migration report refused: check `{check}`: {reason}")]
    MigrationReport { check: String, reason: String },
    #[error("migration refused: the log's head is {}, the migration goes from {from} to {to}: {reason}", .head)]
    MigrationHead {
        head: String,
        from: String,
        to: String,
        reason: String,
    },
    #[error("migration refused: {total} violation(s) on the stored data under the new model, e.g. {}", .offending.join("; "))]
    MigrationData {
        total: usize,
        offending: Vec<String>,
    },
    #[error("migration refused: event id {0} is already in the log")]
    EventIdCollision(uuid::Uuid),
    #[error("migration refused: type `{ty}`{}: {reason}", .field.as_ref().map(|f| format!(" field `{f}`")).unwrap_or_default())]
    MigrationInconsistent {
        ty: String,
        field: Option<String>,
        reason: String,
    },
}

/// A database error with what the server said: `postgres::Error`'s own `Display` is a bare "db error".
fn db_text(e: &postgres::Error) -> String {
    use std::error::Error as _;
    let Some(d) = e.as_db_error() else {
        return match e.source() {
            Some(cause) => format!("{e}: {cause}"),
            None => e.to_string(),
        };
    };
    let mut out = format!(
        "{}: {} (SQLSTATE {})",
        d.severity(),
        d.message(),
        d.code().code()
    );
    for (label, v) in [
        ("detail", d.detail()),
        ("table", d.table()),
        ("constraint", d.constraint()),
    ] {
        if let Some(v) = v {
            out.push_str(&format!("; {label}: {v}"));
        }
    }
    out
}

pub const MIGRATION_OFFENDER_CAP: usize = 20;

/// The event type reserved for a migration event. `fire` refuses it as an action name; `replay`
/// is where a migration is applied to the carried state.
pub const MIGRATION_EVENT: &str = "conform.migration";

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Batch {
    Closed,
    Open,
    /// A firing failed and the transaction was rolled back; only `commit_batch`/`rollback_batch` end it.
    Failed,
}

pub struct Engine {
    pub(crate) client: postgres::Client,
    pub(crate) model: Model,
    pub(crate) model_id: Option<i64>,
    pub(crate) batch: Batch,
    pub(crate) skipped: Vec<String>,
}

impl Engine {
    /// Refuses (`Unverified`) a model that was not loaded with `Model::load_verified`.
    pub fn connect(dsn: &str, model: Model) -> Result<Engine, EngineError> {
        if !model.is_verified() {
            return Err(EngineError::Unverified(
                "use Model::load_verified, or Engine::connect_unverified for tests".into(),
            ));
        }
        Engine::connect_unverified(dsn, model)
    }

    pub fn head_model_hash(&mut self) -> Result<Option<String>, EngineError> {
        Ok(store::head_hash(&mut self.client)?)
    }

    pub fn load_stored_model(&mut self, hash: &str) -> Result<Model, EngineError> {
        Model::from_stored(&mut self.client, hash)
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    /// Replaces the connection. An open batch is gone, as after any lost connection.
    pub fn reconnect(&mut self, dsn: &str) -> Result<(), EngineError> {
        self.client = open(dsn)?;
        self.batch = Batch::Closed;
        Ok(())
    }

    /// Accepts any model. For tests and experiments only.
    pub fn connect_unverified(dsn: &str, model: Model) -> Result<Engine, EngineError> {
        Ok(Engine {
            client: open(dsn)?,
            model,
            model_id: None,
            batch: Batch::Closed,
            skipped: vec![],
        })
    }
}

fn open(dsn: &str) -> Result<postgres::Client, postgres::Error> {
    config(dsn)?.connect(postgres::NoTls)
}

/// Unless the address says otherwise, a server that does not answer is an error after five seconds, and a
/// connection whose other end is gone without a word is lost after half a minute.
fn config(dsn: &str) -> Result<postgres::Config, postgres::Error> {
    let seconds = std::time::Duration::from_secs;
    let mut config: postgres::Config = dsn.parse()?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(seconds(5));
    }
    // The two hours that it has by default do not show whether the address set them.
    if !dsn.contains("keepalives_idle") {
        config.keepalives_idle(seconds(10));
    }
    if config.get_keepalives_interval().is_none() {
        config.keepalives_interval(seconds(5));
    }
    if config.get_keepalives_retries().is_none() {
        config.keepalives_retries(4);
    }
    if config.get_tcp_user_timeout().is_none() {
        config.tcp_user_timeout(seconds(30));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn a_dead_connection_is_noticed_unless_the_address_says_when() {
        let times = |dsn: &str| {
            let c = super::config(dsn).unwrap();
            (
                c.get_connect_timeout().copied(),
                c.get_keepalives_idle(),
                c.get_keepalives_interval(),
                c.get_keepalives_retries(),
                c.get_tcp_user_timeout().copied(),
            )
        };
        let s = Duration::from_secs;
        let ours = (Some(s(5)), s(10), Some(s(5)), Some(4), Some(s(30)));
        assert_eq!(times("postgres://u@h/d"), ours);
        let given = "connect_timeout=1&keepalives_idle=7200&keepalives_interval=3&keepalives_retries=9&tcp_user_timeout=6";
        let theirs = (Some(s(1)), s(7200), Some(s(3)), Some(9), Some(s(6)));
        assert_eq!(times(&format!("postgres://u@h/d?{given}")), theirs);
    }
}
