// SPDX-License-Identifier: Apache-2.0

//! Asks Feral's GameMode for the CPU's full speed while Roblox runs, ported
//! from Nightcap's game_mode.cc. Does nothing if GameMode is not installed.

use std::ffi::{c_char, c_int, c_void, CStr};

use crate::logger::{info, warn};

type Call = unsafe extern "C" fn() -> c_int;

/// Ends the request when dropped.
pub struct GameMode {
    end: Call,
}

impl Drop for GameMode {
    fn drop(&mut self) {
        if unsafe { (self.end)() } != 0 {
            warn("GameMode did not end its boost");
        }
    }
}

fn affinity() -> Option<libc::cpu_set_t> {
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&set);
    (unsafe { libc::sched_getaffinity(0, size, &mut set) } == 0).then_some(set)
}

fn set_affinity_of_all_threads(set: &libc::cpu_set_t) {
    let Ok(threads) = std::fs::read_dir("/proc/self/task") else {
        return;
    };
    for thread in threads.flatten() {
        if let Ok(id) = thread.file_name().to_string_lossy().parse() {
            unsafe { libc::sched_setaffinity(id, std::mem::size_of_val(set), set) };
        }
    }
}

/// `policy` is `performance.gamemode`: `off`, `on`, or `auto`, which refuses
/// GameMode's habit of tying a game to some of the cores.
pub fn start(policy: Option<&str>) -> Option<GameMode> {
    if matches!(policy, Some("off" | "false" | "0")) {
        return None;
    }
    let library = unsafe { libc::dlopen(c"libgamemode.so.0".as_ptr(), libc::RTLD_NOW) };
    if library.is_null() {
        let governor =
            std::fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
                .unwrap_or_default();
        let governor = governor.trim();
        if !matches!(governor, "" | "performance") {
            info(&format!(
                "GameMode is not installed and the processor saves power ({governor}); \
                 the gamemode package can make frames steadier"
            ));
        }
        return None;
    }
    let find = |name: &CStr| {
        let address = unsafe { libc::dlsym(library, name.as_ptr()) };
        (!address.is_null()).then_some(address)
    };
    let (start, end) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Call>(find(c"real_gamemode_request_start")?),
            std::mem::transmute::<*mut c_void, Call>(find(c"real_gamemode_request_end")?),
        )
    };
    let before = affinity();
    if unsafe { start() } != 0 {
        let reason = find(c"real_gamemode_error_string").map(|address| unsafe {
            let describe = std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn() -> *const c_char,
            >(address);
            let text = describe();
            if text.is_null() {
                String::new()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            }
        });
        warn(&format!(
            "GameMode is not running: {}",
            reason.unwrap_or_default()
        ));
        return None;
    }
    let mode = GameMode { end };
    let is_auto = !matches!(policy, Some("on" | "true" | "1"));
    if let (true, Some(before), Some(after)) = (is_auto, before, affinity()) {
        if unsafe { libc::CPU_COUNT(&after) < libc::CPU_COUNT(&before) } {
            info("GameMode tied Roblox to some cores; going without it");
            drop(mode);
            set_affinity_of_all_threads(&before);
            return None;
        }
    }
    info("GameMode is on");
    Some(mode)
}
