# syslockrun: plan

Status: plan. Nothing here is built until a pull request says so.

## The job this is for

Several agents, and sometimes a person, work in separate checkouts of one project on one
Windows machine. Their jobs collide in four ways:

| Case | What the job needs |
|---|---|
| Timing-sensitive tests (network prediction, performance measurement) | A quiet machine: no build and no other heavy run while it measures |
| Heavy processor and disk use (compiling, cooking) | To run beside other heavy jobs up to a limit, and never beside a timing run |
| A build tool that must be the only one running on the machine, such as Unreal's UBT | One at a time, across all checkouts and all projects |
| Screenshots and UI automation with emulated input | The desktop to itself |

**Done when:** one real project runs its build, full-test and capture commands through
`syslockrun` for a week with no build-tool collision and no timing run spoiled by another
checkout's load, and a second project adopts it with no change to the tool.

## The model

A **resource** is a name. A job takes each resource it needs in one of two ways:

- **alone**: nobody else has it;
- **share**: others may share it, up to the resource's limit, but nobody has it alone.

| Job | Takes |
|---|---|
| Timing test | `machine` alone |
| Compile | `machine` share, `ubt` alone |
| Cook or other heavy run | `machine` share |
| Screenshot or UI automation | `desktop` alone, `machine` share |

Names are free and machine-wide. `machine`, `ubt` and `desktop` are a convention that a
project writes in its own instructions; the tool knows none of them. Two projects that both
say `ubt` exclude each other, which is what such a build tool needs.

A name is 1 to 64 characters from `a-z`, `0-9`, `.`, `_` and `-`, starting with a letter or
digit. Upper case is folded to lower.

## The commands

```
syslockrun [--alone <name>]... [--share <name>]... [--timeout <duration>] -- <command> [args]...
syslockrun hold [--alone <name>]... [--share <name>]... [--timeout <duration>] [--owner <pid>] [--note <text>]
syslockrun status [--json]
syslockrun doctor [--json]
syslockrun --help | -h | -?
syslockrun --version
```

### Running a command

- Waits until it has every named resource, runs the command, and frees the resources when
  the command ends, however it ends.
- The exit code is the command's. The tool's own codes follow the `timeout` and `env`
  convention:

  | Code | Meaning |
  |---|---|
  | 124 | Timed out waiting; the command never ran |
  | 125 | The tool itself failed, or was called wrongly |
  | 126 | The command was found but could not be started |
  | 127 | The command was not found |

- `--timeout` takes `45s`, `30m`, `2h` or a bare number of seconds. `0` means try once.
  With no timeout it waits for as long as it takes.
- While it waits it prints to standard error what it is waiting for, who holds it, with what
  command and since when. It prints again when that changes.
- Everything after `--` is the command, passed through unchanged. Output and input are the
  command's own.
- Inside the command, `SYSLOCKRUN_HELD` lists what is held, as `ubt:alone,machine:share`.
  A project's build script can refuse to run without the lock it needs. That is how a
  project makes a lock mandatory; the tool cannot force anyone to use it.
- **Nested runs.** A run started inside another treats what its parent holds as already
  held, so a locked test run can call a locked build without waiting on itself. Asking for
  a resource alone that the parent only shares is an error, because it could never be given.
- A person takes a resource the same way: `syslockrun --alone desktop -- <their tool>`.

### Holding without a command

```
syslockrun hold [--alone <name>]... [--share <name>]... [--timeout <duration>]
                [--owner <pid>] [--note <text>]
```

For a script that takes a lock, does its work in its own process, and lets go: there is no
one command to wrap. `hold` waits like a run, prints one line on standard output,
`held machine:alone,ubt:alone`, and then holds until its owner ends or it is ended itself.

- The owner is the process that started it, or `--owner <pid>`. It is watched from before
  the locks are taken, so a hold for a process that is not running holds nothing.
- The caller starts it with its output piped, reads the line, works, and ends it. If the
  caller dies first, the hold ends with it.
- The caller sets `SYSLOCKRUN_HELD` to the list after `held`, so that runs it starts do
  not wait for what is already held.
- `--note` says what the lock is for; `status` shows it with the owner's process id.
- A timeout exits 124 and prints nothing. Exit code 0 means the owner ended.

This is how a project that already has a lock of its own (a script module with enter and
exit calls, say) moves onto these locks without changing its callers: the module's enter
starts a hold, and its exit ends it.

### `status`

Lists each resource that is held or waited for: who holds it (process id, mode, command,
folder, since when) and who waits. `--json` gives the same as data, for an app to show.
Before it reports a holder it checks that the holder is still alive, and removes records
that are not.

### `doctor`

One command that an agent or a person runs to learn the tool, set it up in a project, and
find out why something is stuck. It prints three parts, and `--json` gives the same as data.

1. **Checks.** The version; where the lock folder is and whether it can be written; a
   self-test that takes a scratch lock, proves a second taker is refused, and proves the
   lock is freed; whether a child can be tied to the run's lifetime here; the limits that
   are set; whether this is a nested run and what it already holds. Each check says pass or
   fail and what to do about a failure.
