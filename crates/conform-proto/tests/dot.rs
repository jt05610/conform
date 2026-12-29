mod common;

use conform_proto::{
    dot::to_dot,
    front,
    ir::{ArcVariableIr, Ir, ModuleKind},
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

type Attrs = BTreeMap<String, String>;

fn attrs(line: &str) -> Attrs {
    let Some((_, rest)) = line.split_once('[') else {
        return Attrs::new();
    };
    let part = rest.rsplit_once(']').unwrap().0;
    part.split(", ")
        .map(|a| {
            let (k, v) = a.split_once('=').unwrap();
            (k.to_owned(), v.trim_matches('"').to_owned())
        })
        .collect()
}
fn id(s: &str) -> String {
    s.trim().trim_matches('"').to_owned()
}
fn attr<'a>(a: &'a Attrs, k: &str) -> &'a str {
    a.get(k).map_or("", String::as_str)
}

fn action_node(action: usize, variant: usize, count: usize) -> String {
    if count == 1 {
        format!("a{action}")
    } else {
        format!("a{action}_v{variant}")
    }
}

fn variants(action: &conform_proto::ir::ActionIr) -> (Vec<Vec<Option<Option<usize>>>>, bool) {
    let mut choices = vec![vec![None; action.arc_variables.len()]];
    let mut compact = false;
    for (ri, arc) in action.arc_variables.iter().enumerate() {
        if arc.inputs.len() < 2 || arc.max > 1 {
            continue;
        }
        let mut states: Vec<Option<usize>> = arc.inputs.iter().copied().map(Some).collect();
        if arc.min == 0 {
            states.push(None);
        }
        if choices.len().saturating_mul(states.len()) > 64 {
            compact = true;
            choices = vec![vec![None; action.arc_variables.len()]];
            break;
        }
        choices = choices
            .into_iter()
            .flat_map(|prior| {
                states.iter().map(move |state| {
                    let mut choice = prior.clone();
                    choice[ri] = Some(*state);
                    choice
                })
            })
            .collect();
    }
    (choices, compact)
}

