// SPDX-License-Identifier: Apache-2.0

//! Settings that depend on this computer, ported from Nightcap's
//! performance_policy.cc, texture_memory_policy.cc and frame_rate_policy.cc.
//! Roblox tunes its Android app for phones; these fit a desktop instead.

#[cfg(windows)]
use super::winlibc as libc;
#[cfg(unix)]
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use crate::roblox_settings::{self, Property};

/// The display's rate in frames per second, which is the limit by default.
static DISPLAY_RATE: OnceLock<u32> = OnceLock::new();

pub fn set_display_rate(hertz: f32) {
    let _ = DISPLAY_RATE.set((hertz.round() as u32).clamp(60, MAXIMUM_SCHEDULER_RATE));
}

/// Whether the limit is one that the main display cannot show.
#[cfg(windows)]
pub fn exceeds_display(limit: Option<&str>) -> bool {
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool()
        && is_above(limit, mode.dmDisplayFrequency)
}

/// A rate of 0 or 1 is Windows' way to say that it does not know.
#[cfg(windows)]
fn is_above(limit: Option<&str>, display_rate: u32) -> bool {
    let limit = limit.and_then(|limit| limit.parse::<u32>().ok());
    display_rate > 1 && limit.is_some_and(|limit| limit > display_rate)
}

const MEBIBYTE: u64 = 1024 * 1024;
/// Roblox's own limit for its scheduler. Its settings menu goes further.
const MAXIMUM_SCHEDULER_RATE: u32 = 240;

/// The processor's cores, without counting hyperthreads twice.
#[cfg(windows)]
fn physical_cores() -> usize {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    let size = std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    let mut bytes = 0;
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut bytes) };
    let mut entries = Vec::with_capacity(bytes as usize / size);
    let cores = unsafe {
        if GetLogicalProcessorInformation(entries.as_mut_ptr(), &mut bytes) == 0 {
            0
        } else {
            entries.set_len(bytes as usize / size);
            entries
                .iter()
                .filter(|entry| entry.Relationship == RelationProcessorCore)
                .count()
        }
    };
    let logical = std::thread::available_parallelism().map_or(1, usize::from);
    if cores == 0 {
        logical
    } else {
        cores.min(logical)
    }
}

/// The cores this process may use, without counting hyperthreads twice.
#[cfg(unix)]
fn physical_cores() -> usize {
    let logical = std::thread::available_parallelism().map_or(1, usize::from);
    let mut allowed: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&allowed);
    if unsafe { libc::sched_getaffinity(0, size, &mut allowed) } != 0 {
        return logical;
    }
    let read = |cpu: usize, name: &str| {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/{name}");
        std::fs::read_to_string(path)
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()
    };
    let cores: Option<BTreeSet<_>> = (0..libc::CPU_SETSIZE as usize)
        .filter(|cpu| unsafe { libc::CPU_ISSET(*cpu, &allowed) })
        .map(|cpu| Some((read(cpu, "physical_package_id")?, read(cpu, "core_id")?)))
        .collect();
    cores.map_or(logical, |cores| cores.len().max(1))
}

fn memory_bytes() -> u64 {
    let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.max(0) as u64 * size.max(0) as u64
}

/// How much Roblox may plan for textures, instead of a phone's 64 MB. None on
/// computers with so little memory that Roblox's own choice fits.
fn texture_budget(memory: u64) -> Option<u64> {
    (memory >= 2048 * MEBIBYTE).then(|| (memory / 8).clamp(256 * MEBIBYTE, 1536 * MEBIBYTE))
}

/// The frame rate Roblox's scheduler is asked to keep, if it takes the limit.
fn scheduler_rate(limit: Option<&str>, display_rate: Option<u32>) -> Option<u32> {
    let rate = match limit {
        None | Some("" | "-1" | "display") => display_rate,
        Some(limit) => limit.parse().ok(),
    };
    rate.filter(|rate| (1..=MAXIMUM_SCHEDULER_RATE).contains(rate))
}

