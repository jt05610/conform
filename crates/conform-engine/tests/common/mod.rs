#![allow(dead_code)] // each test crate uses a different subset
use conform_engine::{Engine, Model};

#[path = "../../../conform-proto/tests/common/mod.rs"]
pub mod proto;

pub const SHOP: &str = include_str!("../fixtures/shop.proto");

pub const MULT: &str = include_str!("../fixtures/mult.proto");

pub fn files(src: &str) -> (Vec<u8>, Vec<u8>) {
    proto::compile_src("model", src)
}

pub fn hash_of(src: &str) -> String {
    let (ds, cel) = files(src);
    conform_proto::model_hash(&ds, &cel)
}

#[allow(clippy::result_large_err)] // EngineError carries a Violation by value
pub fn unverified(src: &str) -> Result<Model, conform_engine::EngineError> {
    let (ds, cel) = files(src);
    Model::load_unverified(&ds, &cel)
}

pub fn variant(src: &str, name: &str) -> String {
    format!("{src}\nmessage {name} {{}}\n")
}

/// DSN from the environment, or None (test should return) unless CONFORM_REQUIRE_PG=1 or under Bazel (TEST_TARGET set), where it panics.
pub fn dsn() -> Option<String> {
    match std::env::var("CONFORM_ENGINE_PG_DSN") {
        Ok(d) => Some(d),
        // Bazel always sets TEST_TARGET; rust_test's `env` (CONFORM_REQUIRE_PG) does not reach the test, so a Bazel run is "required" too.
        Err(_)
            if std::env::var("CONFORM_REQUIRE_PG").as_deref() == Ok("1")
                || std::env::var("TEST_TARGET").is_ok() =>
        {
            panic!("no Postgres for a test that needs one: set CONFORM_ENGINE_PG_DSN")
        }
        Err(_) => {
            println!("BLOCKED: CONFORM_ENGINE_PG_DSN not set");
            None
        }
    }
}

fn theorem(name: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "kind": kind, "status": { "kind": "proved" }, "axioms": ["propext"],
    })
}

pub fn theorems((ds, cel): &(Vec<u8>, Vec<u8>)) -> Vec<serde_json::Value> {
    let ir = conform_proto::front::compile(ds, cel)
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir;
    let theorem = |t: conform_lean::LeanTheoremSpec| {
        serde_json::json!({
            "name": t.lean_name, "kind": t.kind, "subject": t.subject, "description": t.description,
            "status": { "kind": "proved" }, "axioms": ["propext"],
        })
    };
    let expected = conform_lean::expected_theorems(&ir).unwrap();
    expected.into_iter().map(theorem).collect()
}

pub fn report_json(src: &str, status: &str) -> String {
    report_for(&files(src), status)
}

pub fn report_for(files: &(Vec<u8>, Vec<u8>), status: &str) -> String {
    serde_json::json!({
        "model_hash": conform_proto::model_hash(&files.0, &files.1),
        "status": status,
        "weakened": [],
        "theorems": theorems(files),
    })
    .to_string()
}

pub fn verified_shop() -> Model {
    verified(SHOP)
}

pub fn verified(src: &str) -> Model {
    let (ds, cel) = files(src);
    let report = report_json(src, "proved");
    Model::load_verified(&ds, &cel, &report).unwrap()
}

pub fn fresh_dsn() -> Option<String> {
    let dsn = dsn()?;
    let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
    let mut admin = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .unwrap();
    Some(format!("{dsn}?options=-c%20search_path%3D{schema}"))
}

pub fn fresh(src: &str) -> Option<(Engine, postgres::Client)> {
    let scoped = fresh_dsn()?;
    let model = unverified(src).unwrap();
    let engine = Engine::connect_unverified(&scoped, model).unwrap();
    let other = postgres::Client::connect(&scoped, postgres::NoTls).unwrap();
    Some((engine, other))
}

pub const NO: &[(&str, &str)] = &[];

pub fn req<S: AsRef<str>>(
    t: &str,
    b: &[(&str, S)],
    request: serde_json::Value,
) -> conform_engine::FireRequest {
    let mut bindings: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (r, id) in b {
        bindings
            .entry(r.to_string())
            .or_default()
            .push(id.as_ref().to_string());
    }
    conform_engine::FireRequest {
        uuid: uuid::Uuid::new_v4(),
        transition: t.into(),
        bindings,
        create: Default::default(),
        request,
        occurred_at: None,
    }
}

pub fn go<S: AsRef<str>>(e: &mut Engine, t: &str, b: &[(&str, S)]) -> conform_engine::FireOutcome {
    e.fire(&req(t, b, serde_json::json!({}))).unwrap()
}

