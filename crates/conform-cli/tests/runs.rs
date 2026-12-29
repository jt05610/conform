//! The search of `prove` takes the steps that the engine takes: runs that it found, once more on the engine. A caller's
//! step is called. All others the engine takes itself, and has to choose the same one as the search. The clock is that of
//! a server: every step takes some time. After each step the two are compared, with all that the search tells apart.

#[path = "common/mod.rs"]
mod common;
use common::proto;
use conform_core::contracts::{Operand, TimeKind};
use conform_core::time::{format_duration, format_timestamp};
use conform_engine::{Engine, EngineError, FireOutcome, FireRequest, Model};
use conform_proto::ir::{ActionIr, Ir};
use conform_verify::{object_name, search, search_each, By, SearchLimits, Step, Until, DURATION};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const BEGIN: i64 = 1_600_000_000_000;
/// How long each step takes: less than any duration in the models.
const STEP: i64 = 5;

type State = (usize, usize);

struct Edge {
    from: usize,
    to: usize,
    by: By,
    step: Option<Step>,
    data: BTreeMap<String, Value>,
    early: bool,
    until: Option<Until>,
}

struct Whole {
    objects: Vec<(String, State)>,
    values: Vec<(String, String, Value)>,
    /// The place, the first object, another one and its variable.
    links: BTreeSet<[String; 4]>,
    messages: Vec<(usize, BTreeMap<String, String>)>,
    dues: Vec<(i64, Result<String, usize>)>,
}

struct Graph {
    edges: Vec<Edge>,
    out: HashMap<usize, Vec<usize>>,
    first: HashMap<usize, usize>,
    held: HashMap<usize, Whole>,
}

impl Graph {
    fn of(ir: &Ir, objects: usize) -> Graph {
        let states = |ty: usize| (0..ir.types[ty].states.len()).map(move |s| (ty, s));
        let states = (0..ir.types.len()).flat_map(states);
        // An object of each kind in a place with several objects has a state of its own there.
        let places: HashMap<(String, &str), State> = states
            .map(|(ty, s)| ((ir.place_id(ty, s), ir.types[ty].name.as_str()), (ty, s)))
            .collect();
        let mut g = Graph {
            edges: vec![],
            out: HashMap::new(),
            first: HashMap::new(),
            held: HashMap::new(),
        };
        let limits = SearchLimits {
            objects,
            ..SearchLimits::default()
        };
        search_each(ir, &limits, &mut |f| {
            let n = g.edges.len();
            g.out.entry(f.from).or_default().push(n);
            g.held.entry(f.to).or_insert_with(|| {
                let all = f.after.marking.iter();
                let state = |p: &String, id: &str| {
                    places[&(p.clone(), f.after.objects[id].object_type.as_str())]
                };
                let state = &state;
                let objects =
                    all.flat_map(|(p, ids)| ids.iter().map(move |id| (id.clone(), state(p, id))));
                // The engine keeps a token as links from its first object to each other one.
                let tokens = ir.places.iter().flat_map(|p| {
                    let tokens = f.after.marking.get(&p.name).into_iter();
                    let others = move |t: &[String]| {
                        let first = t[0].clone();
                        let others = t.iter().cloned().zip(p.variables.clone()).skip(1);
                        let others = others.map(move |(id, variable)| {
                            [p.name.clone(), first.clone(), id, variable]
                        });
                        others.collect::<Vec<_>>()
                    };
                    tokens.flat_map(|t| t.tokens()).flat_map(move |t| others(t))
                });
                let values = f.after.objects.iter().flat_map(|(id, o)| {
                    let told = o
                        .attributes
                        .iter()
                        .filter(|(a, _)| f.tells(&o.object_type, a));
                    told.map(|(a, v)| (id.clone(), a.clone(), v.clone()))
                });
                let points = |id: &str, a: &str| {
                    let ty = &f.after.objects[id].object_type;
                    let times = &ir.types[ir.type_index(ty).unwrap()].times;
                    times.iter().any(|t| t.name == a)
                };
                Whole {
                    objects: objects.collect(),
                    values: values.filter(|(id, a, _)| !points(id, a)).collect(),
                    links: tokens.collect(),
                    messages: (f.messages.iter())
                        .map(|m| (m.channel, m.fields.clone()))
                        .collect(),
                    dues: f.dues(),
                }
            });
            g.edges.push(Edge {
                from: f.from,
                to: f.to,
                by: f.by,
                step: f.step.cloned(),
                data: f.data.clone(),
                early: f.early.is_some(),
                until: f.until,
            });
        })
        .unwrap();
        let mut todo = VecDeque::from([0]);
        for speed in [false, true] {
            while let Some(node) = todo.pop_front() {
                for &e in g.out.get(&node).into_iter().flatten() {
                    let edge = &g.edges[e];
                    if edge.to != 0 && edge.early <= speed && !g.first.contains_key(&edge.to) {
                        g.first.insert(edge.to, e);
                        todo.push_back(edge.to);
                    }
                }
            }
            todo.push_back(0);
            todo.extend(g.first.keys().copied());
        }
        g
    }

