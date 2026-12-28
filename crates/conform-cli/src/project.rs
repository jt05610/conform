//! A model's files: compiling a `.proto`, reading a `.conform` folder and writing one.

use crate::error::CliError;
use conform_proto::{ir::Ir, Analysis, Diagnostic};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

pub const MODEL: &str = "model.pb";
pub const CEL: &str = "model.cel.json";
pub const CERTIFICATE: &str = "certificate.json";
pub const MIGRATION: &str = "migration.json";

const OPTIONS: &str = include_str!("../../../proto/conform/options.proto");

pub struct Compiled {
    pub descriptor_set: Vec<u8>,
    pub cel: Vec<u8>,
    pub hash: String,
    pub model: conform_proto::Compiled,
    pub warnings: Vec<String>,
}

/// The descriptor set and the checked CEL of a model.
fn files(
    source: &Path,
    include: &[PathBuf],
    warnings: &mut Vec<String>,
) -> Result<(Vec<u8>, Vec<u8>), CliError> {
    if source.is_dir() {
        return Ok((read(&source.join(MODEL))?, read(&source.join(CEL))?));
    }
    let set = protoc(source, include, warnings)?;
    let cel = celcheck(&set, None)?;
    Ok((set, cel))
}

fn refused(source: &Path, a: &Analysis) -> CliError {
    let mut errors = messages(&a.diagnostics, &a.files);
    if source.is_dir() {
        errors.truncate(1);
        errors.insert(
            0,
            format!(
                "{} holds no model that this version of Conform can read",
                source.display()
            ),
        );
    }
    CliError::Model(errors)
}

/// The net of a model, and what the checks say about it. A model with errors is refused only if they leave something out
/// of the net.
pub fn net(source: &Path, include: &[PathBuf]) -> Result<(Ir, Vec<String>), CliError> {
    let mut said = vec![];
    let (descriptor_set, cel) = files(source, include, &mut said)?;
    for line in &mut said {
        line.insert_str(0, "warning: ");
    }
    let (ir, diagnostics, names) = match conform_proto::front::compile(&descriptor_set, &cel) {
        Ok(m) => (m.ir, m.diagnostics, m.files),
        Err(mut a) => match a.ir.take() {
            Some(ir) => (ir, a.diagnostics, a.files),
            None => return Err(refused(source, &a)),
        },
    };
    said.extend(messages(&diagnostics, &names));
    Ok((ir, said))
}

pub fn compile(source: &Path, include: &[PathBuf]) -> Result<Compiled, CliError> {
    let mut warnings = vec![];
    let (descriptor_set, cel) = files(source, include, &mut warnings)?;
    let model =
        conform_proto::front::compile(&descriptor_set, &cel).map_err(|a| refused(source, &a))?;
    warnings.extend(messages(&model.diagnostics, &model.files));
    Ok(Compiled {
        hash: conform_proto::model_hash(&descriptor_set, &cel),
        descriptor_set,
        cel,
        model,
        warnings,
    })
}

pub fn messages(diagnostics: &[Diagnostic], files: &[String]) -> Vec<String> {
    let text = |d: &Diagnostic| {
        let text = d.render_files(files);
        match (text.split_once(":0:0: "), files) {
            (Some((_, rest)), [file]) if d.span.line == 0 => format!("{file}: {rest}"),
            (Some((_, rest)), _) if d.span.line == 0 => rest.to_owned(),
            _ => text,
        }
    };
    diagnostics.iter().map(text).collect()
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>, CliError> {
    std::fs::read(path).map_err(|e| CliError::io(path, e))
}

fn tool(name: &str) -> Result<PathBuf, CliError> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    beside(name)
        .into_iter()
        .chain(std::env::split_paths(&path).map(|dir| dir.join(name)))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            CliError::Usage(format!(
                "`{name}` was not found beside `conform` or on the PATH. The Conform installer puts it beside `conform`: run it again."
            ))
        })
}

fn beside(name: &str) -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?.canonicalize().ok()?;
    Some(program.parent()?.join(name))
}

fn output(program: &Path, args: &mut Command) -> Result<Output, CliError> {
    args.output().map_err(|e| CliError::io(program, e))
}

fn protoc(
    source: &Path,
    include: &[PathBuf],
    warnings: &mut Vec<String>,
) -> Result<Vec<u8>, CliError> {
    // protoc says only that it "could not make proto path relative".
    if !source.is_file() {
        return Err(CliError::io(source, "no such file"));
    }
    let program = tool("protoc")?;
    let temp = Scratch::new(&std::env::temp_dir(), "conform-model")?;
    let options = temp.0.join("proto/conform/options.proto");
    let write = std::fs::create_dir_all(options.with_file_name(""))
        .and_then(|()| std::fs::write(&options, OPTIONS));
    write.map_err(|e| CliError::io(&options, e))?;

    let own = parent(source);
    // An installed Conform has the files of protobuf and protovalidate in `proto/`; protoc's own may
    // be in `include/` beside it.
    let installed = [beside("../proto"), Some(program.with_file_name("include"))];
    let installed = installed.into_iter().flatten().filter(|dir| dir.is_dir());
    // Its own folder first: the name of the file, and so the model's hash, does not depend on `include`.
    let roots = [own.to_owned()]
        .into_iter()
        .chain(include.iter().cloned())
        .chain([temp.0.join("proto")])
        .chain(installed);
    let flag = |name: &str, path: &Path| {
        let mut flag = std::ffi::OsString::from(name);
        flag.push(path);
        flag
    };
    let set = temp.0.join(MODEL);
    let out = output(
        &program,
        Command::new(&program)
            .args(roots.map(|dir| flag("--proto_path=", &dir)))
            .args(["--include_imports", "--include_source_info"])
            .arg(flag("--descriptor_set_out=", &set))
            .arg(source),
    )?;
    let said = String::from_utf8_lossy(&out.stderr);
    let lines = said.lines().map(str::to_owned);
    if !out.status.success() {
        return Err(CliError::Model(lines.collect()));
    }
    // protoc does not see that an option uses an import, as a channel does.
    warnings.extend(lines.filter(|l| !l.ends_with(" is unused.")));
    read(&set)
}

