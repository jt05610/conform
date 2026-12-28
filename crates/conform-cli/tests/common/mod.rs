//! Shared helpers for the CLI tests (included with `mod common;`).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../../conform-proto/tests/common/mod.rs"]
pub mod proto;
pub use proto::TempDir;

#[derive(Debug)]
pub struct Ran {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Ran {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.out).unwrap_or_else(|e| panic!("{e}: {self:?}"))
    }
}

pub fn command(dir: &Path, line: &str) -> Command {
    let program = Path::new(env!("CARGO_BIN_EXE_conform")).canonicalize();
    let celcheck = proto::celcheck_bin().canonicalize().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![celcheck.parent().unwrap().to_owned()];
    dirs.extend(std::env::split_paths(&path));
    let mut c = Command::new(program.unwrap());
    c.args(line.split_whitespace())
        .current_dir(dir)
        .env("PATH", std::env::join_paths(dirs).unwrap());
    c
}

pub fn ran(c: &mut Command) -> Ran {
    let o = c.output().unwrap();
    let r = Ran {
        code: o.status.code().expect("an exit code"),
        out: String::from_utf8(o.stdout).unwrap(),
        err: String::from_utf8(o.stderr).unwrap(),
    };
    println!("$ {c:?}\n{}{}[exit {}]\n", r.err, r.out, r.code);
    r
}

pub fn conform(dir: &Path, line: &str) -> Ran {
    ran(&mut command(dir, line))
}

pub fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

pub fn edited(text: &str, edits: &[(&str, &str)]) -> String {
    edits.iter().fold(text.to_owned(), |text, (from, to)| {
        assert!(text.contains(from), "no `{from}`");
        text.replace(from, to)
    })
}

pub fn todo(name: &str) -> TempDir {
    let dir = temp(name);
    for file in ["todo.proto", "notify.proto", "app.proto"] {
        std::fs::write(dir.0.join(file), fixture(&format!("todo/{file}"))).unwrap();
    }
    dir
}

pub fn temp(name: &str) -> TempDir {
    let dir = TempDir::new(name);
    std::fs::create_dir_all(&dir.0).unwrap();
    dir
}

pub fn files(folder: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let entries = std::fs::read_dir(folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
    let paths = entries.map(|e| e.unwrap().path());
    let named = |p: PathBuf| {
        let name = p.file_name().unwrap().to_str().unwrap().to_owned();
        (name, std::fs::read(&p).unwrap())
    };
    paths.map(named).collect()
}

pub fn validate() -> String {
    let dir = Path::new(proto::FIXTURES).canonicalize().unwrap();
    dir.to_str().unwrap().to_owned()
}