    fn to(&self, mut node: usize) -> Vec<usize> {
        let mut run = vec![];
        while node != 0 {
            let edge = self.first[&node];
            run.push(edge);
            node = self.edges[edge].from;
        }
        run.reverse();
        run
    }

    fn ways(&self, ir: &Ir) -> BTreeMap<State, Vec<usize>> {
        let mut into: HashMap<usize, Vec<usize>> = HashMap::new();
        for (n, e) in self.edges.iter().enumerate().filter(|(_, e)| !e.early) {
            into.entry(e.to).or_default().push(n);
        }
        let mut next: HashMap<(usize, &str), Option<usize>> = HashMap::new();
        for (node, held) in &self.held {
            let ended = held
                .objects
                .iter()
                .filter(|(_, (ty, s))| ir.types[*ty].terminal.contains(s));
            next.extend(ended.map(|(id, _)| ((*node, id.as_str()), None)));
        }
        let mut todo: VecDeque<(usize, &str)> = next.keys().copied().collect();
        while let Some((node, id)) = todo.pop_front() {
            for &e in into.get(&node).into_iter().flatten() {
                let from = self.edges[e].from;
                let held = self.held.get(&from).map_or(&[][..], |held| &held.objects);
                let there = held.iter().any(|(other, _)| other == id);
                if there && !next.contains_key(&(from, id)) {
                    next.insert((from, id), Some(e));
                    todo.push_back((from, id));
                }
            }
        }
        let mut out = BTreeMap::new();
        let mut nodes: Vec<usize> = self.held.keys().copied().collect();
        nodes.sort();
        for node in nodes {
            for (id, state) in &self.held[&node].objects {
                if out.contains_key(state) || !next.contains_key(&(node, id.as_str())) {
                    continue;
                }
                let (mut run, mut at) = (self.to(node), node);
                while let Some(e) = next[&(at, id.as_str())] {
                    run.push(e);
                    at = self.edges[e].to;
                }
                out.insert(*state, run);
            }
        }
        out
    }

    fn walk(&self, seed: &mut u64) -> Vec<usize> {
        let (mut run, mut node) = (vec![], 0);
        while let Some(out) = self.out.get(&node).filter(|_| run.len() < 12) {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            let e = out[(*seed % out.len() as u64) as usize];
            run.push(e);
            node = self.edges[e].to;
        }
        run
    }
}

struct Replay<'a> {
    ir: &'a Ir,
    engine: Engine,
    client: postgres::Client,
    ids: HashMap<String, String>,
    now: i64,
    own_turn: bool,
    /// How long a caller waits for a while the next time: half as long as the last time, so that it still fits in
    /// between what was a while apart.
    a_while: i64,
    /// The engine found that a deadline step is refused, and tries it again later: the model is not proved.
    put_off: bool,
}

