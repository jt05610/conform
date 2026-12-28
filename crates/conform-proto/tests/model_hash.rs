mod common;
use common::compile_srcs;
use conform_proto::model_hash;

#[test]
fn model_hash_is_stable() {
    // Expected value computed independently with python3 hashlib over the documented byte layout.
    assert_eq!(
        model_hash(&[1, 2, 3], b"{}"),
        "fda66c456f958ecb2f9f2c4364b90b262d3619eb04350bfbdb8e788c1b0f92f9"
    );
}

#[test]
fn model_hash_changes_with_either_input() {
    let base = model_hash(b"a", b"b");
    assert_ne!(base, model_hash(b"A", b"b"));
    assert_ne!(base, model_hash(b"a", b"B"));
}

#[test]
fn model_hash_is_not_ambiguous() {
    assert_ne!(model_hash(b"ab", b"c"), model_hash(b"a", b"bc"));
}

const JOBS: &str = include_str!("fixtures/examples/jobs.proto");
const PART: &str = "syntax = \"proto3\";\npackage part;\nmessage Note {\n  string text = 1;\n}\n";

/// The hash of the jobs model, which imports `part`.
fn hash(jobs: &str, part: &str) -> String {
    let import = "import \"conform/options.proto\";";
    let jobs = jobs.replacen(import, &format!("{import}\nimport \"part.proto\";"), 1);
    let (set, cel) = compile_srcs("hash", &[("jobs.proto", &jobs), ("part.proto", part)]);
    model_hash(&set, &cel)
}

#[test]
fn comments_and_layout_do_not_change_the_hash() {
    let noisy = |s: &str| s.replace('\n', "\n\n    // why\n  ");
    let base = hash(JOBS, PART);
    assert_eq!(base, hash(&noisy(JOBS), PART));
    assert_eq!(base, hash(JOBS, &noisy(PART)), "in an imported file");
}

#[test]
fn everything_else_changes_the_hash() {
    let base = hash(JOBS, PART);
    let (from, to) = (" [(conform.state).terminal = true]", "");
    assert!(JOBS.contains(from));
    assert_ne!(base, hash(&JOBS.replacen(from, to, 1), PART), "an option");
    assert_ne!(base, hash(JOBS, &PART.replace("text", "body")), "a field");
}

#[test]
fn only_a_change_to_the_files_that_come_with_conform_keeps_the_hash() {
    use prost_reflect::prost::Message;
    use prost_reflect::prost_types::{DescriptorProto, FileDescriptorSet};
    let own = JOBS.replacen(
        "import \"conform/options.proto\";",
        "import \"conform/options.proto\";\nimport \"buf/validate/validate.proto\";",
        1,
    );
    let (set, cel) = compile_srcs("hash", &[("jobs.proto", &own)]);
    let set = FileDescriptorSet::decode(&set[..]).unwrap();
    let base = model_hash(&set.encode_to_vec(), &cel);
    let mut same = vec![];
    for at in 0..set.file.len() {
        let mut other = set.clone();
        other.file[at].message_type.push(DescriptorProto {
            name: Some("Added".into()),
            ..Default::default()
        });
        if model_hash(&other.encode_to_vec(), &cel) == base {
            same.push(set.file[at].name().to_string());
        }
    }
    for file in [
        "conform/options.proto",
        "buf/validate/validate.proto",
        "google/protobuf/descriptor.proto",
    ] {
        assert!(same.iter().any(|s| s == file), "{file}: {same:?}");
    }
    assert_eq!(same.len(), set.file.len() - 1, "{same:?}");
    assert!(!same.contains(&"jobs.proto".to_string()));
}
