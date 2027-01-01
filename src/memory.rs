// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Memory hygiene: handing freed memory back to the OS at the right moments.
//!
//! Measured on Windows, a GUI process that only allocates during bursts
//! (jobs, downloads) keeps the allocator's freed pages and its start-up
//! peak in the working set long after the work is done. Three cheap
//! counters:
//!
//! * tune the allocator once, before anything allocates much (Windows);
//! * trim once after the window and its graphics are up (start-up peak);
//! * from a background thread, call into the allocator and trim the
//!   working set while the UI sits idle between jobs.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use crate::logger;

/// Seconds between idle ticks; a full release every [RELEASE_EVERY] ticks.
const TICK_SECS: u64 = 10;
const RELEASE_EVERY: u32 = 6;

/// How many jobs are running right now (busy flag mirrors of the UI).
static ACTIVE_JOBS: AtomicU32 = AtomicU32::new(0);

/// Scoped marker for UI work: the idle releaser skips full releases while
/// any guard is alive. Cheap and panic-safe; used by `spawn_job`.
pub struct BusyGuard;

impl BusyGuard {
    pub fn new() -> BusyGuard {
        ACTIVE_JOBS.fetch_add(1, Relaxed);
        BusyGuard
    }
}

impl Default for BusyGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        ACTIVE_JOBS.fetch_sub(1, Relaxed);
    }
}

/// Allocator settings for a small idle footprint, set before anything much
/// is allocated. Windows only (Linux keeps the system allocator).
///
/// * commit page memory when it is first touched, not a whole page run up
///   front (most of the saving: start-up touches many size classes once);
/// * return freed memory to the system at once, not a second later.
#[cfg(windows)]
pub fn tune_allocator(_runs_roblox: bool) -> bool {
    // mimalloc v3 option numbers (mimalloc.h `mi_option_e`), matching the
    // libmimalloc-sys 0.1.x bundled mimalloc 3.x.
    const PURGE_DELAY: i32 = 15;
    const PAGE_COMMIT_ON_DEMAND: i32 = 40;
    // SAFETY: option numbers are valid for the bundled mimalloc version.
    unsafe {
        libmimalloc_sys::mi_option_set(PAGE_COMMIT_ON_DEMAND, 1);
        libmimalloc_sys::mi_option_set(PURGE_DELAY, 0);
    }
    false
}

/// glibc malloc tuning, set before any thread exists (after that it has no
/// effect):
///
/// * cap the per-thread arenas at 2. glibc defaults to 8 x CPU count, each
///   arena a 64 MiB-aligned region that holds its freed memory for itself;
///   threads then fragment across arenas and RSS ratchets up while the heap
///   looks mostly free. Two arenas keep the few worker threads
///   sharing one pool, so `malloc_trim` in the idle releaser reaches it.
/// * pin the mmap threshold at 256 KiB. glibc otherwise adapts it upward
///   whenever a large block is freed (up to 32 MiB), so big job buffers get
///   recycled from the heap instead of returned; pinned, every allocation
///   over 256 KiB is its own mapping and disappears on free. The trim
///   threshold stays at its 128 KiB default so the heap top is handed back
///   just as eagerly as before.
/// * opt this process out of transparent huge pages. Arena regions are
///   64 MiB-aligned, and on THP=always systems khugepaged collapses their
///   sparse heap into 2 MiB pages - a few MiB of lightly used heap then
///   shows up as fully resident huge pages, a stable RSS jump. 4 KiB pages
///   only pay for what is touched; a no-op on THP=madvise systems.
///
/// Roblox gets the opposite, because its many threads allocate all the time:
/// more arenas, so they do not wait for each other, and large blocks from the
/// heap, which keeps what they free. Otherwise each one is mapped, zeroed and
/// unmapped again, and every unmapping interrupts all other cores.
///
/// Explicit MALLOC_* environment variables win over these defaults.
///
/// Returns whether huge pages are off now, because the log is not open yet.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn tune_allocator(runs_roblox: bool) -> bool {
    const MIB: std::ffi::c_int = 1024 * 1024;
    let (arenas, mmap_threshold, trim_threshold) = if runs_roblox {
        (8, 32 * MIB, 256 * MIB)
    } else {
        (2, MIB / 4, MIB / 8)
    };
    // SAFETY: mallopt only adjusts allocator parameters, and prctl with
    // PR_SET_THP_DISABLE only changes huge-page policy for this process;
    // any thread may call either, and the process is single-threaded here.
    unsafe {
        for (variable, option, value) in [
            ("MALLOC_ARENA_MAX", libc::M_ARENA_MAX, arenas),
            (
                "MALLOC_MMAP_THRESHOLD_",
                libc::M_MMAP_THRESHOLD,
                mmap_threshold,
            ),
            (
                "MALLOC_TRIM_THRESHOLD_",
                libc::M_TRIM_THRESHOLD,
                trim_threshold,
            ),
        ] {
            if std::env::var_os(variable).is_none() {
                libc::mallopt(option, value);
            }
        }
        if runs_roblox && std::env::var_os("MALLOC_TOP_PAD_").is_none() {
            libc::mallopt(libc::M_TOP_PAD, 4 * MIB);
        }
        prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0) == 0
    }
}