impl Replay<'_> {
    fn id(&self, name: &str) -> String {
        self.ids.get(name).map_or(name, String::as_str).to_owned()
    }

    fn request(&self, action: &ActionIr, edge: &Edge, now: i64) -> FireRequest {
        let step = edge.step.as_ref().unwrap();
        let mut request = Map::new();
        for (field, v) in &edge.data {
            let time = action.time_params.iter().find(|p| p.name == *field);
            let scaled = action
                .params
                .iter()
                .any(|p| p.name == *field && p.scale > 0);
            let v = match (time, v.as_str()) {
                (Some(p), _) => json!(match p.kind {
                    TimeKind::Duration => format_duration(DURATION),
                    TimeKind::Timestamp => format_timestamp(now + DURATION),
                }),
                (None, Some(text)) if scaled => {
                    json!(text.replace('.', "").parse::<i64>().unwrap())
                }
                (None, Some(text)) => json!(self.id(text)),
                _ => v.clone(),
            };
            request.insert(field.clone(), v);
        }
        let (mut bindings, mut create) = (BTreeMap::new(), BTreeMap::new());
        for arc in action.arc_variables.iter() {
            let names = step.objects.get(&arc.name).into_iter().flatten();
            let ids: Vec<String> = names.map(|name| self.id(name)).collect();
            if arc.created && arc.supplied_by.is_none() {
                create.insert(arc.name.clone(), ids.len() as u32);
                continue;
            }
            match (arc.max, ids.first()) {
                (1, Some(id)) => request.insert(arc.field.clone(), json!(id)),
                (1, None) => request.remove(&arc.field),
                _ => request.insert(arc.field.clone(), json!(ids)),
            };
            if !arc.created {
                bindings.insert(arc.name.clone(), ids);
            }
        }
        FireRequest {
            uuid: uuid::Uuid::new_v4(),
            transition: action.activity.clone(),
            bindings,
            create,
            request: request.into(),
            occurred_at: Some(format_timestamp(now)),
        }
    }

    fn action(&mut self, done: &FireOutcome) -> String {
        let event = "SELECT type FROM event WHERE id = $1";
        let event = self.client.query_one(event, &[&done.event_id]).unwrap();
        let activity: String = event.get(0);
        let action = self.ir.actions.iter().find(|a| a.activity == activity);
        action.unwrap().name.clone()
    }

    fn receive(&mut self, now: i64) -> Option<FireOutcome> {
        let taken = self.engine.receive(Some(&format_timestamp(now))).unwrap();
        assert!(taken.faulty.is_empty(), "{:?}", taken.faulty);
        taken.fired
    }

    fn tick(&mut self, now: i64) -> Option<FireOutcome> {
        loop {
            match self.engine.tick(Some(&format_timestamp(now))) {
                Err(EngineError::NotAsProved(_)) => self.put_off = true,
                done => return done.unwrap().map(|t| t.outcome),
            }
        }
    }

    fn dues(&mut self) -> Vec<(i64, Result<String, usize>)> {
        let ms = "(extract(epoch FROM due_at) * 1000)::bigint";
        let timers = format!(
            "SELECT {ms}, external_id FROM timers t JOIN object o ON o.id = t.object_id
             ORDER BY due_at, t.object_id"
        );
        let timers = self.client.query(&timers, &[]).unwrap();
        let mut all: Vec<_> = timers.iter().map(|r| (r.get(0), Ok(r.get(1)))).collect();
        let inbox = format!("SELECT {ms} FROM incoming ORDER BY event_id, id");
        let inbox = self.client.query(&inbox, &[]).unwrap();
        for (i, row) in inbox.iter().enumerate() {
            let due: Option<i64> = row.get(0);
            all.extend(due.filter(|due| *due > self.now).map(|due| (due, Err(i))));
        }
        all.sort_by_key(|d| d.0);
        all
    }

    /// The step of `edge`, by the engine. `false` if a deadline is over before the step is done, or if it is not its turn:
    /// then no run can count on it.
    fn take(&mut self, graph: &Graph, edge: &Edge) -> Result<bool, String> {
        let mut now = self.now + STEP;
        let next = self
            .dues()
            .into_iter()
            .map(|d| d.0)
            .find(|due| *due > self.now);
        if edge.by != By::Wait && next.is_some_and(|next| next <= now) {
            return match edge.early {
                true => Ok(false),
                false => Err("it has no time before the next deadline".to_owned()),
            };
        }
        // Meanwhile the server goes through its round and passes a turn with nothing to do.
        let to = |by: By| {
            graph.out[&edge.from]
                .iter()
                .any(|e| graph.edges[*e].by == by)
        };
        if matches!(edge.by, By::Wait | By::Call) && !to(By::Tick) {
            let mut still = self.tick(self.now);
            if still.is_none() && !to(By::Receive) {
                still = self.receive(self.now);
            }
            if let Some(done) = still {
                return Err(format!("the engine still takes {}", self.action(&done)));
            }
            self.own_turn = false;
        }
        let done = match edge.by {
            By::Wait => {
                let dues = self.dues();
                let due = |which: usize| dues[which].0;
                let a_while = self.a_while;
                now = match edge.until.unwrap() {
                    Until::Due(which) => due(which).max(self.now),
                    Until::Before(which, ms) => due(which) - ms - a_while,
                    Until::After(which, ms) => due(which) - ms + a_while,
                    Until::Guard { delay, at_equality } => {
                        self.now + (delay - if at_equality { STEP } else { 0 }).max(0)
                    }
                };
                if !matches!(edge.until, Some(Until::Due(_))) {
                    self.a_while /= 2;
                }
                if now < self.now {
                    return Err("the time to wait for is over".to_owned());
                }
                if next.is_some_and(|next| next < now) && !self.put_off {
                    return Err(format!("the next deadline of the engine is {next:?}"));
                }
                None
            }
            By::Call => {
                let step = edge.step.as_ref().unwrap();
                let action = self.ir.actions.iter().find(|a| a.name == step.action);
                let request = self.request(action.unwrap(), edge, now);
                let done = self.engine.fire(&request);
                Some(done.map_err(|e| format!("the engine refuses it: {e}"))?)
            }
            By::Receive | By::Tick => {
                let mut done = None;
                for _ in 0..2 {
                    let own = self.own_turn;
                    self.own_turn = !own;
                    done = if own {
                        self.tick(now)
                    } else {
                        self.receive(now)
                    };
                    if done.is_some() {
                        break;
                    }
                }
                let done = done.ok_or("the engine has nothing to do")?;
                let by = if self.own_turn { By::Receive } else { By::Tick };
                if by != edge.by {
                    return match edge.early {
                        true => Ok(false),
                        false => Err(format!("it is the turn of {}", self.action(&done))),
                    };
                }
                Some(done)
            }
        };
        self.now = now;
        if let (Some(done), Some(step)) = (done, &edge.step) {
            let action = self.action(&done);
            if action != step.action {
                return Err(format!("the engine takes {action}"));
            }
            for (arc, ids) in &done.created {
                let names = step.objects.get(arc).map_or(&[][..], |names| names);
                if names.len() != ids.len() {
                    return Err(format!("the engine makes {} objects for {arc}", ids.len()));
                }
                self.ids
                    .extend(names.iter().cloned().zip(ids.iter().cloned()));
            }
        }
        self.same(&graph.held[&edge.to]).map(|()| true)
    }

    fn same(&mut self, should: &Whole) -> Result<(), String> {
        let differs = |what: &str, has: String, should: String| match has == should {
            true => Ok(()),
            false => Err(format!("the engine has the {what} {has} and not {should}")),
        };
        // The engine writes numbers as such, and the checker as texts.
        let text = |v: &Value| v.as_str().map_or(v.to_string(), str::to_owned);
        let rows = "SELECT type, id, state, attributes FROM object_current";
        let rows = self.client.query(rows, &[]).unwrap();
        let has: BTreeSet<[String; 3]> = rows
            .iter()
            .map(|r| [r.get(0), r.get(1), r.get(2)])
            .collect();
        let objects = should.objects.iter().map(|(id, (ty, s))| {
            let ty = &self.ir.types[*ty];
            let state = ty.states[*s].name.clone();
            [ty.name.clone(), self.id(object_name(id)), state]
        });
        let objects: BTreeSet<_> = objects.collect();
        differs("objects", format!("{has:?}"), format!("{objects:?}"))?;
        for (id, attribute, value) in &should.values {
            let (ty, name) = id.split_once('/').unwrap();
            let name = self.id(name);
            let row = rows.iter().find(|r| {
                let (of, id): (String, String) = (r.get(0), r.get(1));
                of == ty && id == name
            });
            let has: Value = row.unwrap().get(3);
            let what = format!("{attribute} of {name}");
            differs(&what, text(&has[attribute]), self.id(&text(value)))?;
        }
        let rows = "SELECT * FROM relation_current";
        let rows = self.client.query(rows, &[]).unwrap();
        let has: BTreeSet<[String; 4]> = rows
            .iter()
            .map(|r| ["qualifier", "source_id", "target_id", "edge_qualifier"].map(|c| r.get(c)))
            .collect();
        let links = should.links.iter().map(|[place, first, other, variable]| {
            let [first, other] = [first, other].map(|id| self.id(object_name(id)));
            [place.clone(), first, other, variable.clone()]
        });
        let links: BTreeSet<_> = links.collect();
        differs("links", format!("{has:?}"), format!("{links:?}"))?;
        let rows = "SELECT message, channel, payload FROM incoming ORDER BY event_id, id";
        let rows = self.client.query(rows, &[]).unwrap();
        let has = rows.iter().map(|r| {
            let payload: Map<String, Value> = serde_json::from_value(r.get(2)).unwrap();
            let fields = payload.iter().map(|(f, v)| (f.clone(), text(v)));
            (r.get(0), r.get(1), fields.collect())
        });
        let has: Vec<(String, String, BTreeMap<String, String>)> = has.collect();
        let messages = should.messages.iter().enumerate().map(|(i, (c, fields))| {
            let c = &self.ir.channels[*c];
            // The engine keeps the fields that no receiver reads too.
            let mut payload = has.get(i).map_or(BTreeMap::new(), |m| m.2.clone());
            payload.extend(fields.iter().map(|(f, v)| (f.clone(), self.id(v))));
            (c.message.clone(), c.name(self.ir), payload)
        });
        let messages: Vec<_> = messages.collect();
        differs("messages", format!("{has:?}"), format!("{messages:?}"))?;
        if self.put_off {
            return Ok(());
        }
        let grouped = |dues: Vec<(i64, Result<String, usize>)>| {
            let mut groups: BTreeMap<i64, BTreeSet<_>> = BTreeMap::new();
            for (due, whose) in dues {
                groups.entry(due).or_default().insert(whose);
            }
            groups.into_values().collect::<Vec<_>>()
        };
        let named = |(due, whose): &(i64, Result<String, usize>)| {
            let whose = whose.as_ref().map(|id| self.id(object_name(id)));
            (*due, whose.map_err(|i| *i))
        };
        let dues = grouped(should.dues.iter().map(named).collect());
        let has = grouped(self.dues());
        differs("deadlines", format!("{has:?}"), format!("{dues:?}"))
    }
}

