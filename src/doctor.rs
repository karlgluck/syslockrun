//! `syslockrun doctor`: one command to learn the tool, set it up in a project, and find out
//! why something is stuck.

use crate::config::{self, Limits};
use crate::held;
use crate::lock::{Mode, Store, Taker, Want, normalize_wants};
use crate::records;
use crate::status::{self, Report};
use serde::Serialize;
use std::fs;
use std::path::Path;

/// A holder older than this is pointed out.
const LONG_HELD: u64 = 24 * 3600;

#[derive(Debug, PartialEq, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    /// What to do about a failure.
    pub fix: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Doctor {
    pub version: &'static str,
    pub checks: Vec<Check>,
    /// What `status` shows.
    pub now: Report,
    /// Anything in `now` that looks wrong.
    pub notes: Vec<String>,
    pub guide: &'static str,
}

impl Doctor {
    pub fn healthy(&self) -> bool {
        self.checks.iter().all(|check| check.ok)
    }
}

pub const GUIDE: &str = "\
syslockrun runs a command while holding machine-wide named locks, so that jobs started
from different checkouts, by agents or by people, do not run over each other.

  syslockrun [--alone <name>]... [--share <name>]... [--timeout <time>] -- <command>

A resource is a name. A job takes each resource it needs in one of two ways:
  --alone <name>   nobody else has it while the command runs
  --share <name>   others may share it (up to the machine's limit), but nobody has it alone
It waits until it has all of them, runs the command, and frees them when the command ends.

Names are free and the same for everything on the machine. Suggested names:
  machine   the machine's processor and disk
  ubt       a build tool that must be the only one running, such as Unreal's
  desktop   the screen, keyboard and mouse

  A timing or performance test:   syslockrun --alone machine -- <command>
  A build:                        syslockrun --share machine --alone ubt -- <command>
  A cook or other heavy run:      syslockrun --share machine -- <command>
  A screenshot or UI automation:  syslockrun --alone desktop --share machine -- <command>

Rules for whoever runs jobs:
  - Start every build, heavy run, timing test and capture through syslockrun. Take
    everything the job needs in one call.
  - While it waits it prints who is in the way. Waiting is normal: leave it alone, and do
    not start the job some other way.
  - Use --timeout if you must not wait for ever. Exit code 124 means it timed out and the
    command never ran: say so and try later. Do not report it as a failed build.
  - Never end a process you did not start to free a resource. Run 'syslockrun status' to
    see who holds what, and ask a person.
  - Killing syslockrun ends everything its command started.
  - Do not keep a lock while waiting for a person to answer.

Exit code: the command's own, or 124 timed out, 125 syslockrun failed or was called
wrongly, 126 the command could not be started, 127 the command was not found.

Inside the command, SYSLOCKRUN_HELD lists what is held ('machine:share,ubt:alone'). A build
script can refuse to run without its lock, and a syslockrun started inside the command
does not wait for what is already held. Two jobs that each start a second syslockrun for
what the other holds will wait for ever: take everything in the outer call.

A script that takes a lock, works and lets go, without one command to wrap, holds:
  syslockrun hold --alone machine --note timing-tests
It prints one line, 'held machine:alone', when it has the locks, then holds them until the
process that started it ends (or --owner <pid>), or until it is ended itself. Start it with
its output piped, read that line, do the work, then end it. Set SYSLOCKRUN_HELD to the
list after 'held' so that anything the script starts through syslockrun does not wait.

To limit how many share a resource, put this in config.toml in the lock folder:
  [limits]
  machine = 2

To paste into a project's instructions for agents, with the project's own commands:

  ## Machine locks
  Other agents and people use this machine at the same time. Run these only through
  syslockrun, and wait when it says it is waiting:
  - Build:         syslockrun --share machine --alone ubt -- <build command>
  - Timing tests:  syslockrun --alone machine -- <test command>
  - Heavy runs:    syslockrun --share machine -- <command>
  - Captures:      syslockrun --alone desktop --share machine -- <capture command>
  Exit code 124 means the wait timed out and nothing ran. Run 'syslockrun status' to see
  who holds what and 'syslockrun doctor' if something looks wrong. Never end a process
  you did not start.
";

fn passed(name: &'static str, detail: impl Into<String>) -> Check {
    Check {
        name,
        ok: true,
        detail: detail.into(),
        fix: None,
    }
}

fn failed(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        name,
        ok: false,
        detail: detail.into(),
        fix: Some(fix.into()),
    }
}

