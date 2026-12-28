//! Argument parsing and command dispatch.

use crate::draw_cmd::{run_draw, DrawArgs};
use crate::error::CliError;
use crate::migrate_cmd::{run_migrate, MigrateArgs};
use crate::prove_cmd::{run_prove, ProveArgs};
use crate::report::{Report, Status};
use crate::serve_cmd::{run_serve, ServeArgs};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "conform",
    version,
    about = "Prove the rules of a model for any number of objects, and serve it",
    after_help = "Exit code: 0 proved, 1 not proved, 2 not decided or could not run."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Draw a model as an SVG, PNG or DOT file.
    Draw(DrawArgs),
    /// Check a model, search it, prove it, and write APP.conform beside it.
    Prove(ProveArgs),
    /// Prove a new model and the change to it from an old one, and write NEW.conform.
    Migrate(MigrateArgs),
    /// Run a proved model as a gRPC server that decides each step and records it.
    Serve(ServeArgs),
}

pub fn run(cli: Cli) -> u8 {
    match &cli.command {
        Command::Draw(a) => plain(run_draw(a)),
        Command::Serve(a) => plain(run_serve(a)),
        Command::Prove(a) => {
            let mut report = Report::new(&a.model);
            let result = run_prove(a, &mut report);
            finish(a.common.json, report, result)
        }
        Command::Migrate(a) => {
            let mut report = Report::new(&a.new);
            let result = run_migrate(a, &mut report);
            finish(a.common.json, report, result)
        }
    }
}

fn plain(result: Result<(), CliError>) -> u8 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            Status::CouldNotRun as u8
        }
    }
}

fn finish(json: bool, mut report: Report, result: Result<(), CliError>) -> u8 {
    if let Err(e) = result {
        report.status = match e {
            CliError::Model(_) => Status::NotProved,
            _ => Status::CouldNotRun,
        };
        match e {
            CliError::Model(errors) => report.errors.extend(errors),
            e => report.errors.push(e.to_string()),
        }
    }
    report.print(json);
    report.status as u8
}