fn shortest(ir: &Ir) -> i64 {
    let deadlines = ir.types.iter().flat_map(|t| &t.states);
    let deadlines = deadlines.filter_map(|s| s.leave_by.as_ref());
    let updates = ir.actions.iter().flat_map(|a| &a.time_updates);
    let terms = deadlines
        .chain(updates.map(|u| &u.value))
        .flat_map(|e| &e.terms);
    let constants = terms.filter_map(|t| match &t.operand {
        Operand::Const { value } => Some(value.parse::<i64>().unwrap().abs()),
        _ => None,
    });
    let messages = ir.channels.iter().filter_map(|c| c.leave_after_ms);
    let all = constants.chain(messages).filter(|ms| *ms > 0);
    all.fold(DURATION, i64::min)
}

fn models() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let of = |name: &str| crates.join(name).join("tests/fixtures");
    let mut folders = [
        "conform-cli",
        "conform-engine",
        "conform-lean",
        "conform-proto",
    ]
    .map(of)
    .to_vec();
    let mut models = vec![];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "proto") {
                let text = std::fs::read_to_string(&path).unwrap();
                let words = ["(conform.file).channel", "spontaneous: true", "on_leave_by"];
                let options = path.ends_with("conform/options.proto");
                // Two parts that name each other's objects are read with the file that joins them.
                let part = folder.ends_with("turns_idle") && !path.ends_with("shop.proto");
                if !options && !part && words.iter().any(|w| text.contains(w))
                    || folder.ends_with("fixtures/runs")
                {
                    models.push(path);
                }
            }
        }
    }
    models.sort();
    models
}

