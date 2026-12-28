use std::collections::BTreeSet;

pub fn declared_twice(source: &str) -> Vec<String> {
    let (mut seen, mut twice) = (BTreeSet::new(), vec![]);
    let mut add = |name: String| {
        if !seen.insert(name.clone()) {
            twice.push(name);
        }
    };
    let ident = |s: &str| -> String {
        let more = |c: &char| c.is_alphanumeric() || "_'.".contains(*c);
        s.trim_start().chars().take_while(more).collect()
    };
    let (mut of, mut case) = (None::<String>, String::new());
    for line in source.lines() {
        let mut rest = line;
        if !line.starts_with(' ') {
            of = None;
            let words = ["private ", "noncomputable "];
            while let Some(r) = words.iter().find_map(|w| rest.strip_prefix(w)) {
                rest = r;
            }
            let Some((kind, r)) = rest.split_once(' ') else {
                continue;
            };
            if !["theorem", "def", "abbrev", "structure", "inductive"].contains(&kind) {
                continue;
            }
            let name = ident(r);
            assert!(!name.is_empty(), "{line}");
            add(name.clone());
            if !["structure", "inductive"].contains(&kind) {
                continue;
            }
            of = Some(name);
            case = String::new();
            rest = r.split_once(" where").map_or("", |(_, r)| r);
        }
        let Some(of) = &of else { continue };
        let rest = rest.trim_start();
        if rest.starts_with('|') {
            for each in rest.split('|').skip(1) {
                case = ident(each);
                add(format!("{of}.{case}"));
                if each.contains(':') {
                    break;
                }
            }
        } else if let Some(field) = rest.strip_prefix('(') {
            add(format!("{of}.{case}.{}", ident(field)));
        } else if !ident(rest).is_empty() && rest[ident(rest).len()..].starts_with(" :") {
            add(format!("{of}.{}", ident(rest)));
        }
    }
    twice
}
