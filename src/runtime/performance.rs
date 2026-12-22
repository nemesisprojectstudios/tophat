// SPDX-License-Identifier: Apache-2.0

//! Settings that depend on this computer, ported from Nightcap's
//! performance_policy.cc, texture_memory_policy.cc and frame_rate_policy.cc.
//! Roblox tunes its Android app for phones; these fit a desktop instead.

use std::collections::BTreeSet;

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
    let limit = frame_rate_limit.and_then(|limit| limit.parse::<u32>().ok());
    if let Some(limit) = limit.filter(|limit| (1..=MAXIMUM_SCHEDULER_RATE).contains(limit)) {
        settings.push(("DFIntTaskSchedulerTargetFps", limit.to_string()));
    }
    settings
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
    settings_for(cores, memory, limit.as_deref())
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
    fn only_a_rate_the_scheduler_knows_is_set() {
        let rate = |limit| {
            settings_for(6, 0, limit)
                .into_iter()
                .find(|(name, _)| *name == "DFIntTaskSchedulerTargetFps")
                .map(|(_, value)| value)
        };
        assert_eq!(rate(Some("144")).as_deref(), Some("144"));
        for other in [None, Some("display"), Some("0"), Some("-1"), Some("1000")] {
            assert_eq!(rate(other), None);
        }
        assert!(physical_cores() >= 1);
    }
}