/// PR_SET_THP_DISABLE from linux/prctl.h; not exported by libc for
/// desktop gnu targets.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const PR_SET_THP_DISABLE: std::ffi::c_int = 41;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn prctl(option: std::ffi::c_int, ...) -> std::ffi::c_int;
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"))))]
pub fn tune_allocator(_runs_roblox: bool) -> bool {
    false
}

/// Aggregates /proc/self/smaps RSS by mapping path, largest first. The way
/// to answer "what is the rest of the RSS?" on Linux: the graphics driver,
/// shared libraries and heap show up separately, and shared pages (counted
/// by `ps`) can be told apart from private ones. Streams the file line by
/// line so parsing itself never holds a copy of it.
#[cfg(target_os = "linux")]
fn smaps_top(limit: usize) -> Vec<(String, u64)> {
    use std::collections::HashMap;
    use std::io::BufRead;
    let Ok(file) = std::fs::File::open("/proc/self/smaps") else {
        return Vec::new();
    };
    let mut by_name: HashMap<String, u64> = HashMap::new();
    let mut current = String::from("[anon]");
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 5
            && fields[0].contains('-')
            && fields[1]
                .chars()
                .all(|c| matches!(c, 'r' | 'w' | 'x' | 's' | 'p' | '-'))
        {
            current = fields
                .get(5)
                .map(|p| (*p).to_string())
                .unwrap_or_else(|| "[anon]".into());
        } else if fields.first() == Some(&"Rss:") {
            let kb: u64 = fields.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            *by_name.entry(current.clone()).or_default() += kb;
        }
    }
    let mut rows: Vec<(String, u64)> = by_name.into_iter().collect();
    rows.sort_by_key(|(_, kb)| std::cmp::Reverse(*kb));
    rows.truncate(limit);
    rows
}

/// Reads /proc/self/smaps_rollup: (RSS, private) in kB. Private memory is
/// what this process would free if it exited - the honest figure shared
/// libraries and the GPU driver inflate out of `ps`'s RSS.
#[cfg(target_os = "linux")]
fn rollup_kb() -> Option<(u64, u64)> {
    use std::io::BufRead;
    let file = std::fs::File::open("/proc/self/smaps_rollup").ok()?;
    let (mut rss, mut private) = (0u64, 0u64);
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let mut fields = line.split_whitespace();
        match (fields.next(), fields.next().and_then(|v| v.parse().ok())) {
            (Some("Rss:"), Some(kb)) => rss = kb,
            (Some("Private_Clean:"), Some(kb)) => private += kb,
            (Some("Private_Dirty:"), Some(kb)) => private += kb,
            _ => {}
        }
    }
    Some((rss, private))
}

/// How much of this process is in RAM right now (its working set), in MB.
/// 0 when the platform query is unavailable.
pub fn working_set_mb() -> u64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set: usize,
            working_set: usize,
            quota_peak_paged_pool: usize,
            quota_paged_pool: usize,
            quota_peak_non_paged_pool: usize,
            quota_non_paged_pool: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
        }
        let mut c = Counters {
            cb: std::mem::size_of::<Counters>() as u32,
            ..Default::default()
        };
        // SAFETY: `c` is a correctly sized PROCESS_MEMORY_COUNTERS for this call.
        if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0 {
            (c.working_set / (1024 * 1024)) as u64
        } else {
            0
        }
    }
    #[cfg(not(windows))]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
        let fields: Vec<&str> = statm.split_whitespace().collect();
        let pages: u64 = fields.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        pages * 4 / 1024
    }
}

/// Hand memory the allocator is holding but not using back to the system.
/// Cheap when there is nothing to return; safe to call any time.
pub fn release_unused_memory() {
    #[cfg(windows)]
    // SAFETY: no allocation between now and the collect call below.
    unsafe {
        libmimalloc_sys::mi_collect(true)
    };
    trim_working_set();
}

/// Hand back the free pages currently mapped into the process.
#[cfg(windows)]
fn trim_working_set() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSize(process: isize, min: usize, max: usize) -> i32;
    }
    // SAFETY: (-1, -1) is the documented "empty the working set" request for
    // the calling process; it changes no limits and no pages are lost.
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// On glibc, C libraries (the graphics driver, fontconfig) allocate with
/// malloc, which keeps what they free for reuse; this hands those pages
/// back too. Cheap no-op elsewhere.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_working_set() {
    // SAFETY: malloc_trim only releases free memory; any thread may call it.
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"))))]
fn trim_working_set() {}

