// SPDX-License-Identifier: Apache-2.0

//! Runs Roblox behind a window: startup on its own thread, while the main
//! thread serves the window and Roblox's main-thread messages.

use std::time::{Duration, Instant};

use crate::elfid::ElfFile;
use crate::logger::{info, warn};

use super::display_size::{self, DisplaySize};
use super::gamepads::Gamepads;
use super::games::Games;
use super::guest::{GuestLibrary, MainThread};
use super::input::{GuestInput, Input};
use super::text_overlay::TextOverlay;
use super::window::GameWindow;
use super::{
    app_policy, fullscreen, performance, server_info, vulkan, vulkan_etc2, vulkan_text, web_pages,
};

// Roblox posts main-thread work without any signal to wait for, so it has to be
// polled. The default 50 us timer slack would stretch every rest by half.
const REST: Duration = Duration::from_micros(100);
const TIMER_SLACK_NANOS: libc::c_ulong = 10_000;
// Input wakes the loop at once. This only catches events the display library
// had already read, which do not wake it.
const EVENT_INTERVAL: Duration = Duration::from_millis(4);
const STUCK: Duration = Duration::from_secs(5);
/// How long the server's place is shown after joining.
const PLACE_NOTICE: Duration = Duration::from_secs(8);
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

/// Counts frames over half a second.
struct FrameCounter {
    frames: u64,
    since: Instant,
}

impl FrameCounter {
    fn new(frames: u64, now: Instant) -> Self {
        FrameCounter { frames, since: now }
    }

    /// The new rate, if it is time for one.
    fn update(&mut self, frames: u64, now: Instant) -> Option<u32> {
        let elapsed = now.duration_since(self.since);
        if elapsed < Duration::from_millis(500) {
            return None;
        }
        let shown = frames - std::mem::replace(&mut self.frames, frames);
        self.since = now;
        Some((shown as f64 / elapsed.as_secs_f64()).round() as u32)
    }
}

/// Watches the frames of Roblox's menus or of one game.
struct Phase {
    is_game: bool,
    frames: u64,
    since: Instant,
    seen: u64,
    seen_at: Instant,
    is_stuck: bool,
}

impl Phase {
    fn new(is_game: bool) -> Phase {
        let (frames, now) = (vulkan::frame_count(), Instant::now());
        Phase {
            is_game,
            frames,
            since: now,
            seen: frames,
            seen_at: now,
            is_stuck: false,
        }
    }

    fn update(&mut self, is_game: bool, frames: u64, now: Instant) {
        if is_game != self.is_game {
            self.report(frames, now);
            app_policy::set_in_game(is_game);
            if !is_game {
                server_info::left();
            }
            *self = Phase::new(is_game);
        } else if frames != self.seen {
            if self.is_stuck {
                let stuck = now.duration_since(self.seen_at).as_secs();
                info(&format!("The picture moves again after {stuck} s"));
            }
            (self.seen, self.seen_at, self.is_stuck) = (frames, now, false);
        } else if !self.is_stuck && now.duration_since(self.seen_at) >= STUCK {
            self.is_stuck = true;
            warn("Roblox has not drawn a picture for 5 seconds");
        }
    }

    fn report(&self, frames: u64, now: Instant) {
        let frames = frames - self.frames;
        let rate = frames as f64 / now.duration_since(self.since).as_secs_f64();
        let place = if self.is_game { "game" } else { "menus" };
        let slowest = vulkan::take_slowest_frame().map_or_else(String::new, |time| {
            format!("; 1 in 100 took longer than {time} ms")
        });
        info(&format!(
            "In the {place}: {frames} frame(s), {rate:.1} per second{slowest}"
        ));
    }
}

/// What config.yaml says about a running game.
#[derive(Clone, Copy)]
pub struct Settings {
    pub close_on_leave: bool,
    pub shows_frame_rate: bool,
    pub shows_ping: bool,
    pub shows_place: bool,
    /// Joins again after the connection to a game was lost.
    pub rejoins: bool,
    /// Keeps the desktop's cursor over Roblox's own.
    pub system_cursor: bool,
    /// How far a controller's stick moves before it counts, from 0 to 1.
    pub stick_deadzone: f32,
}

