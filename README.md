# syslockrun

Run a command while holding machine-wide named locks.

```
syslockrun --alone ubt --share machine -- build.bat
```

Several agents or people working in separate checkouts on one machine use it so that
builds, timing-sensitive tests and desktop automation do not run over each other.

## How it works

A resource is any name you choose. A job takes each resource it needs in one of two ways:

- `--alone <name>`: nobody else has it while the command runs;
- `--share <name>`: others may share it, but nobody has it alone.

It waits until it has all of them, runs the command, and frees them when the command
ends. The exit code is the command's.

| Job | Command |
|---|---|
| A timing or performance test | `syslockrun --alone machine -- <command>` |
| A build | `syslockrun --share machine --alone ubt -- <command>` |
| A cook or other heavy run | `syslockrun --share machine -- <command>` |
| A screenshot or UI automation | `syslockrun --alone desktop --share machine -- <command>` |

The operating system holds the locks, so one is freed the moment its holder ends, however
it ends. There is no service to run and nothing to clean up. If `syslockrun` is killed,
everything its command started is ended with it.

## Start here

```
syslockrun doctor
```

checks that locking works on this machine, shows what is held, and prints a guide,
including a block to paste into a project's instructions for agents. `syslockrun --help`
lists every option.

## Waiting

While a job waits it says who is in the way, on standard error:

```
syslockrun: waiting for ubt (alone)
syslockrun:   held alone by pid 4120 for 3m: build.bat  (in D:\repos\proj)
```

`--timeout 30m` (or `45s`, `2h`, a plain number of seconds) gives up after that long;
`--timeout 0` tries once. A job that needs a resource alone is not starved by a stream of
sharers: once it waits, new sharers queue behind it. Order among waiters is not promised.

| Exit code | Meaning |
|---|---|
| the command's | the command ran |
| 124 | the wait timed out; nothing ran |
| 125 | `syslockrun` itself failed, or was called wrongly |
| 126 | the command could not be started |
| 127 | the command was not found |

## Who holds what

```
syslockrun status
syslockrun status --json
```

lists each resource that is held or waited for, with every holder's and waiter's process
id, mode, command, folder and age. The JSON form is for tools:

```json
{"resources":[{"name":"ubt","limit":null,
  "holders":[{"pid":4120,"mode":"alone","command":"build.bat","cwd":"D:\\repos\\proj","since":1798400000,"seconds":180}],
  "waiters":[]}]}
```

## Holding without a command

A script that takes a lock, works in its own process and lets go has no one command to
wrap. It holds instead:

```
syslockrun hold --alone machine --note timing-tests
```

`hold` waits like a run, prints one line, `held machine:alone`, and then keeps the locks
until the process that started it ends (or `--owner <pid>`), or until it is ended itself.
Start it with its output piped, read that line, do the work, then end it. If the script
dies, the locks go with it. From PowerShell:

```powershell
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = 'syslockrun'
$start.Arguments = 'hold --alone machine --note timing-tests'
$start.UseShellExecute = $false
$start.RedirectStandardOutput = $true
$hold = [System.Diagnostics.Process]::Start($start)
$line = $hold.StandardOutput.ReadLine()           # "held machine:alone"
if ($line -notlike 'held *') { throw "no lock: exit code $($hold.ExitCode)" }
$env:SYSLOCKRUN_HELD = $line.Substring(5)
try { <# the work #> } finally { $hold.Kill(); $env:SYSLOCKRUN_HELD = $null }
```

## Runs inside runs

A command run under `syslockrun` is told what is held in `SYSLOCKRUN_HELD`
(`machine:share,ubt:alone`). A `syslockrun` it starts does not take those again, so a
build script that locks can call another that locks without waiting on itself. Asking to
have alone what the outer run only shares is refused with 125, as it could never be given.

## Limits

To let only so many jobs share a resource at once, put a `config.toml` in the lock
folder:

```toml
[limits]
machine = 2
```

## Where the locks live

In `%ProgramData%\syslockrun`, as files the operating system locks. Set `SYSLOCKRUN_DIR`
to use another folder; jobs only see each other when they use the same one. Copies of the
program in different places work together, as the folder is all they share.

## Install

Windows only for now. Download `syslockrun.exe` from the
[releases page](https://github.com/karlgluck/syslockrun/releases) and put it on the
`PATH`, or build it with Rust 1.89 or later:

```
cargo install --git https://github.com/karlgluck/syslockrun --tag v0.1.0
```

It builds on Linux and macOS and the locks work there, but a killed `syslockrun` does not
yet end its command on those systems and `hold` is not built for them. A pull request
that adds either is welcome.

## Design

[docs/plan.md](docs/plan.md) has the model, the decisions and what is left out on purpose.

## Licence

MIT. See [LICENSE](LICENSE).
