// SPDX-License-Identifier: Apache-2.0

//! Finds out what slow frames were spent on: how long Roblox was inside each
//! kind of Vulkan call that can hold up a frame, and what its drawing thread
//! waited for.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use ash::vk;

use super::bionic_pthread::current_tid as thread_id;
use super::vulkan::{cached_host_call, host_function, instance, INSTANCE};

const FLOOR_MICROS: u64 = 4_000;
const LONG_WAIT_NANOS: u64 = 1_000_000;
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
    /// The longest wait since the last frame, and the thread that ended it.
    longest: AtomicU64,
    longest_waker: AtomicI32,
    /// How many slow frames each thread's wake-up ended the longest wait of.
    wakers: Mutex<BTreeMap<String, u32>>,
}

static DRAWER: AtomicI32 = AtomicI32::new(0);
/// What the drawing thread waits on right now, and who woke it.
static AWAITED: AtomicUsize = AtomicUsize::new(0);
static WAKER: AtomicI32 = AtomicI32::new(0);

/// Runs a wait on `object`, and times it on the drawing thread. Keeps `errno`.
pub fn wait<T>(object: usize, work: Work, run: impl FnOnce() -> T) -> T {
    if DRAWER.load(Ordering::Relaxed) != thread_id() {
        return run();
    }
    WAKER.store(0, Ordering::Relaxed);
    AWAITED.store(object, Ordering::Relaxed);
    let start = Instant::now();
    let result = run();
    let nanos = start.elapsed().as_nanos() as u64;
    AWAITED.store(0, Ordering::Relaxed);
    SLOW_FRAMES.current[work as usize].fetch_add(nanos, Ordering::Relaxed);
    if nanos > SLOW_FRAMES.longest.load(Ordering::Relaxed) {
        let waker = WAKER.load(Ordering::Relaxed);
        SLOW_FRAMES.longest.store(nanos, Ordering::Relaxed);
        SLOW_FRAMES.longest_waker.store(waker, Ordering::Relaxed);
    }
    result
}

/// Call before waking the threads that wait on `object`.
pub fn wakes(object: usize) {
    if AWAITED.load(Ordering::Relaxed) == object {
        WAKER.store(thread_id(), Ordering::Relaxed);
    }
}

/// Nanoseconds this thread could have run but did not.
fn queued_nanos() -> u64 {
    thread_local!(static STATISTICS: Option<File> = File::open("/proc/thread-self/schedstat").ok());
    let mut text = [0_u8; 96];
    let read = STATISTICS.with(|file| file.as_ref()?.read_at(&mut text, 0).ok());
    std::str::from_utf8(&text[..read.unwrap_or(0)])
        .ok()
        .and_then(|text| text.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

fn thread_name(thread: i32) -> String {
    if thread == 0 {
        return "a timer".to_string();
    }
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

/// Watches the main thread's turns.
pub struct MainTurns(Option<Instant>);

impl MainTurns {
    pub const fn new() -> MainTurns {
        MainTurns(None)
    }

    pub fn step<T>(&mut self, run: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        if let Some(ended) = self.0 {
            let gap = start.duration_since(ended).as_nanos() as u64;
            SLOW_FRAMES.current[Work::MainGap as usize].fetch_max(gap, Ordering::Relaxed);
        }
        let result = run();
        let end = Instant::now();
        let step = end.duration_since(start).as_nanos() as u64;
        SLOW_FRAMES.current[Work::MainStep as usize].fetch_add(step, Ordering::Relaxed);
        self.0 = Some(end);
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
            longest: AtomicU64::new(0),
            longest_waker: AtomicI32::new(0),
            wakers: Mutex::new(BTreeMap::new()),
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
        let longest = self.longest.swap(0, Ordering::Relaxed);
        if self.count(micros) && longest > LONG_WAIT_NANOS {
            let waker = thread_name(self.longest_waker.load(Ordering::Relaxed));
            let mut wakers = self.wakers.lock().unwrap_or_else(PoisonError::into_inner);
            *wakers.entry(waker).or_default() += 1;
        }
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
        let mut wakers = self.wakers.lock().unwrap_or_else(PoisonError::into_inner);
        let mut wakers: Vec<_> = std::mem::take(&mut *wakers).into_iter().collect();
        if count == 0 {
            return None;
        }
        wakers.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let wakers: Vec<String> = wakers
            .iter()
            .take(5)
            .map(|(name, count)| format!("{name} {count}"))
            .collect();
        let each = |nanos: u64, count: u64| nanos as f64 / 1e6 / count.max(1) as f64;
        let parts: Vec<String> = NAMES
            .iter()
            .zip(slow.into_iter().zip(usual))
            .map(|(name, (slow, usual))| {
                let (slow, usual) = (each(slow, count), each(usual, others));
                format!("{slow:.2} ms {name} (usually {usual:.2})")
            })
            .collect();
        Some(format!(
            "{count} slow frame(s) took {:.2} ms on average: {}. Long waits were ended by: {}",
            each(micros * 1000, count),
            parts.join(", "),
            if wakers.is_empty() {
                "nothing".to_string()
            } else {
                wakers.join(", ")
            }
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
        assert!(text.starts_with("1 slow frame(s) took 30.00 ms on average: 20.00 ms building"));
        assert!(text.contains("0.00 ms waiting for the graphics card (usually 0.00)"));
    }

    #[test]
    fn the_thread_that_ends_a_wait_is_known() {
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
}