fn settings_for(
    cores: usize,
    memory: u64,
    frame_rate_limit: Option<&str>,
    display_rate: Option<u32>,
    keeps_workers: bool,
) -> Vec<(&'static str, String)> {
    let (minimum, asynchronous) = if keeps_workers {
        (cores, cores)
    } else {
        (0, cores.min(3))
    };
    let mut settings = vec![
        ("FIntTaskSchedulerThreadMin", minimum.to_string()),
        (
            "FIntTaskSchedulerAsyncTasksMinimumThreadCount",
            asynchronous.to_string(),
        ),
        ("FIntTaskSchedulerAutoThreadLimit", cores.to_string()),
        (
            "FIntSmoothClusterTaskQueueMaxParallelTasks",
            cores.to_string(),
        ),
    ];
    // Roblox gives freed memory back at once and soon asks for it again, which
    // costs far more on Windows than on Linux.
    #[cfg(windows)]
    settings.push(("FIntmi_option_purge_delay", "1000".to_string()));
    if let Some(budget) = texture_budget(memory) {
        settings.push(("FIntRenderForceVideoMemorySize", budget.to_string()));
    }
    if let Some(limit) = scheduler_rate(frame_rate_limit, display_rate) {
        settings.push(("DFIntTaskSchedulerTargetFps", limit.to_string()));
    }
    settings
}

/// The limit for Roblox's own settings file, for rates its scheduler refuses.
fn frame_rate_cap(limit: Option<&str>) -> Option<u32> {
    match limit? {
        "unlimited" => Some(9999),
        limit => limit
            .parse()
            .ok()
            .filter(|limit| *limit > MAXIMUM_SCHEDULER_RATE),
    }
}

const MEMORY_CHECK: Duration = Duration::from_millis(500);

/// RAM and swap in use, from `/proc/self/status`.
#[cfg_attr(windows, allow(dead_code))]
fn committed_memory(status: &str) -> Option<u64> {
    let field = |name: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        let kibibytes: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kibibytes * 1024)
    };
    Some(field("VmRSS:")? + field("VmSwap:").unwrap_or(0))
}

/// Closes Roblox when it grows past `performance.memory_limit_mb`, before the
/// whole desktop starts to swap.
pub fn limit_memory() {
    let config = crate::config::load_text();
    let limit = crate::yamlcfg::get(&config, "performance.memory_limit_mb")
        .and_then(|limit| limit.parse::<u64>().ok())
        .filter(|limit| *limit > 0);
    let Some(limit) = limit else {
        return;
    };
    std::thread::spawn(move || loop {
        #[cfg(unix)]
        let used =
            committed_memory(&std::fs::read_to_string("/proc/self/status").unwrap_or_default());
        #[cfg(windows)]
        let used = Some(libc::memory_in_use().1);
        if used.is_some_and(|used| used / MEBIBYTE >= limit) {
            crate::logger::error(&format!(
                "Roblox used more than {limit} MB of RAM; closing (performance.memory_limit_mb)"
            ));
            unsafe { libc::_exit(137) };
        }
        std::thread::sleep(MEMORY_CHECK);
    });
}

const FRAME_RATE_CAP: Property = Property {
    kind: "int",
    name: "FramerateCap",
    axis: None,
};

/// Must run before Roblox reads its settings file.
pub fn write_frame_rate_cap(android_data_root: &Path) {
    let config = crate::config::load_text();
    let limit = crate::yamlcfg::get(&config, "graphics.frame_rate_limit");
    let Some(cap) = frame_rate_cap(limit.as_deref()) else {
        return;
    };
    let file = roblox_settings::file_in(android_data_root);
    let written = roblox_settings::load(&file).and_then(|text| {
        let new = FRAME_RATE_CAP.set(&text, &cap.to_string());
        if new == text {
            return Ok(());
        }
        roblox_settings::save(&file, &new)
    });
    if let Err(error) = written {
        crate::logger::warn(&format!(
            "Cannot set the frame rate limit in Roblox's settings: {error}"
        ));
    }
}

/// Answering at once keeps two threads busy, which is all that two cores have.
fn chooses_steady(setting: Option<&str>, cores: usize) -> bool {
    match setting {
        Some("steady") => true,
        Some("fast") => false,
        _ => cores <= 2,
    }
}