/// One-line memory figure for log messages: RSS plus private memory where
/// available (Linux), the working set otherwise.
#[cfg(target_os = "linux")]
fn memory_now() -> String {
    match rollup_kb() {
        Some((rss, private)) => format!("RSS {} MB, private {} MB", rss / 1024, private / 1024),
        None => format!("working set {} MB", working_set_mb()),
    }
}

#[cfg(not(target_os = "linux"))]
fn memory_now() -> String {
    format!("working set {} MB", working_set_mb())
}

/// Hands back what Roblox freed, on a thread of its own. Takes about 14 ms, so it
/// is not for the middle of a game. Windows keeps the pages in use: emptying the
/// working set would make the next click load all of them again.
pub fn release_after_loading() {
    std::thread::spawn(|| {
        let before = working_set_mb();
        #[cfg(windows)]
        // SAFETY: only frees memory that nothing uses.
        unsafe {
            libmimalloc_sys::mi_collect(true)
        };
        #[cfg(not(windows))]
        release_unused_memory();
        let after = working_set_mb();
        logger::info(&format!(
            "Memory: released {} MB, {after} MB in use",
            before.saturating_sub(after)
        ));
    });
}

/// First trim shortly after the window and its graphics come up: loading
/// the graphics driver touches memory nothing touches again. Runs on a
/// thread of its own so the first frame never waits for it. On Linux the
/// post-trim working set is broken down by mapping once, so the log shows
/// what the RSS actually consists of (driver, shared libraries, heap...).
pub fn trim_after_graphics_setup() {
    std::thread::Builder::new()
        .name("tophat-trim".into())
        .stack_size(64 * 1024)
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(1500));
            #[cfg(not(windows))]
            release_unused_memory();
            #[cfg(target_os = "linux")]
            {
                logger::info(&format!("Memory: after start-up trim, {}", memory_now()));
                for (name, kb) in smaps_top(8) {
                    logger::info(&format!("Memory: {kb:>6} kB {name}"));
                }
            }
        })
        .ok();
}

/// Background releaser for a UI that sits idle between jobs: a window with
/// nothing to do may not call into the allocator for a long time, so freed
/// pages stay in RAM. Every tick nudges the allocator (cheap when there is
/// nothing to hand back); every [RELEASE_EVERY] idle ticks does a full
/// release and logs the working set so the effect is verifiable.
pub fn start_idle_releaser() {
    std::thread::Builder::new()
        .name("idle-memory".into())
        .stack_size(64 * 1024)
        .spawn(|| {
            let mut idle_ticks = 0u32;
            loop {
                std::thread::sleep(Duration::from_secs(TICK_SECS));
                #[cfg(windows)]
                // SAFETY: no allocation between now and the collect call.
                unsafe {
                    libmimalloc_sys::mi_collect(false)
                };
                if ACTIVE_JOBS.load(Relaxed) > 0 {
                    idle_ticks = 0;
                    continue;
                }
                idle_ticks += 1;
                // Windows would take the whole program out of RAM, and the next
                // click would have to load it again.
                if cfg!(not(windows)) && idle_ticks.is_multiple_of(RELEASE_EVERY) {
                    release_unused_memory();
                    logger::info(&format!("Memory: released unused pages, {}", memory_now()));
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_set_is_reported_or_zero() {
        // Either a real value or 0 (unsupported platform); never a panic.
        let value = working_set_mb();
        assert!(value < 64 * 1024);
    }

    #[test]
    fn busy_guard_counts() {
        assert_eq!(ACTIVE_JOBS.load(Relaxed), 0);
        {
            let _guard = BusyGuard::new();
            assert_eq!(ACTIVE_JOBS.load(Relaxed), 1);
        }
        assert_eq!(ACTIVE_JOBS.load(Relaxed), 0);
    }

    #[test]
    fn release_is_safe_to_call() {
        release_unused_memory();
    }

    #[test]
    fn allocator_tuning_is_safe_to_call() {
        tune_allocator(true);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn smaps_report_names_libraries_and_totals_sane() {
        let rows = smaps_top(8);
        assert!(!rows.is_empty());
        assert!(rows.len() <= 8);
        assert!(rows.iter().any(|(name, kb)| !kb.to_string().is_empty()
            && (name.contains(".so") || name.starts_with('['))));
        let total: u64 = rows.iter().map(|(_, kb)| kb).sum();
        assert!(total > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rollup_reports_rss_and_private() {
        let (rss, private) = rollup_kb().expect("smaps_rollup readable");
        assert!(rss > 0);
        assert!(private > 0 && private <= rss);
        assert!(!memory_now().is_empty());
    }
}
