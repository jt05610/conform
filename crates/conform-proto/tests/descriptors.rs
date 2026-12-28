use conform_proto::{Descriptors, ProtoError};
use serde_json::json;

fn descriptor_set() -> &'static [u8] {
    static SET: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    SET.get_or_init(build_descriptor_set)
}

fn build_descriptor_set() -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("conform-proto-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("t.pb");
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let st = std::process::Command::new("protoc")
        .arg(format!("--proto_path={fixtures}"))
        .arg(format!("--descriptor_set_out={}", out.display()))
        .arg("t.proto")
        .status()
        .expect("protoc must be on PATH (e.g. /opt/homebrew/bin/protoc)");
    assert!(st.success(), "protoc failed");
    let bytes = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

fn d() -> Descriptors {
    Descriptors::from_descriptor_set(descriptor_set()).unwrap()
}

#[test]
fn attribute_fields_lists_scalars_only() {
    assert_eq!(d().attribute_fields()["t.Item"], ["quantity", "weight"]);
}

#[test]
fn canonical_json_fills_defaults() {
    let v = d().canonical_json("t.Item", &json!({"note": "x"})).unwrap();
    assert_eq!(
        v,
        json!({"quantity": 0, "note": "x", "weight": 0, "tags": []})
    );
}

#[test]
fn canonical_json_int64_string_becomes_number() {
    let v = d()
        .canonical_json("t.Item", &json!({"quantity": "5"}))
        .unwrap();
    assert!(v["quantity"].is_number());
    assert_eq!(v["quantity"], 5);
}

#[test]
fn canonical_json_rejects_unknown_field() {
    let r = d().canonical_json("t.Item", &json!({"nope": 1}));
    assert!(matches!(r, Err(ProtoError::InvalidJson { .. })), "{r:?}");
}

#[test]
fn unknown_message() {
    let r = d().canonical_json("t.Missing", &json!({}));
    assert!(matches!(r, Err(ProtoError::UnknownMessage(_))), "{r:?}");
}

#[test]
fn bad_bytes_are_decode_error() {
    assert!(matches!(
        Descriptors::from_descriptor_set(b"\xff\xff\xff"),
        Err(ProtoError::Decode(_))
    ));
}