/// Takes and frees a scratch resource beside the real ones, to prove that locks work in
/// this folder.
fn try_locking(dir: &Path) -> Result<(), String> {
    let scratch = dir.join(format!("doctor-{}", std::process::id()));
    let result = (|| {
        let store = Store::open(&scratch, Limits::new()).map_err(|e| e.to_string())?;
        let once = |mode| {
            let want = Want {
                name: "scratch".to_string(),
                mode,
            };
            let wants = normalize_wants(vec![want]).expect("one valid name");
            Taker::new(&store, wants)
                .try_take()
                .map_err(|e| e.to_string())
        };
        let first = once(Mode::Alone)?.map_err(|_| "a free lock could not be taken")?;
        if once(Mode::Alone)?.is_ok() || once(Mode::Share)?.is_ok() {
            return Err("a second taker was let in while the lock was held".to_string());
        }
        drop(first);
        let a = once(Mode::Share)?.map_err(|_| "a freed lock could not be taken again")?;
        let b = once(Mode::Share)?.map_err(|_| "two sharers could not share")?;
        drop((a, b));
        Ok(())
    })();
    fs::remove_dir_all(&scratch).ok();
    result
}

/// What looks wrong in what `status` shows.
pub fn notes(report: &Report) -> Vec<String> {
    let mut notes = Vec::new();
    for resource in &report.resources {
        for holder in &resource.holders {
            if holder.seconds >= LONG_HELD {
                notes.push(format!(
                    "'{}' has been held by pid {} for {}: {}. If that job is stuck, a person \
                     should decide whether to end it.",
                    resource.name,
                    holder.pid,
                    records::ago(holder.seconds),
                    holder.command
                ));
            }
        }
        if resource.holders.is_empty() && !resource.waiters.is_empty() {
            notes.push(format!(
                "'{}' is waited for but no holder is on record. If this does not clear in a \
                 few seconds, the holder may be a syslockrun that could not write its record.",
                resource.name
            ));
        }
    }
    notes
}

/// Runs every check. `tie` is whether a command can be tied to the run's life here.
pub fn examine(
    dir: &Path,
    dir_is_chosen: bool,
    held_now: &str,
    tie: Result<(), String>,
    at: u64,
) -> Doctor {
    let mut checks = Vec::new();
    let place = if dir_is_chosen {
        "set by SYSLOCKRUN_DIR; jobs that do not set it the same way use other locks"
    } else {
        "the machine-wide default"
    };

    let locking = fs::create_dir_all(dir)
        .map_err(|e| e.to_string())
        .and_then(|()| try_locking(dir));
    checks.push(match &locking {
        Ok(()) => passed("lock folder", format!("{} ({place})", dir.display())),
        Err(e) => failed(
            "lock folder",
            format!("{} ({place}): {e}", dir.display()),
            "Make the folder writable by everyone who runs jobs, or set SYSLOCKRUN_DIR to \
             one folder that is, the same for every job on the machine.",
        ),
    });
    if locking.is_ok() {
        checks.push(passed(
            "locking",
            "a lock keeps a second taker out, sharers share, and a freed lock can be taken",
        ));
    }

    checks.push(match tie {
        Ok(()) => passed(
            "ending the command with syslockrun",
            "if syslockrun is killed, everything its command started is ended too",
        ),
        Err(e) => failed(
            "ending the command with syslockrun",
            e,
            "Locks still work. But if syslockrun is killed its command keeps running without \
             the lock, so end the command yourself before starting the job again.",
        ),
    });

    let limits = config::load(dir);
    checks.push(match &limits {
        Ok(limits) if limits.is_empty() => passed(
            "limits",
            format!(
                "none set; any number may share a resource (set them in {})",
                config::path(dir).display()
            ),
        ),
        Ok(limits) => {
            let list: Vec<String> = limits
                .iter()
                .map(|(name, limit)| format!("{name} shared by at most {limit}"))
                .collect();
            passed("limits", list.join(", "))
        }
        Err(e) => failed(
            "limits",
            e.clone(),
            "Fix or remove the file. Until then no command will run through syslockrun. \
             It should look like:  [limits]  then  machine = 2  on its own line.",
        ),
    });

    let inherited = held::parse(held_now);
    checks.push(passed(
        "nested",
        if inherited.is_empty() {
            "not inside another syslockrun".to_string()
        } else {
            format!(
                "inside a syslockrun that holds {}; those will not be waited for again",
                held::format(&inherited)
            )
        },
    ));

    let now = status::report(dir, &limits.unwrap_or_default(), at);
    let notes = notes(&now);
    Doctor {
        version: env!("CARGO_PKG_VERSION"),
        checks,
        now,
        notes,
        guide: GUIDE,
    }
}