pub fn internal(c: &mut postgres::Client, ext: &str) -> i64 {
    c.query_one("SELECT id FROM object WHERE external_id = $1", &[&ext])
        .unwrap()
        .get(0)
}

pub const CHANGES: &str = "object_change c LEFT JOIN LATERAL (
    SELECT state, leave_by FROM object_change p WHERE p.object_id = c.object_id AND p.event_id < c.event_id
    ORDER BY p.event_id DESC LIMIT 1) p ON true";

pub const CHANGED_FIELDS: &str = "(ARRAY(SELECT v.attribute FROM object_value v
      WHERE v.object_id = c.object_id AND v.event_id = c.event_id ORDER BY v.attribute)
    || CASE WHEN p.state IS DISTINCT FROM c.state THEN ARRAY['state'] ELSE '{}'::text[] END
    || CASE WHEN p.leave_by IS DISTINCT FROM c.leave_by THEN ARRAY['leave_by'] ELSE '{}'::text[] END)";

pub fn counts(c: &mut postgres::Client) -> Vec<i64> {
    [
        "event",
        "object",
        "event_object",
        "object_change",
        "object_value",
        "object_object",
    ]
    .iter()
    .map(|t| {
        c.query_one(&format!("SELECT count(*) FROM {t}"), &[])
            .unwrap()
            .get(0)
    })
    .collect()
}

pub const HEAD_LOCK: &str = "hashtextextended('conform.log_head:' || current_schema(), 0)";

pub fn engine_on(c: &mut postgres::Client, src: &str) -> Engine {
    let schema: String = c.query_one("SELECT current_schema()", &[]).unwrap().get(0);
    let dsn = format!("{}?options=-c%20search_path%3D{schema}", dsn().unwrap());
    Engine::connect_unverified(&dsn, unverified(src).unwrap()).unwrap()
}

pub fn move_head_to(c: &mut postgres::Client, src: &str) -> String {
    let (ds, cel) = files(src);
    let hash = hash_of(src);
    let id: i64 = c
        .query_one(
            "INSERT INTO model (hash, descriptor_set, cel_json) VALUES ($1, $2, $3) RETURNING id",
            &[&hash, &ds, &cel],
        )
        .unwrap()
        .get(0);
    c.execute("UPDATE log_head SET model_id = $1", &[&id])
        .unwrap();
    hash
}

pub const MIG_V1: &str = include_str!("../fixtures/mig_v1.proto");
pub const MIG_V2: &str = include_str!("../fixtures/mig_v2.proto");
pub const MIG_1_2: &str = include_str!("../fixtures/mig_v1_to_v2.migration.txtpb");
pub const LEDGER_V0: &str = include_str!("../fixtures/ledger_v0.proto");
pub const LEDGER_V1: &str = include_str!("../fixtures/ledger.proto");
pub const LEDGER_ADOPT: &str = include_str!("../fixtures/ledger_adopt.migration.txtpb");

pub fn migration_cel(old: &str, txtpb: &str) -> Vec<u8> {
    proto::migration_cel(&files(old).0, txtpb)
}

pub fn migration_report(old: &str, new: &str, migration: &str) -> serde_json::Value {
    migration_report_of(&files(old), &files(new), migration)
}

pub type Files = (Vec<u8>, Vec<u8>);