fn compiled(path: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (folder, file) = (path.parent().unwrap(), path.file_name().unwrap());
    let file = file.to_str().unwrap();
    let compile = |folder: &Path| {
        let descriptors = proto::descriptor_set(folder, file);
        let cel = proto::celcheck(&descriptors, file, None);
        (descriptors, cel)
    };
    if file != "plant.proto" {
        return vec![compile(folder)];
    }
    let with = |worker: &str| {
        let dir = common::temp("plant");
        for (from, to) in [
            (file, file),
            ("maker.proto", "maker.proto"),
            (worker, "worker.proto"),
        ] {
            std::fs::copy(folder.join(from), dir.0.join(to)).unwrap();
        }
        compile(&dir.0)
    };
    ["waits.proto", "closes.proto", "never.proto"]
        .map(with)
        .to_vec()
}

fn connect(dsn: &str) -> postgres::Client {
    postgres::Client::connect(dsn, postgres::NoTls).unwrap()
}

fn database() -> String {
    let dsn = std::env::var("CONFORM_ENGINE_PG_DSN").expect("the test's own Postgres");
    let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
    let create = format!("CREATE SCHEMA {schema}");
    connect(&dsn).batch_execute(&create).unwrap();
    format!("{dsn}?options=-c%20search_path%3D{schema}")
}

