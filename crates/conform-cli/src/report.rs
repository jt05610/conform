//! What a command says: one [`Report`], printed as text or as JSON.

use conform_verify::{Broken, Search, Step};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Proved = 0,
    NotProved = 1,
    CouldNotRun = 2,
}

#[derive(Debug, Serialize)]
pub struct Unproved {
    pub rule: String,
    pub at: Vec<String>,
    pub note: String,
}

/// What the check of the ways to an end covers, but for the states in `uncovered`. docs/ASSURANCE.md and
/// docs/model.md say the same.
pub fn checked(search: &Search, uncovered: &[String]) -> String {
    let most = search.objects.max(search.objects_for_ways);
    let mut s = format!(
        "from every state that an object got to, some run brings one and the same object to an end, \
         without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to {} of each type. This shows that it can happen, not that it can for each object: \
         guards and values, counts, which object a message names, and deadlines can still stop another one.",
        count(most, "object")
    );
    if !uncovered.is_empty() {
        let _ = write!(
            s,
            " Not covered, since no object got there: {}.",
            uncovered.join(", ")
        );
    }
    s
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub status: Status,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_hash: Option<String>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<Search>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<String>,
    pub proved: Vec<String>,
    /// Fields that are the number of some objects, for any number of them.
    pub counts: Vec<String>,
    /// The steps that make new objects, by kind.
    pub creates: BTreeMap<String, Vec<String>>,
    pub not_proved: Vec<Unproved>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrote: Option<String>,
}

impl Report {
    pub fn new(model: &Path) -> Report {
        Report {
            status: Status::NotProved,
            model: model.display().to_string(),
            model_hash: None,
            errors: vec![],
            warnings: vec![],
            search: None,
            checked: None,
            proved: vec![],
            counts: vec![],
            creates: BTreeMap::new(),
            not_proved: vec![],
            wrote: None,
        }
    }

    pub fn print(&self, json: bool) {
        if json {
            println!("{}", serde_json::to_string_pretty(self).expect("json"));
            return;
        }
        for w in &self.warnings {
            match w.contains("warning") {
                true => eprintln!("{w}"),
                false => eprintln!("warning: {w}"),
            }
        }
        print!("{}", self.text());
        let own = self.status == Status::CouldNotRun;
        for e in &self.errors {
            match own {
                true => eprintln!("error: {e}"),
                false => eprintln!("{e}"),
            }
        }
    }

    fn text(&self) -> String {
        let mut s = String::new();
        let answer = match self.status {
            Status::Proved => "is proved",
            Status::NotProved => "is not proved",
            Status::CouldNotRun => "was not proved",
        };
        let _ = writeln!(s, "{} {answer}.", self.model);
        if let Some(search) = &self.search {
            let _ = writeln!(s, "\n{}", searched(search));
            if let Some(broken) = &search.broken {
                s += &run(broken);
            }
        }
        if let Some(checked) = &self.checked {
            let _ = writeln!(s, "\nChecked: {checked}");
        }
        if !self.not_proved.is_empty() {
            s += "\nNot proved:\n";
        }
        for u in &self.not_proved {
            let _ = writeln!(s, "  {}", u.rule);
            for at in &u.at {
                let _ = writeln!(s, "    at {at}");
            }
            let _ = writeln!(s, "    {}", u.note);
        }
        if !self.proved.is_empty() {
            s += "\nProved, for any number of objects:\n";
        }
        for rule in &self.proved {
            let _ = writeln!(s, "  {rule}");
        }
        if !self.counts.is_empty() {
            s += "\nCounts, for any number of objects, until the owner is at an end:\n";
        }
        for count in &self.counts {
            let _ = writeln!(s, "  {count}");
        }
        if self.status == Status::Proved && !self.creates.is_empty() {
            s += "\nNew objects come from:\n";
            for (kind, steps) in &self.creates {
                let _ = writeln!(s, "  {kind}: {}", steps.join(", "));
            }
        }
        if let Some(folder) = &self.wrote {
            let _ = writeln!(s, "\nWrote {folder}");
        }
        s
    }
}

fn count(n: usize, what: &str) -> String {
    match n {
        1 => format!("1 {what}"),
        _ => format!("{n} {what}s"),
    }
}

pub fn bounds(search: &Search) -> String {
    let mut s = format!("up to {} of each type", count(search.objects, "object"));
    if let Some(n) = search.messages {
        let _ = write!(
            s,
            ", up to {} in flight in each channel",
            count(n, "message")
        );
    }
    if !search.numbers.is_empty() {
        let _ = write!(s, ", the numbers {}", search.numbers.join(", "));
    }
    s
}

fn searched(search: &Search) -> String {
    let (states, bounds) = (count(search.states, "state"), bounds(search));
    if search.broken.is_some() {
        "Found a way to break a rule.".to_owned()
    } else if search.complete {
        format!("Analyzed runs of the net ({bounds}): {states}.")
    } else {
        format!("Analyzed runs of the net ({bounds}): {states}, and hit a limit on some checks.")
    }
}

fn run(broken: &Broken) -> String {
    let way = if broken.shortest {
        "The shortest way there"
    } else {
        "The way there"
    };
    let mut s = format!("\n  {}\n\n{way}:\n", broken.rule);
    let calls: Vec<String> = broken.steps.iter().map(call).collect();
    let width = calls.iter().map(|c| c.chars().count()).max().unwrap_or(0);
    for (i, (step, call)) in broken.steps.iter().zip(&calls).enumerate() {
        let states: Vec<String> = step
            .states
            .iter()
            .map(|(object, state)| format!("{object} is {state}"))
            .collect();
        let line = format!("{:>3}. {call:width$}   {}", i + 1, states.join(", "));
        let _ = writeln!(s, "{}", line.trim_end());
    }
    s
}

fn call(step: &Step) -> String {
    let objects = step.objects.iter().map(|(arc, names)| match &names[..] {
        [one] => format!("{arc}: {one}"),
        many => format!("{arc}: [{}]", many.join(", ")),
    });
    let values = step.values.iter().map(|(field, value)| match value {
        Value::String(text) => format!("{field}: {text}"),
        other => format!("{field}: {other}"),
    });
    let with: Vec<String> = objects.chain(values).collect();
    let from = step.message.as_ref().map(|m| format!(" on {m}"));
    format!(
        "{}({}){}",
        step.action,
        with.join(", "),
        from.unwrap_or_default()
    )
}
