//! The proof generator knows no particular model: names mean nothing to it, and a deadline is proved from the model's
//! own guards and rules, or refused by name.

mod common;
#[path = "../../conform-proto/tests/common/mod.rs"]
mod proto;
use conform_lean::{
    emit, emit_compositional, resolve_lean, run_lean, run_lean_compositional, LeanBundle,
    LeanConfig, LeanReport, LeanRunnerConfig, LeanStatus, LeanTheoremStatus,
};
use conform_proto::ir::{IdSource, Ir};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const TIMEOUT: &str = include_str!("../../conform-engine/tests/fixtures/timeout.proto");
const SPONTANEOUS: &str = include_str!("../../conform-engine/tests/fixtures/spontaneous.proto");
const INVENTORY: &str = include_str!("../../conform-verify/tests/fixtures/inventory.proto");
const THREE_WAYS: &str = include_str!("fixtures/deadline/three_ways.proto");

fn ir(src: &str) -> Ir {
    let a = proto::analyze_src(src);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    a.ir.expect("ir")
}

fn prove(src: &str) -> Option<LeanReport> {
    let executable = resolve_lean(None);
    if executable.is_none() {
        assert!(
            std::env::var_os("CONFORM_REQUIRE_LEAN").is_none(),
            "no lean"
        );
        eprintln!("BLOCKED: lean unavailable; nothing was checked");
        return None;
    }
    let cfg = LeanRunnerConfig {
        executable,
        ..Default::default()
    };
    let bundle = emit(&ir(src), &LeanConfig::default()).expect("emit");
    Some(run_lean(&bundle, &cfg))
}

fn replaced(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "{from}");
    src.replace(from, to)
}

fn refusal(r: &LeanReport, thm: &str) -> Vec<String> {
    let open: Vec<_> = (r.theorems.iter())
        .filter(|t| t.status != LeanTheoremStatus::Proved)
        .collect();
    assert_eq!(open.len(), 1, "{:?}\n{:?}", r.theorems, r.raw_output);
    assert_eq!(open[0].name, thm);
    match &open[0].status {
        LeanTheoremStatus::Failed { reasons, .. } => reasons.clone(),
        other => panic!("{other:?}"),
    }
}

fn assert_proved(r: &LeanReport) {
    assert_eq!(r.status, LeanStatus::Proved, "{:?}", r.raw_output);
}

#[test]
fn three_ways_out_of_a_deadline() {
    let Some(r) = prove(THREE_WAYS) else { return };
    assert_proved(&r);
}

#[test]
fn a_deadline_that_can_be_missed() {
    let why = "past the deadline of Repair.waiting, no rule of the model was found to rule out that Desk.Retry and Desk.Escalate and Desk.GiveUp are all refused. If that cannot happen, a (conform.message).invariant that says so would settle it";
    for (from, to) in [
        ("repair.tries >= 3", "repair.tries > 3"),
        ("repair.helpers <= 0", "repair.helpers < 0"),
    ] {
        let Some(r) = prove(&replaced(THREE_WAYS, from, to)) else {
            return;
        };
        assert_eq!(refusal(&r, "thm_deadline_escape_Repair_waiting"), [why]);
    }
}

fn vocabulary() -> BTreeSet<String> {
    let options = std::fs::read_to_string(format!("{}/conform/options.proto", proto::PROTO))
        .expect("the options");
    let code: String = (options.lines())
        .map(|l| l.split("//").next().unwrap_or_default().to_owned() + "\n")
        .collect();
    let more = "syntax proto3 package import option enum service rpc returns repeated optional reserved true false \
        int32 int64 uint32 bool string bytes unspecified state states buf validate field cel expression gt gte lt lte \
        id message const required google protobuf timestamp duration event time this request response \
        size has all exists one map filter in items min max ids";
    words(&code)
        .into_iter()
        .chain(more.split(' ').map(str::to_owned))
        .collect()
}

