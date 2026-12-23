# Tophat

A Rust port of the [Mocktail](https://github.com/komaruworld/mocktail) /
[Nightcap](https://github.com/CoderDayton/nightcap) Roblox launcher for
Linux. It runs Roblox's Android client on Linux and Windows without depending
on an external launcher.

**Status: milestone 2 payload pipeline implemented; milestone 3 runtime
foundations underway.** The crate includes verified APK/payload handling,
runtime paths and activation, launch parsing, command-line parsing, linker
policy, Bionic adapters, ELF dynamic/relocation inspection, and a headless
JNI/pseudo-Java runtime with synthetic dispatch tests and a Nightcap-compatible
Android object graph. Opt-in local ELF dependency composition and an explicit
`runtime initialize` live probe are implemented. The probe replays the payload
constructors and runs the headless JNI startup sequence through app-bridge app
start, V2 initialization, task scheduler foreground, StartApp, Lua startup, and
AppReady; the real Roblox 2.749.1427 payload passed this startup check, including
the Bionic `dl_iterate_phdr` bridge and destructor-safe pthread TLS cleanup.
Pending JNI exceptions are rejected after guest initialization and each startup
call. Guest process-destructor ownership, idempotent finalization, and an
active-payload `launch` path are implemented; real-payload teardown validation
and the remaining Roblox-specific host bridges are still pending. See
[docs/roadmap.md](docs/roadmap.md).

Sibling project: [Ruststrap](https://github.com/nemesisprojectstudios/Ruststrap),
which drives Mocktail/Nightcap/Sober from the outside. Tophat reuses much of
Ruststrap's foundation code.

## Layout

```
src/
  ui.rs        the window: install, play and edit settings
  settings.rs  table of all settings and the files they live in
  roblox_settings.rs  editor for Roblox's own settings file (from Ruststrap)
  startup.rs          startup times in the log
  updates.rs          looking for new versions
  desktop.rs          app menu entry and Roblox links
  runtime/store.rs    buying Robux in the browser
  history.rs          servers played on last
  flags.rs            fast flag import, checks and other launchers' files
  profiles.rs         saved sets of fast flags and settings
  install.rs   downloads, checks and activates Roblox for the window
  main.rs      CLI for payload, inspection and runtime commands
  elfid.rs     pure-Rust ELF identity and dynamic-table inspection
  android_reloc.rs  MIT-licensed Android APS2 relocation decoder
  runtime/     paths, launch parsing and Bionic/linker shims
  runtime/windows/    all code that only runs on Windows: the Linux C library
                      that Roblox expects, WASAPI, WebView2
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
  credits.md   ported-source and pure-Rust dependency credits
  memory.md    resource-usage guidelines (binding)
  windows.md   how the Android client runs on Windows
AGENTS.md      instructions for AI coding agents (binding)
scripts/check-windows.sh  checks Linux and Windows from Linux
.github/workflows/
  ci.yml       format + clippy + tests + release build (main, PRs, dispatch)
  release.yml  tag pushes build all platforms; -experimental tags are
               pre-releases
```

## Using it

Run `tophat` without arguments. The window installs Roblox, starts it and
changes all settings. It needs a graphics card with Vulkan.

**On Windows**, how the Android app runs there is in
[docs/windows.md](docs/windows.md).

## Building

```sh
cargo build --release          # Linux
cargo build --release --target x86_64-pc-windows-msvc   # Windows
cargo test                     # unit tests
```

Both need an x86-64 processor and Rust 1.88 or newer.

## Releases

Push a `v*` tag to build and publish release archives for all target
platforms. A tag ending in `-experimental` publishes a pre-release instead
(of the form `v0.0.1-beta-experimental`). The version in `Cargo.toml` must
match the tag.

## Licensing

New Tophat code is Apache-2.0 (matching upstream Mocktail; see `LICENSE`).
Files reused from Ruststrap keep their original MPL-2.0 SPDX headers and
remain MPL-2.0 — see the table in `AGENTS.md`.