2. **Now.** What `status` shows, plus anything that looks wrong: a holder older than a day,
   a waiter with no holder.
3. **How to use it.** A short guide written for an agent's instructions file: the model,
   the command, the exit codes, the suggested names, and a block ready to paste into a
   project's instructions with the project's own commands filled in by the reader.

It changes nothing except removing dead records and its own scratch lock.

## Decisions

1. **The operating system holds the lock.** A file lock per resource, which has share and
   alone modes and is freed by the system when the holder dies. No heartbeat, no stale lock,
   nothing to recover.
2. **Lock files live in one machine-wide folder:** `%ProgramData%\syslockrun`, or the folder
   in `SYSLOCKRUN_DIR` when that is set (tests use this). The files are empty and are never
   deleted.
3. **All or nothing.** A job takes all its resources in one attempt or none, then tries
   again shortly. A waiting job never sits on one resource while it waits for another, so
   two jobs cannot deadlock and a waiting build does not use up a share of the machine.
4. **A job that wants a resource alone is not starved.** Each resource has a second file, a
   gate. A job waiting to be alone holds the gate; a new sharer must pass the gate, so it
   waits behind. Jobs already sharing finish, then the waiting job goes. A job waiting for
   several resources alone takes their gates in name order.
5. **Order among waiters is not promised.** Waiters try again every fraction of a second and
   whichever tries first after a release wins, apart from decision 4.
6. **The job dies with the tool.** The tool and everything the command starts are in one
   Windows job object, set to end when the tool does. If the tool is killed, the whole tree
   is ended, so a lock is never free while its job still runs.
7. **A normal end leaves stragglers alone.** When the command itself exits, the lock is
   freed and anything the command left running (a compiler server, say) keeps running, the
   same as it would without the tool.
8. **Ctrl+C goes to the command.** The tool waits for the command to end and passes on its
   exit code. While still waiting for a lock, Ctrl+C ends the tool.
9. **A share limit is per machine,** in `config.toml` in the lock folder (`machine = 2`).
   With no limit, any number may share. A limited resource is a set of slots; a sharer needs
   one free slot.
10. **The holder's record is for people only.** A small file per holder and per waiter says
    who, what command, where and since when. The owner keeps its own record locked, so a
    record that can be locked by someone else is dead and is removed. The record never
    decides who has a resource; the lock does.
11. **The tool never frees, steals or kills.** A stuck holder is shown; a person decides.
12. **No service and no background process.** The tool is one program that exits with its
    command.
13. **Few dependencies.** File locks come from the Rust standard library. Windows calls
    come from `windows-sys`.

## Known limits

- **Nested runs can deadlock each other.** One job holds `a` and starts a run that wants
  `b`, while another holds `b` and starts a run that wants `a`. Take everything a job needs
  in the outer run. A timeout is the backstop, and `doctor` says this.
- **`SYSLOCKRUN_HELD` can be set by hand.** It is a convenience, not a guard.
- **A second user on the machine** may be unable to open lock files the first user made.
  One user per machine is the case this is built for.

## Other systems

Only Windows is built and tested. The file locks and everything else in the standard
library already work on Linux and macOS. What is missing there is decision 6 (ending the
command's tree with the tool) and a checked choice of lock folder. Until someone adds them
the tool builds on those systems, runs, and says in `doctor` that the tree is not tied to
the tool. A pull request that adds them is welcome.

## Not in this plan

Each is one line until a real job asks for it:

- First-come order among waiters; reordering or cancelling waiters by hand.
- A hook that stops an agent running a build tool outside the lock.
- A resource scoped to one checkout.
- Locks across machines.
- Measuring load.
- Installers and packages. A release is the one program file.

## Steps

One pull request each, in this order. Each ships with tests in the same change.

1. **Run under locks.** `--alone`, `--share`, `--timeout`, all-or-nothing taking, the gate,
   the waiting line (resource names only), exit codes, the job object, help.
2. **Records and `status`.** Holder and waiter records; the waiting line names the holder.
3. **Nested runs** and `SYSLOCKRUN_HELD`.
4. **Share limits** and `config.toml`.
5. **`doctor`.**
6. **Checks on every pull request** and a built program attached to each release.

Then the tool is used on the real project: first the build alone, then timing tests and
heavy runs, then the project's scripts refuse unlocked runs, then the week of counting.
What hurt in that week picks the next thing from "Not in this plan".

## Tests

- In one process: two takers of the same resource alone exclude each other; sharers share;
  alone excludes share and the reverse; a job that cannot have everything holds nothing; a
  waiting alone-taker holds off a new sharer.
- With real processes: a second run waits for the first; a run times out with 124 and never
  starts its command; the command's exit code comes back; when the holder is killed, the
  command it started is ended and the next run gets the lock; a batch file runs with its
  arguments unchanged.

## To find out on the real project

- Whether the build tool's own single-instance guard gets in the way when checkouts queue.
- Whether the agent's shell passes the command through unchanged.
- Which of the project's commands are builds, timing runs and captures, and whether it
  already has a lock of its own.