fn pieces(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        if b[i].is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_alphanumeric() {
                i += 1;
            }
        } else if b[i].is_ascii_alphabetic() {
            i += 1;
            let upper =
                b[start].is_ascii_uppercase() && b.get(i).is_some_and(|c| c.is_ascii_uppercase());
            while i < b.len()
                && (b[i].is_ascii_digit()
                    || b[i].is_ascii_alphabetic() && b[i].is_ascii_uppercase() == upper)
            {
                i += 1;
            }
            if upper && b.get(i).is_some_and(|c| c.is_ascii_lowercase()) {
                i -= 1;
            }
        } else {
            while i < b.len() && !b[i].is_ascii_alphanumeric() {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
        }
        out.push(&text[start..i]);
    }
    out
}

fn words(text: &str) -> BTreeSet<String> {
    let of = |p: &&str| p.starts_with(|c: char| c.is_ascii_alphabetic());
    (pieces(text).into_iter().filter(of))
        .map(str::to_lowercase)
        .collect()
}

fn rename(text: &str, keep: &BTreeSet<String>, with: &dyn Fn(&str) -> String) -> String {
    let code: Vec<&str> = (text.lines())
        .map(|l| l.split("//").next().unwrap_or_default())
        .collect();
    let code = code.join("\n");
    let pieces = pieces(&code);
    let new = |(i, p): (usize, &&str)| {
        let low = p.to_lowercase();
        if !p.starts_with(|c: char| c.is_ascii_alphabetic()) || keep.contains(&low) {
            return (*p).to_owned();
        }
        // A state of one letter: `A = 1` and `T.A`. The name of a message is never written like that.
        let state = pieces.get(i + 1).is_some_and(|n| *n == " = ") || i > 0 && pieces[i - 1] == ".";
        let whole = p.len() > 1 || state || pieces.get(i + 1).is_some_and(|n| n.starts_with('_'));
        let n = with(&low);
        if whole && p.chars().all(|c| !c.is_ascii_lowercase()) {
            n.to_uppercase()
        } else if p.starts_with(|c: char| c.is_ascii_uppercase()) {
            n[..1].to_uppercase() + &n[1..]
        } else {
            n
        }
    };
    pieces.iter().enumerate().map(new).collect()
}

fn marked(w: &str) -> String {
    format!("zq{w}")
}

fn unmark(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = ["zq", "Zq", "ZQ"].iter().filter_map(|m| rest.find(m)).min() {
        out.push_str(&rest[..at]);
        let capital = rest[at..].starts_with('Z');
        let next = rest[at + 2..].chars().next().expect("a word");
        out.push(if capital {
            next.to_ascii_uppercase()
        } else {
            next
        });
        rest = &rest[at + 3..];
    }
    out + rest
}

fn fixtures() -> BTreeMap<PathBuf, Vec<(String, String)>> {
    let mut found = Vec::new();
    let mut dirs: Vec<PathBuf> = ["engine", "verify", "proto", "lean", "cli"]
        .iter()
        .map(|c| format!("{}/../conform-{c}/tests", env!("CARGO_MANIFEST_DIR")).into())
        .collect();
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap_or_else(|e| panic!("{}: {e}", d.display())) {
            let p = e.expect("entry").path();
            if p.is_dir() {
                if !p.ends_with("buf") {
                    dirs.push(p);
                }
            } else if p.extension().is_some_and(|x| x == "proto") {
                found.push(p);
            }
        }
    }
    let read = |p: &Path| std::fs::read_to_string(p).expect("a fixture");
    let with_imports = |p: PathBuf| {
        let mut files = vec![p.clone()];
        let mut i = 0;
        while i < files.len() {
            for l in read(&files[i]).lines() {
                let import = l
                    .strip_prefix("import \"")
                    .and_then(|l| l.split('"').next());
                let own = import.filter(|f| !f.contains('/'));
                let file = own.map(|f| p.with_file_name(f));
                files.extend(file.filter(|f| f.is_file() && !files.contains(f)));
            }
            i += 1;
        }
        let name = |f: &PathBuf| f.file_name().expect("name").to_string_lossy().into_owned();
        (p, files.iter().map(|f| (name(f), read(f))).collect())
    };
    let mut all: BTreeMap<_, Vec<(String, String)>> = found.into_iter().map(with_imports).collect();
    // The plant is wired to a `worker.proto`, for which there are several files.
    let is_plant = |p: &&PathBuf| p.ends_with("stuck/plant.proto");
    let plant = all.keys().find(is_plant).cloned().expect("the plant");
    let parts = all.remove(&plant).expect("the plant");
    // The sender names a slot of that worker, so it is read with the plant only.
    all.remove(&plant.with_file_name("maker.proto"));
    for worker in ["closes", "expires", "never", "waits"] {
        let at = plant.with_file_name(format!("{worker}.proto"));
        let mut files = parts.clone();
        files.push(("worker.proto".to_owned(), read(&at)));
        all.insert(plant.join(worker), files);
    }
    all
}

