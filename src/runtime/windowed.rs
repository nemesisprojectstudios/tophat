// SPDX-License-Identifier: Apache-2.0

//! Runs Roblox behind a window: startup on its own thread, while the main
//! thread serves the window and Roblox's main-thread messages.

use std::time::{Duration, Instant};

use crate::elfid::ElfFile;
use crate::logger::{info, warn};

use super::guest::{GuestLibrary, MainThread, NativeCalls};
use super::window::GameWindow;

// Roblox posts main-thread work without any signal to wait for, so it has to be
// polled. The default 50 us timer slack would stretch every rest by half.
const REST: Duration = Duration::from_micros(100);
const TIMER_SLACK_NANOS: libc::c_ulong = 10_000;
// Input wakes the loop at once. This only catches events the display library
// had already read, which do not wake it.
const EVENT_INTERVAL: Duration = Duration::from_millis(4);
const STARTUP_STACK: usize = 64 * 1024 * 1024;
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Session<'a> {
    pub elf: &'a ElfFile,
    pub asset_path: &'a str,
    pub app_params: &'a str,
    pub stop_requested: &'a dyn Fn() -> bool,
    /// Ends the process. Used while Roblox's startup cannot be joined.
    pub exit: fn(Result<(), String>) -> !,
}

struct Exclusive<'a>(&'a mut GuestLibrary);

// The startup thread is the guest's only user until it is joined; the main
// thread works through `NativeCalls`.
unsafe impl Send for Exclusive<'_> {}

impl Exclusive<'_> {
    fn start_app(self, session: (&ElfFile, &str, &str), main: &MainThread) -> Result<i32, String> {
        self.0
            .start_app(session.0, session.1, session.2, Some(main))
    }
}

/// Returns once the window is closed or a stop is requested, with Roblox's app
/// stopped. Its worker threads are still running.
pub fn run(
    guest: &mut GuestLibrary,
    window: &mut GameWindow,
    session: Session,
) -> Result<(), String> {
    let report = guest.initialize()?;
    info(&format!(
        "Roblox loaded with {} constructor(s)",
        report.constructors_run
    ));
    let calls = guest.native_calls(session.elf)?;
    let env = calls.attach()?;
    let main_thread = MainThread::default();
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, TIMER_SLACK_NANOS) };

    let mut events_ready = true;
    let mut pumped = Instant::now();
    let mut turn = |window: &mut GameWindow| -> Result<bool, String> {
        if events_ready || pumped.elapsed() >= EVENT_INTERVAL {
            if !window.pump() {
                return Ok(false);
            }
            pumped = Instant::now();
        }
        main_thread.serve(&calls, env)?;
        events_ready = window.wait(REST);
        Ok(!(session.stop_requested)())
    };

    let arguments = (session.elf, session.asset_path, session.app_params);
    std::thread::scope(|scope| {
        let guest = Exclusive(guest);
        let main_thread = &main_thread;
        let startup = std::thread::Builder::new()
            .name("roblox-startup".to_string())
            .stack_size(STARTUP_STACK)
            .spawn_scoped(scope, move || guest.start_app(arguments, main_thread))
            .map_err(|error| format!("cannot start Roblox's startup thread: {error}"))?;
        while !startup.is_finished() {
            match turn(window) {
                Ok(true) => {}
                Ok(false) => (session.exit)(Ok(())),
                Err(error) => (session.exit)(Err(error)),
            }
        }
        startup
            .join()
            .map_err(|_| "Roblox's startup thread panicked".to_string())?
    })?;
    info("Roblox startup finished; close the window to quit");

    while turn(window)? {}
    info("Window closed; stopping Roblox");
    stop(&calls, session.exit)?;
    window.hide();
    Ok(())
}

fn stop(calls: &NativeCalls, exit: fn(Result<(), String>) -> !) -> Result<(), String> {
    std::thread::spawn(move || {
        std::thread::sleep(STOP_TIMEOUT);
        warn("Roblox did not stop in time");
        exit(Ok(()))
    });
    calls.stop_app()
}
