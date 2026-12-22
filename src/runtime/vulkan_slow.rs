// SPDX-License-Identifier: Apache-2.0

//! Finds out what slow frames were spent on: how long Roblox was inside each
//! kind of Vulkan call that can hold up a frame.

use std::ffi::CStr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use ash::vk;

use super::vulkan::{cached_host_call, host_function, instance, INSTANCE};

const FLOOR_MICROS: u64 = 4_000;

#[derive(Clone, Copy)]
pub(super) enum Work {
    Shaders,
    Memory,
    Waiting,
    Showing,
}

const NAMES: [&str; 4] = [
    "building shaders",
    "getting video memory",
    "waiting for the graphics card",
    "showing the picture",
];

pub(super) struct SlowFrames {
    /// Nanoseconds in each kind of work since the last frame.
    current: [AtomicU64; 4],
    /// The same, added up over slow frames.
    slow: [AtomicU64; 4],
    slow_count: AtomicU64,
    slow_micros: AtomicU64,
    usual_micros: AtomicU64,
}

pub(super) static SLOW_FRAMES: SlowFrames = SlowFrames::new();

impl SlowFrames {
    const fn new() -> SlowFrames {
        SlowFrames {
            current: [const { AtomicU64::new(0) }; 4],
            slow: [const { AtomicU64::new(0) }; 4],
            slow_count: AtomicU64::new(0),
            slow_micros: AtomicU64::new(0),
            usual_micros: AtomicU64::new(0),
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
        let usual = self.usual_micros.load(Ordering::Relaxed);
        let is_slow = usual != 0 && micros > FLOOR_MICROS.max(usual * 2);
        for (current, slow) in self.current.iter().zip(&self.slow) {
            let nanos = current.swap(0, Ordering::Relaxed);
            if is_slow {
                slow.fetch_add(nanos, Ordering::Relaxed);
            }
        }
        if is_slow {
            self.slow_count.fetch_add(1, Ordering::Relaxed);
            self.slow_micros.fetch_add(micros, Ordering::Relaxed);
        }
        let usual = if usual == 0 {
            micros
        } else {
            (usual * 31 + micros) / 32
        };
        self.usual_micros.store(usual, Ordering::Relaxed);
    }

    /// Describes the slow frames since the last call.
    pub(super) fn take(&self) -> Option<String> {
        let count = self.slow_count.swap(0, Ordering::Relaxed);
        let micros = self.slow_micros.swap(0, Ordering::Relaxed);
        self.usual_micros.store(0, Ordering::Relaxed);
        let work = self
            .slow
            .each_ref()
            .map(|slow| slow.swap(0, Ordering::Relaxed));
        if count == 0 {
            return None;
        }
        let each = |nanos: u64| nanos as f64 / 1e6 / count as f64;
        let parts: Vec<String> = NAMES
            .iter()
            .zip(work)
            .map(|(name, nanos)| format!("{:.2} ms {name}", each(nanos)))
            .collect();
        Some(format!(
            "{count} slow frame(s) took {:.2} ms on average: {}",
            each(micros * 1000),
            parts.join(", ")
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
            frames.frame(4_000);
        }
        assert_eq!(frames.take(), None);
        frames.frame(4_000);
        frames.current[Work::Shaders as usize].store(20_000_000, Ordering::Relaxed);
        frames.frame(30_000);
        let text = frames.take().unwrap();
        assert!(text.starts_with("1 slow frame(s) took 30.00 ms on average: 20.00 ms building"));
        assert!(text.contains("0.00 ms waiting"));
    }
}
