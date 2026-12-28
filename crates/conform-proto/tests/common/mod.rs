//! Helpers shared by the proto front end tests: protoc, celcheck, IR comparison.
#![allow(dead_code)]

pub const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../conform-proto/tests/fixtures/proto"
);
pub const PROTO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../proto");

pub struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new(name: &str) -> TempDir {
        let d = temp(name);
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("conform-test-{}-{n}-{name}", std::process::id()))
}

pub fn descriptor_set(dir: &std::path::Path, file: &str) -> Vec<u8> {
    descriptor_set_of(dir, &[file])
}

pub fn descriptor_set_of(dir: &std::path::Path, files: &[&str]) -> Vec<u8> {
    let out = temp(&format!("{}.pb", files[0].replace('/', "_")));
    let mut cmd = std::process::Command::new("protoc");
    cmd.arg(format!("--proto_path={}", dir.display()))
        .arg(format!("--proto_path={FIXTURES}"))
        .arg(format!("--proto_path={PROTO}"));
    // The hermetic protoc (//bazel:tools) has descriptor.proto in `include/` beside it; a system
    // protoc finds its own includes.
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(include) = std::env::split_paths(&path)
        .filter(|d| d.join("protoc").is_file())
        .map(|d| d.join("include"))
        .next()
        .filter(|i| i.is_dir())
    {
        cmd.arg(format!("--proto_path={}", include.display()));
    }
    let st = cmd
        .arg("--include_imports")
        .arg("--include_source_info")
        .arg(format!("--descriptor_set_out={}", out.display()))
        .args(files)
        .status()
        .expect("protoc must be on PATH (e.g. /opt/homebrew/bin/protoc)");
    assert!(st.success(), "protoc failed on {files:?}");
    take(&out)
}

fn take(path: &std::path::Path) -> Vec<u8> {
    let bytes = std::fs::read(path).unwrap();
    let _ = std::fs::remove_file(path);
    bytes
}

pub fn without_spans(ir: impl std::fmt::Debug) -> String {
    let s = format!("{ir:?}");
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(i) = rest.find("Span {") {
        out.push_str(&rest[..i]);
        let end = rest[i..].find('}').unwrap();
        rest = &rest[i + end + 1..];
    }
    out.push_str(rest);
    out
}

pub const CRATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../conform-proto");

pub fn celcheck_bin() -> &'static std::path::Path {
    static BIN: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let bazel =
            std::path::PathBuf::from(format!("{CRATE}/../../tools/celcheck/celcheck_/celcheck"));
        if bazel.is_file() {
            return bazel;
        }
        // One binary per target directory (go caches the build), not one per test process.
        let dir = option_env!("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, Into::into);
        let out = dir.join("celcheck");
        let st = std::process::Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(format!("{CRATE}/../../tools/celcheck"))
            .status()
            .expect("cargo test builds tools/celcheck with `go`, which must be on PATH");
        assert!(st.success(), "go build tools/celcheck failed");
        out
    })
}

pub fn celcheck(ds: &[u8], name: &str, migration: Option<&std::path::Path>) -> Vec<u8> {
    let name = name.replace('/', "_");
    let pb = temp(&format!("{name}.pb"));
    let out = temp(&format!("{name}.cel.json"));
    std::fs::write(&pb, ds).unwrap();
    let mut cmd = std::process::Command::new(celcheck_bin());
    if let Some(m) = migration {
        cmd.arg("--migration").arg(m);
    }
    let st = cmd
        .arg("--descriptor-set")
        .arg(&pb)
        .arg("--out")
        .arg(&out)
        .status()
        .unwrap();
    let _ = std::fs::remove_file(&pb);
    assert!(st.success(), "celcheck failed on {name}");
    take(&out)
}

/// Descriptor set and `model.cel.json` of the model `src` (`.proto` text) compiled as
/// `name.proto`, as protoc and celcheck run in Bazel. Cached per (name, text): the same text gives
/// the same bytes, so the same model hash.
pub fn compile_src(name: &str, src: &str) -> (Vec<u8>, Vec<u8>) {
    type Cache = std::collections::HashMap<(String, String), (Vec<u8>, Vec<u8>)>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (name.to_string(), src.to_string());
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return hit.clone();
    }
    let dir = TempDir::new(name);
    let file = format!("{name}.proto");
    std::fs::write(dir.0.join(&file), src).unwrap();
    let ds = descriptor_set(&dir.0, &file);
    drop(dir);
    let cel = celcheck(&ds, name, None);
    cache.lock().unwrap().insert(key, (ds.clone(), cel.clone()));
    (ds, cel)
}

pub fn compile_srcs(name: &str, srcs: &[(&str, &str)]) -> (Vec<u8>, Vec<u8>) {
    let dir = TempDir::new(name);
    for (file, src) in srcs {
        std::fs::write(dir.0.join(file), src).unwrap();
    }
    let files: Vec<&str> = srcs.iter().map(|(f, _)| *f).collect();
    let ds = descriptor_set_of(&dir.0, &files);
    drop(dir);
    let cel = celcheck(&ds, name, None);
    (ds, cel)
}

pub fn compile_file(path: impl AsRef<std::path::Path>) -> (Vec<u8>, Vec<u8>) {
    let p = path.as_ref();
    let src = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    compile_src(p.file_stem().unwrap().to_str().unwrap(), &src)
}

pub fn analyze_src(src: &str) -> conform_proto::Analysis {
    let (ds, cel) = compile_src("model", src);
    conform_proto::front::analyze(&ds, &cel)
}

pub fn compile_model(src: &str) -> Result<conform_proto::Compiled, Box<conform_proto::Analysis>> {
    let (ds, cel) = compile_src("model", src);
    conform_proto::front::compile(&ds, &cel)
}

pub fn error_codes(src: &str) -> Vec<&'static str> {
    let a = analyze_src(src);
    a.diagnostics
        .iter()
        .filter(|d| d.severity == conform_proto::Severity::Error)
        .map(|d| d.code)
        .collect()
}

pub fn migration_cel(old_ds: &[u8], txtpb: &str) -> Vec<u8> {
    let path = temp("migration.txtpb");
    std::fs::write(&path, txtpb).unwrap();
    let cel = celcheck(old_ds, "migration", Some(&path));
    let _ = std::fs::remove_file(&path);
    cel
}
