// SPDX-License-Identifier: Apache-2.0

//! Logs how long Tophat and Roblox take until they can be used.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::logger::info;

#[derive(Clone, Copy)]
pub enum Step {
    Window,
    FirstFrame,
    Menu,
}

/// The boot clock in clock ticks at which this process began, from
/// `/proc/self/stat`. The program's name may contain spaces and brackets.
#[cfg(unix)]
fn start_ticks(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(')')?;
    fields.split_whitespace().nth(19)?.parse().ok()
}

/// How long this process has existed, to a hundredth of a second. Counts what
/// happens before `main` too.
#[cfg(unix)]
fn age() -> Option<Duration> {
    let started = start_ticks(&std::fs::read_to_string("/proc/self/stat").ok()?)?;
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) };
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let started = Duration::from_millis(started * 1000 / u64::try_from(ticks).ok()?.max(1));
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32).checked_sub(started)
}

#[cfg(windows)]
fn age() -> Option<Duration> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times: [FILETIME; 5] = unsafe { std::mem::zeroed() };
    let [started, ended, kernel, user, now] = &mut times;
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), started, ended, kernel, user) == 0 {
            return None;
        }
        GetSystemTimePreciseAsFileTime(now);
    }
    let units =
        |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    let age = units(now).checked_sub(units(started))?;
    Some(Duration::from_micros(age / 10))
}

/// Logs the first time a step is reached.
pub fn reached(step: Step) {
    static REACHED: AtomicU32 = AtomicU32::new(0);
    let bit = 1 << step as u32;
    if REACHED.load(Ordering::Relaxed) & bit != 0
        || REACHED.fetch_or(bit, Ordering::Relaxed) & bit != 0
    {
        return;
    }
    let Some(age) = age() else { return };
    let what = match step {
        Step::Window => "Tophat's window was ready",
        Step::FirstFrame => "Roblox drew its first frame",
        Step::Menu => "Roblox's menu was ready",
    };
    info(&format!("Startup: {what} after {:.2} s", age.as_secs_f64()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_is_found_behind_any_name() {
        assert!(age().unwrap() < Duration::from_secs(3600));
        #[cfg(unix)]
        {
            let numbers: Vec<String> = (3..=30).map(|field| field.to_string()).collect();
            let stat = format!("12 (a) b) {}", numbers.join(" "));
            assert_eq!(start_ticks(&stat), Some(22));
            assert_eq!(start_ticks("12 (a) S"), None);
        }
    }
}
