use crate::{error::CliError, project};
use clap::Args;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Args, Debug)]
pub struct DrawArgs {
    /// A .proto file or .conform folder.
    pub model: PathBuf,
    /// The output file (.svg, .png or .dot).
    pub file: Option<PathBuf>,
    /// Look for imports in this folder too. May be repeated.
    #[arg(short = 'I', value_name = "DIR")]
    pub include: Vec<PathBuf>,
}

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn temporary(file: &Path) -> Result<(Temporary, File), CliError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".conform-draw-{}-{n}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((Temporary(path), f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(CliError::io(file, e)),
        }
    }
}

pub fn run_draw(args: &DrawArgs) -> Result<(), CliError> {
    let file = args
        .file
        .clone()
        .unwrap_or_else(|| args.model.with_extension("svg"));
    let format = file
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| ["svg", "png", "dot"].contains(s))
        .ok_or_else(|| CliError::Usage("output must end in .svg, .png or .dot".into()))?;
    let model = project::compile(&args.model, &args.include)?;
    for warning in &model.warnings {
        eprintln!("warning: {warning}");
    }
    let dot = conform_proto::dot::to_dot(&model.model.ir);
    let (temp, mut output) = temporary(&file)?;
    if format == "dot" {
        output
            .write_all(dot.as_bytes())
            .map_err(|e| CliError::io(&file, e))?;
    } else {
        let mut child = Command::new("dot").arg(format!("-T{format}")).stdin(Stdio::piped()).stdout(Stdio::from(output)).stderr(Stdio::piped()).spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CliError::Usage("Graphviz is not installed; install Graphviz to use .svg or .png, or write a .dot file".into())
            } else { CliError::io(Path::new("dot"), e) }
        })?;
        let input = child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(dot.as_bytes());
        let result = child
            .wait_with_output()
            .map_err(|e| CliError::io(Path::new("dot"), e))?;
        if !result.status.success() {
            return Err(CliError::Usage(format!(
                "Graphviz dot failed: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            )));
        }
        input.map_err(|e| CliError::io(Path::new("dot"), e))?;
    }
    std::fs::rename(&temp.0, &file).map_err(|e| CliError::io(&file, e))?;
    println!("Wrote {}", file.display());
    Ok(())
}
