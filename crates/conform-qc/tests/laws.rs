use std::path::PathBuf;

#[test]
fn repository_laws() {
    let root = std::fs::canonicalize("Cargo.toml")
        .ok()
        .filter(|p| p.parent().is_some_and(|p| p.join("crates").is_dir()))
        .map(|p| p.parent().unwrap().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let errors = conform_qc::check(&root);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn mutants() {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    let root = std::env::temp_dir().join(format!(
        "conform-qc-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let write = |path: &str, contents: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    };
    write(
        "crates/x/src/lib.rs",
        r##"// UPDATE event SET x = 1
#[cfg(test)] mod tests { const Q: &str = "DELETE FROM model"; }
fn load_unverified() {}
const Q: &str = r#"UPDATE event SET x = 1"#;
"##,
    );
    write(
        "crates/conform-lean/src/emitter.rs",
        "fn f() { emit(\"by sorry\"); }",
    );
    write(
        "crates/conform-lean/src/settle.rs",
        "fn f() { emit(\"by admit\"); }",
    );
    let errors = conform_qc::check(&root).join("\n");
    for expected in ["Law 1", "sorry", "admit"] {
        assert!(errors.contains(expected), "missing {expected}: {errors}");
    }
    assert!(!errors.contains("load_unverified"), "{errors}");
    assert!(!errors.contains("model"), "{errors}");
    write(
        "crates/x/src/lib.rs",
        "fn f() { Engine::load_unverified(); }",
    );
    assert!(conform_qc::check(&root)
        .join("\n")
        .contains("load_unverified"));
    fs::remove_dir_all(root).unwrap();
}