fn indented(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                "\n".to_string()
            } else {
                format!("  {line}\n")
            }
        })
        .collect()
}

/// The findings as text for a person or an agent.
pub fn text(doctor: &Doctor) -> String {
    let mut out = format!("syslockrun {} doctor\n\nChecks\n", doctor.version);
    for check in &doctor.checks {
        let mark = if check.ok { "ok  " } else { "FAIL" };
        out.push_str(&format!("  {mark}  {}: {}\n", check.name, check.detail));
        if let Some(fix) = &check.fix {
            out.push_str(&format!("        What to do: {fix}\n"));
        }
    }
    out.push_str("\nNow\n");
    out.push_str(&indented(&status::text(&doctor.now)));
    for note in &doctor.notes {
        out.push_str(&format!("  Note: {note}\n"));
    }
    out.push_str("\nHow to use it\n");
    out.push_str(&indented(doctor.guide));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{Entry, Resource};
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("syslockrun-doc-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        dir
    }

    fn check<'a>(doctor: &'a Doctor, name: &str) -> &'a Check {
        doctor
            .checks
            .iter()
            .find(|check| check.name == name)
            .unwrap_or_else(|| panic!("no check named {name}"))
    }

    #[test]
    fn a_fresh_folder_passes_every_check_and_is_left_clean() {
        let dir = scratch("fresh");
        let doctor = examine(&dir, true, "", Ok(()), 0);
        assert!(doctor.healthy(), "{:?}", doctor.checks);
        assert!(
            check(&doctor, "lock folder")
                .detail
                .contains("SYSLOCKRUN_DIR")
        );
        assert!(check(&doctor, "limits").detail.contains("none set"));
        assert!(check(&doctor, "nested").detail.contains("not inside"));
        // The scratch lock is removed again.
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(left.is_empty(), "left behind: {left:?}");

        let said = text(&doctor);
        for part in [
            "Checks",
            "Now",
            "Nothing is held",
            "How to use it",
            "## Machine locks",
        ] {
            assert!(said.contains(part), "missing {part:?} in:\n{said}");
        }
        assert!(!said.contains("FAIL"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn failures_say_what_to_do() {
        let dir = scratch("bad");
        fs::create_dir_all(&dir).unwrap();
        fs::write(config::path(&dir), "[limits]\nmachine = lots\n").unwrap();
        let doctor = examine(
            &dir,
            false,
            "ubt:alone",
            Err("not built for this system".into()),
            0,
        );
        assert!(!doctor.healthy());
        assert!(check(&doctor, "lock folder").ok);
        let limits = check(&doctor, "limits");
        assert!(!limits.ok && limits.detail.contains("line 2") && limits.fix.is_some());
        let tie = check(&doctor, "ending the command with syslockrun");
        assert!(!tie.ok && tie.fix.as_ref().unwrap().contains("Locks still work"));
        assert!(check(&doctor, "nested").detail.contains("ubt:alone"));
        let said = text(&doctor);
        assert!(said.contains("FAIL  limits") && said.contains("What to do:"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn limits_that_are_set_are_listed() {
        let dir = scratch("limits");
        fs::create_dir_all(&dir).unwrap();
        fs::write(config::path(&dir), "[limits]\nmachine = 2\n").unwrap();
        let doctor = examine(&dir, false, "", Ok(()), 0);
        assert_eq!(
            check(&doctor, "limits").detail,
            "machine shared by at most 2"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_long_hold_and_a_wait_without_a_holder_are_pointed_out() {
        let entry = |pid, seconds| Entry {
            pid,
            mode: Mode::Alone,
            command: "build.bat".into(),
            cwd: String::new(),
            since: 0,
            seconds,
        };
        let report = Report {
            resources: vec![
                Resource {
                    name: "fine".into(),
                    limit: None,
                    holders: vec![entry(1, 600)],
                    waiters: vec![entry(2, 30)],
                },
                Resource {
                    name: "old".into(),
                    limit: None,
                    holders: vec![entry(3, 25 * 3600)],
                    waiters: vec![],
                },
                Resource {
                    name: "orphan".into(),
                    limit: None,
                    holders: vec![],
                    waiters: vec![entry(4, 30)],
                },
            ],
        };
        let notes = notes(&report);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("'old'") && notes[0].contains("pid 3"));
        assert!(notes[1].contains("'orphan'"));
    }
}
