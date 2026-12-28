//! Generates the clients and the traits of the services into OUT_DIR. Bazel runs this program too, from the root of the repository.
use std::path::{Path, PathBuf};

fn main() {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let root = manifest.map_or_else(|| PathBuf::from("."), |dir| dir.join("../.."));
    let from = |path: &str| root.join(path);
    let mut include = vec![
        from("proto"),
        from("crates/conform-cli/tests/fixtures/todo"),
        from("crates/conform-engine/tests/fixtures"),
    ];
    // Bazel's protoc has the files of protobuf beside it; another one finds its own.
    if let Some(protoc) = std::env::var_os("PROTOC") {
        let own = Path::new(&protoc).with_file_name("include");
        include.extend(own.is_dir().then_some(own));
    }
    let protos = ["app.proto", "timeout.proto", "conform/v1/history.proto"].map(PathBuf::from);
    tonic_prost_build::configure()
        .build_server(true)
        .out_dir(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
        .include_file("clients.rs")
        .compile_protos(&protos, &include)
        .unwrap();
}
