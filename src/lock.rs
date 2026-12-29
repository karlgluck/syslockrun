//! Taking named resources, alone or shared, through operating-system file locks.
//!
//! Each resource has two empty files in the store folder: its lock, and its gate. The lock
//! says who has the resource. The gate is held by a job that is waiting to have the
//! resource alone, so that new sharers wait behind it instead of starving it.

use crate::config::Limits;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// How long a waiting job sleeps between attempts.
const RETRY: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Alone,
    Share,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Alone => "alone",
            Mode::Share => "share",
        })
    }
}

/// One resource a job asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Want {
    pub name: String,
    pub mode: Mode,
}

impl fmt::Display for Want {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.name, self.mode)
    }
}

/// Checks a resource name and folds it to lower case.
pub fn normalize_name(raw: &str) -> Result<String, String> {
    let name = raw.to_ascii_lowercase();
    let ok_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    let starts_ok = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    if !starts_ok || name.len() > 64 || !name.chars().all(ok_char) {
        return Err(format!(
            "'{raw}' is not a usable resource name: use 1 to 64 of a-z, 0-9, '.', '_' and '-', \
             starting with a letter or digit"
        ));
    }
    Ok(name)
}

/// Sorts the wants by name and refuses a name asked for twice.
pub fn normalize_wants(mut wants: Vec<Want>) -> Result<Vec<Want>, String> {
    wants.sort_by(|a, b| a.name.cmp(&b.name));
    for pair in wants.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(format!("'{}' is asked for more than once", pair[0].name));
        }
    }
    Ok(wants)
}

/// The folder that holds every resource's files.
pub struct Store {
    dir: PathBuf,
    /// How many may share each limited resource at once.
    limits: Limits,
}

impl Store {
    pub fn open(dir: &Path, limits: Limits) -> io::Result<Store> {
        fs::create_dir_all(dir.join("locks"))?;
        fs::create_dir_all(dir.join("gates"))?;
        fs::create_dir_all(dir.join("slots"))?;
        Ok(Store {
            dir: dir.to_path_buf(),
            limits,
        })
    }

