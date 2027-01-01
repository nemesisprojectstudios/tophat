// SPDX-License-Identifier: Apache-2.0

//! Runs Roblox behind a window: startup on its own thread, while the main
//! thread serves the window and Roblox's main-thread messages.

#[cfg(windows)]
use super::winlibc as libc;
use std::time::{Duration, Instant};

use crate::elfid::ElfFile;
use crate::logger::{info, warn};

use super::display_size::{self, DisplaySize};
use super::gamepads::Gamepads;
use super::games::Games;
use super::guest::{GuestLibrary, MainThread};
use super::input::{GuestInput, Input};
use super::stats_overlay::StatsOverlay;
use super::text_overlay::TextOverlay;
use super::vulkan_slow::{MainTurns, REST};
use super::window::GameWindow;
use super::{fullscreen, performance, server_info, vulkan, vulkan_etc2, vulkan_text, web_pages};

#[cfg(unix)]
const TIMER_SLACK_NANOS: libc::c_ulong = 10_000;
// Input wakes the loop at once. This only catches events the display library
// had already read, which do not wake it.
const EVENT_INTERVAL: Duration = Duration::from_millis(4);
// Starting up and leaving a game free a lot of memory. By then the menu is still.
const MENU_SETTLES: Duration = Duration::from_secs(5);
const STUCK: Duration = Duration::from_secs(5);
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

/// Watches the frames of Roblox's menus or of one game.
struct Phase {
    is_game: bool,
    frames: u64,
    since: Instant,
    seen: u64,
    seen_at: Instant,
    is_stuck: bool,
    minute: Minute,
}

/// The last whole minute of a game. Loading is only in the first ones.
struct Minute {
    number: u32,
    since: Instant,
    frames: u64,
    threads: Threads,
}

impl Minute {
    fn new(number: u32, frames: u64, now: Instant) -> Minute {
        Minute {
            number,
            since: now,
            frames,
            threads: thread_times(),
        }
    }

    fn update(&mut self, frames: u64, now: Instant) {
        let elapsed = now.duration_since(self.since);
        if elapsed < Duration::from_secs(60) {
            return;
        }
        let next = Minute::new(self.number + 1, frames, now);
        let rate = (frames - self.frames) as f64 / elapsed.as_secs_f64();
        info(&format!(
            "Minute {} of the game: {rate:.1} frames per second{}{}",
            self.number,
            busiest(&self.threads, &next.threads, elapsed),
            memory_left()
        ));
        *self = next;
    }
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
            minute: Minute::new(1, frames, now),
        }
    }

    /// Returns true when a game was joined or left.
    fn update(&mut self, is_game: bool, frames: u64, now: Instant) -> bool {
        let has_changed = is_game != self.is_game;
        if is_game != self.is_game {
            self.report(frames, now);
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
        if is_game {
            self.minute.update(frames, now);
        }
        has_changed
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
        if let Some(slow) = vulkan::take_slow_frames() {
            info(&format!("In the {place}: {slow}"));
        }
    }
}

/// What config.yaml says about a running game.
#[derive(Clone, Copy)]
pub struct Settings {
    pub close_on_leave: bool,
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
    let main_thread = MainThread::new(window.refresh_rate());
    if let Some(rate) = window.refresh_rate() {
        performance::set_display_rate(rate);
    }
    let started_size = display_size::window_size();
    #[cfg(unix)]
    unsafe {
        libc::prctl(libc::PR_SET_TIMERSLACK, TIMER_SLACK_NANOS)
    };

