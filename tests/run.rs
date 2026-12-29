//! Runs the real program against a scratch lock folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// A scratch lock folder, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("syslockrun-it-{tag}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn tool(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_syslockrun"));
        command
            .env("SYSLOCKRUN_DIR", &self.0)
            .env_remove("SYSLOCKRUN_HELD")
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.tool(args).stdin(Stdio::null()).output().unwrap()
    }

    fn start(&self, args: &[&str]) -> Child {
        self.tool(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{path:?} never appeared"
        );
        sleep(Duration::from_millis(50));
    }
}

/// A command that writes `marker` and then stays busy for about `seconds`.
#[cfg(windows)]
fn busy(marker: &Path, seconds: u32) -> Vec<String> {
    vec![
        "cmd".into(),
        "/c".into(),
        format!(
            "echo x> {} & ping -n {} 127.0.0.1 >nul",
            marker.display(),
            seconds + 1
        ),
    ]
}

fn with<'a>(head: &[&'a str], tail: &'a [String]) -> Vec<&'a str> {
    head.iter()
        .copied()
        .chain(tail.iter().map(String::as_str))
        .collect()
}

#[test]
fn help_is_printed() {
    let scratch = Scratch::new("help");
    let out = scratch.run(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--alone") && text.contains("--share") && text.contains("124"));
}

#[test]
fn a_wrong_call_exits_125_with_a_reason() {
    let scratch = Scratch::new("usage");
    let out = scratch.run(&["build.bat"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&out.stderr).contains("after '--'"));
}

#[test]
fn a_missing_command_exits_127() {
    let scratch = Scratch::new("missing");
    let out = scratch.run(&["--alone", "a", "--", "no-such-program-here"]);
    assert_eq!(out.status.code(), Some(127));
}

#[cfg(windows)]
#[test]
fn the_exit_code_and_output_are_the_commands() {
    let scratch = Scratch::new("code");
    let out = scratch.run(&["--alone", "a", "--", "cmd", "/c", "echo hello& exit 7"]);
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
}

#[cfg(windows)]
#[test]
fn a_batch_file_gets_its_arguments_unchanged() {
    let scratch = Scratch::new("batch");
    let batch = scratch.path("show.bat");
    fs::write(
        &batch,
        "@echo off\r\necho [%~1] [%~2] [%~3]\r\nexit /b 3\r\n",
    )
    .unwrap();
    let out = scratch.run(&[
        "--share",
        "a",
        "--",
        batch.to_str().unwrap(),
        "two words",
        "--alone",
        "-x=1",
    ]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "[two words] [--alone] [-x=1]"
    );
}

#[cfg(windows)]
#[test]
fn a_second_run_times_out_while_the_first_holds() {
    let scratch = Scratch::new("timeout");
    let marker = scratch.path("first-started");
    let ran = scratch.path("second-ran");
    let mut first = scratch.start(&with(&["--alone", "a", "--"], &busy(&marker, 20)));
    wait_for(&marker);

    let touch = format!("echo x> {}", ran.display());
    let out = scratch.run(&["--timeout", "1s", "--share", "a", "--", "cmd", "/c", &touch]);
    assert_eq!(out.status.code(), Some(124));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("waiting for a (share)"), "said: {said}");
    assert!(!ran.exists(), "the command must not run after a timeout");

    first.kill().unwrap();
    first.wait().unwrap();
}

#[cfg(windows)]
#[test]
fn a_second_run_waits_and_then_runs() {
    let scratch = Scratch::new("wait");
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(&["--alone", "a", "--"], &busy(&marker, 3)));
    wait_for(&marker);

    let start = Instant::now();
    let out = scratch.run(&[
        "--timeout",
        "30s",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        start.elapsed() > Duration::from_secs(1),
        "the second run should have waited for the first"
    );
    assert!(first.wait().unwrap().success());
}