fn compare(path: &Path, descriptors: &[u8], cel: &[u8]) -> (Vec<String>, BTreeMap<String, usize>) {
    let (mut wrong, mut by) = (vec![], BTreeMap::new());
    let load = || Model::load_unverified(descriptors, cel).unwrap();
    let compiled = conform_proto::front::compile(descriptors, cel);
    let ir = compiled
        .unwrap_or_else(|a| panic!("{:#?}", a.diagnostics))
        .ir;
    let found = search(&ir, &SearchLimits::default()).unwrap();
    let mut open = found.seen.ways.clone();
    for objects in 1..=found.objects.max(found.objects_for_ways) {
        let graph = Graph::of(&ir, objects);
        let mut runs = BTreeSet::new();
        for (state, run) in graph.ways(&ir) {
            if open.remove(&state) {
                runs.insert(run);
            }
        }
        if objects == found.objects {
            let mut seed = 6;
            runs.extend((0..12).map(|_| graph.walk(&mut seed)));
        }
        for run in runs {
            let dsn = database();
            let mut engine = Engine::connect_unverified(&dsn, load()).unwrap();
            engine.migrate().unwrap();
            let mut replay = Replay {
                ir: &ir,
                engine,
                client: connect(&dsn),
                ids: HashMap::new(),
                now: BEGIN,
                own_turn: false,
                a_while: shortest(&ir) / 4,
                put_off: false,
            };
            let mut told = String::new();
            for e in run {
                let edge = &graph.edges[e];
                let step = edge.step.as_ref();
                let step = step.map(|s| format!("{} {:?}", s.action, s.objects));
                told += &format!("\n  {:?} {}", edge.by, step.unwrap_or_default());
                *by.entry(format!("{:?}", edge.by)).or_insert(0) += 1;
                match replay.take(&graph, edge) {
                    Ok(true) => {}
                    Ok(false) => {
                        *by.entry("early".to_owned()).or_insert(0) += 1;
                        break;
                    }
                    Err(why) => {
                        wrong.push(format!("{}: {why}{told}", path.display()));
                        break;
                    }
                }
            }
        }
        if open.is_empty() && objects >= found.objects {
            break;
        }
    }
    assert!(open.is_empty(), "{path:?}: no run for {open:?}");
    (wrong, by)
}

#[test]
fn the_engine_takes_the_steps_of_the_search() {
    let models = models().into_iter();
    let models = models.flat_map(|p| compiled(&p).into_iter().map(move |m| (p.clone(), m)));
    let models = Mutex::new(models.collect::<Vec<_>>());
    let work = || {
        let mut out = vec![];
        loop {
            let next = models.lock().unwrap().pop();
            let Some((path, (descriptors, cel))) = next else {
                return out;
            };
            out.push(compare(&path, &descriptors, &cel));
        }
    };
    let done: Vec<_> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..8).map(|_| s.spawn(work)).collect();
        (threads.into_iter())
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    let mut by = BTreeMap::new();
    for (kind, n) in done.iter().flat_map(|(_, by)| by) {
        *by.entry(kind.as_str()).or_insert(0) += n;
    }
    let wrong: Vec<&str> = done
        .iter()
        .flat_map(|(w, _)| w)
        .map(String::as_str)
        .collect();
    assert!(
        wrong.is_empty(),
        "{} runs:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    println!("steps: {by:?}");
    assert_eq!(by.len(), 5, "{by:?}");
}
