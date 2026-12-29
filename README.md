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
including a block to paste into a project's instructions for agents.

```
syslockrun hold ...    hold locks for a script that has no one command to wrap
syslockrun status      who holds and who waits
syslockrun --help      every option and exit code
```

## Install

Windows only for now. Download `syslockrun.exe` from the releases page and put it on the
`PATH`, or build it with Rust 1.89 or later:

```
cargo install --path .
```

It builds on Linux and macOS and the locks work there, but a killed `syslockrun` does not
yet end its command on those systems. A pull request that adds this is welcome.

## Design

[docs/plan.md](docs/plan.md) has the model, the decisions and what is left out on purpose.

## Licence

MIT. See [LICENSE](LICENSE).
