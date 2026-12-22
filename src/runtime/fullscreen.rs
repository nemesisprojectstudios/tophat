// SPDX-License-Identifier: Apache-2.0

//! Roblox's own requests for fullscreen, ported from Nightcap's
//! window_fullscreen_request_gate.cc and roblox_fullscreen_menu_request_gate.cc.

use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::jni_ffi::{JValue, JniEnv};
use super::jni_runtime::JniRuntime;

const FULLSCREEN: i32 = 0x400;
const FORCE_NOT_FULLSCREEN: i32 = 0x800;
/// The menu's messages come in bursts.
const QUIET: Duration = Duration::from_millis(20);
const AFTER_BURST: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    Set(bool),
    Toggle,
}

struct Requests {
    flags: i32,
    set: Option<bool>,
    last_message: Option<Instant>,
    ignored_until: Option<Instant>,
}

static REQUESTS: Mutex<Requests> = Mutex::new(Requests::new());

impl Requests {
    const fn new() -> Requests {
        Requests {
            flags: 0,
            set: None,
            last_message: None,
            ignored_until: None,
        }
    }

    fn change_flags(&mut self, flags: i32, mask: i32) {
        if mask & (FULLSCREEN | FORCE_NOT_FULLSCREEN) != 0 {
            self.flags = (self.flags & !mask) | (flags & mask);
            self.set = Some(self.flags & (FULLSCREEN | FORCE_NOT_FULLSCREEN) == FULLSCREEN);
        }
    }

    fn message(&mut self, now: Instant) {
        if self.ignored_until.is_none_or(|until| now >= until) {
            self.last_message = Some(now);
        }
    }

    fn take(&mut self, now: Instant) -> Option<Request> {
        if let Some(fullscreen) = self.set.take() {
            return Some(Request::Set(fullscreen));
        }
        self.last_message
            .take_if(|last| now.duration_since(*last) >= QUIET)?;
        self.ignored_until = Some(now + AFTER_BURST);
        Some(Request::Toggle)
    }
}

fn requests() -> std::sync::MutexGuard<'static, Requests> {
    REQUESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn take(now: Instant) -> Option<Request> {
    requests().take(now)
}

/// The settings page has a fullscreen switch that Android's engine does not
/// support. Its scripts then call each other in circles, which Roblox logs.
pub fn observe_log(message: &str) {
    if message.contains("Maximum event re-entrancy depth exceeded for BindableEvent.Event")
        && message.contains("CoreGui.RobloxGui.Modules.Settings.Pages.GameSettings")
    {
        requests().message(Instant::now());
    }
}

unsafe extern "sysv64" fn set_window_flags(
    _: *mut JniEnv,
    _: *mut c_void,
    args: *const JValue,
) -> JValue {
    if !args.is_null() {
        requests().change_flags((*args).i, (*args.add(1)).i);
    }
    JValue::zero()
}

pub fn install(jni: &JniRuntime) -> Result<(), String> {
    for class in [
        "com/roblox/client/startup/MainGameActivity",
        "com/google/androidgamesdk/GameActivity",
    ] {
        jni.register_method_handler(class, "setWindowFlags", "(II)V", false, set_window_flags)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_bursts_become_one_request() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut requests = Requests::new();
        requests.change_flags(1, 1);
        assert_eq!(requests.take(at(0)), None);
        requests.change_flags(FULLSCREEN, FULLSCREEN);
        assert_eq!(requests.take(at(0)), Some(Request::Set(true)));
        requests.change_flags(FORCE_NOT_FULLSCREEN, FORCE_NOT_FULLSCREEN);
        assert_eq!(requests.take(at(0)), Some(Request::Set(false)));

        requests.message(at(10));
        requests.message(at(20));
        assert_eq!(requests.take(at(30)), None);
        assert_eq!(requests.take(at(40)), Some(Request::Toggle));
        requests.message(at(100));
        assert_eq!(requests.take(at(200)), None);
        requests.message(at(300));
        assert_eq!(requests.take(at(320)), Some(Request::Toggle));
    }
}