#[cfg(windows)]
#[test]
fn sharers_run_together() {
    let scratch = Scratch::new("share");
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(&["--share", "a", "--"], &busy(&marker, 20)));
    wait_for(&marker);

    let out = scratch.run(&[
        "--timeout",
        "0",
        "--share",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let out = scratch.run(&[
        "--timeout",
        "0",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(124));

    first.kill().unwrap();
    first.wait().unwrap();
}

/// The holder is killed while its command runs a second, inner run that holds `inner`.
/// The inner run and its command must be ended too, which shows as `inner` coming free.
#[cfg(windows)]
#[test]
fn killing_the_holder_ends_what_it_started_and_frees_the_locks() {
    let scratch = Scratch::new("kill");
    let marker = scratch.path("inner-started");
    let mut inner: Vec<String> = [env!("CARGO_BIN_EXE_syslockrun"), "--alone", "inner", "--"]
        .map(String::from)
        .to_vec();
    inner.extend(busy(&marker, 60));
    let mut outer = scratch.start(&with(&["--alone", "outer", "--"], &inner));
    wait_for(&marker);

    let held = scratch.run(&[
        "--timeout",
        "0",
        "--alone",
        "inner",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(
        held.status.code(),
        Some(124),
        "the inner run should hold its lock"
    );

    outer.kill().unwrap();
    outer.wait().unwrap();

    for name in ["outer", "inner"] {
        let out = scratch.run(&[
            "--timeout",
            "5s",
            "--alone",
            name,
            "--",
            "cmd",
            "/c",
            "exit 0",
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{name} should be free after the kill"
        );
    }
}

/// When the command ends on its own, what it left running is not ended.
#[cfg(windows)]
#[test]
fn a_normal_end_leaves_a_straggler_running() {
    let scratch = Scratch::new("straggler");
    let marker = scratch.path("straggler-started");
    let done = scratch.path("straggler-done");
    // `start /b` leaves a process behind that outlives the command.
    let slow = scratch.path("slow.bat");
    fs::write(
        &slow,
        format!(
            "@echo off\r\necho x> {}\r\nping -n 4 127.0.0.1 >nul\r\necho x> {}\r\n",
            marker.display(),
            done.display()
        ),
    )
    .unwrap();
    let behind = format!("start /b {}", slow.display());
    let out = scratch
        .tool(&["--alone", "a", "--", "cmd", "/c", &behind])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(out.code(), Some(0));
    wait_for(&marker);
    assert!(!done.exists(), "the straggler should still be running");
    // The lock is free although the straggler lives.
    let next = scratch.run(&[
        "--timeout",
        "0",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(next.status.code(), Some(0));
    wait_for(&done);
}

#[cfg(windows)]
#[test]
fn status_shows_the_holder_and_the_waiter_and_then_nothing() {
    let scratch = Scratch::new("status");
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(
        &["--alone", "a", "--share", "b", "--"],
        &busy(&marker, 20),
    ));
    wait_for(&marker);
    let mut second = scratch.start(&["--alone", "a", "--", "cmd", "/c", "exit 0"]);

    // The waiter's record appears a moment after it starts.
    let start = Instant::now();
    let text = loop {
        let out = scratch.run(&["status"]);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.contains("waiting to have it alone") {
            break text;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "no waiter in: {text}"
        );
        sleep(Duration::from_millis(100));
    };
    assert!(
        text.contains(&format!("held alone by pid {}", first.id())),
        "{text}"
    );
    assert!(
        text.contains(&format!("shared by pid {}", first.id())),
        "{text}"
    );
    assert!(
        text.contains(&format!("alone: pid {}", second.id())),
        "{text}"
    );
    assert!(text.contains("ping -n 21"), "the command is shown: {text}");

    let out = scratch.run(&["status", "--json"]);
    let json = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(json.contains("\"resources\"") && json.contains(&format!("\"pid\": {}", first.id())));

    // A killed holder leaves its record behind; status must not believe it.
    first.kill().unwrap();
    first.wait().unwrap();
    assert!(second.wait().unwrap().success());
    let out = scratch.run(&["status"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Nothing is held or waited for.\n"
    );
}

#[cfg(windows)]
#[test]
fn the_waiting_line_names_the_holder() {
    let scratch = Scratch::new("named");
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(&["--alone", "a", "--"], &busy(&marker, 20)));
    wait_for(&marker);

    let out = scratch.run(&[
        "--timeout",
        "1s",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(124));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains(&format!("held alone by pid {}", first.id())),
        "said: {said}"
    );

    first.kill().unwrap();
    first.wait().unwrap();
}

#[cfg(windows)]
#[test]
fn the_command_is_told_what_is_held() {
    let scratch = Scratch::new("told");
    let out = scratch.run(&[
        "--alone",
        "ubt",
        "--share",
        "machine",
        "--",
        "cmd",
        "/c",
        "echo %SYSLOCKRUN_HELD%",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "machine:share,ubt:alone"
    );
}

/// An inner run asks for what the outer run holds, plus one more. With a zero timeout it
/// would exit 124 if it tried to take the outer run's resources again.
#[cfg(windows)]
#[test]
fn a_run_inside_another_does_not_wait_for_its_parent() {
    let scratch = Scratch::new("nested");
    let tool = env!("CARGO_BIN_EXE_syslockrun");
    let out = scratch.run(&[
        "--alone",
        "ubt",
        "--share",
        "machine",
        "--",
        tool,
        "--timeout",
        "0",
        "--alone",
        "ubt",
        "--share",
        "machine",
        "--alone",
        "desktop",
        "--",
        "cmd",
        "/c",
        "echo %SYSLOCKRUN_HELD%& exit 5",
    ]);
    assert_eq!(
        out.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "desktop:alone,machine:share,ubt:alone"
    );
}

#[cfg(windows)]
#[test]
fn alone_inside_a_sharing_run_is_refused_at_once() {
    let scratch = Scratch::new("upgrade");
    let tool = env!("CARGO_BIN_EXE_syslockrun");
    let out = scratch.run(&[
        "--share", "machine", "--", tool, "--alone", "machine", "--", "cmd", "/c", "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&out.stderr).contains("wait for itself"));
}

/// A run that takes nothing new holds no record of its own.
#[cfg(windows)]
#[test]
fn a_fully_nested_run_is_not_listed_twice() {
    let scratch = Scratch::new("nested-status");
    let tool = env!("CARGO_BIN_EXE_syslockrun");
    let out = scratch.run(&[
        "--alone", "ubt", "--", tool, "--alone", "ubt", "--", tool, "status", "--json",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let json = String::from_utf8_lossy(&out.stdout);
    assert_eq!(json.matches("\"pid\"").count(), 1, "{json}");
}

/// With `a` limited to one sharer, a second sharer waits and `status` shows the limit.
#[cfg(windows)]
#[test]
fn a_share_limit_from_the_config_file_is_kept() {
    let scratch = Scratch::new("limit");
    fs::write(scratch.path("config.toml"), "[limits]\na = 1\n").unwrap();
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(&["--share", "a", "--"], &busy(&marker, 20)));
    wait_for(&marker);

    let out = scratch.run(&[
        "--timeout",
        "0",
        "--share",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(124));
    let out = scratch.run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("a  (shared by at most 1)"), "{text}");

    first.kill().unwrap();
    first.wait().unwrap();
    let out = scratch.run(&[
        "--timeout",
        "5s",
        "--share",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn a_config_file_that_cannot_be_understood_stops_the_run() {
    let scratch = Scratch::new("badconfig");
    fs::write(scratch.path("config.toml"), "[limits]\na = lots\n").unwrap();
    let out = scratch.run(&["--share", "a", "--", "no-such-program-here"]);
    assert_eq!(out.status.code(), Some(125));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("config.toml") && said.contains("line 2"),
        "{said}"
    );
}

#[test]
fn doctor_checks_shows_and_explains() {
    let scratch = Scratch::new("doctor");
    let out = scratch.run(&["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    for part in [
        "Checks",
        "ok    locking",
        "Nothing is held",
        "How to use it",
    ] {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
    // It leaves nothing behind in the lock folder.
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn doctor_gives_data_and_shows_what_is_held() {
    let scratch = Scratch::new("doctor-json");
    let marker = scratch.path("first-started");
    let mut first = scratch.start(&with(&["--alone", "a", "--"], &busy(&marker, 20)));
    wait_for(&marker);

    let out = scratch.run(&["doctor", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        data["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ok"] == true)
    );
    assert_eq!(data["now"]["resources"][0]["name"], "a");
    assert_eq!(data["now"]["resources"][0]["holders"][0]["pid"], first.id());
    assert!(data["guide"].as_str().unwrap().contains("--alone"));

    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
fn doctor_exits_1_when_a_check_fails() {
    let scratch = Scratch::new("doctor-bad");
    fs::write(scratch.path("config.toml"), "[limits]\na = lots\n").unwrap();
    let out = scratch.run(&["doctor"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("FAIL  limits") && text.contains("What to do:"),
        "{text}"
    );
}

/// Starts `hold` and reads its one line. The child keeps its end of the pipe open.
#[cfg(windows)]
fn start_hold(scratch: &Scratch, args: &[&str]) -> (Child, String) {
    use std::io::{BufRead, BufReader};
    let mut child = scratch
        .tool(&with_strs(&["hold"], args))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line.trim().to_string())
}

#[cfg(windows)]
fn with_strs<'a>(head: &[&'a str], tail: &[&'a str]) -> Vec<&'a str> {
    head.iter().chain(tail).copied().collect()
}

#[cfg(windows)]
#[test]
fn hold_says_when_it_holds_and_keeps_the_lock_until_it_is_ended() {
    let scratch = Scratch::new("hold");
    let me = std::process::id().to_string();
    let (mut held, line) = start_hold(
        &scratch,
        &[
            "--alone",
            "a",
            "--share",
            "b",
            "--owner",
            &me,
            "--note",
            "full tier",
        ],
    );
    assert_eq!(line, "held a:alone,b:share");

    let out = scratch.run(&[
        "--timeout",
        "0",
        "--share",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(124));
    let out = scratch.run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&format!("held alone by pid {}", held.id()))
            && text.contains(&format!("full tier (held for pid {me})")),
        "{text}"
    );

    held.kill().unwrap();
    held.wait().unwrap();
    let out = scratch.run(&[
        "--timeout",
        "5s",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn hold_lets_go_when_its_owner_ends() {
    let scratch = Scratch::new("hold-owner");
    let marker = scratch.path("owner-started");
    let owner_command = busy(&marker, 3);
    let mut owner = Command::new(&owner_command[0])
        .args(&owner_command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&marker);
    let (mut held, line) = start_hold(
        &scratch,
        &["--alone", "a", "--owner", &owner.id().to_string()],
    );
    assert_eq!(line, "held a:alone");

    owner.wait().unwrap();
    assert_eq!(held.wait().unwrap().code(), Some(0));
    let out = scratch.run(&[
        "--timeout",
        "0",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
}

/// With no owner named, the owner is whatever started `hold`: here a shell that leaves it
/// running behind and ends.
#[cfg(windows)]
#[test]
fn hold_is_owned_by_the_process_that_started_it() {
    let scratch = Scratch::new("hold-parent");
    let tool = env!("CARGO_BIN_EXE_syslockrun");
    let script = scratch.path("leave.bat");
    fs::write(
        &script,
        format!(
            "@echo off\r\nstart /b \"\" \"{tool}\" hold --alone a\r\nping -n 3 127.0.0.1 >nul\r\n"
        ),
    )
    .unwrap();
    let mut shell = Command::new("cmd")
        .args(["/c", script.to_str().unwrap()])
        .env("SYSLOCKRUN_DIR", &scratch.0)
        .env_remove("SYSLOCKRUN_HELD")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Held while the shell lives...
    let start = Instant::now();
    loop {
        let out = scratch.run(&[
            "--timeout",
            "0",
            "--alone",
            "a",
            "--",
            "cmd",
            "/c",
            "exit 0",
        ]);
        if out.status.code() == Some(124) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "hold never took the lock"
        );
        sleep(Duration::from_millis(50));
    }
    // ...and free once it has ended.
    shell.wait().unwrap();
    let out = scratch.run(&[
        "--timeout",
        "5s",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn hold_for_a_process_that_is_not_running_holds_nothing() {
    let scratch = Scratch::new("hold-nobody");
    let out = scratch.run(&["hold", "--alone", "a", "--owner", "4294967294"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(out.stdout.is_empty());
    let out = scratch.run(&[
        "--timeout",
        "0",
        "--alone",
        "a",
        "--",
        "cmd",
        "/c",
        "exit 0",
    ]);
    assert_eq!(out.status.code(), Some(0));
}

#[cfg(windows)]
#[test]
fn hold_times_out_like_a_run() {
    let scratch = Scratch::new("hold-timeout");
    let me = std::process::id().to_string();
    let (mut first, _) = start_hold(&scratch, &["--alone", "a", "--owner", &me]);
    let out = scratch.run(&["hold", "--alone", "a", "--owner", &me, "--timeout", "1s"]);
    assert_eq!(out.status.code(), Some(124));
    assert!(out.stdout.is_empty(), "nothing is said to be held");
    first.kill().unwrap();
    first.wait().unwrap();
}