fn check(ir: &Ir) {
    let dot = to_dot(ir);
    assert_eq!(dot, to_dot(ir));
    assert!(dot.contains("rankdir=TB"));
    let mut nodes = BTreeMap::new();
    let mut edges = Vec::new();
    let mut cluster = None;
    let mut clusters = BTreeMap::new();
    for line in dot.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("subgraph cluster_") {
            cluster = Some(rest.split_whitespace().next().unwrap().to_owned());
        } else if line == "}" && cluster.is_some() {
            cluster = None;
        } else if line.starts_with("label=") && cluster.is_some() {
            clusters.insert(
                cluster.clone().unwrap(),
                line.trim_start_matches("label=")
                    .trim_end_matches(';')
                    .trim_matches('"')
                    .to_owned(),
            );
        } else if line.starts_with('"') && line.contains(" -> ") {
            let (from, rest) = line.split_once(" -> ").unwrap();
            let to = rest
                .split_once(" [")
                .map_or(rest.trim_end_matches(';'), |(to, _)| to);
            edges.push((id(from), id(to), attrs(line)));
        } else if line.starts_with('"') && line.contains(" [") {
            let (name, _) = line.split_once(" [").unwrap();
            assert!(
                nodes
                    .insert(id(name), (attrs(line), cluster.clone()))
                    .is_none(),
                "duplicate node {line}"
            );
        } else if matches!(
            line,
            "digraph conform {"
                | "rankdir=TB;"
                | "node [fontname=Helvetica];"
                | "style=rounded;"
                | "}"
        ) {
            continue;
        } else {
            panic!("unknown DOT line: {line}");
        }
    }
    let leaves: Vec<_> = ir
        .modules
        .iter()
        .enumerate()
        .filter(|(_, m)| m.kind == ModuleKind::Leaf)
        .collect();
    let clustered = leaves.len() > 1;
    let expected_clusters: BTreeMap<_, _> = if clustered {
        leaves
            .iter()
            .map(|(i, m)| (i.to_string(), m.package.clone()))
            .collect()
    } else {
        BTreeMap::new()
    };
    assert_eq!(clusters, expected_clusters, "{dot}");
    let owner_type = |t| {
        if clustered {
            leaves
                .iter()
                .find(|(_, m)| m.types.contains(&t))
                .map(|(i, _)| i.to_string())
        } else {
            None
        }
    };
    let owner_action = |a| {
        if clustered {
            leaves
                .iter()
                .find(|(_, m)| m.actions.contains(&a))
                .map(|(i, _)| i.to_string())
        } else {
            None
        }
    };
    let mut expected_nodes = 0;
    let mut colors = Vec::new();
    for (t, ty) in ir.types.iter().enumerate() {
        for (s, state) in ty.states.iter().enumerate() {
            if state.place.is_some() {
                assert!(!nodes.contains_key(&format!("p{t}_{s}")), "{dot}");
                continue;
            }
            let (a, c) = &nodes[&format!("p{t}_{s}")];
            assert_eq!(*c, owner_type(t));
            let end = ty.terminal.contains(&s);
            assert_eq!(
                attr(a, "shape"),
                if end { "doublecircle" } else { "circle" }
            );
            assert_eq!(attr(a, "label"), format!("{}\\n{}", ty.name, state.name));
            assert!(!attr(a, "color").is_empty());
            if s == 0 {
                colors.push(attr(a, "color").to_owned());
            } else {
                assert_eq!(attr(a, "color"), colors[t]);
            }
            expected_nodes += 1;
        }
        let created = |v: &ArcVariableIr| v.created && v.ty == t;
        if ir
            .actions
            .iter()
            .any(|a| a.arc_variables.iter().any(created))
        {
            let (a, c) = &nodes[&format!("n{t}")];
            assert_eq!(*c, owner_type(t));
            assert_eq!(attr(a, "shape"), "circle");
            assert_eq!(attr(a, "label"), format!("new\\n{}", ty.name));
            assert_eq!(attr(a, "color"), colors[t]);
            expected_nodes += 1;
        }
    }
    for (i, place) in ir.places.iter().enumerate() {
        let (a, c) = &nodes[&format!("v{i}")];
        let owner = expected_clusters.iter().find(|(_, p)| **p == place.package);
        assert_eq!(c.as_ref(), owner.map(|(cluster, _)| cluster));
        assert_eq!(attr(a, "shape"), "circle");
        let types: Vec<_> = place.types.iter().map(|&t| &*ir.types[t].name).collect();
        let label = format!("{}\\n{}", place.name, types.join(" and "));
        assert_eq!(attr(a, "label"), label);
        expected_nodes += 1;
    }
    for (i, action) in ir.actions.iter().enumerate() {
        let (variants, compact) = variants(action);
        let deadline = ir
            .types
            .iter()
            .flat_map(|t| &t.states)
            .any(|s| s.on_leave_by.contains(&i));
        let mut label = action.activity.clone();
        if deadline {
            label.push_str("\\nat the deadline");
        }
        if action.spontaneous {
            label.push_str("\\nby itself");
        }
        if compact {
            label.push_str("\\nXOR input alternatives summarized");
        }
        if action
            .arc_variables
            .iter()
            .any(|arc| arc.inputs.len() > 1 && arc.max > 1)
        {
            label.push_str("\\nmay mix input states");
        }
        for (vi, _) in variants.iter().enumerate() {
            let (a, c) = &nodes[&action_node(i, vi, variants.len())];
            assert_eq!(*c, owner_action(i));
            assert_eq!(attr(a, "shape"), "box");
            assert_eq!(attr(a, "style"), "filled");
            assert_eq!(attr(a, "label"), label);
            expected_nodes += 1;
        }
    }
    for (i, channel) in ir.channels.iter().enumerate() {
        let (a, c) = &nodes[&format!("m{i}")];
        assert_eq!(*c, None);
        assert_eq!(attr(a, "shape"), "ellipse");
        assert_eq!(attr(a, "style"), "dashed");
        assert_eq!(attr(a, "label"), channel.message);
        expected_nodes += 1;
    }
    assert_eq!(nodes.len(), expected_nodes, "{dot}");
    let mut expected = Vec::new();
    for (i, action) in ir.actions.iter().enumerate() {
        let (variants, _) = variants(action);
        for (vi, choice) in variants.iter().enumerate() {
            let node = action_node(i, vi, variants.len());
            for (ri, arc) in action.arc_variables.iter().enumerate() {
                let count = if (arc.min, arc.max) == (1, 1) {
                    String::new()
                } else if arc.min == arc.max {
                    arc.min.to_string()
                } else {
                    format!("{}..{}", arc.min, arc.max)
                };
                let count = if arc.inputs.len() > 1 && arc.max > 1 {
                    format!("{count} total across input states")
                } else {
                    count
                };
                if arc.created {
                    expected.push((
                        format!("n{}", arc.ty),
                        node.clone(),
                        count.clone(),
                        "".into(),
                        colors[arc.ty].clone(),
                    ));
                }
                let input_states = match choice[ri] {
                    Some(Some(s)) => vec![s],
                    Some(None) => vec![],
                    None => arc.inputs.clone(),
                };
                let alone = |s: &usize| ir.types[arc.ty].states[*s].place.is_none();
                for s in input_states.iter().filter(|s| alone(s)) {
                    expected.push((
                        format!("p{}_{}", arc.ty, s),
                        node.clone(),
                        count.clone(),
                        "".to_owned(),
                        colors[arc.ty].clone(),
                    ));
                    if arc.preserves() {
                        expected.push((
                            node.clone(),
                            format!("p{}_{}", arc.ty, s),
                            count.clone(),
                            "".to_owned(),
                            colors[arc.ty].clone(),
                        ));
                    }
                }
                if let Some(s) = arc
                    .output
                    .filter(|s| ir.types[arc.ty].states[*s].place.is_none())
                {
                    expected.push((
                        node.clone(),
                        format!("p{}_{}", arc.ty, s),
                        count.clone(),
                        "".to_owned(),
                        colors[arc.ty].clone(),
                    ));
                }
            }
        }
    }
    // One arrow for each shared place that a step takes from or puts into, however many objects are in it.
    for (i, action) in ir.actions.iter().enumerate() {
        let (variants, _) = variants(action);
        for (vi, choice) in variants.iter().enumerate() {
            let node = action_node(i, vi, variants.len());
            let mut arrows = BTreeSet::new();
            for (ri, arc) in action.arc_variables.iter().enumerate() {
                let place = |s: &usize| ir.types[arc.ty].states[*s].place;
                let input_states = match choice[ri] {
                    Some(Some(s)) => vec![s],
                    Some(None) => vec![],
                    None => arc.inputs.clone(),
                };
                for p in input_states.iter().filter_map(place) {
                    arrows.insert((format!("v{p}"), node.clone()));
                    if arc.preserves() {
                        arrows.insert((node.clone(), format!("v{p}")));
                    }
                }
                for p in arc.output.iter().filter_map(place) {
                    arrows.insert((node.clone(), format!("v{p}")));
                }
            }
            let plain = |(from, to)| (from, to, String::new(), String::new(), String::new());
            expected.extend(arrows.into_iter().map(plain));
        }
    }
    for (i, c) in ir.channels.iter().enumerate() {
        for (a, action) in ir.actions.iter().enumerate() {
            if action.emits.iter().any(|e| e.message == c.message) {
                let (variants, _) = variants(action);
                for vi in 0..variants.len() {
                    expected.push((
                        action_node(a, vi, variants.len()),
                        format!("m{i}"),
                        "".into(),
                        "dashed".into(),
                        "".into(),
                    ));
                }
            }
        }
        for r in &c.receivers {
            let (variants, _) = variants(&ir.actions[r.to]);
            for vi in 0..variants.len() {
                expected.push((
                    format!("m{i}"),
                    action_node(r.to, vi, variants.len()),
                    if r.late { "after the deadline" } else { "" }.into(),
                    "dashed".into(),
                    "".into(),
                ));
            }
        }
    }
    let mut actual: Vec<_> = edges
        .into_iter()
        .map(|(f, t, a)| {
            (
                f,
                t,
                attr(&a, "label").to_owned(),
                attr(&a, "style").to_owned(),
                attr(&a, "color").to_owned(),
            )
        })
        .collect();
    for (i, action) in ir.actions.iter().enumerate() {
        let receives = ir
            .channels
            .iter()
            .any(|c| c.receivers.iter().any(|r| r.to == i));
        if !action.arc_variables.is_empty() || receives {
            let (variants, _) = variants(action);
            assert!(
                (0..variants.len()).any(|vi| {
                    let node = action_node(i, vi, variants.len());
                    actual.iter().any(|(_, to, _, _, _)| to == &node)
                }),
                "{} has no incoming arrow",
                action.name
            );
        }
    }
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected, "{dot}");
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "proto") {
            out.push(path);
        }
    }
}