    /// Takes one of a limited resource's slots, if one is free.
    fn free_slot(&self, name: &str, limit: u32) -> io::Result<Option<File>> {
        for number in 0..limit {
            let slot = self.file("slots", &format!("{name}.{number}"))?;
            if try_file(&slot, Mode::Alone)? {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    fn file(&self, kind: &str, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(kind).join(name))
    }
}

/// The resources a job holds. Dropping it frees them.
#[derive(Debug)]
pub struct Held {
    _files: Vec<File>,
}

/// One job's attempt to take its resources, kept between tries so that it keeps its place
/// at the gates.
pub struct Taker<'a> {
    store: &'a Store,
    wants: Vec<Want>,
    /// Gates held for the resources wanted alone, in the order of `wants`.
    gates: Vec<File>,
}

fn try_file(file: &File, mode: Mode) -> io::Result<bool> {
    let tried = match mode {
        Mode::Alone => file.try_lock(),
        Mode::Share => file.try_lock_shared(),
    };
    match tried {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl<'a> Taker<'a> {
    /// `wants` must come from [`normalize_wants`].
    pub fn new(store: &'a Store, wants: Vec<Want>) -> Taker<'a> {
        Taker {
            store,
            wants,
            gates: Vec::new(),
        }
    }

    /// Tries once to take everything. On `Err(want)`, nothing is held except this job's
    /// place at the gates, and `want` is the resource that stopped it.
    pub fn try_take(&mut self) -> io::Result<Result<Held, Want>> {
        // Take a place at the gate of each resource wanted alone, in name order.
        let alone: Vec<&Want> = self
            .wants
            .iter()
            .filter(|w| w.mode == Mode::Alone)
            .collect();
        while self.gates.len() < alone.len() {
            let want = alone[self.gates.len()];
            let gate = self.store.file("gates", &want.name)?;
            if !try_file(&gate, Mode::Alone)? {
                return Ok(Err(want.clone()));
            }
            self.gates.push(gate);
        }

        let mut files = Vec::with_capacity(self.wants.len());
        for want in &self.wants {
            let lock = self.store.file("locks", &want.name)?;
            let got = match want.mode {
                Mode::Alone => try_file(&lock, Mode::Alone)?,
                Mode::Share => {
                    // A sharer passes the gate only while nobody is waiting to be alone.
                    let gate = self.store.file("gates", &want.name)?;
                    let mut got = try_file(&gate, Mode::Share)? && try_file(&lock, Mode::Share)?;
                    if got && let Some(limit) = self.store.limits.get(&want.name) {
                        // A limited resource is shared by at most as many as it has slots.
                        match self.store.free_slot(&want.name, *limit)? {
                            Some(slot) => files.push(slot),
                            None => got = false,
                        }
                    }
                    got
                }
            };
            if !got {
                // Dropping `files` frees what this attempt took.
                return Ok(Err(want.clone()));
            }
            files.push(lock);
        }
        self.gates.clear();
        Ok(Ok(Held { _files: files }))
    }
}

#[derive(Debug)]
pub enum TakeError {
    /// Time ran out; the resource that was still unavailable.
    TimedOut(Want),
    Io(io::Error),
}

impl From<io::Error> for TakeError {
    fn from(e: io::Error) -> Self {
        TakeError::Io(e)
    }
}

/// Waits until every want is held. `timeout` of `None` waits without limit; zero tries once.
/// `on_wait` is called after every failed attempt with the resource that stopped it.
pub fn take(
    store: &Store,
    wants: Vec<Want>,
    timeout: Option<Duration>,
    mut on_wait: impl FnMut(&Want),
) -> Result<Held, TakeError> {
    let start = Instant::now();
    let mut taker = Taker::new(store, wants);
    loop {
        let blocker = match taker.try_take()? {
            Ok(held) => return Ok(held),
            Err(want) => want,
        };
        let mut sleep = RETRY;
        if let Some(limit) = timeout {
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(TakeError::TimedOut(blocker));
            }
            sleep = sleep.min(left);
        }
        on_wait(&blocker);
        thread::sleep(sleep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "syslockrun-test-{}-{}-{:?}",
            tag,
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(dir.to_string_lossy().replace([' ', ':', '{', '}'], ""));
        (Store::open(&dir, Limits::new()).unwrap(), dir)
    }

    fn wants(list: &[(&str, Mode)]) -> Vec<Want> {
        let wants = list
            .iter()
            .map(|(name, mode)| Want {
                name: name.to_string(),
                mode: *mode,
            })
            .collect();
        normalize_wants(wants).unwrap()
    }

    fn once(store: &Store, list: &[(&str, Mode)]) -> Result<Held, Want> {
        Taker::new(store, wants(list)).try_take().unwrap()
    }

    #[test]
    fn names_are_checked_and_folded() {
        assert_eq!(normalize_name("UBT").unwrap(), "ubt");
        assert_eq!(normalize_name("gpu-0.a_b").unwrap(), "gpu-0.a_b");
        for bad in ["", ".hidden", "a b", "a/b", "a\\b", "..", &"x".repeat(65)] {
            assert!(normalize_name(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn a_name_asked_for_twice_is_refused() {
        let twice = vec![
            Want {
                name: "a".into(),
                mode: Mode::Alone,
            },
            Want {
                name: "a".into(),
                mode: Mode::Share,
            },
        ];
        assert!(normalize_wants(twice).is_err());
    }

    #[test]
    fn alone_excludes_alone_until_freed() {
        let (store, dir) = temp_store("alone");
        let first = once(&store, &[("a", Mode::Alone)]).unwrap();
        assert_eq!(once(&store, &[("a", Mode::Alone)]).unwrap_err().name, "a");
        drop(first);
        once(&store, &[("a", Mode::Alone)]).unwrap();
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sharers_share_and_exclude_alone() {
        let (store, dir) = temp_store("share");
        let one = once(&store, &[("a", Mode::Share)]).unwrap();
        let two = once(&store, &[("a", Mode::Share)]).unwrap();
        assert!(once(&store, &[("a", Mode::Alone)]).is_err());
        drop(one);
        assert!(once(&store, &[("a", Mode::Alone)]).is_err());
        drop(two);
        let alone = once(&store, &[("a", Mode::Alone)]).unwrap();
        assert!(once(&store, &[("a", Mode::Share)]).is_err());
        drop(alone);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_job_that_cannot_have_everything_holds_nothing() {
        let (store, dir) = temp_store("all-or-nothing");
        let b = once(&store, &[("b", Mode::Alone)]).unwrap();
        // Wants a (free) and b (taken): must leave a free.
        assert_eq!(
            once(&store, &[("a", Mode::Share), ("b", Mode::Alone)])
                .unwrap_err()
                .name,
            "b"
        );
        once(&store, &[("a", Mode::Alone)]).unwrap();
        drop(b);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_waiting_alone_taker_holds_off_new_sharers() {
        let (store, dir) = temp_store("gate");
        let sharer = once(&store, &[("a", Mode::Share)]).unwrap();
        let mut waiting = Taker::new(&store, wants(&[("a", Mode::Alone)]));
        assert!(waiting.try_take().unwrap().is_err());
        // A new sharer could share with `sharer`, but must wait behind the alone-taker.
        assert!(once(&store, &[("a", Mode::Share)]).is_err());
        drop(sharer);
        let alone = waiting.try_take().unwrap().unwrap();
        drop(alone);
        // The gate is given up once the resource is held and freed.
        once(&store, &[("a", Mode::Share)]).unwrap();
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_taker_that_gives_up_leaves_the_gate() {
        let (store, dir) = temp_store("gate-drop");
        let sharer = once(&store, &[("a", Mode::Share)]).unwrap();
        let mut waiting = Taker::new(&store, wants(&[("a", Mode::Alone)]));
        assert!(waiting.try_take().unwrap().is_err());
        drop(waiting);
        once(&store, &[("a", Mode::Share)]).unwrap();
        drop(sharer);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn take_times_out_and_names_the_blocker() {
        let (store, dir) = temp_store("timeout");
        let _held = once(&store, &[("a", Mode::Alone)]).unwrap();
        let mut told = Vec::new();
        let result = take(
            &store,
            wants(&[("a", Mode::Share)]),
            Some(Duration::from_millis(300)),
            |w| told.push(w.clone()),
        );
        match result {
            Err(TakeError::TimedOut(want)) => assert_eq!(want.name, "a"),
            other => panic!("expected a timeout, got {other:?}"),
        }
        assert!(told.iter().all(|w| w.name == "a") && !told.is_empty());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn take_with_zero_timeout_tries_once() {
        let (store, dir) = temp_store("zero");
        take(
            &store,
            wants(&[("a", Mode::Alone)]),
            Some(Duration::ZERO),
            |_| {},
        )
        .unwrap();
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_limited_resource_is_shared_by_no_more_than_its_limit() {
        let (_, dir) = temp_store("limit");
        let store = Store::open(&dir, Limits::from([("a".to_string(), 2)])).unwrap();
        let one = once(&store, &[("a", Mode::Share)]).unwrap();
        let two = once(&store, &[("a", Mode::Share)]).unwrap();
        assert_eq!(once(&store, &[("a", Mode::Share)]).unwrap_err().name, "a");
        // Another resource has no limit.
        let _b = once(&store, &[("b", Mode::Share)]).unwrap();
        let _b2 = once(&store, &[("b", Mode::Share)]).unwrap();
        let _b3 = once(&store, &[("b", Mode::Share)]).unwrap();
        drop(one);
        let three = once(&store, &[("a", Mode::Share)]).unwrap();
        // Alone still waits for every sharer.
        assert!(once(&store, &[("a", Mode::Alone)]).is_err());
        drop((two, three));
        once(&store, &[("a", Mode::Alone)]).unwrap();
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_sharer_refused_a_slot_holds_nothing() {
        let (_, dir) = temp_store("limit-nothing");
        let store = Store::open(&dir, Limits::from([("b".to_string(), 1)])).unwrap();
        let _b = once(&store, &[("b", Mode::Share)]).unwrap();
        // Wants a (free) and b (full): must leave a free.
        assert_eq!(
            once(&store, &[("a", Mode::Alone), ("b", Mode::Share)])
                .unwrap_err()
                .name,
            "b"
        );
        once(&store, &[("a", Mode::Alone)]).unwrap();
        fs::remove_dir_all(dir).ok();
    }
}
