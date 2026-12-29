//! Notes for people about who holds and who waits. They never decide who has a resource:
//! the locks do.
//!
//! Each run posts one small file while it waits and another while it holds. The owner keeps
//! a shared lock on its file for as long as it lives, so a file that someone else can lock
//! alone belongs to a run that is gone, and is removed.

use crate::lock::{Mode, Want};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Which list a record is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Waiting,
    Holding,
}

impl Kind {
    fn folder(self) -> &'static str {
        match self {
            Kind::Waiting => "waiting",
            Kind::Holding => "holding",
        }
    }
}

/// What one run says about itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub pid: u32,
    pub wants: Vec<Want>,
    pub command: String,
    pub cwd: String,
    /// When the run started waiting or holding, in seconds since 1970.
    pub since: u64,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The command as a person would type it.
pub fn command_line(command: &[OsString]) -> String {
    let parts: Vec<String> = command
        .iter()
        .map(|part| {
            let text = part.to_string_lossy();
            if text.is_empty() || text.contains(' ') {
                format!("\"{text}\"")
            } else {
                text.into_owned()
            }
        })
        .collect();
    parts.join(" ")
}

impl Record {
    /// This run's record; `command` says what it runs, or what it holds for.
    pub fn for_this_run(wants: &[Want], command: String) -> Record {
        Record {
            pid: std::process::id(),
            wants: wants.to_vec(),
            command,
            cwd: std::env::current_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            since: now(),
        }
    }

    /// How this run has, or wants, the named resource.
    pub fn mode_of(&self, name: &str) -> Option<Mode> {
        self.wants.iter().find(|w| w.name == name).map(|w| w.mode)
    }
}

/// A record on disk. Dropping it removes the file.
#[derive(Debug)]
pub struct Posted {
    path: PathBuf,
    _file: File,
}

impl Drop for Posted {
    fn drop(&mut self) {
        fs::remove_file(&self.path).ok();
    }
}

/// Writes the record and keeps it marked as alive.
pub fn post(dir: &Path, kind: Kind, record: &Record) -> io::Result<Posted> {
    let folder = dir.join(kind.folder());
    fs::create_dir_all(&folder)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let stem = format!("{}-{}-{}", record.pid, record.since, nanos);
    // Written and locked under a name readers skip, then renamed, so that a reader never
    // sees a record that is not yet marked alive.
    let draft = folder.join(format!("{stem}.tmp"));
    let path = folder.join(format!("{stem}.json"));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&draft)?;
    let posted = (|| {
        file.write_all(serde_json::to_string(record)?.as_bytes())?;
        file.flush()?;
        file.lock_shared()?;
        fs::rename(&draft, &path)
    })();
    if let Err(e) = posted {
        drop(file);
        fs::remove_file(&draft).ok();
        return Err(e);
    }
    Ok(Posted { path, _file: file })
}

/// Reads the records of runs that are still alive, oldest first, and removes the rest.
pub fn read(dir: &Path, kind: Kind) -> Vec<Record> {
    let Ok(entries) = fs::read_dir(dir.join(kind.folder())) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        match file.try_lock() {
            // Nobody keeps it alive: its run is gone.
            Ok(()) => {
                drop(file);
                fs::remove_file(&path).ok();
            }
            Err(TryLockError::WouldBlock) => {
                let mut text = String::new();
                if file.read_to_string(&mut text).is_ok()
                    && let Ok(record) = serde_json::from_str::<Record>(&text)
                {
                    records.push(record);
                }
            }
            Err(TryLockError::Error(_)) => {}
        }
    }
    records.sort_by_key(|r| (r.since, r.pid));
    records
}

/// A length of time for people: `45s`, `12m`, `3h 5m`.
pub fn ago(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

/// One line about a run, for the waiting message and for `status`.
pub fn describe(record: &Record, at: u64) -> String {
    let mut line = format!(
        "pid {} for {}: {}",
        record.pid,
        ago(at.saturating_sub(record.since)),
        record.command
    );
    if !record.cwd.is_empty() {
        line.push_str(&format!("  (in {})", record.cwd));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("syslockrun-rec-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(pid: u32, since: u64) -> Record {
        Record {
            pid,
            wants: vec![Want {
                name: "a".into(),
                mode: Mode::Alone,
            }],
            command: "build.bat -x".into(),
            cwd: "D:/repos/proj".into(),
            since,
        }
    }

    #[test]
    fn a_posted_record_is_read_until_it_is_dropped() {
        let dir = scratch("post");
        let posted = post(&dir, Kind::Holding, &record(7, 100)).unwrap();
        assert_eq!(read(&dir, Kind::Holding), vec![record(7, 100)]);
        assert!(read(&dir, Kind::Waiting).is_empty());
        // Reading twice must not remove a live record.
        assert_eq!(read(&dir, Kind::Holding).len(), 1);
        drop(posted);
        assert!(read(&dir, Kind::Holding).is_empty());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_record_nobody_keeps_alive_is_removed() {
        let dir = scratch("dead");
        let folder = dir.join("holding");
        fs::create_dir_all(&folder).unwrap();
        let dead = folder.join("9-1-1.json");
        fs::write(&dead, serde_json::to_string(&record(9, 1)).unwrap()).unwrap();
        assert!(read(&dir, Kind::Holding).is_empty());
        assert!(!dead.exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn records_come_oldest_first_and_drafts_are_skipped() {
        let dir = scratch("order");
        let _late = post(&dir, Kind::Waiting, &record(1, 300)).unwrap();
        let _early = post(&dir, Kind::Waiting, &record(2, 200)).unwrap();
        fs::write(dir.join("waiting").join("5-1-1.tmp"), "{").unwrap();
        let pids: Vec<u32> = read(&dir, Kind::Waiting).iter().map(|r| r.pid).collect();
        assert_eq!(pids, vec![2, 1]);
        assert!(dir.join("waiting").join("5-1-1.tmp").exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn times_and_commands_read_well() {
        assert_eq!(ago(45), "45s");
        assert_eq!(ago(12 * 60 + 5), "12m");
        assert_eq!(ago(3 * 3600 + 5 * 60), "3h 5m");
        let line: Vec<OsString> = ["build.bat", "two words", ""].map(OsString::from).to_vec();
        assert_eq!(command_line(&line), "build.bat \"two words\" \"\"");
        assert_eq!(
            describe(&record(7, 100), 160),
            "pid 7 for 1m: build.bat -x  (in D:/repos/proj)"
        );
    }
}
