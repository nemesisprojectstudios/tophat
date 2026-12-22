// SPDX-License-Identifier: Apache-2.0

//! Asks Windows for full speed. Its own Game Mode turns on by itself.

use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
};

/// Ends the request when dropped.
pub struct GameMode;

impl Drop for GameMode {
    fn drop(&mut self) {
        unsafe { timeEndPeriod(1) };
    }
}

/// Waits have to end on time even with `performance.gamemode: off`, which
/// only leaves the processor's power saving alone.
pub fn start(policy: Option<&str>) -> Option<GameMode> {
    let keeps_saving = matches!(policy, Some("off" | "false" | "0"));
    let speed = if keeps_saving {
        0
    } else {
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED
    };
    // Named in the mask but not in the state: throttling is off for these.
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: speed | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    unsafe {
        timeBeginPeriod(1);
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
    Some(GameMode)
}