fn generated(files: &[(String, String)]) -> Result<Vec<LeanBundle>, Vec<String>> {
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (&**n, &**t)).collect();
    let (ds, cel) = proto::compile_srcs("model", &files);
    let a = conform_proto::front::analyze(&ds, &cel);
    let codes = a.diagnostics.iter().map(|d| d.code.to_owned()).collect();
    let Some(ir) = a.ir.filter(|_| a.diagnostics.is_empty()) else {
        return Err(codes);
    };
    let said = |d: Vec<conform_lean::LeanDiagnostic>| -> Vec<String> {
        d.iter()
            .map(|d| format!("{} {} {}", d.code, d.location, d.message))
            .collect()
    };
    let config = LeanConfig::default();
    if ir.modules.iter().filter(|m| !m.types.is_empty()).count() < 2 {
        return emit(&ir, &config).map(|b| vec![b]).map_err(said);
    }
    let c = emit_compositional(&ir, &config).map_err(said)?;
    let leaves = c.leaves.into_iter().map(|l| l.bundle);
    Ok(leaves.chain([c.composite]).chain(c.rules).collect())
}

fn uses(source: &str) -> BTreeSet<&str> {
    (source.split(['.', '|']).skip(1))
        .map(|s| {
            let s = s.trim_start_matches(' ');
            let end = s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            &s[..end.unwrap_or(s.len())]
        })
        .filter(|t| !t.is_empty())
        .collect()
}

#[test]
fn a_name_that_is_declared_twice_is_found() {
    let source = "structure S where\n  a : Nat\n  a : Nat\ninductive T where | x | y | x deriving Repr\n\
                  inductive W (n : Nat) : Prop where\n  | mk\n    (h : n = 1)\n    (h : n = 2)\n    : W n\n\
                  theorem t : True := by\n  trivial\nprivate theorem t : True := by\n  trivial\n";
    assert_eq!(
        common::declared_twice(source),
        ["S.a", "T.x", "W.mk.h", "t"]
    );
}

