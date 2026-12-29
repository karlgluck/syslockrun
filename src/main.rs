mod config;
mod doctor;
mod held;
mod job;
mod lock;
mod records;
mod status;

use lock::{Mode, Store, TakeError, Want};
use records::{Kind, Record};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::time::{Duration, Instant};

const TIMED_OUT: i32 = 124;
const TOOL_FAILED: i32 = 125;
const CANNOT_START: i32 = 126;
const NOT_FOUND: i32 = 127;

const HELP: &str = "\
Run a command while holding machine-wide named locks.

Usage:
  syslockrun [--alone <name>]... [--share <name>]... [--timeout <time>] -- <command> [args]...
  syslockrun status [--json]
  syslockrun doctor [--json]
  syslockrun --help
  syslockrun --version

Options:
  --alone <name>    Take the resource alone: nobody else has it while the command runs.
  --share <name>    Share the resource: others may share it, but nobody has it alone.
  --timeout <time>  Give up waiting after this long: 45s, 30m, 2h, or seconds as a number.
                    0 tries once. Without it, waits for as long as it takes.

A machine may limit how many share a resource at once, in config.toml in the lock folder
(%ProgramData%\\syslockrun, or the folder in SYSLOCKRUN_DIR):
  [limits]
  machine = 2

A resource is any name you choose (a-z, 0-9, '.', '_', '-'). It is the same resource for
everything on this machine that names it. Waits until it has every resource named, runs
the command, and frees them when the command ends.

Commands:
  status            Show who holds and who waits for each resource. --json gives data.
  doctor            Check that locking works here, show what is held, and print a guide
                    to using syslockrun, with a block to paste into a project's
                    instructions for agents. Start here. Exits 1 if a check fails.

Examples:
  syslockrun --alone ubt --share machine -- build.bat   one build tool at a time
  syslockrun --alone machine -- run-timing-tests.bat    a quiet machine
  syslockrun --share machine -- cook.bat                beside other heavy jobs
  syslockrun --alone desktop --share machine -- capture.bat

Exit code:
  The command's own, or:
  124  timed out waiting; the command never ran
  125  syslockrun failed or was called wrongly
  126  the command could not be started
  127  the command was not found

If syslockrun is killed, everything the command started is ended with it.

Inside the command, SYSLOCKRUN_HELD lists what is held, as 'machine:share,ubt:alone'.
A script can check it and refuse to run without its lock. A syslockrun started inside
the command does not wait for what is already held.
";

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
    Status {
        json: bool,
    },
    Doctor {
        json: bool,
    },
    Run {
        wants: Vec<Want>,
        timeout: Option<Duration>,
        command: Vec<OsString>,
    },
}

fn parse_duration(text: &str) -> Result<Duration, String> {
    let (digits, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => text.split_at(at),
        None => (text, "s"),
    };
    let seconds_per = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => 0,
    };
    match digits.parse::<u64>() {
        Ok(n) if seconds_per > 0 => n
            .checked_mul(seconds_per)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("'{text}' is too long a time")),
        _ => Err(format!(
            "'{text}' is not a time: use a number followed by s, m or h, such as 45s or 30m"
        )),
    }
}