    if performance::is_steady() {
        info("Answering Roblox at a steady 240 times a second");
    }
    let mut pumped = Instant::now();
    let mut turns = MainTurns::new(performance::frame_time(), performance::is_steady());
    let mut turn = |window: &mut GameWindow| -> Result<bool, String> {
        turns.serve(|| main_thread.serve(&calls, env))?;
        // Last, so the caller hands input to Roblox right after it arrived.
        let (rest, for_drawing) = turns.rest();
        if window.wait(rest, for_drawing) || pumped.elapsed() >= EVENT_INTERVAL {
            let mut served = Ok(());
            let is_open = window.pump_and(&mut || {
                if served.is_ok() {
                    served = turns.serve(|| main_thread.serve(&calls, env));
                }
            });
            served?;
            if !is_open {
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

    let mut resizes = SettledSize::new(started_size);
    // Clicks made while Roblox was starting were not meant for it.
    window.take_events();
    let mut input = Input::new(roblox_input, window.has_focus());
    let mut gamepads = Gamepads::new(session.settings.stick_deadzone);
    let mut overlay = TextOverlay::new(std::path::Path::new(session.asset_path));
    let (mut text, mut counted) = (Vec::new(), Vec::new());
    let mut stats = StatsOverlay::new();
    let mut phase = Phase::new(false);
    let mut release_at = Some(Instant::now() + MENU_SETTLES);
    while turn(window)? {
        for event in window.take_events() {
            input.handle(event);
        }
        let focused = input.has_focus();
        gamepads.serve(Instant::now(), focused, input.roblox_mut());
        input.apply_text_commands();
        input.roblox_mut().serve_purchases();
        web_pages::serve(Instant::now());
        if games.serve()? {
            calls.restart_app(session.asset_path, session.app_params)?;
        }
        input.set_playing(games.is_playing());
        if phase.update(games.is_playing(), vulkan::frame_count(), Instant::now()) {
            stats.restart();
            release_at = (!games.is_playing()).then(|| Instant::now() + MENU_SETTLES);
        }
        if release_at.is_some_and(|due| Instant::now() >= due) {
            release_at = None;
            crate::memory::release_after_loading();
        }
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
        if let Some(picture) = stats.update(Instant::now(), &mut overlay) {
            counted = picture;
            picture_changed = true;
        }
        if picture_changed {
            let picture = [text.as_slice(), &counted].concat();
            vulkan_text::show((!picture.is_empty()).then_some(picture));
        }
        let resized = resizes.changed(display_size::window_size(), Instant::now());
        if resized && !games.resize()? {
            calls.update_surface(session.asset_path)?;
        }
    }
    phase.report(vulkan::frame_count(), Instant::now());
    info(&resource_usage(launched.elapsed()));
    info(&format!(
        "Since launch{}",
        busiest(&Threads::new(), &thread_times(), launched.elapsed())
    ));
    #[cfg(windows)]
    info(&libc::memory_calls());
    #[cfg(windows)]
    info(&libc::syscall_calls());
    let (texts, others, bytes) = guest.jni().usage();
    info(&format!(
        "Java side: {texts} text(s) with {} KB and {others} other object(s)",
        bytes / 1024
    ));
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

/// Processor time in nanoseconds and name of each running thread, by its number.
type Threads = std::collections::BTreeMap<String, (u64, String)>;

#[cfg(windows)]
fn thread_times() -> Threads {
    let times = libc::thread_times().into_iter();
    times
        .map(|(number, nanos, name)| (number.to_string(), (nanos, name)))
        .collect()
}

#[cfg(unix)]
fn thread_times() -> Threads {
    let tasks = std::fs::read_dir("/proc/self/task").into_iter().flatten();
    tasks
        .filter_map(|task| {
            let task = task.ok()?;
            let read = |file| std::fs::read_to_string(task.path().join(file)).ok();
            let nanos = read("schedstat")?.split(' ').next()?.parse().ok()?;
            let number = task.file_name().to_string_lossy().into_owned();
            Some((number, (nanos, read("comm")?.trim().to_string())))
        })
        .collect()
}

/// The threads that used the most between two moments, as shares of one core.
fn busiest(before: &Threads, now: &Threads, elapsed: Duration) -> String {
    let mut shares: Vec<_> = now
        .iter()
        .map(|(number, (nanos, name))| {
            let earlier = before.get(number).map_or(0, |(nanos, _)| *nanos);
            let used = nanos.saturating_sub(earlier);
            (used as f64 / elapsed.as_nanos() as f64 * 100.0, name)
        })
        .collect();
    shares.sort_by(|one, other| other.0.total_cmp(&one.0));
    let shares: Vec<_> = shares
        .iter()
        .take(8)
        .map(|(share, name)| format!("{name} {share:.0}%"))
        .collect();
    match shares.is_empty() {
        true => String::new(),
        false => format!("; busiest, in parts of one core: {}", shares.join(", ")),
    }
}

#[cfg(windows)]
fn memory_left() -> String {
    const PAGES_PER_MEGABYTE: i64 = 256;
    let pages = unsafe { libc::sysconf(libc::_SC_AVPHYS_PAGES) };
    format!("; {} MB of RAM left", pages / PAGES_PER_MEGABYTE)
}

/// A computer that swaps is slow whatever Roblox does.
#[cfg(unix)]
fn memory_left() -> String {
    let megabytes = |file: &str, field: &str| -> Option<u64> {
        let text = std::fs::read_to_string(file).ok()?;
        let line = text.lines().find_map(|line| line.strip_prefix(field))?;
        let kibibytes: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kibibytes / 1024)
    };
    let free = megabytes("/proc/meminfo", "MemAvailable:").unwrap_or(0);
    let swapped = megabytes("/proc/self/status", "VmSwap:").unwrap_or(0);
    format!("; {free} MB of RAM left, {swapped} MB of Roblox swapped out")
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
    fn the_busiest_threads_come_first() {
        let threads = |list: &[(&str, u64)]| -> Threads {
            let list = list.iter();
            list.map(|(name, nanos)| (name.to_string(), (*nanos, name.to_string())))
                .collect()
        };
        let before = threads(&[("a", 900), ("b", 100)]);
        let now = threads(&[("a", 1000), ("b", 600), ("c", 250)]);
        let text = busiest(&before, &now, Duration::from_nanos(1000));
        assert!(text.ends_with(": b 50%, c 25%, a 10%"), "{text}");
        assert_eq!(
            busiest(&before, &Threads::new(), Duration::from_nanos(1)),
            ""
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
