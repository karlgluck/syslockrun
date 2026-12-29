mod job;
mod lock;

use lock::{Mode, Store, TakeError, Want};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, exit};
use std::time::Duration;

const TIMED_OUT: i32 = 124;
const TOOL_FAILED: i32 = 125;
const CANNOT_START: i32 = 126;
const NOT_FOUND: i32 = 127;

const HELP: &str = "\
Run a command while holding machine-wide named locks.

Usage:
  syslockrun [--alone <name>]... [--share <name>]... [--timeout <time>] -- <command> [args]...
  syslockrun --help
  syslockrun --version

Options:
  --alone <name>    Take the resource alone: nobody else has it while the command runs.
  --share <name>    Share the resource: others may share it, but nobody has it alone.
  --timeout <time>  Give up waiting after this long: 45s, 30m, 2h, or seconds as a number.
                    0 tries once. Without it, waits for as long as it takes.

A resource is any name you choose (a-z, 0-9, '.', '_', '-'). It is the same resource for
everything on this machine that names it. Waits until it has every resource named, runs
the command, and frees them when the command ends.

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
";

#[derive(Debug, PartialEq)]
enum Parsed {
    Help,
    Version,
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

fn run(wants: Vec<Want>, timeout: Option<Duration>, command: Vec<OsString>) -> i32 {
    let dir = store_dir();
    let store = match Store::open(&dir) {
        Ok(store) => store,
        Err(e) => {
            eprintln!(
                "syslockrun: cannot use the lock folder {}: {e}",
                dir.display()
            );
            return TOOL_FAILED;
        }
    };

    let held = match lock::take(&store, wants, timeout, |want| {
        eprintln!("syslockrun: waiting for {want}");
    }) {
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
    let code = match Command::new(&command[0]).args(&command[1..]).status() {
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