/// The value of an option: the part after '=', or else the next argument.
fn option_value(
    flag: &str,
    inline: Option<&str>,
    rest: &mut dyn Iterator<Item = OsString>,
) -> Result<String, String> {
    let value = match inline {
        Some(value) => Some(value.to_string()),
        None => rest.next().and_then(|v| v.into_string().ok()),
    };
    value
        .filter(|v| !v.is_empty() && v != "--")
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn parse(args: Vec<OsString>) -> Result<Parsed, String> {
    let named = args.first().and_then(|first| first.to_str());
    if let Some(name @ ("status" | "doctor")) = named {
        let json = match &args[1..] {
            [] => false,
            [flag] if flag == "--json" => true,
            _ => return Err(format!("{name} takes only --json")),
        };
        return Ok(match name {
            "status" => Parsed::Status { json },
            _ => Parsed::Doctor { json },
        });
    }
    let mut wants = Vec::new();
    let mut timeout = None;
    let mut args = args.into_iter();
    let mut command: Vec<OsString> = Vec::new();

    while let Some(arg) = args.next() {
        if arg == "--" {
            command = args.by_ref().collect();
            break;
        }
        let text = arg
            .to_str()
            .ok_or_else(|| format!("{arg:?} is not an option"))?;
        let (flag, inline) = match text.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (text, None),
        };
        match flag {
            "--help" | "-h" | "-?" | "/?" | "help" => return Ok(Parsed::Help),
            "--version" | "-V" => return Ok(Parsed::Version),
            "--alone" | "--share" => {
                let mode = if flag == "--alone" {
                    Mode::Alone
                } else {
                    Mode::Share
                };
                let name = lock::normalize_name(&option_value(flag, inline, &mut args)?)?;
                wants.push(Want { name, mode });
            }
            "--timeout" => {
                timeout = Some(parse_duration(&option_value(flag, inline, &mut args)?)?);
            }
            _ => {
                return Err(format!(
                    "'{text}' is not an option. Put the command after '--', for example: \
                     syslockrun --alone ubt -- build.bat"
                ));
            }
        }
    }

    if command.is_empty() {
        return Err("no command given. Put it after '--', for example: \
                    syslockrun --alone ubt -- build.bat"
            .to_string());
    }
    if wants.is_empty() {
        return Err("no resource named. Use --alone <name> or --share <name>".to_string());
    }
    Ok(Parsed::Run {
        wants: lock::normalize_wants(wants)?,
        timeout,
        command,
    })
}

/// The machine-wide folder of lock files, unless `SYSLOCKRUN_DIR` names another.
fn store_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SYSLOCKRUN_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if cfg!(windows) {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(base).join("syslockrun")
    } else {
        std::env::temp_dir().join("syslockrun")
    }
}

/// Says what a waiting run is waiting for, and says it again when that changes.
struct Announcer<'a> {
    dir: &'a Path,
    said: Option<(Want, Vec<u32>)>,
    looked: Option<Instant>,
}

impl<'a> Announcer<'a> {
    /// How often a waiting run looks again at who is in its way.
    const LOOK_EVERY: Duration = Duration::from_secs(2);

    fn new(dir: &'a Path) -> Announcer<'a> {
        Announcer {
            dir,
            said: None,
            looked: None,
        }
    }

    fn tell(&mut self, want: &Want) {
        let same_resource = self.said.as_ref().is_some_and(|(said, _)| said == want);
        let fresh = self
            .looked
            .is_some_and(|at| at.elapsed() < Self::LOOK_EVERY);
        if same_resource && fresh {
            return;
        }
        self.looked = Some(Instant::now());
        let (lines, pids) = in_the_way(self.dir, want, std::process::id(), records::now());
        let now = (want.clone(), pids);
        if self.said.as_ref() != Some(&now) {
            eprintln!("syslockrun: waiting for {want}");
            for line in lines {
                eprintln!("syslockrun:   {line}");
            }
            self.said = Some(now);
        }
    }
}

/// Who stands between a run and `want`: the holders, or else those waiting to have it alone.
fn in_the_way(dir: &Path, want: &Want, me: u32, at: u64) -> (Vec<String>, Vec<u32>) {
    let mut lines = Vec::new();
    let mut pids = Vec::new();
    for record in records::read(dir, Kind::Holding) {
        let lead = match record.mode_of(&want.name) {
            Some(Mode::Alone) => "held alone by",
            Some(Mode::Share) => "shared by",
            None => continue,
        };
        lines.push(format!("{lead} {}", records::describe(&record, at)));
        pids.push(record.pid);
    }
    if lines.is_empty() {
        for record in records::read(dir, Kind::Waiting) {
            if record.pid != me && record.mode_of(&want.name) == Some(Mode::Alone) {
                lines.push(format!(
                    "behind {}, which is waiting to have it alone",
                    records::describe(&record, at)
                ));
                pids.push(record.pid);
            }
        }
    }
    (lines, pids)
}

fn show_doctor(json: bool) -> i32 {
    let chosen = std::env::var_os("SYSLOCKRUN_DIR").is_some_and(|dir| !dir.is_empty());
    let held_now = std::env::var(held::VARIABLE).unwrap_or_default();
    // Tying this process shows whether a command could be tied; it changes nothing else.
    let tie = job::Tie::new().map(|_| ()).map_err(|e| e.to_string());
    let doctor = doctor::examine(&store_dir(), chosen, &held_now, tie, records::now());
    if json {
        match serde_json::to_string_pretty(&doctor) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("syslockrun: cannot write the findings: {e}");
                return TOOL_FAILED;
            }
        }
    } else {
        print!("{}", doctor::text(&doctor));
    }
    if doctor.healthy() { 0 } else { 1 }
}

