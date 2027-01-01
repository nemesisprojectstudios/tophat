// SPDX-License-Identifier: Apache-2.0

//! Finds out what slow frames were spent on: how long Roblox was inside each
//! kind of Vulkan call that can hold up a frame, and what its drawing thread
//! waited for.

#[cfg(windows)]
use super::winlibc as libc;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::CStr;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
pub use std::os::fd::RawFd as Bell;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ash::vk;

use super::bionic_pthread::current_tid as thread_id;
use super::vulkan::{cached_host_call, host_function, instance, INSTANCE};

const FLOOR_MICROS: u64 = 4_000;
/// Frames at least this long are visible hitches on any display.
const HITCH_MICROS: u64 = 33_000;
/// Frames this long are freezes, and each gets a line in the log.
const FREEZE_MICROS: u64 = 250_000;
/// How long the main thread stays alert after it answered another thread.
const ALERT: Duration = Duration::from_micros(50);
/// How long the drawing thread watches for an answer before it sleeps.
const WATCH: Duration = Duration::from_micros(20);
/// Input has to get its turn.
const LONGEST_ALERT: Duration = Duration::from_millis(2);
// Roblox posts main-thread work without any signal to wait for, so it has to be
// polled. The default 50 us timer slack would stretch every rest by half.
pub const REST: Duration = Duration::from_micros(100);
/// Nightcap's rhythm unless it draws without a limit: 240 times a second.
const STEADY: Duration = Duration::from_nanos(4_166_667);
const KINDS: usize = 11;

#[derive(Clone, Copy)]
pub enum Work {
    Shaders,
    Memory,
    Waiting,
    Showing,
    /// Tophat's text and overlay on top of the picture.
    Overlay,
    /// What Roblox gives Android's main thread to do.
    MainStep,
    /// The longest time in which nothing ran on the main thread for Roblox.
    MainGap,
    /// How long the thread that shows pictures was running at all.
    Drawing,
    /// The drawing thread wanted a lock that another thread held.
    Locks,
    /// The drawing thread waited for another thread to finish or give it work.
    Others,
    /// The drawing thread could run, but no processor was free for it.
    Queued,
}

const NAMES: [&str; KINDS] = [
    "building shaders",
    "getting video memory",
    "waiting for the graphics card",
    "showing the picture",
    "drawing the overlay",
    "in the main thread's work",
    "longest wait for the main thread",
    "of processor time on the drawing thread",
    "of it waiting for locks",
    "of it waiting for other threads",
    "of it waiting for a free processor",
];

pub(super) struct SlowFrames {
    /// Nanoseconds in each kind of work since the last frame.
    current: [AtomicU64; KINDS],
    /// The same, added up over slow frames.
    slow: [AtomicU64; KINDS],
    /// The same, added up over all other frames.
    others: [AtomicU64; KINDS],
    slow_count: AtomicU64,
    slow_micros: AtomicU64,
    other_count: AtomicU64,
    usual_micros: AtomicU64,
    /// The drawing thread's processor time at its last frame.
    drawing: AtomicU64,
    /// The same for its time in the scheduler's queue.
    queued: AtomicU64,
    /// Waits since the last frame, by the thread that ended them.
    waits: Mutex<Vec<(i32, Waits)>>,
    /// The same, added up over slow frames, by the thread's name.
    slow_waits: Mutex<BTreeMap<String, Waits>>,
    hitches: AtomicU64,
    longest_micros: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct Waits {
    nanos: u64,
    count: u64,
}

impl Waits {
    fn add(&mut self, other: Waits) {
        self.nanos += other.nanos;
        self.count += other.count;
    }
}

static DRAWER: AtomicI32 = AtomicI32::new(0);
/// What the drawing thread waits on right now, and who woke it.
static AWAITED: AtomicUsize = AtomicUsize::new(0);
static WAKER: AtomicI32 = AtomicI32::new(0);

super::thread_value::thread_value! {
    static WAKE_CALLS: Cell<u64> = Cell::new(0);
}

/// How often Roblox woke other threads from this one.
fn wake_calls() -> u64 {
    WAKE_CALLS.with(Cell::get)
}

/// The main thread's number, which on Linux is the one of the process.
#[cfg(unix)]
fn main_thread() -> i32 {
    std::process::id() as i32
}

#[cfg(windows)]
static MAIN: AtomicI32 = AtomicI32::new(0);
#[cfg(windows)]
fn main_thread() -> i32 {
    MAIN.load(Ordering::Relaxed)
}

static MAIN_RESTS: AtomicBool = AtomicBool::new(false);

/// Readable once the drawing thread waits, which is often for the main thread.
#[cfg(unix)]
fn doorbell() -> Bell {
    static BELL: OnceLock<Bell> = OnceLock::new();
    *BELL.get_or_init(|| unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })
}

