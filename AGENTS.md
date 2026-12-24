# AGENTS.md — instructions for AI coding agents

## Project

Tophat is a Rust port of the Mocktail/Nightcap Roblox launcher for Linux
(<https://github.com/komaruworld/mocktail>, <https://github.com/CoderDayton/nightcap>).
It runs Roblox's Android client on Linux and Windows without depending on an
external launcher. It is a sibling project of Ruststrap
(<https://github.com/nemesisprojectstudios/Ruststrap>), which drives those
launchers from the outside.

Current state: Roblox is playable on Linux; on Windows the one game tested
disconnects with error 304. The milestone 2 payload pipeline is implemented,
including the readiness canary (`src/canary.rs`). Milestone 3 is current and has runtime paths, activation, launch parsing, linker symbol policy and
registry, the Bionic sysconf, large-file, stdio, errno, fortify, locale,
path, pthread, signal and host-libc adapters, headless Android/media/system
and fail-closed graphics stubs, runtime command-line parsing, startup C ABI
shims with filtered symbol resolution,
ELF program-header inspection, dynamic/relocation parsing, and sparse
non-executable ELF memory images with dynamic relocation, Unix
executable ELF mapping with relocated entry/init metadata, a safe JNI core
model with class/method registries, thread attachment, object/reference and
field storage, boxed arrays, modified UTF-8 strings, C-compatible JNI ABI
layouts, and live host-side callbacks for objects, references, fields, arrays,
strings and exceptions. The JNI layer also supports host-registered
pseudo-Java method handlers, instance/static/nonvirtual/constructor dispatch,
plain/`V`/`A` call forms, getter/field fallback, direct buffers and critical
array access. Guest startup composition attaches the main thread, supports
Nightcap's default constructor skip, explicit replay/finalization, validated
`JNI_OnLoad` calls, and restores VM/environment function tables afterward;
synthetic tests do not execute Roblox code, while the explicit real-payload
probe replays constructors and validates the headless startup sequence.
Nightcap-compatible
display/window size handoff and a non-sensitive Roblox JNI bridge provide
stable singleton Android objects, common constants, display dimensions and safe primitive
results while preserving field/handler priority. Named instance/static fields
and an eager Nightcap-compatible Android object graph provide stable context,
window, surface, package and display relationships without signature-specific
duplicates. Exact-signature argument handling covers service selection, feature
queries, identity hashes, native-helper lookup and dialog IDs; numeric getter
results are coerced to the JNI return type. Identity, attestation, audio,
graphics and other unsupported calls remain fail-closed. Local ELF dependencies
are mapped dependency-first by the opt-in `GuestLibrary::load_with_dependencies`
path, with cycle, link, path-traversal and ELF-identity checks. `tophat runtime
load` remains inspection-only and never calls `initialize`; `tophat runtime
initialize <library.so>` is the explicit live-test path for dependency mapping,
constructor replay and the headless startup sequence through app-bridge app
start, V2 initialization, task scheduler foreground, StartApp, Lua startup, and
AppReady. The real Roblox 2.749.1427 payload passes this probe (2,361 constructors
and JNI 1.6), including its Bionic `dl_iterate_phdr` bridge and destructor-safe
pthread TLS cleanup. Pending JNI exceptions are rejected after guest
initialization and each startup call. Guest process-destructor and
thread-local destructor ownership, idempotent finalization, and the
active-payload `tophat launch` path are implemented. Once a guest has started,
the probe and `tophat launch` must end with `_exit`: Roblox's worker threads
cannot be joined, so never finalize or unmap a running guest. This path
is validated with the real payload; full guest lifecycle coverage and the remaining
Roblox-specific JNI host bridges are still pending. On Windows the same runtime runs on
`src/runtime/windows/winlibc/`, a Linux C library on Win32; read `docs/windows.md` before
changing it. Declare every function Roblox calls or is called through as
`extern "sysv64"`, never `extern "C"`, and variadic ones with `guest_variadic!`.
Owner decisions and the next
steps are in `pickup.md`. The roadmap lives in `docs/roadmap.md`.

## Binding directives

- **Primary reference: Nightcap** (<https://github.com/CoderDayton/nightcap>),
  not upstream Mocktail, wherever the two differ. Nightcap is the better
  launcher feature-wise and overall; its config schema, patches and docs win.
  Assembly (`.S`) files may stay; the port target is C, C++ and Python.
- **UI: egui is preferred.** Reuse Ruststrap's UI layout (`src/ui.rs` in the
  Ruststrap repo): nav panel + pages + bottom action bar, uniform button
  sizes, tile grid. It is designed to be expandable.
- **No releases**: do not push a new tag or trigger a release until a minimal
  working launcher exists, or something explicitly needs testing.

## Mental model (binding)

- Minimal, functional, light on resources. One small binary; no daemons, no
  tray, no auto-updater unless a milestone explicitly adds one.
- Reuse before writing. Prefer code already in this repo or in Ruststrap
  over new code. Standard library over dependencies. No dependency without
  a concrete reason.
- Smallest complete change. Finish every part a change touches (callers,
  tests). No speculative abstractions, options, or "for later" code.
- New non-trivial logic (a branch, a parser, a download path) ships with one
  small unit test. Trivial changes need none.
- No code comments except the why the code cannot show, in one line.

## Code reuse (binding)

Foundations reused from Ruststrap (keep their MPL-2.0 SPDX headers, do not
relicense them):

| Tophat file | Ruststrap origin | Notes |
|---|---|---|
| `src/logger.rs` | `src/logger.rs` | rolling log file + in-memory ring |
| `src/memory.rs` | `src/memory.rs` | allocator tuning, idle release, trims |
| `src/paths.rs` | adapted | Tophat directory layout |
| `src/state.rs` | adapted | JSON state stores (atomic writes) |
| `src/lock.rs` | `src/lock.rs` | stale-tolerant single-instance lock |
| `src/progress.rs` | `src/progress.rs` | shared progress slot |
| `src/http.rs` | `src/http.rs` | one shared agent + streaming MD5 |
| `src/gamejoin.rs` | `src/gamejoin.rs` | launch-URI parsing/translation |
| `src/roblox_settings.rs` | from `src/gbs.rs` | Roblox's settings file, edited as text |
| `src/flags.rs` | from `src/fastflags.rs` | allowlist and lenient import of fast flags |
| `src/yamlcfg.rs` | from `src/mocktail.rs` | comment-preserving YAML scalar editor |

When a milestone needs a capability Ruststrap already has (fast flags,
packages, deployment channels, GBS editor, Sober/Mocktail flatpak flows),
port it from the Ruststrap repo instead of redesigning it. Ruststrap lives
at `/workspace/github__nemesisprojectstudios__Ruststrap` in the development
sandbox; clone it elsewhere if absent.

## Memory hygiene (binding)

Read `docs/memory.md` before touching allocation, threading, HTTP, logging,
or the release profile. The rules there are verified measurements, not
opinions: allocator tuning before anything allocates, idle release from a
background thread, one HTTP agent, small worker stacks, streaming downloads,
capped logs, the `opt-level = "s"` release profile. Do not use mimalloc on
glibc Linux, do not use wgpu for UI, do not set `panic = "abort"`.

## CI and releases (binding)

- `.github/workflows/ci.yml`: format, clippy (`-D warnings`), tests, release
  build on pushes to `main`, pull requests, and `workflow_dispatch`. All
  must pass before pushing.
- Run `scripts/check-windows.sh` before pushing a change to `src/`: it lints and
  tests Linux and Windows from Linux. Functions that Roblox calls are
  `extern "sysv64"`, never `extern "C"`. Keep code for one system out of the
  other's build with `#[cfg]`; see `docs/windows.md`. Code that only runs on
  Windows lives in `src/runtime/windows/`.
- `.github/workflows/release.yml`: on `v*` tag pushes, builds release
  archives for all target platforms and attaches them to a GitHub release.
  Tags ending in `-experimental` create a **pre-release** (titled
  `Tophat <tag> (experimental)`, never marked latest). The first tag is
  `v0.0.1-beta-experimental`.
- Bump `Cargo.toml` version when tagging; keep `Cargo.lock` in sync
  (CI builds with `--locked`).
- **Never use `actions/upload-artifact`** in any workflow. Actions artifacts
  collect quickly, eat the storage quota, and make build flows fail. Publish
  release binaries directly to the GitHub release, as `release.yml` does.

## Delivery (binding)

- Work straight on `main`. No branches, no pull requests, no drafts.
- Commit focused changes with descriptive messages; push to `main`.
- Tag releases only on purpose: version bump + `v*` tag + push.

## Documentation (binding)

- `docs/` holds human-readable documentation (roadmap, memory guidelines,
  design notes). Keep it accurate as milestones land.
- This file is the AI/LLM-readable instruction set. Keep instructions here
  atomic and imperative; put rationale in `docs/`.

## Licensing (binding)

- New Tophat code: Apache-2.0 (matches upstream Mocktail; see `LICENSE`).
- Files reused from Ruststrap keep their MPL-2.0 SPDX headers and remain
  MPL-2.0. Do not strip or change those headers. New files carry an
  Apache-2.0 SPDX header.
- `src/android_reloc.rs` is MIT-licensed derived code from mcpelauncher-linker.
  Keep its SPDX header and the full notice in `docs/credits.md`.