fn show_status(json: bool) -> i32 {
    let dir = store_dir();
    let limits = config::load(&dir).unwrap_or_else(|e| {
        eprintln!("syslockrun: warning: the limits cannot be read: {e}");
        config::Limits::new()
    });
    let report = status::report(&dir, &limits, records::now());
    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("syslockrun: cannot write the status: {e}");
                return TOOL_FAILED;
            }
        }
    } else {
        print!("{}", status::text(&report));
    }
    0
}

fn run(wants: Vec<Want>, timeout: Option<Duration>, command: Vec<OsString>) -> i32 {
    // Inside another run, what that run holds is not taken again.
    let inherited = held::parse(&std::env::var(held::VARIABLE).unwrap_or_default());
    let wants = match held::still_to_take(&inherited, wants) {
        Ok(wants) => wants,
        Err(message) => {
            eprintln!("syslockrun: {message}");
            return TOOL_FAILED;
        }
    };
    let told = held::format(&held::merge(&inherited, &wants));

    let dir = store_dir();
    let limits = match config::load(&dir) {
        Ok(limits) => limits,
        Err(e) => {
            eprintln!("syslockrun: the limits cannot be read: {e}");
            return TOOL_FAILED;
        }
    };
    let store = match Store::open(&dir, limits) {
        Ok(store) => store,
        Err(e) => {
            eprintln!(
                "syslockrun: cannot use the lock folder {}: {e}",
                dir.display()
            );
            return TOOL_FAILED;
        }
    };

    let mut me = Record::for_this_run(&wants, &command);
    let mut waiting = None;
    let mut announcer = Announcer::new(&dir);
    let taken = lock::take(&store, wants, timeout, |want| {
        if waiting.is_none() {
            // Records are for people; a run goes on without one.
            waiting = records::post(&dir, Kind::Waiting, &me).ok();
        }
        announcer.tell(want);
    });
    drop(waiting);
    let held = match taken {
        Ok(held) => held,
        Err(TakeError::TimedOut(want)) => {
            eprintln!("syslockrun: gave up waiting for {want}; the command was not run");
            return TIMED_OUT;
        }
        Err(TakeError::Io(e)) => {
            eprintln!("syslockrun: cannot lock in {}: {e}", dir.display());
            return TOOL_FAILED;
        }
    };
    me.since = records::now();
    let holding = if me.wants.is_empty() {
        None
    } else {
        records::post(&dir, Kind::Holding, &me).ok()
    };

    let tie = match job::Tie::new() {
        Ok(tie) => Some(tie),
        Err(e) => {
            eprintln!(
                "syslockrun: warning: the command will not be ended if syslockrun is killed: {e}"
            );
            None
        }
    };
    job::leave_interrupts_to_the_command();

    let name = command[0].to_string_lossy().into_owned();
    let code = match Command::new(&command[0])
        .args(&command[1..])
        .env(held::VARIABLE, told)
        .status()
    {
        // A command ended by a signal has no code; report it as a plain failure.
        Ok(status) => status.code().unwrap_or(1),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("syslockrun: command not found: {name}");
            NOT_FOUND
        }
        Err(e) => {
            eprintln!("syslockrun: cannot start {name}: {e}");
            CANNOT_START
        }
    };

    drop(holding);
    drop(held);
    if let Some(tie) = tie {
        tie.release();
    }
    code
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        print!("{HELP}");
        exit(TOOL_FAILED);
    }
    let code = match parse(args) {
        Ok(Parsed::Help) => {
            print!("{HELP}");
            0
        }
        Ok(Parsed::Version) => {
            println!("syslockrun {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Ok(Parsed::Status { json }) => show_status(json),
        Ok(Parsed::Doctor { json }) => show_doctor(json),
        Ok(Parsed::Run {
            wants,
            timeout,
            command,
        }) => run(wants, timeout, command),
        Err(message) => {
            eprintln!("syslockrun: {message}");
            eprintln!("Try 'syslockrun --help'.");
            TOOL_FAILED
        }
    };
    exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn times_are_read() {
        assert_eq!(parse_duration("45s").unwrap(), Duration::from_secs(45));
        assert_eq!(parse_duration("30m").unwrap(), Duration::from_secs(1800));
        assert_eq!(parse_duration("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        for bad in ["", "m", "5d", "1.5h", "-3s", "5 m", "99999999999999999999h"] {
            assert!(parse_duration(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn a_run_is_parsed_with_wants_in_name_order() {
        let parsed = parse(args(&[
            "--alone",
            "UBT",
            "--share=machine",
            "--timeout",
            "30m",
            "--",
            "build.bat",
            "--alone",
            "-x",
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            Parsed::Run {
                wants: vec![
                    Want {
                        name: "machine".into(),
                        mode: Mode::Share
                    },
                    Want {
                        name: "ubt".into(),
                        mode: Mode::Alone
                    },
                ],
                timeout: Some(Duration::from_secs(1800)),
                command: args(&["build.bat", "--alone", "-x"]),
            }
        );
    }

    #[test]
    fn help_and_version_are_found_in_every_spelling() {
        for spelling in ["--help", "-h", "-?", "/?", "help"] {
            assert_eq!(parse(args(&[spelling])).unwrap(), Parsed::Help);
        }
        assert_eq!(parse(args(&["--version"])).unwrap(), Parsed::Version);
    }

    #[test]
    fn status_is_parsed() {
        assert_eq!(
            parse(args(&["status"])).unwrap(),
            Parsed::Status { json: false }
        );
        assert_eq!(
            parse(args(&["status", "--json"])).unwrap(),
            Parsed::Status { json: true }
        );
        assert!(parse(args(&["status", "--yaml"])).is_err());
        assert_eq!(
            parse(args(&["doctor"])).unwrap(),
            Parsed::Doctor { json: false }
        );
        assert_eq!(
            parse(args(&["doctor", "--json"])).unwrap(),
            Parsed::Doctor { json: true }
        );
        assert!(parse(args(&["doctor", "now"])).is_err());
    }

    #[test]
    fn the_waiting_message_names_who_is_in_the_way() {
        let dir = std::env::temp_dir().join(format!("syslockrun-way-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let want = Want {
            name: "a".into(),
            mode: Mode::Share,
        };
        let record = |pid, mode| Record {
            pid,
            wants: vec![Want {
                name: "a".into(),
                mode,
            }],
            command: "build.bat".into(),
            cwd: String::new(),
            since: 100,
        };
        assert_eq!(in_the_way(&dir, &want, 1, 160), (vec![], vec![]));

        // With no holder on record, a run waiting to be alone is what is in the way.
        let _waiter = records::post(&dir, Kind::Waiting, &record(5, Mode::Alone)).unwrap();
        let _me = records::post(&dir, Kind::Waiting, &record(1, Mode::Alone)).unwrap();
        let (lines, pids) = in_the_way(&dir, &want, 1, 160);
        assert_eq!(pids, [5]);
        assert_eq!(
            lines,
            ["behind pid 5 for 1m: build.bat, which is waiting to have it alone"]
        );

        let _holder = records::post(&dir, Kind::Holding, &record(9, Mode::Alone)).unwrap();
        let (lines, pids) = in_the_way(&dir, &want, 1, 160);
        assert_eq!(pids, [9]);
        assert_eq!(lines, ["held alone by pid 9 for 1m: build.bat"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn wrong_calls_are_refused_with_a_reason() {
        let cases: &[&[&str]] = &[
            &["--alone", "a"],                            // no command
            &["--alone", "a", "--"],                      // empty command
            &["--", "build.bat"],                         // no resource
            &["--alone", "--", "build.bat"],              // option without a value
            &["--alone"],                                 // option without a value at the end
            &["--alone=", "--", "x"],                     // empty value
            &["--alone", "a b", "--", "x"],               // bad name
            &["--alone", "a", "--share", "A", "--", "x"], // same resource twice
            &["--timeout", "soon", "--alone", "a", "--", "x"],
            &["build.bat"],                // command without '--'
            &["--shared", "a", "--", "x"], // unknown option
        ];
        for case in cases {
            assert!(parse(args(case)).is_err(), "{case:?} should be refused");
        }
    }
}