/// Whether the main thread answers Roblox at a steady rate instead of at once.
pub fn is_steady() -> bool {
    let setting = crate::yamlcfg::get(&crate::config::load_text(), "performance.main_thread");
    chooses_steady(setting.as_deref(), physical_cores())
}

/// How long a frame lasts at the frame rate limit.
pub fn frame_time() -> Option<Duration> {
    let limit = crate::yamlcfg::get(&crate::config::load_text(), "graphics.frame_rate_limit");
    let rate = scheduler_rate(limit.as_deref(), DISPLAY_RATE.get().copied())?;
    Some(Duration::from_secs(1) / rate)
}

/// Roblox's settings for this computer, by name.
pub fn settings() -> Vec<(&'static str, String)> {
    let config = crate::config::load_text();
    let limit = crate::yamlcfg::get(&config, "graphics.frame_rate_limit");
    let (cores, memory) = (physical_cores(), memory_bytes());
    crate::logger::info(&format!(
        "Tuning Roblox for {cores} core(s) and {} MB of RAM",
        memory / MEBIBYTE
    ));
    let display_rate = DISPLAY_RATE.get().copied();
    let keeps_workers = crate::yamlcfg::get(&config, "performance.multithreaded_rendering")
        .as_deref()
        == Some("true");
    settings_for(cores, memory, limit.as_deref(), display_rate, keeps_workers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_processors_answer_steadily() {
        assert!(chooses_steady(None, 2) && !chooses_steady(None, 4));
        assert!(chooses_steady(Some("steady"), 8) && !chooses_steady(Some("fast"), 1));
    }

    #[cfg(windows)]
    #[test]
    fn only_a_number_above_a_known_display_rate_exceeds_it() {
        assert!(is_above(Some("120"), 60));
        for (limit, rate) in [("60", 60), ("120", 0), ("120", 1), ("display", 60)] {
            assert!(!is_above(Some(limit), rate), "{limit} at {rate} Hz");
        }
        assert!(!exceeds_display(None));
    }

    #[test]
    fn the_texture_budget_follows_the_memory() {
        assert_eq!(texture_budget(1024 * MEBIBYTE), None);
        assert_eq!(texture_budget(4096 * MEBIBYTE), Some(512 * MEBIBYTE));
        assert_eq!(texture_budget(64 * 1024 * MEBIBYTE), Some(1536 * MEBIBYTE));
    }

    #[test]
    fn high_limits_go_into_the_settings_file() {
        assert_eq!(frame_rate_cap(Some("unlimited")), Some(9999));
        assert_eq!(frame_rate_cap(Some("360")), Some(360));
        for other in [None, Some("display"), Some("144")] {
            assert_eq!(frame_rate_cap(other), None);
        }
    }

    #[test]
    fn the_memory_limit_counts_ram_and_swap() {
        let status = "Name:\ttophat\nVmRSS:\t  2048 kB\nVmSwap:\t    1024 kB\nThreads:\t3\n";
        assert_eq!(committed_memory(status), Some(3 * MEBIBYTE));
        assert_eq!(committed_memory("VmRSS: 1024 kB\n"), Some(MEBIBYTE));
        assert_eq!(committed_memory("VmSwap: 1024 kB\n"), None);
        #[cfg(unix)]
        let own = std::fs::read_to_string("/proc/self/status").unwrap();
        #[cfg(unix)]
        assert!(committed_memory(&own).unwrap() > 0);
    }

    #[test]
    fn only_a_rate_the_scheduler_knows_is_set() {
        let rate = |limit| {
            settings_for(6, 0, limit, Some(165), false)
                .into_iter()
                .find(|(name, _)| *name == "DFIntTaskSchedulerTargetFps")
                .map(|(_, value)| value)
        };
        assert_eq!(rate(Some("144")).as_deref(), Some("144"));
        for display in [None, Some("display"), Some("-1")] {
            assert_eq!(rate(display).as_deref(), Some("165"));
        }
        for other in ["0", "1000", "unlimited"] {
            assert_eq!(rate(Some(other)), None);
        }
        assert!(physical_cores() >= 1);
    }
}