#[test]
fn no_generated_file_declares_a_name_twice() {
    let (mut files, mut wrong) = (0, vec![]);
    for (path, model) in fixtures() {
        for bundle in generated(&model).unwrap_or_default() {
            files += 1;
            let twice = common::declared_twice(&bundle.source);
            if !twice.is_empty() {
                let module = &bundle.module_name;
                wrong.push(format!("{} {module}: {twice:?}", path.display()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(files > 60, "only {files} files were looked at");
}

/// Every type, state, action, field and relation of every fixture gets another name, and what is generated
/// differs in nothing but the names.
#[test]
fn names_do_not_matter() {
    let keep = vocabulary();
    let mut proved = 0;
    let mut wrong: Vec<String> = Vec::new();
    for (path, files) in fixtures() {
        let renamed: Vec<(String, String)> = (files.iter())
            .map(|(n, t)| (rename(n, &keep, &marked), rename(t, &keep, &marked)))
            .collect();
        let (old, new) = (generated(&files), generated(&renamed));
        let path = path.display();
        let (old, new) = match (old, new) {
            (Ok(old), Ok(new)) => (old, new),
            (old, new) => {
                let new = new.map_err(|m| m.iter().map(|m| unmark(m)).collect::<Vec<_>>());
                let (old, new) = (old.map(|_| ()), new.map(|_| ()));
                if old != new {
                    wrong.push(format!("{path}:\n{old:?}\n{new:?}"));
                }
                continue;
            }
        };
        proved += 1;
        assert_eq!(old.len(), new.len(), "{path}");
        for (old, new) in old.iter().zip(&new) {
            let text = unmark(&new.source);
            let before = &old.source;
            let mut lines = before.lines().zip(text.lines());
            if let Some((a, b)) = lines.find(|(a, b)| a != b) {
                wrong.push(format!("{path}:\n{a}\n{b}"));
            }
            assert_eq!(before.lines().count(), text.lines().count(), "{path}");
            // A name that the generator brought itself reads the same in both: it has to be gone.
            let used = uses(&new.source);
            for name in old.name_map.values() {
                let gone = new.name_map.values().any(|n| n == name) || !used.contains(&**name);
                assert!(gone, "{path}: the generator itself writes {name}");
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert!(proved > 40, "only {proved} fixtures were compared");
}

/// The alphabet turned round: what is sorted by name comes in the opposite order.
fn turned(w: &str) -> String {
    (w.bytes())
        .map(|c| {
            if c.is_ascii_lowercase() {
                char::from(b'a' + b'z' - c)
            } else {
                char::from(c)
            }
        })
        .collect()
}

#[test]
fn lean_settles_the_same_rules_in_another_order_of_names() {
    let keep = vocabulary();
    let verdicts = |r: &LeanReport| {
        let mut v: Vec<String> = (r.theorems.iter())
            .map(|t| format!("{:?} {}", t.kind, t.status == LeanTheoremStatus::Proved))
            .collect();
        v.sort();
        v
    };
    for src in [TIMEOUT, SPONTANEOUS, INVENTORY, THREE_WAYS] {
        let Some(old) = prove(src) else { return };
        let new = prove(&rename(src, &keep, &turned)).expect("lean");
        assert_eq!(verdicts(&old), verdicts(&new), "{:?}", new.raw_output);
    }
}

#[test]
fn lean_settles_a_composite_under_other_names() {
    let Some(executable) = resolve_lean(None) else {
        assert!(prove(THREE_WAYS).is_none());
        return;
    };
    let cfg = LeanRunnerConfig {
        executable: Some(executable),
        ..Default::default()
    };
    let verdicts = |files: &[(String, String)]| {
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (&**n, &**t)).collect();
        let (ds, cel) = proto::compile_srcs("model", &files);
        let a = conform_proto::front::analyze(&ds, &cel);
        assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
        let c = emit_compositional(&a.ir.expect("ir"), &LeanConfig::default()).expect("emit");
        let r = run_lean_compositional(&c, &cfg);
        let parts = (r.leaves.values()).chain([&r.composite]).chain(&r.rules);
        let mut v: Vec<String> = parts
            .flat_map(|p| &p.theorems)
            .map(|t| format!("{:?} {}", t.kind, t.status == LeanTheoremStatus::Proved))
            .collect();
        v.sort();
        (r.status, v)
    };
    let keep = vocabulary();
    let fixtures = fixtures();
    for (worker, status) in [("waits", LeanStatus::Proved), ("never", LeanStatus::Failed)] {
        let of = |p: &&PathBuf| p.ends_with(format!("stuck/plant.proto/{worker}"));
        let old = &fixtures[fixtures.keys().find(of).expect("the plant")];
        let new: Vec<(String, String)> = (old.iter())
            .map(|(n, t)| (rename(n, &keep, &turned), rename(t, &keep, &turned)))
            .collect();
        let old = verdicts(old);
        assert_eq!(old.0, status);
        assert_eq!(old, verdicts(&new));
    }
}

#[test]
fn names_that_mean_something_to_lean() {
    let mut src = THREE_WAYS.to_owned();
    for (from, to) in [
        ("awake", "rec"),
        ("assign", "example"),
        ("gone", "local"),
        ("waiting", "prefix"),
        ("abandoned", "none"),
        ("escalated", "mutual"),
        ("repair", "nb"),
        ("helper", "st"),
    ] {
        let keep: BTreeSet<String> = words(&src).into_iter().filter(|w| w != from).collect();
        src = rename(&src, &keep, &|_| to.to_owned());
    }
    let Some(r) = prove(&src) else { return };
    assert_proved(&r);
}

fn lean_words() -> Option<BTreeSet<String>> {
    let lean = resolve_lean(None)?;
    let dir = proto::TempDir::new("lean_words");
    let file = dir.0.join("Words.lean");
    let ask = "import Lean\nopen Lean in\n#eval show CoreM Unit from do\n  \
               for t in (Parser.getTokenTable (← getEnv)).values do IO.println t\n";
    std::fs::write(&file, ask).expect("write");
    let out = std::process::Command::new(lean).arg(&file).output();
    let out = out.expect("lean");
    assert!(out.status.success(), "{out:?}");
    let word = |l: &&str| {
        l.starts_with(|c: char| c.is_ascii_alphabetic())
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let said = String::from_utf8(out.stdout).expect("text");
    let words: BTreeSet<String> = said.lines().filter(word).map(str::to_owned).collect();
    assert!(
        words.contains("public") && words.contains("theorem"),
        "{words:?}"
    );
    Some(words)
}

fn named_after(states: &[String], fields: &[String]) -> String {
    let every = |words: &[String], f: &dyn Fn(usize, &str) -> String| -> String {
        words.iter().enumerate().map(|(i, w)| f(i, w)).collect()
    };
    let list = |f: &dyn Fn(usize, &str) -> String| every(fields, f);
    let states = every(states, &|i, w| {
        format!("    {} = {};\n", w.to_uppercase(), i + 2)
    });
    let fields = list(&|i, w| format!("  int64 {w} = {};\n", i + 2));
    let sent = list(&|_, w| format!("{w}: request.{w}, "));
    let set = list(&|_, w| format!("    set: {{ field: \"thing.{w}\" to: \"request.{w}\" }}\n"));
    format!(
        r#"syntax = "proto3";
package words.v1;
import "conform/options.proto";
import "google/protobuf/timestamp.proto";
message Thing {{
  enum State {{
    UNSPECIFIED = 0;
    FIRST = 1;
{states}  }}
  State state = 1;
{fields}}}
message Said {{
  string thing_id = 1;
{fields}}}
message SayRequest {{
  string thing_id = 1;
{fields}}}
message A {{
  enum State {{
    UNSPECIFIED = 0;
    B_C = 1 [(conform.state) = {{ leave_by: "this.since + duration(\"1s\")" on_leave_by: "Words.EndA" }}];
    OVER = 2 [(conform.state).terminal = true];
  }}
  State state = 1;
  int64 b_c = 2;
  google.protobuf.Timestamp since = 3;
  google.protobuf.Timestamp b_at = 4;
}}
message A_b {{
  enum State {{
    UNSPECIFIED = 0;
    C = 1 [(conform.state) = {{ leave_by: "this.since + duration(\"1s\")" on_leave_by: "Words.EndB" }}];
    OVER = 2 [(conform.state).terminal = true];
  }}
  State state = 1;
  int64 c = 2;
  google.protobuf.Timestamp since = 3;
  google.protobuf.Timestamp at = 4;
}}
message One {{ string x_id = 1; }}
message Empty {{}}
service Words {{
  rpc Say(SayRequest) returns (Empty) {{ option (conform.method).action = {{
    output: "Thing.FIRST"
{set}    emit: "words.v1.Said{{{sent}thing_id: request.thing_id}}"
  }}; }}
  rpc NewA(One) returns (Empty) {{ option (conform.method).action = {{
    output: "A.B_C(x)"
    set: {{ field: "x.b_c" to: "1" }}
    set: {{ field: "x.since" to: "event.time" }}
    set: {{ field: "x.b_at" to: "event.time" }}
  }}; }}
  rpc NewB(One) returns (Empty) {{ option (conform.method).action = {{
    output: "A_b.C(x)"
    set: {{ field: "x.c" to: "1" }}
    set: {{ field: "x.since" to: "event.time" }}
    set: {{ field: "x.at" to: "event.time" }}
  }}; }}
  rpc EndA(One) returns (Empty) {{ option (conform.method).action = {{ input: "A.B_C(x)" output: "A.OVER(x)" }}; }}
  rpc EndB(One) returns (Empty) {{ option (conform.method).action = {{ input: "A_b.C(x)" output: "A_b.OVER(x)" }}; }}
}}
"#
    )
}

/// The `words` that can name a field: CEL reserves some for itself, and no model has them.
fn fields_of_a_model(words: &[String]) -> Vec<String> {
    let (ds, cel) = proto::compile_src("model", &named_after(&[], words));
    if (conform_proto::front::analyze(&ds, &cel).diagnostics).is_empty() {
        return words.to_vec();
    }
    if words.len() < 2 {
        return Vec::new();
    }
    let (a, b) = words.split_at(words.len() / 2);
    [fields_of_a_model(a), fields_of_a_model(b)].concat()
}

#[test]
fn every_word_of_lean_is_a_name() {
    let Some(words) = lean_words() else {
        assert!(prove(THREE_WAYS).is_none());
        return;
    };
    let words: Vec<String> = words.into_iter().collect();
    let fields = fields_of_a_model(&words);
    assert!(fields.len() * 10 > words.len() * 9, "{fields:?}");
    let r = prove(&named_after(&words, &fields)).expect("lean");
    assert_proved(&r);
}

#[test]
fn a_text_that_is_not_lean_is_a_fault_in_conform() {
    let Some(good) = prove(THREE_WAYS) else {
        return;
    };
    assert_proved(&good);
    let cfg = LeanRunnerConfig {
        executable: resolve_lean(None),
        ..Default::default()
    };
    let bundle = emit(&ir(THREE_WAYS), &LeanConfig::default()).expect("emit");
    let proof = "theorem thm_deadline_escape_Repair_waiting :";
    for (from, to) in [
        ("s_awake", "public"),
        ("  intro st x", "  exact nothing_of_this_name st x"),
        (proof, "theorem thm_single_token :"),
    ] {
        assert!(bundle.source.contains(from), "{from}");
        let mut broken = bundle.clone();
        broken.source = bundle.source.replace(from, to);
        let r = run_lean(&broken, &cfg);
        assert_eq!(r.status, LeanStatus::ExecutionFailure, "{:?}", r.raw_output);
        assert!(r.diagnostics[0].message.contains("a fault in Conform"));
    }
}

#[test]
fn an_update_that_cannot_be_translated_names_its_action() {
    let refused = |ir: &Ir, action: &str, what: &str| {
        let said = emit(ir, &LeanConfig::default()).expect_err("refused");
        let named = |d: &conform_lean::LeanDiagnostic| {
            d.message.contains(action) && d.message.contains(what)
        };
        assert!(said.iter().any(named), "{said:?}");
    };
    let good = ir(TIMEOUT);
    let ai = (good.actions.iter())
        .position(|a| a.name == "Orders.Reschedule")
        .expect("Reschedule");
    let mut value = good.clone();
    value.actions[ai].time_params.clear();
    refused(&value, "Orders.Reschedule", "lead_time");
    let mut time = good.clone();
    time.actions[ai].time_updates[0].attribute = "nowhere".to_owned();
    refused(&time, "Orders.Reschedule", "nowhere");
    let mut plain = ir(THREE_WAYS);
    let open = (plain.actions.iter_mut())
        .find(|a| a.name == "Desk.Open")
        .expect("Open");
    open.updates[0].attribute = "nowhere".to_owned();
    refused(&plain, "Desk.Open", "nowhere");

    let fixtures = fixtures();
    let of = |p: &&PathBuf| p.ends_with("stuck/plant.proto/waits");
    let files = &fixtures[fixtures.keys().find(of).expect("the plant")];
    let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (&**n, &**t)).collect();
    let (ds, cel) = proto::compile_srcs("model", &files);
    let mut sent = conform_proto::front::analyze(&ds, &cel).ir.expect("ir");
    let place = (sent.actions.iter_mut())
        .find(|a| a.name == "Maker.Place")
        .expect("Place");
    place.emits[0].ids[0].1 = IdSource::Attr {
        arc: 0,
        attribute: "nowhere".to_owned(),
    };
    refused(&sent, "Maker.Place", "nowhere");
}