/// Number of an event object that resets itself once a wait saw it.
#[cfg(windows)]
pub type Bell = usize;

#[cfg(windows)]
fn doorbell() -> Bell {
    use windows_sys::Win32::System::Threading::CreateEventW;
    static BELL: OnceLock<Bell> = OnceLock::new();
    *BELL.get_or_init(|| unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) } as Bell)
}

/// Runs the main thread's rest, which has to end when the given descriptor is
/// readable and to return whether it was.
pub fn rest(run: impl FnOnce(Bell) -> bool) {
    #[cfg(windows)]
    MAIN.store(thread_id(), Ordering::Relaxed);
    MAIN_RESTS.store(true, Ordering::SeqCst);
    let was_rung = run(doorbell());
    MAIN_RESTS.store(false, Ordering::SeqCst);
    // A late ring stays readable, so the next rest ends at once and clears it.
    if was_rung {
        #[cfg(unix)]
        let mut count = 0_u64;
        #[cfg(unix)]
        unsafe {
            libc::read(doorbell(), (&raw mut count).cast(), 8)
        };
    }
}

fn ring() {
    if MAIN_RESTS.swap(false, Ordering::SeqCst) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(doorbell() as _)
        };
        #[cfg(unix)]
        let one = 1_u64;
        #[cfg(unix)]
        unsafe {
            libc::write(doorbell(), (&raw const one).cast(), 8)
        };
    }
}

/// Whether the main thread ended the drawing thread's last wait at once, so that
/// it is likely to do so again.
static ANSWERS_AT_ONCE: AtomicBool = AtomicBool::new(false);

/// Watches a futex word for a moment before the caller sleeps on it. Going to
/// sleep and waking up takes longer than the main thread's usual answer.
/// Returns whether the word changed.
///
/// # Safety
/// `word` has to be a valid futex word.
pub unsafe fn changes_soon(word: *const u32, expected: u32) -> bool {
    if DRAWER.load(Ordering::Relaxed) != thread_id() || !ANSWERS_AT_ONCE.load(Ordering::Relaxed) {
        return false;
    }
    let word = &*word.cast::<AtomicU32>();
    let start = Instant::now();
    while start.elapsed() < WATCH {
        for _ in 0..16 {
            if word.load(Ordering::Acquire) != expected {
                return true;
            }
            std::hint::spin_loop();
        }
    }
    false
}

/// Runs a wait on `object`, and times it on the drawing thread. Keeps `errno`.
pub fn wait<T>(object: usize, work: Work, run: impl FnOnce() -> T) -> T {
    if DRAWER.load(Ordering::Relaxed) != thread_id() {
        return run();
    }
    WAKER.store(0, Ordering::Relaxed);
    AWAITED.store(object, Ordering::Relaxed);
    ring();
    let start = Instant::now();
    let result = run();
    let nanos = start.elapsed().as_nanos() as u64;
    AWAITED.store(0, Ordering::Relaxed);
    SLOW_FRAMES.current[work as usize].fetch_add(nanos, Ordering::Relaxed);
    let main = main_thread();
    let waker = match WAKER.load(Ordering::Relaxed) {
        // It saw the answer before the main thread said that it woke anyone.
        0 if ANSWERS_AT_ONCE.load(Ordering::Relaxed) && nanos < WATCH.as_nanos() as u64 => main,
        waker => waker,
    };
    let is_quick = waker == main && nanos < ALERT.as_nanos() as u64;
    ANSWERS_AT_ONCE.store(is_quick, Ordering::Relaxed);
    let mut waits = lock(&SLOW_FRAMES.waits);
    let one = Waits { nanos, count: 1 };
    match waits.iter_mut().find(|(thread, _)| *thread == waker) {
        Some((_, waits)) => waits.add(one),
        None => waits.push((waker, one)),
    }
    result
}

