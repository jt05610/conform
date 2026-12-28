mod common;
use common::*;
use std::path::Path;

fn model(dir: &Path) {
    let src = include_str!("../../conform-proto/tests/fixtures/examples/jobs.proto");
    let (ds, cel) = proto::compile_src("jobs", src);
    let folder = dir.join("jobs.conform");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("model.pb"), ds).unwrap();
    std::fs::write(folder.join("model.cel.json"), cel).unwrap();
}

#[test]
fn dot_and_default_output() {
    let dir = temp("draw-dot");
    model(&dir.0);
    let r = ran(command(&dir.0, "draw jobs.conform net.dot").env("PATH", &dir.0));
    assert_eq!(r.code, 0, "{r:?}");
    assert!(std::fs::read_to_string(dir.0.join("net.dot"))
        .unwrap()
        .starts_with("digraph"));
    let r = ran(command(&dir.0, "draw jobs.conform invalid.pdf").env("PATH", &dir.0));
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.err.contains(".svg") && r.err.contains(".png") && r.err.contains(".dot"),
        "{r:?}"
    );
    let r = ran(command(&dir.0, "draw jobs.conform").env("PATH", &dir.0));
    assert_eq!(r.code, 2, "{r:?}");
    assert!(
        r.err.contains("Graphviz") && r.err.contains("install") && r.err.contains(".dot"),
        "{r:?}"
    );
}

#[cfg(unix)]
#[test]
fn graphviz_receives_the_requested_format() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("draw-graphviz");
    model(&dir.0);
    let dot = dir.0.join("dot");
    std::fs::write(&dot, "#!/bin/sh\nprintf '%s\\n' \"$1\"\n/bin/cat\n").unwrap();
    std::fs::set_permissions(&dot, std::fs::Permissions::from_mode(0o755)).unwrap();
    for format in ["svg", "png"] {
        let r =
            ran(command(&dir.0, &format!("draw jobs.conform net.{format}")).env("PATH", &dir.0));
        assert_eq!(r.code, 0, "{r:?}");
        let output = std::fs::read_to_string(dir.0.join(format!("net.{format}"))).unwrap();
        assert!(
            output.starts_with(&format!("-T{format}\ndigraph")),
            "{output}"
        );
    }
    let r = ran(command(&dir.0, "draw jobs.conform").env("PATH", &dir.0));
    assert_eq!(r.code, 0, "{r:?}");
    assert!(dir.0.join("jobs.svg").exists());
}

#[cfg(unix)]
#[test]
fn failed_writes_preserve_the_existing_picture() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("draw-failure");
    model(&dir.0);
    let picture = dir.0.join("net.svg");
    std::fs::write(&picture, "old picture").unwrap();
    let dot = dir.0.join("dot");
    std::fs::write(&dot, "#!/bin/sh\nprintf broken\nexit 1\n").unwrap();
    std::fs::set_permissions(&dot, std::fs::Permissions::from_mode(0o755)).unwrap();
    let r = ran(command(&dir.0, "draw jobs.conform net.svg").env("PATH", &dir.0));
    assert_ne!(r.code, 0, "{r:?}");
    assert_eq!(std::fs::read_to_string(&picture).unwrap(), "old picture");
    assert!(std::fs::read_dir(&dir.0).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".conform-draw-")));
    let readonly = dir.0.join("readonly");
    std::fs::create_dir(&readonly).unwrap();
    let old = readonly.join("net.dot");
    std::fs::write(&old, "old picture").unwrap();
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = ran(command(&dir.0, "draw jobs.conform readonly/net.dot").env("PATH", &dir.0));
    std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(r.code, 0, "{r:?}");
    assert!(
        r.err.contains("readonly/net.dot") && !r.err.contains(".conform-draw-"),
        "{r:?}"
    );
    assert_eq!(std::fs::read_to_string(&old).unwrap(), "old picture");
    assert_eq!(std::fs::read_dir(&readonly).unwrap().count(), 1);
}
