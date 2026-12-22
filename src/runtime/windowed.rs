// SPDX-License-Identifier: Apache-2.0

//! Runs Roblox behind a window: startup on its own thread, while the main
//! thread serves the window and Roblox's main-thread messages.

use std::time::{Duration, Instant};

use crate::elfid::ElfFile;
use crate::logger::{info, warn};

use super::display_size::{self, DisplaySize};
use super::games::Games;
use super::guest::{GuestLibrary, MainThread};
use super::input::{GuestInput, Input};
use super::text_overlay::TextOverlay;
use super::window::GameWindow;
use super::{vulkan, vulkan_etc2, vulkan_text, web_pages};

// Roblox posts main-thread work without any signal to wait for, so it has to be
// polled. The default 50 us timer slack would stretch every rest by half.
const REST: Duration = Duration::from_micros(100);
const TIMER_SLACK_NANOS: libc::c_ulong = 10_000;
// Input wakes the loop at once. This only catches events the display library
// had already read, which do not wake it.
const EVENT_INTERVAL: Duration = Duration::from_millis(4);
const STARTUP_STACK: usize = 64 * 1024 * 1024;
// Leaving a game waits for its server.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
// Rebuilding the swapchain for every step of a drag would stutter.
const RESIZE_SETTLE: Duration = Duration::from_millis(100);

/// Reports a size once it differs from the last one and stopped changing.
struct SettledSize {
    reported: DisplaySize,
    seen: DisplaySize,
    since: Option<Instant>,
}

impl SettledSize {
    fn new(size: DisplaySize) -> Self {
        SettledSize {
            reported: size,
            seen: size,
            since: None,
        }
    }

    fn changed(&mut self, size: DisplaySize, now: Instant) -> bool {
        if size != self.seen {
            self.seen = size;
            self.since = Some(now);
        }
        let settled = self
            .since
            .is_some_and(|since| now.duration_since(since) >= RESIZE_SETTLE);
        if !settled {
            return false;
        }
        self.since = None;
        std::mem::replace(&mut self.reported, size) != size
    }
}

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
    let launched = Instant::now();
    let report = guest.initialize()?;
    info(&format!(
        "Roblox loaded with {} constructor(s)",
        report.constructors_run
    ));
    let calls = guest.native_calls(session.elf)?;
    let env = calls.attach()?;
    let roblox_input = GuestInput::new(guest, session.elf, env)?;
    let mut games = Games::new(guest, session.elf, session.asset_path)?;
    let main_thread = MainThread::new(window.refresh_rate());
    let started_size = display_size::window_size();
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

    let mut resizes = SettledSize::new(started_size);
    // Clicks made while Roblox was starting were not meant for it.
    window.take_events();
    let mut input = Input::new(roblox_input, window.has_focus());
    let mut overlay = TextOverlay::new(std::path::Path::new(session.asset_path));
    while turn(window)? {
        for event in window.take_events() {
            input.handle(event);
        }
        input.apply_text_commands();
        web_pages::serve(Instant::now());
        let app_missed_resize = games.serve()?;
        input.set_playing(games.is_playing());
        window.set_mouse_locked(input.update_lock(Instant::now()), input.position());
        window.set_text_area(input.text_area());
        if let Some(editor) = input.changed_editor(Instant::now()) {
            vulkan_text::show(editor.map(|editor| overlay.draw(editor)));
        }
        let resized = resizes.changed(display_size::window_size(), Instant::now());
        if app_missed_resize || (resized && !games.resize()?) {
            calls.update_surface(session.asset_path)?;
        }
    }
    let (frames, rate) = vulkan::frame_statistics();
    info(&format!("Rendered {frames} frame(s), {rate:.1} per second"));
    info(&resource_usage(launched.elapsed()));
    let texture_bytes = vulkan_etc2::peak_image_bytes();
    if texture_bytes > 0 {
        info(&format!(
            "Converted textures took at most {} MB of video memory",
            texture_bytes / (1024 * 1024)
        ));
    }
    info("Window closed; stopping Roblox");
    limit_stop(session.exit);
    games.stop(|| {
        if let Err(error) = main_thread.serve(&calls, env) {
            warn(&error);
        }
        std::thread::sleep(REST);
    });
    calls.stop_app()?;
    window.hide();
    Ok(())
}

fn resource_usage(elapsed: Duration) -> String {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
    let busy = seconds(usage.ru_utime) + seconds(usage.ru_stime);
    format!(
        "Used {:.0}% of one CPU core on average and at most {} MB of RAM",
        100.0 * busy / elapsed.as_secs_f64(),
        usage.ru_maxrss / 1024
    )
}

fn limit_stop(exit: fn(Result<(), String>) -> !) {
    std::thread::spawn(move || {
        std::thread::sleep(STOP_TIMEOUT);
        warn("Roblox did not stop in time");
        exit(Ok(()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resize_is_reported_once_after_it_settles() {
        let size = |width| DisplaySize { width, height: 720 };
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut resizes = SettledSize::new(size(1280));
        assert!(!resizes.changed(size(1280), at(0)));
        assert!(!resizes.changed(size(1300), at(10)));
        assert!(!resizes.changed(size(1400), at(90)));
        assert!(!resizes.changed(size(1400), at(150)));
        assert!(resizes.changed(size(1400), at(190)));
        assert!(!resizes.changed(size(1400), at(400)));
        // Back to the reported size before it settled: nothing to do.
        assert!(!resizes.changed(size(1500), at(410)));
        assert!(!resizes.changed(size(1400), at(420)));
        assert!(!resizes.changed(size(1400), at(600)));
    }
}