pub(crate) fn celcheck(
    descriptor_set: &[u8],
    migration: Option<&Path>,
) -> Result<Vec<u8>, CliError> {
    let program = tool("celcheck")?;
    let temp = Scratch::new(&std::env::temp_dir(), "conform-cel")?;
    let (set, cel) = (temp.0.join(MODEL), temp.0.join(CEL));
    std::fs::write(&set, descriptor_set).map_err(|e| CliError::io(&set, e))?;
    let mut command = Command::new(&program);
    command.arg("--descriptor-set").arg(&set);
    command.arg("--out").arg(&cel);
    if let Some(file) = migration {
        command.arg("--migration").arg(file);
    }
    let out = output(&program, &mut command)?;
    if !out.status.success() {
        let mut said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        // celcheck does not say which file it could not read.
        if let Some(file) = migration {
            said = format!("{}: {said}", file.display());
        }
        return Err(CliError::Model(vec![said]));
    }
    read(&cel)
}

pub fn folder_of(source: &Path) -> Result<PathBuf, CliError> {
    if source.extension() != Some(OsStr::new("proto")) {
        return Err(CliError::Usage(format!(
            "{} is not a .proto file",
            source.display()
        )));
    }
    Ok(source.with_extension("conform"))
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(dir) if dir != Path::new("") => dir,
        _ => Path::new("."),
    }
}

/// Refuses a `folder` that [`write_folder`] could not write, so that nobody waits for a proof first.
pub(crate) fn check_folder(folder: &Path) -> Result<(), CliError> {
    refuse_foreign(folder)?;
    // To move an old folder away, it has to be writable itself.
    for dir in [parent(folder), folder] {
        if dir == folder && !folder.exists() {
            continue;
        }
        match Scratch::new(dir, ".conform-new") {
            Err(CliError::Io { message, .. }) => return Err(CliError::io(folder, message)),
            other => drop(other?),
        }
    }
    Ok(())
}

/// Writes `folder` with exactly `files`, whole or not at all: another process sees the old folder or the
/// new one, but for the moment between two renames.
pub fn write_folder(folder: &Path, files: &[(&str, &[u8])]) -> Result<(), CliError> {
    refuse_foreign(folder)?;
    let parent = parent(folder);
    let new = Scratch::new(parent, ".conform-new")?;
    for (name, bytes) in files {
        let path = new.0.join(name);
        std::fs::write(&path, bytes).map_err(|e| CliError::io(&path, e))?;
    }
    let io = |e| CliError::io(folder, e);
    // A folder with files in it cannot be renamed over.
    let old = Scratch::new(parent, ".conform-old")?;
    let moved = old.0.join("folder");
    let replaces = folder.exists();
    if replaces {
        std::fs::rename(folder, &moved).map_err(io)?;
    }
    std::fs::rename(&new.0, folder).map_err(|e| {
        if replaces && std::fs::rename(&moved, folder).is_err() {
            let kept = CliError::Usage(format!(
                "cannot write {}: {e}. What it held is now in {}",
                folder.display(),
                moved.display()
            ));
            std::mem::forget(old);
            return kept;
        }
        io(e)
    })
}

/// The folder is replaced as a whole, so it must hold nothing that Conform did not write.
fn refuse_foreign(folder: &Path) -> Result<(), CliError> {
    if !folder.exists() {
        return Ok(());
    }
    if !folder.is_dir() {
        return Err(CliError::Usage(format!(
            "{} is in the way and is not a folder: move it",
            folder.display()
        )));
    }
    let entries = std::fs::read_dir(folder).map_err(|e| CliError::io(folder, e))?;
    for entry in entries {
        let name = entry.map_err(|e| CliError::io(folder, e))?.file_name();
        let ours = [MODEL, CEL, CERTIFICATE, MIGRATION, ".DS_Store"];
        if !ours.iter().any(|n| OsStr::new(n) == name) {
            return Err(CliError::Usage(format!(
                "{} holds {}, which Conform did not write: move it, since the folder is replaced as a whole",
                folder.display(),
                Path::new(&name).display()
            )));
        }
    }
    Ok(())
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(parent: &Path, name: &str) -> Result<Scratch, CliError> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // The time too: a process with the same id may have been killed before it could clean up.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_or(0, |t| t.as_nanos());
        let path = parent.join(format!("{name}-{}-{n}-{now}", std::process::id()));
        std::fs::create_dir(&path).map_err(|e| CliError::io(&path, e))?;
        Ok(Scratch(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
