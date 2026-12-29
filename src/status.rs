//! What `syslockrun status` shows: each resource that is held or waited for, and by whom.

use crate::config::Limits;
use crate::lock::Mode;
use crate::records::{self, Kind, Record};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, PartialEq, Serialize)]
pub struct Entry {
    pub pid: u32,
    pub mode: Mode,
    pub command: String,
    pub cwd: String,
    /// When it started holding or waiting, in seconds since 1970.
    pub since: u64,
    /// How long ago that was.
    pub seconds: u64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Resource {
    pub name: String,
    /// How many may share it at once, when the machine sets a limit.
    pub limit: Option<u32>,
    pub holders: Vec<Entry>,
    pub waiters: Vec<Entry>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Report {
    pub resources: Vec<Resource>,
}

fn entry(record: &Record, mode: Mode, at: u64) -> Entry {
    Entry {
        pid: record.pid,
        mode,
        command: record.command.clone(),
        cwd: record.cwd.clone(),
        since: record.since,
        seconds: at.saturating_sub(record.since),
    }
}

/// Gathers the live records under `dir` into one entry per resource, in name order.
pub fn report(dir: &Path, limits: &Limits, at: u64) -> Report {
    let mut by_name: BTreeMap<String, Resource> = BTreeMap::new();
    for kind in [Kind::Holding, Kind::Waiting] {
        for record in records::read(dir, kind) {
            for want in &record.wants {
                let resource = by_name
                    .entry(want.name.clone())
                    .or_insert_with(|| Resource {
                        name: want.name.clone(),
                        limit: limits.get(&want.name).copied(),
                        holders: Vec::new(),
                        waiters: Vec::new(),
                    });
                let list = match kind {
                    Kind::Holding => &mut resource.holders,
                    Kind::Waiting => &mut resource.waiters,
                };
                list.push(entry(&record, want.mode, at));
            }
        }
    }
    Report {
        resources: by_name.into_values().collect(),
    }
}

fn line(lead: &str, entry: &Entry) -> String {
    let mut line = format!(
        "  {lead} pid {} for {}: {}",
        entry.pid,
        records::ago(entry.seconds),
        entry.command
    );
    if !entry.cwd.is_empty() {
        line.push_str(&format!("  (in {})", entry.cwd));
    }
    line.push('\n');
    line
}

/// The report as text for a person.
pub fn text(report: &Report) -> String {
    if report.resources.is_empty() {
        return "Nothing is held or waited for.\n".to_string();
    }
    let mut out = String::new();
    for resource in &report.resources {
        out.push_str(&resource.name);
        if let Some(limit) = resource.limit {
            out.push_str(&format!("  (shared by at most {limit})"));
        }
        out.push('\n');
        for holder in &resource.holders {
            let lead = match holder.mode {
                Mode::Alone => "held alone by",
                Mode::Share => "shared by",
            };
            out.push_str(&line(lead, holder));
        }
        for waiter in &resource.waiters {
            let lead = match waiter.mode {
                Mode::Alone => "waiting to have it alone:",
                Mode::Share => "waiting to share it:",
            };
            out.push_str(&line(lead, waiter));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::Want;
    use std::fs;

    fn record(pid: u32, since: u64, wants: &[(&str, Mode)]) -> Record {
        Record {
            pid,
            wants: wants
                .iter()
                .map(|(name, mode)| Want {
                    name: name.to_string(),
                    mode: *mode,
                })
                .collect(),
            command: format!("job{pid}.bat"),
            cwd: "D:/repos/proj".into(),
            since,
        }
    }

    #[test]
    fn nothing_held_says_so() {
        let dir = std::env::temp_dir().join(format!("syslockrun-st-none-{}", std::process::id()));
        let report = report(&dir, &Limits::new(), 0);
        assert!(report.resources.is_empty());
        assert_eq!(text(&report), "Nothing is held or waited for.\n");
    }

    #[test]
    fn holders_and_waiters_are_listed_per_resource() {
        let dir = std::env::temp_dir().join(format!("syslockrun-st-list-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let build = record(1, 100, &[("machine", Mode::Share), ("ubt", Mode::Alone)]);
        let cook = record(2, 130, &[("machine", Mode::Share)]);
        let timing = record(3, 150, &[("machine", Mode::Alone)]);
        let _a = records::post(&dir, Kind::Holding, &build).unwrap();
        let _b = records::post(&dir, Kind::Holding, &cook).unwrap();
        let _c = records::post(&dir, Kind::Waiting, &timing).unwrap();

        let report = report(&dir, &Limits::from([("machine".to_string(), 2)]), 220);
        let names: Vec<&str> = report.resources.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["machine", "ubt"]);
        assert_eq!(
            text(&report),
            "machine  (shared by at most 2)\n\
             \x20 shared by pid 1 for 2m: job1.bat  (in D:/repos/proj)\n\
             \x20 shared by pid 2 for 1m: job2.bat  (in D:/repos/proj)\n\
             \x20 waiting to have it alone: pid 3 for 1m: job3.bat  (in D:/repos/proj)\n\
             ubt\n\
             \x20 held alone by pid 1 for 2m: job1.bat  (in D:/repos/proj)\n"
        );

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["resources"][0]["limit"], 2);
        assert!(json["resources"][1]["limit"].is_null());
        assert_eq!(json["resources"][0]["waiters"][0]["pid"], 3);
        assert_eq!(json["resources"][0]["waiters"][0]["mode"], "alone");
        assert_eq!(json["resources"][1]["holders"][0]["seconds"], 120);
        fs::remove_dir_all(dir).ok();
    }
}