/// Call before waking the threads that wait on `object`.
pub fn wakes(object: usize) {
    WAKE_CALLS.with(|calls| calls.set(calls.get() + 1));
    if AWAITED.load(Ordering::Relaxed) == object {
        WAKER.store(thread_id(), Ordering::Relaxed);
    }
}

/// Windows does not tell how long a thread waited for a processor.
#[cfg(windows)]
fn queued_nanos() -> u64 {
    0
}

/// Nanoseconds this thread could have run but did not.
#[cfg(unix)]
fn queued_nanos() -> u64 {
    thread_local!(static STATISTICS: Option<File> = File::open("/proc/thread-self/schedstat").ok());
    let mut text = [0_u8; 96];
    let read = STATISTICS.with(|file| file.as_ref()?.read_at(&mut text, 0).ok());
    std::str::from_utf8(&text[..read.unwrap_or(0)])
        .ok()
        .and_then(|text| text.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn thread_name(thread: i32) -> String {
    if thread == 0 {
        return "a timer".to_string();
    }
    #[cfg(windows)]
    return libc::thread_name(thread).unwrap_or_else(|| "a thread without a name".to_string());
    #[cfg(unix)]
    std::fs::read_to_string(format!("/proc/self/task/{thread}/comm")).map_or_else(
        |_| "a closed thread".to_string(),
        |name| name.trim().to_string(),
    )
}

pub(super) static SLOW_FRAMES: SlowFrames = SlowFrames::new();

fn thread_nanos() -> u64 {
    let mut time: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// Roblox needs two or three answers for a normal frame. While its frame rate
/// limit holds the next one back, it asks again as fast as it is answered.
const ANSWERS_AT_FULL_SPEED: u32 = 32;
/// Some frames need hundreds. One that asks for more waits for Roblox's workers,
/// and two threads that only ask and answer take the processor from them.
#[cfg(windows)]
fn answers_before_rest(is_steady: bool) -> u32 {
    if is_steady {
        1_000
    } else {
        5_000
    }
}

/// Time until the next steady turn. A late one is not followed by a full rest,
/// which would hold up the next frame too.
fn steady_rest(due: &mut Instant, now: Instant) -> Duration {
    // Input ended the last rest early, which must not put the next turn off.
    if *due > now + STEADY {
        *due -= STEADY;
    }
    let rest = due.saturating_duration_since(now);
    *due = if rest.is_zero() { now } else { *due } + STEADY;
    rest
}

/// Watches the main thread's turns.
pub struct MainTurns {
    ended: Option<Instant>,
    frame: u64,
    frame_seen: Instant,
    answers: u32,
    /// How long a frame lasts at the frame rate limit.
    limit: Option<Duration>,
    /// When the next steady turn is due. None answers at once instead.
    steady: Option<Instant>,
}

impl MainTurns {
    pub fn new(limit: Option<Duration>, is_steady: bool) -> MainTurns {
        MainTurns {
            ended: None,
            frame: 0,
            frame_seen: Instant::now(),
            answers: 0,
            limit,
            steady: is_steady.then(Instant::now),
        }
    }

    fn note(&mut self, frame: u64, has_answered: bool, now: Instant) {
        if frame != self.frame {
            (self.frame, self.frame_seen, self.answers) = (frame, now, 0);
        }
        self.answers += u32::from(has_answered);
    }

    /// Whether Roblox only passes the time until its next frame is due, so that
    /// quick answers would keep two processor cores busy for nothing. A computer
    /// that does not reach the limit has no time to pass: it waits for real work.
    fn is_passing_time(&self, usual_micros: u64, now: Instant) -> bool {
        let Some(limit) = self.limit else {
            return false;
        };
        let usual = Duration::from_micros(usual_micros);
        self.answers > ANSWERS_AT_FULL_SPEED
            && !usual.is_zero()
            && usual < limit * 5 / 4
            && now.duration_since(self.frame_seen) < limit
    }

    /// Whether the main thread should rest even if the drawing thread asks.
    fn may_rest(&self) -> bool {
        #[cfg(windows)]
        let only_asks = self.answers > answers_before_rest(self.steady.is_some());
        #[cfg(unix)]
        let only_asks = self.steady.is_some();
        only_asks
            || self.is_passing_time(
                SLOW_FRAMES.usual_micros.load(Ordering::Relaxed),
                Instant::now(),
            )
    }

    /// How long to rest now, and whether the drawing thread may end it.
    pub fn rest(&mut self) -> (Duration, bool) {
        // Some of the questions still matter, and a steady turn for each adds up.
        #[cfg(windows)]
        if self.may_rest() {
            return (REST, false);
        }
        let rest = match &mut self.steady {
            Some(due) => steady_rest(due, Instant::now()),
            None => REST,
        };
        (rest, !self.may_rest())
    }

    /// Runs `serve` until Roblox has had no use for it for a moment. In some
    /// frames another thread asks over a hundred times in a row and waits for
    /// each answer, so a rest after every one would add up.
    pub fn serve<E>(&mut self, mut serve: impl FnMut() -> Result<(), E>) -> Result<(), E> {
        let started = Instant::now();
        let mut alert_until = started;
        loop {
            let calls = wake_calls();
            self.step(&mut serve)?;
            let now = Instant::now();
            let has_answered = wake_calls() != calls;
            self.note(super::vulkan::frame_count(), has_answered, now);
            if has_answered {
                alert_until = now + ALERT;
            }
            if self.may_rest() || now >= alert_until || now >= started + LONGEST_ALERT {
                return Ok(());
            }
            std::hint::spin_loop();
        }
    }

    fn step<T>(&mut self, run: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        if let Some(ended) = self.ended {
            let gap = start.duration_since(ended).as_nanos() as u64;
            SLOW_FRAMES.current[Work::MainGap as usize].fetch_max(gap, Ordering::Relaxed);
        }
        let result = run();
        let end = Instant::now();
        let step = end.duration_since(start).as_nanos() as u64;
        SLOW_FRAMES.current[Work::MainStep as usize].fetch_add(step, Ordering::Relaxed);
        self.ended = Some(end);
        result
    }
}

impl SlowFrames {
    const fn new() -> SlowFrames {
        SlowFrames {
            current: [const { AtomicU64::new(0) }; KINDS],
            slow: [const { AtomicU64::new(0) }; KINDS],
            others: [const { AtomicU64::new(0) }; KINDS],
            slow_count: AtomicU64::new(0),
            slow_micros: AtomicU64::new(0),
            other_count: AtomicU64::new(0),
            usual_micros: AtomicU64::new(0),
            drawing: AtomicU64::new(0),
            queued: AtomicU64::new(0),
            waits: Mutex::new(Vec::new()),
            slow_waits: Mutex::new(BTreeMap::new()),
            hitches: AtomicU64::new(0),
            longest_micros: AtomicU64::new(0),
        }
    }

    pub(super) fn time<T>(&self, work: Work, run: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = run();
        let nanos = start.elapsed().as_nanos() as u64;
        self.current[work as usize].fetch_add(nanos, Ordering::Relaxed);
        result
    }

    /// Only the thread that presents calls this.
    pub(super) fn frame(&self, micros: u64) {
        DRAWER.store(thread_id(), Ordering::Relaxed);
        let clocks = [
            (Work::Drawing, thread_nanos(), &self.drawing),
            (Work::Queued, queued_nanos(), &self.queued),
        ];
        for (work, now, last) in clocks {
            let nanos = now.saturating_sub(last.swap(now, Ordering::Relaxed));
            // Another thread's clock says nothing about this one.
            let nanos = if nanos > micros * 1_100 { 0 } else { nanos };
            self.current[work as usize].store(nanos, Ordering::Relaxed);
        }
        let mut waits = lock(&self.waits);
        if micros >= FREEZE_MICROS {
            let spent =
                |work: Work| self.current[work as usize].load(Ordering::Relaxed) / 1_000_000;
            crate::logger::info(&format!(
                "The picture stood still for {} ms: {} ms in the main thread's work, {} ms of processor time on the drawing thread, {} ms waiting for the graphics card, {} wait(s) for other threads",
                micros / 1000,
                spent(Work::MainStep),
                spent(Work::Drawing),
                spent(Work::Waiting),
                waits.iter().map(|(_, waits)| waits.count).sum::<u64>(),
            ));
        }
        if self.count(micros) {
            let mut slow_waits = lock(&self.slow_waits);
            for (thread, waits) in waits.iter() {
                slow_waits
                    .entry(thread_name(*thread))
                    .or_default()
                    .add(*waits);
            }
        }
        waits.clear();
    }

    /// Whether the frame was slow.
    fn count(&self, micros: u64) -> bool {
        let usual = self.usual_micros.load(Ordering::Relaxed);
        let is_slow = usual != 0 && micros > FLOOR_MICROS.max(usual * 2);
        let totals = if is_slow { &self.slow } else { &self.others };
        for (current, total) in self.current.iter().zip(totals) {
            total.fetch_add(current.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        }
        if is_slow {
            self.slow_count.fetch_add(1, Ordering::Relaxed);
            self.slow_micros.fetch_add(micros, Ordering::Relaxed);
            self.longest_micros.fetch_max(micros, Ordering::Relaxed);
            if micros >= HITCH_MICROS {
                self.hitches.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.other_count.fetch_add(1, Ordering::Relaxed);
        }
        let usual = if usual == 0 {
            micros
        } else {
            (usual * 31 + micros) / 32
        };
        self.usual_micros.store(usual, Ordering::Relaxed);
        is_slow
    }

    /// Describes the slow frames since the last call, next to the others.
    pub(super) fn take(&self) -> Option<String> {
        let take = |value: &AtomicU64| value.swap(0, Ordering::Relaxed);
        let (count, others) = (take(&self.slow_count), take(&self.other_count));
        let micros = take(&self.slow_micros);
        take(&self.usual_micros);
        let (slow, usual) = (
            self.slow.each_ref().map(take),
            self.others.each_ref().map(take),
        );
        let (hitches, longest) = (take(&self.hitches), take(&self.longest_micros));
        let mut waits: Vec<_> = std::mem::take(&mut *lock(&self.slow_waits))
            .into_iter()
            .collect();
        if count == 0 {
            return None;
        }
        waits.sort_by_key(|(_, waits)| std::cmp::Reverse(waits.nanos));
        let each = |nanos: u64, count: u64| nanos as f64 / 1e6 / count.max(1) as f64;
        let parts: Vec<String> = NAMES
            .iter()
            .zip(slow.into_iter().zip(usual))
            .map(|(name, (slow, usual))| {
                let (slow, usual) = (each(slow, count), each(usual, others));
                format!("{slow:.2} ms {name} (usually {usual:.2})")
            })
            .collect();
        let waits: Vec<String> = waits
            .iter()
            .take(6)
            .map(|(name, waits)| {
                let share = waits.count as f64 / count as f64;
                format!("{name} {:.2} ms in {share:.1}", each(waits.nanos, count))
            })
            .collect();
        let waits = if waits.is_empty() {
            "none".to_string()
        } else {
            waits.join(", ")
        };
        Some(format!(
            "{count} slow frame(s) took {:.2} ms on average, {hitches} of them over 33 ms and the longest {:.0} ms: {}. Waits by who ended them: {waits}",
            each(micros * 1000, count),
            longest as f64 / 1e3,
            parts.join(", "),
        ))
    }
}

const MISSING: vk::Result = vk::Result::ERROR_INITIALIZATION_FAILED;

unsafe extern "system" fn create_graphics_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    infos: *const vk::GraphicsPipelineCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Pipeline,
) -> vk::Result {
    match cached_host_call!(
        c"vkCreateGraphicsPipelines",
        vk::PFN_vkCreateGraphicsPipelines
    ) {
        Some(create) => SLOW_FRAMES.time(Work::Shaders, || {
            create(device, cache, count, infos, allocator, output)
        }),
        None => MISSING,
    }
}

unsafe extern "system" fn create_compute_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    infos: *const vk::ComputePipelineCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Pipeline,
) -> vk::Result {
    match cached_host_call!(
        c"vkCreateComputePipelines",
        vk::PFN_vkCreateComputePipelines
    ) {
        Some(create) => SLOW_FRAMES.time(Work::Shaders, || {
            create(device, cache, count, infos, allocator, output)
        }),
        None => MISSING,
    }
}

unsafe extern "system" fn allocate_memory(
    device: vk::Device,
    info: *const vk::MemoryAllocateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::DeviceMemory,
) -> vk::Result {
    match cached_host_call!(c"vkAllocateMemory", vk::PFN_vkAllocateMemory) {
        Some(allocate) => {
            SLOW_FRAMES.time(Work::Memory, || allocate(device, info, allocator, output))
        }
        None => MISSING,
    }
}

unsafe extern "system" fn wait_for_fences(
    device: vk::Device,
    count: u32,
    fences: *const vk::Fence,
    wait_all: vk::Bool32,
    timeout: u64,
) -> vk::Result {
    match cached_host_call!(c"vkWaitForFences", vk::PFN_vkWaitForFences) {
        Some(wait) => SLOW_FRAMES.time(Work::Waiting, || {
            wait(device, count, fences, wait_all, timeout)
        }),
        None => MISSING,
    }
}

pub(super) fn device_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkCreateGraphicsPipelines" => create_graphics_pipelines as *const (),
        b"vkCreateComputePipelines" => create_compute_pipelines as *const (),
        b"vkAllocateMemory" => allocate_memory as *const (),
        b"vkWaitForFences" => wait_for_fences as *const (),
        _ => return None,
    };
    Some(function as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_steady_turn_does_not_rest() {
        let start = Instant::now();
        let mut due = start + STEADY;
        assert_eq!(steady_rest(&mut due, start), STEADY);
        assert_eq!(due, start + STEADY * 2);
        assert!(steady_rest(&mut due, start + STEADY * 5).is_zero());
        assert_eq!(due, start + STEADY * 6);
    }

    #[test]
    fn input_does_not_put_the_next_steady_turn_off() {
        let start = Instant::now();
        let mut due = start + STEADY;
        for millis in 0..1000 {
            let rest = steady_rest(&mut due, start + Duration::from_millis(millis));
            assert!(rest <= STEADY, "{rest:?} after {millis} ms");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_frame_that_only_asks_gets_short_rests() {
        for is_steady in [true, false] {
            let mut turns = MainTurns::new(None, is_steady);
            for _ in 0..answers_before_rest(is_steady) {
                turns.note(1, true, Instant::now());
            }
            assert!(turns.rest().1);
            turns.note(1, true, Instant::now());
            assert_eq!(turns.rest(), (REST, false));
            turns.note(2, false, Instant::now());
            assert!(turns.rest().1);
        }
    }

    #[test]
    fn answers_slow_down_only_while_the_limit_holds_a_frame_back() {
        let (start, soon) = (Instant::now(), Duration::from_millis(10));
        let mut turns = MainTurns::new(Some(Duration::from_micros(16_667)), false);
        for _ in 0..ANSWERS_AT_FULL_SPEED {
            turns.note(1, true, start);
        }
        assert!(!turns.is_passing_time(17_000, start + soon));
        turns.note(1, true, start);
        assert!(turns.is_passing_time(17_000, start + soon));
        assert!(!turns.is_passing_time(17_000, start + soon * 2));
        // Below the limit, as after a long freeze.
        assert!(!turns.is_passing_time(40_000, start + soon));
        turns.limit = None;
        assert!(!turns.is_passing_time(17_000, start + soon));
    }

    #[test]
    fn only_slow_frames_count() {
        let frames = SlowFrames::new();
        assert_eq!(frames.take(), None);
        for _ in 0..10 {
            frames.current[Work::Waiting as usize].store(3_000_000, Ordering::Relaxed);
            frames.count(4_000);
        }
        assert_eq!(frames.take(), None);
        frames.count(4_000);
        frames.current[Work::Shaders as usize].store(20_000_000, Ordering::Relaxed);
        frames.count(30_000);
        let text = frames.take().unwrap();
        assert!(text.starts_with("1 slow frame(s) took 30.00 ms on average, 0 of them over 33 ms and the longest 30 ms: 20.00 ms building"));
        assert!(text.contains("0.00 ms waiting for the graphics card (usually 0.00)"));
        let waits = Waits {
            nanos: 8_000_000,
            count: 4,
        };
        lock(&frames.slow_waits).insert("Main".to_string(), waits);
        for _ in 0..10 {
            frames.count(4_000);
        }
        frames.count(40_000);
        frames.count(50_000);
        let text = frames.take().unwrap();
        assert!(text.contains("2 of them over 33 ms and the longest 50 ms"));
        assert!(text.ends_with("Waits by who ended them: Main 4.00 ms in 2.0"));
    }

    #[test]
    fn the_thread_that_ends_a_wait_is_known() {
        let _bell = lock(&BELL);
        DRAWER.store(thread_id(), Ordering::Relaxed);
        let object = 0x1000;
        let waker = wait(object, Work::Locks, || {
            let other = std::thread::spawn(move || {
                wakes(object + 8);
                wakes(object);
                thread_id()
            });
            other.join().unwrap()
        });
        assert_eq!(WAKER.load(Ordering::Relaxed), waker);
        assert_eq!(AWAITED.load(Ordering::Relaxed), 0);
        assert_eq!(thread_name(0), "a timer");
        DRAWER.store(0, Ordering::Relaxed);
    }

    /// For tests that share the doorbell.
    static BELL: Mutex<()> = Mutex::new(());

    #[test]
    fn a_ring_ends_the_rest_once() {
        let _bell = lock(&BELL);
        #[cfg(windows)]
        let poll = |bell: Bell| unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(bell as _, 0) == 0
        };
        #[cfg(unix)]
        let poll = |bell: Bell| {
            let mut watched = libc::pollfd {
                fd: bell,
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe { libc::poll(&mut watched, 1, 0) > 0 }
        };
        let mut rung = Vec::new();
        for rings in [true, false] {
            rest(|bell| {
                if rings {
                    ring();
                }
                rung.push(poll(bell));
                rung[rung.len() - 1]
            });
        }
        assert_eq!(rung, [true, false]);
    }

    #[test]
    fn the_main_thread_stays_alert_after_an_answer() {
        let mut turns = 0;
        let serve = || -> Result<(), ()> {
            turns += 1;
            if turns < 5 {
                wakes(1);
            }
            Ok(())
        };
        MainTurns::new(None, false).serve(serve).unwrap();
        assert!(turns > 5, "{turns}");
        let mut idle = 0;
        let serve = || -> Result<(), ()> {
            idle += 1;
            Ok(())
        };
        MainTurns::new(None, false).serve(serve).unwrap();
        assert_eq!(idle, 1);
    }

    #[test]
    fn only_a_quick_answer_is_watched_for() {
        let _bell = lock(&BELL);
        DRAWER.store(thread_id(), Ordering::Relaxed);
        let word = AtomicU32::new(1);
        let soon = |expected| unsafe { changes_soon(word.as_ptr(), expected) };
        ANSWERS_AT_ONCE.store(false, Ordering::Relaxed);
        assert!(!soon(0));
        ANSWERS_AT_ONCE.store(true, Ordering::Relaxed);
        assert!(soon(0));
        assert!(!soon(1));
        // A slow wait stops the watching.
        wait(0x2000, Work::Others, || std::thread::sleep(ALERT * 2));
        assert!(!soon(0));
        DRAWER.store(0, Ordering::Relaxed);
    }
}
