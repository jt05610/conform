//! `conform serve APP.conform`: run the proved model as a gRPC server.

use crate::error::CliError;
use crate::project;
use clap::Args;
use conform_server::Folder;
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct ServeArgs {
    /// The folder written by `conform prove` or `conform migrate`.
    #[arg(value_name = "APP.conform")]
    pub folder: PathBuf,
    /// The Postgres database that the steps are recorded in.
    #[arg(long, value_name = "postgres://...")]
    pub db: String,
    /// The address to serve on. There is no authentication: keep it private.
    #[arg(long, value_name = "HOST:PORT", default_value = "127.0.0.1:7400")]
    pub listen: String,
    /// Your own service for one net: it gets every recorded step of the net. Can be given for each net.
    #[arg(long, value_name = "PACKAGE=HOST:PORT")]
    pub service: Vec<String>,
}

pub fn run_serve(args: &ServeArgs) -> Result<(), CliError> {
    if !args.folder.exists() {
        return Err(CliError::Usage(format!(
            "{} does not exist: run `conform prove {}` first",
            args.folder.display(),
            args.folder.with_extension("proto").display()
        )));
    }
    if !args.folder.is_dir() {
        return Err(CliError::Usage(format!(
            "{} is not a folder written by `conform prove`",
            args.folder.display()
        )));
    }
    let text = |name: &str| {
        let path = args.folder.join(name);
        std::fs::read_to_string(&path).map_err(|e| CliError::io(&path, e))
    };
    let migration = args.folder.join(project::MIGRATION).exists();
    let folder = Folder {
        descriptor_set: project::read(&args.folder.join(project::MODEL))?,
        cel: project::read(&args.folder.join(project::CEL))?,
        certificate: text(project::CERTIFICATE)?,
        migration: migration.then(|| text(project::MIGRATION)).transpose()?,
    };
    conform_server::serve(&folder, &args.db, &args.listen, &args.service).map_err(CliError::Usage)
}
