// SPDX-License-Identifier: Apache-2.0

//! Settings that depend on this computer, ported from Nightcap's
//! performance_policy.cc, texture_memory_policy.cc and frame_rate_policy.cc.
//! Roblox tunes its Android app for phones; these fit a desktop instead.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

/// The display's rate in frames per second, which is the limit by default.
static DISPLAY_RATE: OnceLock<u32> = OnceLock::new();

pub fn set_display_rate(hertz: f32) {
    let _ = DISPLAY_RATE.set((hertz.round() as u32).clamp(60, MAXIMUM_SCHEDULER_RATE));
}

const MEBIBYTE: u64 = 1024 * 1024;
/// Roblox's own limit for its scheduler. Its settings menu goes further.
const MAXIMUM_SCHEDULER_RATE: u32 = 240;

/// The cores this process may use, without counting hyperthreads twice.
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

fn settings_for(
    cores: usize,
    memory: u64,
    frame_rate_limit: Option<&str>,
    display_rate: Option<u32>,
) -> Vec<(&'static str, String)> {
    let mut settings = vec![
        ("FIntTaskSchedulerThreadMin", "0".to_string()),
        (
            "FIntTaskSchedulerAsyncTasksMinimumThreadCount",
            cores.min(3).to_string(),
        ),
        ("FIntTaskSchedulerAutoThreadLimit", cores.to_string()),
        (
            "FIntSmoothClusterTaskQueueMaxParallelTasks",
            cores.to_string(),
        ),
    ];
    if let Some(budget) = texture_budget(memory) {
        settings.push(("FIntRenderForceVideoMemorySize", budget.to_string()));
    }
    let limit = match frame_rate_limit {
        None | Some("" | "-1" | "display") => display_rate,
        Some(limit) => limit.parse().ok(),
    };
    if let Some(limit) = limit.filter(|limit| (1..=MAXIMUM_SCHEDULER_RATE).contains(limit)) {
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

/// Roblox's settings file with another frame rate limit, or none if it does not
/// look as expected.
fn with_frame_rate_cap(text: &str, cap: u32) -> Option<String> {
    const OPEN: &str = "<int name=\"FramerateCap\">";
    if let Some((before, rest)) = text.split_once(OPEN) {
        let after = &rest[rest.find("</int>")?..];
        return Some(format!("{before}{OPEN}{cap}{after}"));
    }
    let (before, after) = text.split_once("<Properties>\n")?;
    Some(format!("{before}<Properties>\n{OPEN}{cap}</int>\n{after}"))
}

/// Must run before Roblox reads its settings file. It has none until its first
/// run ends.
pub fn write_frame_rate_cap(android_data_root: &Path) {
    let config = crate::config::load_text();
    let limit = crate::yamlcfg::get(&config, "graphics.frame_rate_limit");
    let Some(cap) = frame_rate_cap(limit.as_deref()) else {
        return;
    };
    let file = android_data_root.join("files/appData/GlobalBasicSettings_13.xml");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return;
    };
    let is_written = with_frame_rate_cap(&text, cap).is_some_and(|new| {
        new == text || super::client_settings::replace_file(&file, &new).is_ok()
    });
    if !is_written {
        crate::logger::warn("Cannot set the frame rate limit in Roblox's settings");
    }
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
    settings_for(cores, memory, limit.as_deref(), display_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let file = |line: &str| format!("<roblox>\n<Properties>\n{line}</Properties>\n");
        let capped = file("<int name=\"FramerateCap\">360</int>\n");
        let old = file("<int name=\"FramerateCap\">-1</int>\n");
        for text in [file(""), old, capped.clone()] {
            assert_eq!(with_frame_rate_cap(&text, 360).as_ref(), Some(&capped));
        }
        assert_eq!(with_frame_rate_cap("broken", 360), None);
    }

    #[test]
    fn only_a_rate_the_scheduler_knows_is_set() {
        let rate = |limit| {
            settings_for(6, 0, limit, Some(165))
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