fn compile(path: &Path) -> Result<(Ir, String), Box<conform_proto::Analysis>> {
    let file = path.file_name().unwrap().to_str().unwrap();
    let dir = path.parent().unwrap();
    let ds = if dir.ends_with("composition_refs") {
        common::descriptor_set_of(
            dir,
            &["orders.proto", "shipments.proto", "fulfilment.proto"],
        )
    } else {
        common::descriptor_set(dir, file)
    };
    let cel = common::celcheck(&ds, file, None);
    front::compile(&ds, &cel).map(|c| (c.ir, conform_proto::model_hash(&ds, &cel)))
}

#[test]
fn the_drawing_is_the_model() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for krate in [
        "conform-proto",
        "conform-engine",
        "conform-lean",
        "conform-cli",
    ] {
        sources(&root.join(krate).join("tests"), &mut files);
    }
    files.sort();
    let mut checked = BTreeSet::new();
    for path in files {
        let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
        if relative == "conform-proto/tests/guards/references.proto" {
            println!("{relative}: deliberate nonterminal guard fixture, not a draw model");
            continue;
        }
        if [
            "conform-proto/tests/fixtures/t.proto",
            "conform-proto/tests/fixtures/proto/buf/validate/validate.proto",
        ]
        .contains(&relative)
        {
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(
                !text.contains("(conform.method)") && !text.contains("(conform.file)"),
                "{relative} became a model"
            );
            println!("{relative}: protobuf test support, not a model");
            continue;
        }
        if relative == "conform-lean/tests/fixtures/stuck/plant.proto" {
            let dir = path.parent().unwrap();
            let maker = std::fs::read_to_string(dir.join("maker.proto")).unwrap();
            let plant = std::fs::read_to_string(&path).unwrap();
            for worker in [
                "waits.proto",
                "closes.proto",
                "never.proto",
                "expires.proto",
            ] {
                let source = std::fs::read_to_string(dir.join(worker)).unwrap();
                let (ds, cel) = common::compile_srcs(
                    "draw-plant",
                    &[
                        ("maker.proto", &maker),
                        ("worker.proto", &source),
                        ("plant.proto", &plant),
                    ],
                );
                let ir = front::compile(&ds, &cel)
                    .unwrap_or_else(|a| panic!("{relative} with {worker}: {:#?}", a.diagnostics))
                    .ir;
                check(&ir);
                checked.insert(conform_proto::model_hash(&ds, &cel));
                if worker == "expires.proto" {
                    let end = plant.rfind("};").expect("the channel");
                    let deadline = r#"  leave_by: "event.time + duration('24h')"
  on_leave_by: "stuck.worker.v1.Worker.GiveUp""#;
                    let with_deadline = format!("{}{deadline}\n{}", &plant[..end], &plant[end..]);
                    let (ds, cel) = common::compile_srcs(
                        "draw-late",
                        &[
                            ("maker.proto", &maker),
                            ("worker.proto", &source),
                            ("plant.proto", &with_deadline),
                        ],
                    );
                    let ir = front::compile(&ds, &cel)
                        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
                        .ir;
                    assert!(ir
                        .channels
                        .iter()
                        .flat_map(|c| &c.receivers)
                        .any(|r| r.late));
                    check(&ir);
                    checked.insert(conform_proto::model_hash(&ds, &cel));
                }
            }
            continue;
        }
        // Parts that name each other's objects, or a worker of several: drawn with the file that joins them.
        if relative == "conform-lean/tests/fixtures/stuck/maker.proto"
            || relative.contains("/runs/turns_idle/") && !relative.ends_with("shop.proto")
        {
            continue;
        }
        let (ir, hash) =
            compile(&path).unwrap_or_else(|a| panic!("{relative}: {:#?}", a.diagnostics));
        check(&ir);
        checked.insert(hash);
    }
    assert!(
        checked.len() >= 72,
        "only {} distinct models were drawn",
        checked.len()
    );
    println!("drawn {} distinct models", checked.len());
    let files = [
        (
            "orders.proto",
            include_str!("fixtures/composition/orders.proto"),
        ),
        (
            "shipments.proto",
            include_str!("fixtures/composition/shipments.proto"),
        ),
        (
            "billing.proto",
            include_str!("fixtures/composition/billing.proto"),
        ),
        (
            "fulfilment.proto",
            include_str!("fixtures/composition/fulfilment.proto"),
        ),
        (
            "shop.proto",
            include_str!("fixtures/composition/shop.proto"),
        ),
    ];
    let (ds, cel) = common::compile_srcs("shop", &files);
    let mut ir = front::compile(&ds, &cel)
        .unwrap_or_else(|a| panic!("{:?}", a.diagnostics))
        .ir;
    check(&ir);
    let mut no_end = ir.clone();
    for ty in &mut no_end.types {
        ty.terminal.clear();
    }
    no_end.types[0].states[0].name = "new".into();
    no_end.types[1].states[0].name = "end".into();
    check(&no_end);
    ir.channels[0].receivers[0].late = true;
    ir.actions[0].spontaneous = true;
    ir.types[0].states[0].on_leave_by.push(0);
    let two_states = ir.types.iter().position(|t| t.states.len() >= 2).unwrap();
    let arc = &mut ir.actions[0].arc_variables[0];
    arc.ty = two_states;
    arc.created = false;
    arc.inputs = vec![0, 1];
    arc.output = None;
    arc.min = 0;
    arc.max = 3;
    let duplicate = arc.clone();
    let mut exact = duplicate.clone();
    exact.min = 2;
    exact.max = 2;
    let mut optional = duplicate.clone();
    optional.min = 0;
    optional.max = 1;
    ir.actions[0]
        .arc_variables
        .extend([duplicate, exact, optional]);
    check(&ir);
    let dot = to_dot(&ir);
    assert!(!dot.contains("one of"), "{dot}");
    assert!(
        dot.contains("a0_v0") && dot.contains("a0_v1") && dot.contains("a0_v2"),
        "{dot}"
    );
    assert!(dot.contains("0..3 total across input states"), "{dot}");
    assert!(dot.contains("may mix input states"), "{dot}");
}

#[test]
fn names_are_quoted() {
    let mut ir = common::analyze_src(include_str!("fixtures/examples/jobs.proto"))
        .ir
        .unwrap();
    ir.types[0].name = "quote\" and slash\\".into();
    ir.actions[0].activity = "quote\" and slash\\".into();
    assert!(to_dot(&ir).matches("quote\\\" and slash\\\\").count() >= 2);
}
