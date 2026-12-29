//! The loop: what the model wants done and nobody calls for.
use crate::database::{Connection, Failure};
use crate::say;
use conform_core::time::parse_timestamp;
use conform_engine::{FaultyMessage, Uuid};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The longest wait. Another server on the same database can record a step without waking this one.
pub const WAIT: Duration = Duration::from_secs(1);
const SLOW: Duration = Duration::from_secs(30);

pub fn run(mut connection: Connection, wake: Receiver<()>, recorded: impl Fn()) {
    let mut said = Said::default();
    let round = Arc::new(Mutex::new(None));
    std::thread::spawn({
        let round = Arc::downgrade(&round);
        move || watch(round, SLOW, WAIT, say)
    });
    loop {
        *round.lock().unwrap() = Some(Instant::now());
        recorded();
        // Every kind of work gets its turn, one piece each.
        let received = connection.run(|engine| engine.receive(None));
        let received = said.result("messages", received);
        let fired = connection.run(|engine| {
            let fired = engine.tick(None)?;
            Ok((fired.is_some(), engine.take_skipped()))
        });
        let fired = said.result("deadlines", fired);
        let failed = received.is_none() || fired.is_none();
        let mut done = false;
        if let Some((fired, skipped)) = fired {
            done = fired;
            said.skipped(skipped, !fired).iter().for_each(|l| say(l));
        }
        if let Some(outcome) = received {
            done |= outcome.fired.is_some();
            let news = said.faulty(&outcome.faulty, outcome.fired.is_none());
            news.iter().for_each(|line| say(line));
        }
        let wait = match done {
            true => Duration::ZERO,
            false if failed => WAIT,
            false => {
                let deadline = connection.run(|engine| engine.next_deadline());
                until(said.result("the next deadline", deadline).flatten())
            }
        };
        *round.lock().unwrap() = None;
        if wake.recv_timeout(wait) == Err(RecvTimeoutError::Disconnected) {
            return;
        }
    }
}

fn watch(
    round: Weak<Mutex<Option<Instant>>>,
    slow: Duration,
    every: Duration,
    tell: impl Fn(&str),
) {
    let mut told = false;
    while let Some(round) = round.upgrade() {
        let late = (*round.lock().unwrap()).is_some_and(|began| began.elapsed() > slow);
        drop(round);
        if late && !told {
            tell(&format!(
                "messages and deadlines have waited {} s for the database",
                slow.as_secs()
            ));
        } else if told && !late {
            tell("messages and deadlines: going on");
        }
        told = late;
        std::thread::sleep(every);
    }
}

/// How long to wait for the deadline: never quite nothing, since the clocks here and in Postgres differ.
fn until(deadline: Option<String>) -> Duration {
    let Some(deadline) = deadline.and_then(|d| parse_timestamp(&d)) else {
        return WAIT;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let left = deadline - now.map_or(0, |now| now.as_nanos() as i128);
    let left = Duration::from_nanos(u64::try_from(left).unwrap_or(0));
    left.clamp(Duration::from_millis(10), WAIT)
}

#[derive(Default)]
pub struct Said {
    errors: HashMap<&'static str, String>,
    faulty: HashSet<(Uuid, String, String)>,
    skipped: HashSet<String>,
}

impl Said {
    fn skipped(&mut self, steps: Vec<String>, all: bool) -> Vec<String> {
        let new = steps.iter().filter(|s| !self.skipped.contains(*s));
        let lines = new
            .map(|s| format!("a transition is skipped: {s}"))
            .collect();
        if all {
            self.skipped.clear();
        }
        self.skipped.extend(steps);
        lines
    }

    pub fn result<T>(&mut self, work: &'static str, result: Result<T, Failure>) -> Option<T> {
        match result {
            Ok(value) => {
                if self.errors.remove(work).is_some() {
                    say(&format!("{work}: going on"));
                }
                Some(value)
            }
            Err(e) => {
                let e = e.to_string();
                if self.errors.get(work) != Some(&e) {
                    say(&format!("{work}: {e}"));
                    self.errors.insert(work, e);
                }
                None
            }
        }
    }

    fn faulty(&mut self, messages: &[FaultyMessage], all: bool) -> Vec<String> {
        let key = |m: &FaultyMessage| (m.source, m.message.clone(), m.channel.clone());
        let new = messages.iter().filter(|m| !self.faulty.contains(&key(m)));
        let lines = new.map(|m| {
            format!(
                "the message {} of event {} cannot be taken from {}: {}",
                m.message, m.source, m.channel, m.reason
            )
        });
        let lines = lines.collect();
        if all {
            self.faulty.clear();
        }
        self.faulty.extend(messages.iter().map(key));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_for_the_deadline_but_a_second_at_most() {
        assert_eq!(until(None), WAIT);
        assert_eq!(until(Some("2099-01-01T00:00:00Z".into())), WAIT);
        let past = until(Some("2020-01-01T00:00:00Z".into()));
        assert_eq!(past, Duration::from_millis(10));
    }

    #[test]
    fn a_loop_that_hangs_is_told_once() {
        let ms = Duration::from_millis;
        let round = Arc::new(Mutex::new(Some(Instant::now())));
        let (tell, told) = std::sync::mpsc::channel();
        let watched = Arc::downgrade(&round);
        let tell = move |line: &str| tell.send(line.to_string()).unwrap();
        let watcher = std::thread::spawn(move || watch(watched, ms(50), ms(1), tell));
        assert!(told
            .recv_timeout(WAIT * 10)
            .unwrap()
            .contains("have waited"));
        std::thread::sleep(ms(50));
        assert!(told.try_recv().is_err());
        *round.lock().unwrap() = None;
        assert!(told.recv_timeout(WAIT * 10).unwrap().contains("going on"));
        drop(round);
        watcher.join().unwrap();
    }

    #[test]
    fn a_skipped_step_is_told_once() {
        let mut said = Said::default();
        let one = || vec!["Job a: Start: too large".to_string()];
        assert_eq!(said.skipped(one(), true).len(), 1);
        assert!(said.skipped(one(), true).is_empty());
    }

    #[test]
    fn a_faulty_message_is_told_once() {
        let message = || FaultyMessage {
            source: Uuid::new_v4(),
            message: "todo.TaskFinished".into(),
            channel: "app.proto#0".into(),
            reason: "no id".into(),
        };
        let (one, two) = (message(), message());
        let mut said = Said::default();
        let one = [one];
        assert_eq!(said.faulty(&one, true).len(), 1);
        assert!(said.faulty(&one, true)[..].is_empty());
        let [one] = one;
        assert_eq!(said.faulty(&[one, two], false).len(), 1);
    }
}
