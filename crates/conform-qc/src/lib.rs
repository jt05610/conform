//! Two laws of the repository, checked on parsed source: the log is never edited (Law 1) and no unverified model runs
//! (Law 4).
use sqlparser::{
    ast::{self, Visit as SqlVisit, Visitor},
    dialect::PostgreSqlDialect,
    parser::Parser,
};
use std::{
    fs,
    ops::ControlFlow,
    path::{Path, PathBuf},
};
use syn::{
    visit::{self, Visit},
    Attribute, Item, LitStr,
};

const IMMUTABLE: &[&str] = &[
    "event",
    "object",
    "event_object",
    "object_change",
    "object_value",
    "object_object",
    "event_emitted",
    "received",
    "expired",
    "model",
];
const GATES: &[&str] = &[
    "crates/conform-engine/src/lib.rs",
    "crates/conform-engine/src/model.rs",
    "crates/conform-engine/src/migrate.rs",
];

fn files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, extension, out);
            } else if path.extension().is_some_and(|x| x == extension) {
                out.push(path);
            }
        }
    }
}
fn src_files(root: &Path, top: &str) -> Vec<PathBuf> {
    let mut result = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join(top)) {
        for e in entries.flatten() {
            files(&e.path().join("src"), "rs", &mut result);
        }
    }
    result.sort();
    result
}
fn test_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test")
    })
}
fn attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        _ => &[],
    }
}
#[derive(Default)]
struct RustScan {
    strings: Vec<String>,
    paths: Vec<String>,
    test_modules: Vec<String>,
}
impl<'ast> Visit<'ast> for RustScan {
    fn visit_item(&mut self, item: &'ast Item) {
        if test_attr(attrs(item)) {
            if let Item::Mod(m) = item {
                if m.content.is_none() {
                    self.test_modules.push(m.ident.to_string());
                }
            }
            return;
        }
        visit::visit_item(self, item);
    }
    fn visit_lit_str(&mut self, s: &'ast LitStr) {
        self.strings.push(s.value());
    }
    fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
        self.paths
            .extend(p.path.segments.iter().map(|s| s.ident.to_string()));
        visit::visit_expr_path(self, p);
    }
    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.paths.push(m.method.to_string());
        visit::visit_expr_method_call(self, m);
    }
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        fn tokens(scan: &mut RustScan, stream: proc_macro2::TokenStream) {
            for token in stream {
                match token {
                    proc_macro2::TokenTree::Group(g) => tokens(scan, g.stream()),
                    proc_macro2::TokenTree::Literal(l) => {
                        if let Ok(s) = syn::parse_str::<LitStr>(&l.to_string()) {
                            scan.strings.push(s.value());
                        }
                    }
                    _ => {}
                }
            }
        }
        tokens(self, m.tokens.clone());
    }
}
fn parse(path: &Path, errors: &mut Vec<String>) -> Option<RustScan> {
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            errors.push(format!("{}: {e}", path.display()));
            return None;
        }
    };
    match syn::parse_file(&source) {
        Ok(tree) => {
            let mut scan = RustScan::default();
            scan.visit_file(&tree);
            Some(scan)
        }
        Err(e) => {
            errors.push(format!("{}: {e}", path.display()));
            None
        }
    }
}
fn name(n: &ast::ObjectName) -> String {
    n.0.last()
        .map(|i| i.value.to_lowercase())
        .unwrap_or_default()
}
fn factor(f: &ast::TableFactor) -> Option<String> {
    if let ast::TableFactor::Table { name: n, .. } = f {
        Some(name(n))
    } else {
        None
    }
}
#[derive(Default)]
struct SqlScan {
    mutations: Vec<String>,
}
impl Visitor for SqlScan {
    type Break = ();
    fn pre_visit_statement(&mut self, s: &ast::Statement) -> ControlFlow<()> {
        match s {
            ast::Statement::Update { table, .. } => {
                if let Some(n) = factor(&table.relation) {
                    self.mutations.push(n);
                }
            }
            ast::Statement::Delete(d) => {
                let (ast::FromTable::WithFromKeyword(t) | ast::FromTable::WithoutKeyword(t)) =
                    &d.from;
                for x in t {
                    if let Some(n) = factor(&x.relation) {
                        self.mutations.push(n);
                    }
                }
            }
            ast::Statement::Insert(i) => {
                if matches!(
                    &i.on,
                    Some(ast::OnInsert::OnConflict(ast::OnConflict {
                        action: ast::OnConflictAction::DoUpdate(_),
                        ..
                    }))
                ) {
                    self.mutations.push(name(&i.table_name));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}
fn sql(s: &str) -> Option<SqlScan> {
    let statements = Parser::parse_sql(&PostgreSqlDialect {}, s).ok()?;
    let mut scan = SqlScan::default();
    let _ = statements.visit(&mut scan);
    Some(scan)
}
pub fn check(root: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    let paths = src_files(root, "crates");
    let mut scans = Vec::new();
    let mut excluded = Vec::new();
    for path in paths {
        if let Some(scan) = parse(&path, &mut errors) {
            let parent = path.parent().unwrap();
            let dir = if matches!(
                path.file_stem().and_then(|s| s.to_str()),
                Some("lib" | "main" | "mod")
            ) {
                parent.to_path_buf()
            } else {
                parent.join(path.file_stem().unwrap())
            };
            for m in &scan.test_modules {
                excluded.push(dir.join(format!("{m}.rs")));
                excluded.push(dir.join(m));
            }
            scans.push((path, scan));
        }
    }
    for (path, scan) in scans {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if excluded.iter().any(|p| path == *p || path.starts_with(p)) {
            continue;
        }
        if !GATES.contains(&rel.as_str()) {
            for p in &scan.paths {
                if ["connect_unverified", "load_unverified"].contains(&p.as_str()) {
                    errors.push(format!("Law 4: {rel}: {p}"));
                }
            }
        }
        let emitter = rel.starts_with("crates/conform-lean/src/");
        for s in &scan.strings {
            if emitter {
                for word in s.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    if ["sorry", "admit"].contains(&word) {
                        errors.push(format!("Law 4: {rel}: {word}"));
                    }
                }
            }
            if let Some(q) = sql(s) {
                if rel.starts_with("crates/") && rel != "crates/conform-engine/src/schema.rs" {
                    for t in q.mutations {
                        if IMMUTABLE.contains(&t.as_str()) {
                            errors.push(format!("Law 1: {rel}: {t}"));
                        }
                    }
                }
            }
        }
    }
    errors
}
