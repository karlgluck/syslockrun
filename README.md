# syslockrun

Run a command while holding machine-wide named locks.

```
syslockrun --alone ubt --share machine -- build.bat
```

Several agents or people working in separate checkouts on one machine use it so that
builds, timing-sensitive tests and desktop automation do not run over each other.

Status: early. Windows only for now; the design is in [docs/plan.md](docs/plan.md).

## Licence

MIT. See [LICENSE](LICENSE).