pub struct Session<'a> {
    pub elf: &'a ElfFile,
    pub asset_path: &'a str,
    pub app_params: &'a str,
    pub settings: Settings,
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
    let mut games = Games::new(
        guest,
        session.elf,
        session.asset_path,
        session.settings.rejoins,
    )?;
    server_info::start(session.settings.shows_place, session.settings.shows_ping);
    let main_thread = MainThread::new(window.refresh_rate());
    if let Some(rate) = window.refresh_rate() {
        performance::set_display_rate(rate);
    }
    let segments = guest.data_segments(session.elf);
    let started_size = display_size::window_size();
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, TIMER_SLACK_NANOS) };

    let mut pumped = Instant::now();
    let mut turn = |window: &mut GameWindow| -> Result<bool, String> {
        main_thread.serve(&calls, env)?;
        // Last, so the caller hands input to Roblox right after it arrived.
        if window.wait(REST) || pumped.elapsed() >= EVENT_INTERVAL {
            if !window.pump() {
                return Ok(false);
            }
            pumped = Instant::now();
        }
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
    app_policy::find_menu_code(segments);

    let mut resizes = SettledSize::new(started_size);
    // Clicks made while Roblox was starting were not meant for it.
    window.take_events();
    let mut input = Input::new(roblox_input, window.has_focus());
    let mut gamepads = Gamepads::new(session.settings.stick_deadzone);
    let mut overlay = TextOverlay::new(std::path::Path::new(session.asset_path));
    let (mut text, mut counted) = (Vec::new(), Vec::new());
    let Settings {
        shows_frame_rate,
        shows_ping,
        shows_place,
        ..
    } = session.settings;
    let mut counter = (shows_frame_rate || shows_ping || shows_place)
        .then(|| FrameCounter::new(vulkan::frame_count(), Instant::now()));
    let mut phase = Phase::new(false);
    while turn(window)? {
        for event in window.take_events() {
            input.handle(event);
        }
        let focused = input.has_focus();
        gamepads.serve(Instant::now(), focused, input.roblox_mut());
        input.apply_text_commands();
        web_pages::serve(Instant::now());
        let app_missed_resize = games.serve()?;
        input.set_playing(games.is_playing());
        phase.update(games.is_playing(), vulkan::frame_count(), Instant::now());
        if session.settings.close_on_leave && games.has_ended() {
            info("Left the game; closing (window.close_on_leave)");
            break;
        }
        window.set_mouse_locked(input.update_lock(Instant::now()), input.position());
        window.set_text_area(input.text_area());
        match fullscreen::take(Instant::now()) {
            Some(fullscreen::Request::Set(wanted)) => window.set_fullscreen(Some(wanted)),
            Some(fullscreen::Request::Toggle) => window.set_fullscreen(None),
            None => {}
        }
        let roblox_draws = vulkan::frame_count() > 0;
        window.set_cursor_visible(session.settings.system_cursor || !roblox_draws);
        let mut picture_changed = false;
        if let Some(editor) = input.changed_editor(Instant::now()) {
            text = editor.map_or_else(Vec::new, |editor| overlay.draw(editor));
            picture_changed = true;
        }
        if let Some(rate) = counter
            .as_mut()
            .and_then(|counter| counter.update(vulkan::frame_count(), Instant::now()))
        {
            let size = display_size::window_size();
            let frames = shows_frame_rate.then(|| format!("{rate} FPS"));
            let ping = server_info::ping()
                .filter(|_| shows_ping)
                .map(|ping| format!("{ping} ms"));
            let line = frames.into_iter().chain(ping).collect::<Vec<_>>();
            counted = overlay.draw_counter(line.join("   "), size);
            let place = server_info::new_place(PLACE_NOTICE).filter(|_| shows_place);
            if let Some(place) = place {
                counted.extend(overlay.draw_notice(format!("Server: {place}"), size));
            }
            picture_changed = true;
        }
        if picture_changed {
            let picture = [text.as_slice(), &counted].concat();
            vulkan_text::show((!picture.is_empty()).then_some(picture));
        }
        let resized = resizes.changed(display_size::window_size(), Instant::now());
        if app_missed_resize || (resized && !games.resize()?) {
            calls.update_surface(session.asset_path)?;
        }
    }
    phase.report(vulkan::frame_count(), Instant::now());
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
    let cores = busy / elapsed.as_secs_f64();
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    format!(
        "Used {cores:.1} of {} CPU threads on average ({:.0}% of the processor) and at most {} MB of RAM",
        threads,
        100.0 * cores / threads as f64,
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
    fn the_frame_rate_is_counted_twice_a_second() {
        let start = Instant::now();
        let mut counter = FrameCounter::new(10, start);
        assert_eq!(counter.update(20, start + Duration::from_millis(100)), None);
        assert_eq!(
            counter.update(82, start + Duration::from_millis(500)),
            Some(144)
        );
        assert_eq!(
            counter.update(82, start + Duration::from_millis(1000)),
            Some(0)
        );
    }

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
