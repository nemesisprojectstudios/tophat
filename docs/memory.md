# Resource usage guidelines (binding)

Adapted from Ruststrap's `docs/ram-usage-guidelines.md` (which derived these
from measured investigations). They apply to every Tophat milestone and are
enforced in code review, not just documentation.

## Why a Rust process shows more RAM than its data

The working set is roughly, in order of size:

1. **GPU driver memory** mapped into the process (20–40 MB with any
   GPU-rendered UI). Unavoidable; never measured by non-GPU apps.
2. **The allocator holding freed pages.** glibc keeps freed small blocks;
   mimalloc keeps pages in arenas with a purge delay. A bursty app peaks and
   stays at the peak.
3. **Start-up peak pages** nothing touches again (font loading, config
   parsing, shader compilation).
4. Actual program data: usually only a few MB.

The realistic levers are 2 and 3. All of them are implemented in
`src/memory.rs`; do not remove or weaken them.

## The exact measures (already in `src/memory.rs`)

1. **Tune the allocator before anything allocates** (`memory::tune_allocator`,
   called first in `main`):
   - Windows (mimalloc): commit pages on first touch, purge delay 0.
   - glibc Linux: cap per-thread arenas at 2 (`M_ARENA_MAX`), pin the mmap
     threshold at 256 KiB and the trim threshold at its 128 KiB default,
     disable transparent huge pages for the process. Explicit `MALLOC_*`
     environment variables win.
   - **Never use mimalloc on glibc Linux** — it measured worse there.
   `tophat launch` uses other values, made for speed: see `src/memory.rs`. It hands freed memory
   back five seconds after Roblox starts or a game ends, never during a game.
2. **Idle releaser** (`memory::start_idle_releaser`): a background thread
   nudges the allocator every 10 s and does a full release every 6 idle
   ticks, skipping while any `BusyGuard` is alive. Long-running modes must
   start it; a window that repaints nothing cannot do it in the UI loop.
3. **Trim after graphics set-up** (`memory::trim_after_graphics_setup`):
   one release ~1.5 s after start-up, off the first frame, with a Linux
   `/proc/self/smaps` breakdown logged so the RSS composition is visible.
4. **One HTTP agent** (`http::Http::shared`): a single connection pool for
   the whole process; never build an agent per job.
5. **Small worker stacks**: 512 KiB for job threads, 64 KiB for housekeeping
   threads (as the releaser and trim threads use).
6. **Minimal UI stack if a UI happens**: egui with the glow renderer, never
   wgpu; reactive repaints only (`request_repaint_after` tied to real work,
   never a continuous loop).
7. **Stream, don't buffer**: downloads to disk in fixed chunks with a
   running hasher; never `read_to_end` a payload into memory. ELF execution
   mapping uses file-backed segments and bounded relocation writes; release
   the sparse image before creating the final mapping rather than keeping
   two full payload copies alive.
8. **Release profile** (already in `Cargo.toml`): `opt-level = "s"`, `lto`,
   one codegen unit, `strip`. Do **not** set `panic = "abort"` — worker
   threads use `catch_unwind` for crash reporting.
9. **Capped logs**: the in-memory ring is capped and files rotate/prune
   (`src/logger.rs`). Keep it that way.

## How to measure

- Windows: Task Manager → Details → "Memory (private working set)".
- Linux: prefer `smem -P tophat` (USS) or `/proc/<pid>/smaps_rollup` →
  `Private_Clean + Private_Dirty`. `ps` RSS counts shared pages (driver,
  libc, fontconfig) and misleads.
- Measure: idle 30 s after launch; after one full job cycle back to idle;
  after minimize + restore. Compare across runs with the same GPU driver.
- When a number is still high, break it down with `/proc/self/smaps`
  aggregated by mapping path (the start-up trim already logs the top 8).

## What does NOT help (verified)

- wgpu instead of glow — larger GPU stack, slower start.
- mimalloc on Linux/glibc — arena reservation regressed there.
- `panic = "abort"` — saves ~nothing with strip+LTO, breaks `catch_unwind`.
- Chasing the last 10–20 MB below the GPU driver floor.