pub fn migration_report_of(old: &Files, new: &Files, migration: &str) -> serde_json::Value {
    let compile = |(ds, cel): &Files| {
        let d = conform_proto::Descriptors::from_descriptor_set(ds).unwrap();
        let ir = conform_proto::front::compile(ds, cel)
            .unwrap_or_else(|e| panic!("{:?}", e.diagnostics))
            .ir;
        (ir, conform_proto::model_hash(ds, cel), d.message_fields())
    };
    let (oir, oh, of) = compile(old);
    let (nir, nh, nf) = compile(new);
    let r = conform_proto::front::check_migration(
        migration,
        &old.0,
        &proto::migration_cel(&old.0, migration),
        &conform_proto::ModelSide {
            ir: &oir,
            hash: oh.clone(),
            messages: &of,
        },
        &conform_proto::ModelSide {
            ir: &nir,
            hash: nh.clone(),
            messages: &nf,
        },
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    serde_json::json!({
        "kind": "migration",
        "from_hash": oh,
        "to_hash": nh,
        "mapping_hash": r.ir.mapping_hash,
        "status": "proved",
        "theorems": [
            theorem("MigrationProof.thm_migration_o1", "migration_o1"),
            theorem("MigrationProof.thm_migration_o2", "migration_o2"),
            theorem("MigrationProof.thm_migration_o3", "migration_o3"),
        ],
        "weakened": [],
    })
}

pub fn verified_engine(dsn: &str, src: &str) -> Engine {
    Engine::connect(dsn, verified(src)).unwrap()
}

pub fn unverified_engine(dsn: &str, src: &str) -> Engine {
    Engine::connect_unverified(dsn, unverified(src).unwrap()).unwrap()
}

#[allow(clippy::result_large_err)]
pub fn apply(
    e: &mut Engine,
    uuid: uuid::Uuid,
    old: &str,
    migration: &str,
    report: &str,
) -> Result<conform_engine::MigrationSummary, conform_engine::EngineError> {
    let (ds, cel) = files(old);
    e.apply_migration(
        uuid,
        &ds,
        &cel,
        migration,
        &migration_cel(old, migration),
        report,
    )
}

pub fn add_item(e: &mut Engine, qty: i64, reserved: i64, key: &str) -> String {
    let request = serde_json::json!({"key": key, "qty": qty, "reserved": reserved, "batch": 9, "bin_id": "bin"});
    e.fire(&req("AddItem", NO, request)).unwrap().created["item"][0].clone()
}

pub struct Ids {
    pub bin: String,
    pub a: String,
    pub b: String,
    pub c: String,
    pub d: String,
}

pub fn fill_v1(e: &mut Engine) -> Ids {
    e.migrate().unwrap();
    let bin = go(e, "AddBin", NO).created["bin"][0].clone();
    let a = add_item(e, 5, 7, "alpha");
    let b = add_item(e, 3, 4, "beta");
    go(e, "Pick", &[("item", &b)]);
    let c = add_item(e, 2, 1, "gamma");
    go(e, "Pick", &[("item", &c)]);
    go(e, "Finish", &[("item", &c)]);
    let d = add_item(e, 1, 0, "delta");
    go(e, "Archive", &[("item", &d)]);
    Ids { bin, a, b, c, d }
}

pub fn world_v1() -> Option<(String, Engine, postgres::Client, Ids)> {
    let dsn = fresh_dsn()?;
    let mut old = unverified_engine(&dsn, MIG_V1);
    let ids = fill_v1(&mut old);
    let c = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    Some((dsn, old, c, ids))
}

pub fn v2_engine(dsn: &str) -> Engine {
    verified_engine(dsn, MIG_V2)
}

pub fn v1_to_v2_report() -> String {
    migration_report(MIG_V1, MIG_V2, MIG_1_2).to_string()
}

#[allow(clippy::result_large_err)]
pub fn apply_1_2(
    e: &mut Engine,
) -> Result<conform_engine::MigrationSummary, conform_engine::EngineError> {
    apply(e, uuid::Uuid::new_v4(), MIG_V1, MIG_1_2, &v1_to_v2_report())
}

pub fn log_fingerprint(c: &mut postgres::Client, up_to: i64) -> String {
    let mut out = String::new();
    for q in [
        "SELECT row_to_json(t)::text FROM (SELECT * FROM event WHERE id <= $1 ORDER BY id) t",
        "SELECT row_to_json(t)::text FROM (SELECT * FROM event_object WHERE event_id <= $1 ORDER BY 1,2,3) t",
        "SELECT row_to_json(t)::text FROM (SELECT * FROM object_change WHERE event_id <= $1 ORDER BY 2,1) t",
        "SELECT row_to_json(t)::text FROM (SELECT * FROM object_value WHERE event_id <= $1 ORDER BY 1,2,3) t",
        "SELECT row_to_json(t)::text FROM (SELECT * FROM object_object WHERE event_id <= $1 ORDER BY 1,2,3,4) t",
    ] {
        for r in c.query(q, &[&up_to]).unwrap() {
            out.push_str(&r.get::<_, String>(0));
            out.push('\n');
        }
    }
    out
}

pub fn max_event(c: &mut postgres::Client) -> i64 {
    c.query_one("SELECT coalesce(max(id), 0) FROM event", &[])
        .unwrap()
        .get(0)
}

/// `MULT` with ids of `B` that the caller supplies.
pub fn supplied() -> String {
    let src = MULT
        .replace(
            "message MakeBRequest {}",
            "message MakeBRequest {\n  string b_id = 1;\n}",
        )
        .replace(
            "message MakeBResponse {\n  string b_id = 1;\n}",
            "message MakeBResponse {}",
        );
    assert_ne!(src, MULT);
    src
}
