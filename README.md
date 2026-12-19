# Tophat

A Rust port of the [Mocktail](https://github.com/komaruworld/mocktail) /
[Nightcap](https://github.com/CoderDayton/nightcap) Roblox launcher for
Linux. Long-term goal: run Roblox's Android client on Linux without depending
on an external launcher.

**Status: milestone 1 skeleton.** The crate currently carries the reusable
foundations (logging, memory hygiene, JSON state, single-instance lock,
shared HTTP agent, launch-URI parsing, comment-preserving config editing)
with unit tests. The launcher itself arrives with the milestones in
[docs/roadmap.md](docs/roadmap.md).

Sibling project: [Ruststrap](https://github.com/nemesisprojectstudios/Ruststrap),
which drives Mocktail/Nightcap/Sober from the outside. Tophat reuses much of
Ruststrap's foundation code.

## Layout

```
src/
  main.rs      CLI skeleton (--help/--version); grows with the milestones
  logger.rs    rolling log file + in-memory ring (reused from Ruststrap)
  memory.rs    allocator tuning + idle memory release (reused; see docs/memory.md)
  paths.rs     config/data/log directories per OS
  state.rs     JSON state stores with atomic writes (adapted)
  lock.rs      stale-tolerant single-instance lock (reused)
  progress.rs  shared progress slot (reused)
  http.rs      one shared HTTP agent + streaming MD5 (reused)
  gamejoin.rs  Roblox launch-URI parsing/translation (reused)
  yamlcfg.rs   comment-preserving YAML scalar editor (from Ruststrap)
docs/
  roadmap.md   milestones and current status
  memory.md    resource-usage guidelines (binding)
AGENTS.md      instructions for AI coding agents (binding)
.github/workflows/
  ci.yml       format + clippy + tests + release build (main, PRs, dispatch)
  release.yml  tag pushes build all platforms; -experimental tags are
               pre-releases
```

## Building

```sh
cargo build --release          # Linux
cargo build --release --target x86_64-pc-windows-msvc   # Windows
cargo test                     # unit tests
```

## Releases

Push a `v*` tag to build and publish release archives for all target
platforms. A tag ending in `-experimental` publishes a pre-release instead
(of the form `v0.0.1-beta-experimental`). The version in `Cargo.toml` must
match the tag.

## Licensing

New Tophat code is Apache-2.0 (matching upstream Mocktail; see `LICENSE`).
Files reused from Ruststrap keep their original MPL-2.0 SPDX headers and
remain MPL-2.0 — see the table in `AGENTS.md`.
