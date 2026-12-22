// SPDX-License-Identifier: Apache-2.0

//! ETC2 and EAC textures for desktop GPUs, which cannot sample them.
//!
//! The format rules and shader come from Nightcap's vulkan_etc2_emulation.cc;
//! the scheduling does not. Images are created in an uncompressed format, and
//! each upload is decoded by a compute shader into scratch memory. Those
//! dispatches go into a companion command buffer that is submitted right before
//! the one holding the upload, so Roblox's own compute state stays untouched and
//! the CPU never waits for or copies a texture.

use std::collections::HashMap;
use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use ash::vk;

use super::vulkan::{cached_host_call, host_function, instance, lock, read_list, write_list};
use super::vulkan::{HostFunction, INSTANCE};
use crate::logger::{info, warn};

const BLOCK_BYTES: u64 = 16 * 1024 * 1024;
const IDLE_BLOCKS: usize = 4;
const SETS_PER_POOL: u32 = 64;
// The largest value a driver may ask for.
const STORAGE_ALIGNMENT: u64 = 256;
const GROUP_BLOCKS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    host: vk::Format,
    /// The number the shader knows the encoding by.
    encoding: u32,
    block_bytes: u64,
    texel_bytes: u64,
}

fn emulated_format(format: vk::Format) -> Option<Format> {
    use vk::Format as F;
    let (host, encoding, block_bytes, texel_bytes) = match format {
        F::ETC2_R8G8B8_UNORM_BLOCK => (F::R8G8B8A8_UNORM, 0, 8, 4),
        F::ETC2_R8G8B8_SRGB_BLOCK => (F::R8G8B8A8_SRGB, 0, 8, 4),
        F::ETC2_R8G8B8A1_UNORM_BLOCK => (F::R8G8B8A8_UNORM, 1, 8, 4),
        F::ETC2_R8G8B8A1_SRGB_BLOCK => (F::R8G8B8A8_SRGB, 1, 8, 4),
        F::ETC2_R8G8B8A8_UNORM_BLOCK => (F::R8G8B8A8_UNORM, 2, 16, 4),
        F::ETC2_R8G8B8A8_SRGB_BLOCK => (F::R8G8B8A8_SRGB, 2, 16, 4),
        F::EAC_R11_UNORM_BLOCK => (F::R16_UNORM, 3, 8, 2),
        F::EAC_R11_SNORM_BLOCK => (F::R16_SNORM, 4, 8, 2),
        F::EAC_R11G11_UNORM_BLOCK => (F::R16G16_UNORM, 5, 16, 4),
        F::EAC_R11G11_SNORM_BLOCK => (F::R16G16_SNORM, 6, 16, 4),
        _ => return None,
    };
    Some(Format {
        host,
        encoding,
        block_bytes,
        texel_bytes,
    })
}

/// One region of an upload, in the units the shader needs.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Job {
    blocks_wide: u32,
    blocks_high: u32,
    layers: u32,
    source_row_blocks: u32,
    source_layer_blocks: u32,
    source_start: u64,
    source_end: u64,
    decoded_layer_bytes: u64,
}

impl Job {
    fn new(format: Format, region: &vk::BufferImageCopy) -> Option<Job> {
        let extent = region.image_extent;
        let layers = region.image_subresource.layer_count * extent.depth;
        if extent.width == 0 || extent.height == 0 || layers == 0 {
            return None;
        }
        let blocks = |packed: u32, tight: u32| if packed == 0 { tight } else { packed }.div_ceil(4);
        let blocks_wide = extent.width.div_ceil(4);
        let blocks_high = extent.height.div_ceil(4);
        let source_row_blocks = blocks(region.buffer_row_length, extent.width);
        let source_layer_blocks =
            source_row_blocks * blocks(region.buffer_image_height, extent.height);
        let last_block = u64::from(layers - 1) * u64::from(source_layer_blocks)
            + u64::from(blocks_high - 1) * u64::from(source_row_blocks)
            + u64::from(blocks_wide);
        Some(Job {
            blocks_wide,
            blocks_high,
            layers,
            source_row_blocks,
            source_layer_blocks,
            source_start: region.buffer_offset,
            source_end: region.buffer_offset + last_block * format.block_bytes,
            decoded_layer_bytes: u64::from(blocks_wide)
                * u64::from(blocks_high)
                * 16
                * format.texel_bytes,
        })
    }

    fn decoded_bytes(&self) -> u64 {
        // Copies need offsets aligned to both the texel and four bytes.
        (self.decoded_layer_bytes * u64::from(self.layers)).next_multiple_of(16)
    }

    /// The same region, read from decoded texels at `offset`.
    fn decoded_copy(&self, region: &vk::BufferImageCopy, offset: u64) -> vk::BufferImageCopy {
        vk::BufferImageCopy {
            buffer_offset: offset,
            buffer_row_length: self.blocks_wide * 4,
            buffer_image_height: self.blocks_high * 4,
            ..*region
        }
    }
}

struct Block {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    used: u64,
}

/// The decodes that must run before one of Roblox's command buffers.
struct Companion {
    family: u32,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    recording: bool,
    descriptor_pools: Vec<vk::DescriptorPool>,
    sets_used: u32,
    blocks: Vec<Block>,
}

struct Commands {
    pool: vk::CommandPool,
    companion: Option<Companion>,
    secondaries: Vec<vk::CommandBuffer>,
}

#[derive(Default)]
struct State {
    images: HashMap<vk::Image, Format>,
    pool_families: HashMap<vk::CommandPool, u32>,
    commands: HashMap<vk::CommandBuffer, Commands>,
    idle_companions: Vec<Companion>,
    idle_blocks: Vec<Block>,
}

struct Decoder {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    state: Mutex<State>,
    /// Command buffers that need work before they are submitted or reused.
    /// Zero lets the per-frame calls skip the lock.
    tracked: AtomicUsize,
}

static DECODER: RwLock<Option<Arc<Decoder>>> = RwLock::new(None);

fn decoder() -> Option<Arc<Decoder>> {
    DECODER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn replace_decoder(decoder: Option<Decoder>) -> Option<Arc<Decoder>> {
    std::mem::replace(
        &mut DECODER
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        decoder.map(Arc::new),
    )
}

pub unsafe fn needs_emulation(physical_device: vk::PhysicalDevice) -> bool {
    let mut features = vk::PhysicalDeviceFeatures::default();
    match cached_host_call!(
        c"vkGetPhysicalDeviceFeatures",
        vk::PFN_vkGetPhysicalDeviceFeatures
    ) {
        Some(query) => query(physical_device, &mut features),
        None => return false,
    }
    features.texture_compression_etc2 == vk::FALSE
}

/// Prepares a new device for emulation.
pub unsafe fn attach(physical_device: vk::PhysicalDevice, device: vk::Device) {
    match Decoder::new(physical_device, device) {
        Ok(decoder) => {
            replace_decoder(Some(decoder));
            info("Decoding ETC2 textures on the GPU");
        }
        Err(error) => warn(&format!("ETC2 textures will not work: {error:?}")),
    }
}

impl Decoder {
    unsafe fn new(
        physical_device: vk::PhysicalDevice,
        device: vk::Device,
    ) -> Result<Decoder, vk::Result> {
        let load = cached_host_call!(c"vkGetDeviceProcAddr", vk::PFN_vkGetDeviceProcAddr)
            .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let device = ash::Device::load_with(
            |name| {
                load(device, name.as_ptr())
                    .map_or(std::ptr::null(), |function| function as *const c_void)
            },
            device,
        );
        let mut memory = vk::PhysicalDeviceMemoryProperties::default();
        cached_host_call!(
            c"vkGetPhysicalDeviceMemoryProperties",
            vk::PFN_vkGetPhysicalDeviceMemoryProperties
        )
        .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?(physical_device, &mut memory);

        let binding = |binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        };
        let bindings = [binding(0), binding(1)];
        let set_layout = device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )?;
        let constants = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(32)];
        let layouts = [set_layout];
        let pipeline_layout = device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts)
                .push_constant_ranges(&constants),
            None,
        )?;
        let code = ash::util::read_spv(&mut std::io::Cursor::new(include_bytes!(
            "shaders/etc2_decode.spv"
        )))
        .map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let module = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
        let pipelines = device.create_compute_pipelines(
            vk::PipelineCache::null(),
            &[vk::ComputePipelineCreateInfo::default()
                .layout(pipeline_layout)
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(module)
                        .name(c"main"),
                )],
            None,
        );
        device.destroy_shader_module(module, None);
        Ok(Decoder {
            device,
            memory,
            set_layout,
            pipeline_layout,
            pipeline: pipelines.map_err(|(_, error)| error)?[0],
            state: Mutex::new(State::default()),
            tracked: AtomicUsize::new(0),
        })
    }

    unsafe fn create_block(&self, size: u64) -> Result<Block, vk::Result> {
        let buffer = self.device.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC),
            None,
        )?;
        let requirements = self.device.get_buffer_memory_requirements(buffer);
        let usable = |index: &u32| requirements.memory_type_bits & (1 << index) != 0;
        let is_local = |index: &u32| {
            self.memory.memory_types[*index as usize]
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        };
        let types = 0..self.memory.memory_type_count;
        let memory_type = types
            .clone()
            .find(|index| usable(index) && is_local(index))
            .or_else(|| types.clone().find(usable))
            .unwrap_or(0);
        let memory = self
            .device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(memory_type),
                None,
            )
            .inspect_err(|_| self.device.destroy_buffer(buffer, None))?;
        let block = Block {
            buffer,
            memory,
            size,
            used: 0,
        };
        match self.device.bind_buffer_memory(buffer, memory, 0) {
            Ok(()) => Ok(block),
            Err(error) => {
                self.destroy_block(block);
                Err(error)
            }
        }
    }

    unsafe fn destroy_block(&self, block: Block) {
        self.device.destroy_buffer(block.buffer, None);
        self.device.free_memory(block.memory, None);
    }

    unsafe fn create_companion(&self, family: u32) -> Result<Companion, vk::Result> {
        let pool = self.device.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(family),
            None,
        )?;
        let commands = self
            .device
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .inspect_err(|_| self.device.destroy_command_pool(pool, None))?[0];
        Ok(Companion {
            family,
            pool,
            commands,
            recording: false,
            descriptor_pools: Vec::new(),
            sets_used: 0,
            blocks: Vec::new(),
        })
    }

    unsafe fn begin(&self, companion: &mut Companion) -> Result<(), vk::Result> {
        self.device.begin_command_buffer(
            companion.commands,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::SIMULTANEOUS_USE),
        )?;
        companion.recording = true;
        // Earlier submissions may have filled the staging buffer, or still use
        // the scratch memory when a command buffer is submitted again.
        self.device.cmd_pipeline_barrier(
            companion.commands,
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)],
            &[],
            &[],
        );
        self.device.cmd_bind_pipeline(
            companion.commands,
            vk::PipelineBindPoint::COMPUTE,
            self.pipeline,
        );
        Ok(())
    }

    unsafe fn finish(&self, companion: &mut Companion) -> Result<(), vk::Result> {
        if !companion.recording {
            return Ok(());
        }
        companion.recording = false;
        self.device.cmd_pipeline_barrier(
            companion.commands,
            vk::PipelineStageFlags::COMPUTE_SHADER,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
            &[],
            &[],
        );
        self.device.end_command_buffer(companion.commands)
    }

    unsafe fn allocate_set(
        &self,
        companion: &mut Companion,
    ) -> Result<vk::DescriptorSet, vk::Result> {
        let pool_index = (companion.sets_used / SETS_PER_POOL) as usize;
        if pool_index == companion.descriptor_pools.len() {
            let sizes = [vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: 2 * SETS_PER_POOL,
            }];
            let pool = self.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(SETS_PER_POOL)
                    .pool_sizes(&sizes),
                None,
            )?;
            companion.descriptor_pools.push(pool);
        }
        let layouts = [self.set_layout];
        let sets = self.device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(companion.descriptor_pools[pool_index])
                .set_layouts(&layouts),
        )?;
        companion.sets_used += 1;
        Ok(sets[0])
    }

    /// Reserves scratch memory and returns its buffer and offset.
    unsafe fn reserve(
        &self,
        idle: &mut Vec<Block>,
        companion: &mut Companion,
        bytes: u64,
    ) -> Result<(vk::Buffer, u64), vk::Result> {
        let fits = |block: &Block| block.size - block.used >= bytes;
        if !companion.blocks.last().is_some_and(fits) {
            let block = match idle.iter().position(fits) {
                Some(index) => idle.swap_remove(index),
                None => self.create_block(bytes.max(BLOCK_BYTES))?,
            };
            companion.blocks.push(block);
        }
        let block = companion.blocks.last_mut().unwrap();
        let offset = block.used;
        block.used += bytes;
        Ok((block.buffer, offset))
    }

    /// Records an upload into an emulated image. Returns false if the image is
    /// not one, so the host can do it.
    unsafe fn upload(
        &self,
        commands: vk::CommandBuffer,
        source: vk::Buffer,
        image: vk::Image,
        layout: vk::ImageLayout,
        regions: &[vk::BufferImageCopy],
    ) -> bool {
        let mut state = lock(&self.state);
        let Some(format) = state.images.get(&image).copied() else {
            return false;
        };
        match self.decode(&mut state, commands, source, format, regions) {
            Ok(Some((buffer, copies))) => {
                drop(state);
                self.device
                    .cmd_copy_buffer_to_image(commands, buffer, image, layout, &copies);
            }
            Ok(None) => {}
            Err(error) => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| warn(&format!("Cannot decode an ETC2 texture: {error:?}")));
            }
        }
        true
    }

    unsafe fn decode(
        &self,
        state: &mut State,
        commands: vk::CommandBuffer,
        source: vk::Buffer,
        format: Format,
        regions: &[vk::BufferImageCopy],
    ) -> Result<Option<(vk::Buffer, Vec<vk::BufferImageCopy>)>, vk::Result> {
        let jobs: Vec<_> = regions
            .iter()
            .filter_map(|region| Some((region, Job::new(format, region)?)))
            .collect();
        let Some(start) = jobs.iter().map(|(_, job)| job.source_start).min() else {
            return Ok(None);
        };
        let start = start & !(STORAGE_ALIGNMENT - 1);
        let end = jobs.iter().map(|(_, job)| job.source_end).max().unwrap();
        let bytes = jobs.iter().map(|(_, job)| job.decoded_bytes()).sum();

        let State {
            commands: tracked,
            idle_companions,
            idle_blocks,
            pool_families,
            ..
        } = state;
        let record = tracked
            .get_mut(&commands)
            .ok_or(vk::Result::ERROR_UNKNOWN)?;
        if record.companion.is_none() {
            let family = pool_families.get(&record.pool).copied().unwrap_or(0);
            let companion = match idle_companions
                .iter()
                .position(|companion| companion.family == family)
            {
                Some(index) => idle_companions.swap_remove(index),
                None => self.create_companion(family)?,
            };
            if record.secondaries.is_empty() {
                self.tracked.fetch_add(1, Ordering::Release);
            }
            self.begin(record.companion.insert(companion))?;
        }
        let companion = record.companion.as_mut().unwrap();
        let (scratch, scratch_offset) = self.reserve(idle_blocks, companion, bytes)?;
        let set = self.allocate_set(companion)?;
        let buffers = [
            [vk::DescriptorBufferInfo {
                buffer: source,
                offset: start,
                range: end - start,
            }],
            [vk::DescriptorBufferInfo {
                buffer: scratch,
                offset: 0,
                range: vk::WHOLE_SIZE,
            }],
        ];
        let write = |binding: usize| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&buffers[binding])
        };
        self.device
            .update_descriptor_sets(&[write(0), write(1)], &[]);
        self.device.cmd_bind_descriptor_sets(
            companion.commands,
            vk::PipelineBindPoint::COMPUTE,
            self.pipeline_layout,
            0,
            &[set],
            &[],
        );

        let mut offset = scratch_offset;
        let mut copies = Vec::with_capacity(jobs.len());
        for (region, job) in &jobs {
            let constants = [
                format.encoding,
                job.blocks_wide,
                job.blocks_high,
                ((job.source_start - start) / 4) as u32,
                job.source_row_blocks,
                job.source_layer_blocks,
                (offset / 4) as u32,
                (job.decoded_layer_bytes / 4) as u32,
            ];
            let constants: Vec<u8> = constants
                .iter()
                .flat_map(|value| value.to_ne_bytes())
                .collect();
            self.device.cmd_push_constants(
                companion.commands,
                self.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                &constants,
            );
            self.device.cmd_dispatch(
                companion.commands,
                job.blocks_wide.div_ceil(GROUP_BLOCKS),
                job.blocks_high.div_ceil(GROUP_BLOCKS),
                job.layers,
            );
            copies.push(job.decoded_copy(region, offset));
            offset += job.decoded_bytes();
        }
        Ok(Some((scratch, copies)))
    }

    /// Forgets what a command buffer held. Vulkan only lets Roblox reuse or
    /// free it once the GPU is done, so its scratch memory is free too.
    unsafe fn release(&self, state: &mut State, commands: vk::CommandBuffer) {
        let Some(record) = state.commands.get_mut(&commands) else {
            return;
        };
        if record.companion.is_none() && record.secondaries.is_empty() {
            return;
        }
        self.tracked.fetch_sub(1, Ordering::Release);
        record.secondaries.clear();
        let Some(mut companion) = record.companion.take() else {
            return;
        };
        for mut block in companion.blocks.drain(..) {
            block.used = 0;
            if state.idle_blocks.len() < IDLE_BLOCKS && block.size == BLOCK_BYTES {
                state.idle_blocks.push(block);
            } else {
                self.destroy_block(block);
            }
        }
        companion.recording = false;
        companion.sets_used = 0;
        let reset = companion.descriptor_pools.iter().try_for_each(|pool| {
            self.device
                .reset_descriptor_pool(*pool, vk::DescriptorPoolResetFlags::empty())
        });
        let reset = reset.and(
            self.device
                .reset_command_pool(companion.pool, vk::CommandPoolResetFlags::empty()),
        );
        match reset {
            Ok(()) => state.idle_companions.push(companion),
            Err(_) => self.destroy_companion(companion),
        }
    }

    unsafe fn release_if_tracked(&self, commands: vk::CommandBuffer) {
        if self.tracked.load(Ordering::Acquire) != 0 {
            self.release(&mut lock(&self.state), commands);
        }
    }

    unsafe fn release_pool(&self, pool: vk::CommandPool) {
        let mut state = lock(&self.state);
        let members: Vec<_> = state
            .commands
            .iter()
            .filter(|(_, record)| record.pool == pool)
            .map(|(commands, _)| *commands)
            .collect();
        for commands in members {
            self.release(&mut state, commands);
        }
    }

    unsafe fn destroy_companion(&self, companion: Companion) {
        for pool in companion.descriptor_pools {
            self.device.destroy_descriptor_pool(pool, None);
        }
        self.device.destroy_command_pool(companion.pool, None);
        for block in companion.blocks {
            self.destroy_block(block);
        }
    }

    unsafe fn destroy(&self) {
        let state = std::mem::take(&mut *lock(&self.state));
        let active = state
            .commands
            .into_values()
            .filter_map(|record| record.companion);
        for companion in active.chain(state.idle_companions) {
            self.destroy_companion(companion);
        }
        for block in state.idle_blocks {
            self.destroy_block(block);
        }
        self.device.destroy_pipeline(self.pipeline, None);
        self.device
            .destroy_pipeline_layout(self.pipeline_layout, None);
        self.device
            .destroy_descriptor_set_layout(self.set_layout, None);
    }

    /// Lists the companions that must run before `commands`.
    unsafe fn companions_of(
        &self,
        state: &mut State,
        commands: vk::CommandBuffer,
        output: &mut Vec<vk::CommandBuffer>,
    ) -> Result<(), vk::Result> {
        let Some(record) = state.commands.get_mut(&commands) else {
            return Ok(());
        };
        if let Some(companion) = &mut record.companion {
            self.finish(companion)?;
            output.push(companion.commands);
        }
        for secondary in record.secondaries.clone() {
            self.companions_of(state, secondary, output)?;
        }
        Ok(())
    }
}

unsafe fn slice<'a, T>(values: *const T, count: u32) -> &'a [T] {
    if count == 0 || values.is_null() {
        &[]
    } else {
        std::slice::from_raw_parts(values, count as usize)
    }
}

/// Finds a structure in a pNext chain. Roblox owns the chain, so a change made
/// through this must be undone after the host call.
unsafe fn find_in_chain<T>(chain: *const c_void, kind: vk::StructureType) -> Option<*mut T> {
    let mut next = chain.cast::<vk::BaseInStructure>();
    while let Some(structure) = next.as_ref() {
        if structure.s_type == kind {
            return Some(next.cast_mut().cast());
        }
        next = structure.p_next;
    }
    None
}

/// Calls `create` without asking the driver for ETC2 support it lacks.
pub unsafe fn without_etc2_feature(
    create_info: &vk::DeviceCreateInfo,
    create: impl FnOnce(&vk::DeviceCreateInfo) -> vk::Result,
) -> vk::Result {
    let mut host = *create_info;
    let enabled =
        create_info
            .p_enabled_features
            .as_ref()
            .map(|requested| vk::PhysicalDeviceFeatures {
                texture_compression_etc2: vk::FALSE,
                ..*requested
            });
    if let Some(enabled) = &enabled {
        host.p_enabled_features = enabled;
    }
    let chained = find_in_chain::<vk::PhysicalDeviceFeatures2>(
        create_info.p_next,
        vk::StructureType::PHYSICAL_DEVICE_FEATURES_2,
    );
    let requested = chained.map(|chained| {
        std::mem::replace(&mut (*chained).features.texture_compression_etc2, vk::FALSE)
    });
    let result = create(&host);
    if let (Some(chained), Some(requested)) = (chained, requested) {
        (*chained).features.texture_compression_etc2 = requested;
    }
    result
}

/// Calls `create` with the host's version of an emulated image.
unsafe fn with_host_image<R>(
    create_info: &vk::ImageCreateInfo,
    create: impl FnOnce(&vk::ImageCreateInfo) -> R,
) -> R {
    let Some(format) = emulated_format(create_info.format) else {
        return create(create_info);
    };
    let mut host = *create_info;
    host.format = format.host;
    host.flags &= !vk::ImageCreateFlags::BLOCK_TEXEL_VIEW_COMPATIBLE;
    let list = find_in_chain::<vk::ImageFormatListCreateInfo>(
        create_info.p_next,
        vk::StructureType::IMAGE_FORMAT_LIST_CREATE_INFO,
    );
    let Some(list) = list else {
        return create(&host);
    };
    let original = (*list).p_view_formats;
    let formats: Vec<_> = slice(original, (*list).view_format_count)
        .iter()
        .map(|format| emulated_format(*format).map_or(*format, |format| format.host))
        .collect();
    (*list).p_view_formats = formats.as_ptr();
    let result = create(&host);
    (*list).p_view_formats = original;
    result
}

unsafe extern "system" fn create_image(
    device: vk::Device,
    create_info: *const vk::ImageCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Image,
) -> vk::Result {
    let Some(create) = cached_host_call!(c"vkCreateImage", vk::PFN_vkCreateImage) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let (Some(format), Some(decoder)) = (emulated_format((*create_info).format), decoder()) else {
        return create(device, create_info, allocator, output);
    };
    let result = with_host_image(&*create_info, |host| {
        create(device, host, allocator, output)
    });
    if result == vk::Result::SUCCESS {
        lock(&decoder.state).images.insert(*output, format);
    }
    result
}

unsafe extern "system" fn destroy_image(
    device: vk::Device,
    image: vk::Image,
    allocator: *const vk::AllocationCallbacks,
) {
    if let Some(decoder) = decoder() {
        lock(&decoder.state).images.remove(&image);
    }
    if let Some(destroy) = cached_host_call!(c"vkDestroyImage", vk::PFN_vkDestroyImage) {
        destroy(device, image, allocator);
    }
}

unsafe extern "system" fn get_device_image_requirements(
    device: vk::Device,
    requirements_info: *const vk::DeviceImageMemoryRequirements,
    output: *mut vk::MemoryRequirements2,
) {
    type Query = vk::PFN_vkGetDeviceImageMemoryRequirements;
    let query = cached_host_call!(c"vkGetDeviceImageMemoryRequirements", Query)
        .or_else(|| cached_host_call!(c"vkGetDeviceImageMemoryRequirementsKHR", Query));
    let Some(query) = query else { return };
    if decoder().is_none() {
        return query(device, requirements_info, output);
    }
    with_host_image(&*(*requirements_info).p_create_info, |host| {
        let mut host_info = *requirements_info;
        host_info.p_create_info = host;
        query(device, &host_info, output);
    });
}

unsafe extern "system" fn create_image_view(
    device: vk::Device,
    create_info: *const vk::ImageViewCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::ImageView,
) -> vk::Result {
    let Some(create) = cached_host_call!(c"vkCreateImageView", vk::PFN_vkCreateImageView) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let mut host = *create_info;
    if let Some(format) = emulated_format(host.format) {
        if decoder().is_some() {
            host.format = format.host;
        }
    }
    create(device, &host, allocator, output)
}

unsafe extern "system" fn create_buffer(
    device: vk::Device,
    create_info: *const vk::BufferCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Buffer,
) -> vk::Result {
    let Some(create) = cached_host_call!(c"vkCreateBuffer", vk::PFN_vkCreateBuffer) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let mut host = *create_info;
    // Any of these may turn out to hold textures the shader has to read.
    if host.usage.contains(vk::BufferUsageFlags::TRANSFER_SRC) && decoder().is_some() {
        host.usage |= vk::BufferUsageFlags::STORAGE_BUFFER;
    }
    create(device, &host, allocator, output)
}

unsafe extern "system" fn create_command_pool(
    device: vk::Device,
    create_info: *const vk::CommandPoolCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::CommandPool,
) -> vk::Result {
    let Some(create) = cached_host_call!(c"vkCreateCommandPool", vk::PFN_vkCreateCommandPool)
    else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = create(device, create_info, allocator, output);
    if let (vk::Result::SUCCESS, Some(decoder)) = (result, decoder()) {
        lock(&decoder.state)
            .pool_families
            .insert(*output, (*create_info).queue_family_index);
    }
    result
}

unsafe extern "system" fn destroy_command_pool(
    device: vk::Device,
    pool: vk::CommandPool,
    allocator: *const vk::AllocationCallbacks,
) {
    if let Some(decoder) = decoder() {
        decoder.release_pool(pool);
        let mut state = lock(&decoder.state);
        state.commands.retain(|_, record| record.pool != pool);
        state.pool_families.remove(&pool);
    }
    if let Some(destroy) = cached_host_call!(c"vkDestroyCommandPool", vk::PFN_vkDestroyCommandPool)
    {
        destroy(device, pool, allocator);
    }
}

unsafe extern "system" fn reset_command_pool(
    device: vk::Device,
    pool: vk::CommandPool,
    flags: vk::CommandPoolResetFlags,
) -> vk::Result {
    if let Some(decoder) = decoder() {
        if decoder.tracked.load(Ordering::Acquire) != 0 {
            decoder.release_pool(pool);
        }
    }
    match cached_host_call!(c"vkResetCommandPool", vk::PFN_vkResetCommandPool) {
        Some(reset) => reset(device, pool, flags),
        None => vk::Result::ERROR_INITIALIZATION_FAILED,
    }
}

unsafe extern "system" fn allocate_command_buffers(
    device: vk::Device,
    allocate_info: *const vk::CommandBufferAllocateInfo,
    output: *mut vk::CommandBuffer,
) -> vk::Result {
    let Some(allocate) = cached_host_call!(
        c"vkAllocateCommandBuffers",
        vk::PFN_vkAllocateCommandBuffers
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = allocate(device, allocate_info, output);
    if let (vk::Result::SUCCESS, Some(decoder)) = (result, decoder()) {
        let mut state = lock(&decoder.state);
        for commands in slice(output, (*allocate_info).command_buffer_count) {
            let record = Commands {
                pool: (*allocate_info).command_pool,
                companion: None,
                secondaries: Vec::new(),
            };
            state.commands.insert(*commands, record);
        }
    }
    result
}

unsafe extern "system" fn free_command_buffers(
    device: vk::Device,
    pool: vk::CommandPool,
    count: u32,
    commands: *const vk::CommandBuffer,
) {
    if let Some(decoder) = decoder() {
        let mut state = lock(&decoder.state);
        for commands in slice(commands, count) {
            decoder.release(&mut state, *commands);
            state.commands.remove(commands);
        }
    }
    if let Some(free) = cached_host_call!(c"vkFreeCommandBuffers", vk::PFN_vkFreeCommandBuffers) {
        free(device, pool, count, commands);
    }
}

unsafe extern "system" fn begin_command_buffer(
    commands: vk::CommandBuffer,
    begin_info: *const vk::CommandBufferBeginInfo,
) -> vk::Result {
    if let Some(decoder) = decoder() {
        decoder.release_if_tracked(commands);
    }
    match cached_host_call!(c"vkBeginCommandBuffer", vk::PFN_vkBeginCommandBuffer) {
        Some(begin) => begin(commands, begin_info),
        None => vk::Result::ERROR_INITIALIZATION_FAILED,
    }
}

unsafe extern "system" fn reset_command_buffer(
    commands: vk::CommandBuffer,
    flags: vk::CommandBufferResetFlags,
) -> vk::Result {
    if let Some(decoder) = decoder() {
        decoder.release_if_tracked(commands);
    }
    match cached_host_call!(c"vkResetCommandBuffer", vk::PFN_vkResetCommandBuffer) {
        Some(reset) => reset(commands, flags),
        None => vk::Result::ERROR_INITIALIZATION_FAILED,
    }
}

unsafe extern "system" fn execute_commands(
    commands: vk::CommandBuffer,
    count: u32,
    secondaries: *const vk::CommandBuffer,
) {
    if let Some(decoder) = decoder() {
        if decoder.tracked.load(Ordering::Acquire) != 0 {
            let mut state = lock(&decoder.state);
            let uploading: Vec<_> = slice(secondaries, count)
                .iter()
                .filter(|commands| {
                    state.commands.get(commands).is_some_and(|record| {
                        record.companion.is_some() || !record.secondaries.is_empty()
                    })
                })
                .copied()
                .collect();
            if let Some(record) = state.commands.get_mut(&commands) {
                let was_tracked = record.companion.is_some() || !record.secondaries.is_empty();
                record.secondaries.extend(&uploading);
                if !was_tracked && !uploading.is_empty() {
                    decoder.tracked.fetch_add(1, Ordering::Release);
                }
            }
        }
    }
    if let Some(execute) = cached_host_call!(c"vkCmdExecuteCommands", vk::PFN_vkCmdExecuteCommands)
    {
        execute(commands, count, secondaries);
    }
}

unsafe extern "system" fn copy_buffer_to_image(
    commands: vk::CommandBuffer,
    source: vk::Buffer,
    image: vk::Image,
    layout: vk::ImageLayout,
    count: u32,
    regions: *const vk::BufferImageCopy,
) {
    if let Some(decoder) = decoder() {
        if decoder.upload(commands, source, image, layout, slice(regions, count)) {
            return;
        }
    }
    if let Some(copy) = cached_host_call!(c"vkCmdCopyBufferToImage", vk::PFN_vkCmdCopyBufferToImage)
    {
        copy(commands, source, image, layout, count, regions);
    }
}

unsafe extern "system" fn copy_buffer_to_image2(
    commands: vk::CommandBuffer,
    copy_info: *const vk::CopyBufferToImageInfo2,
) {
    let copy_info = &*copy_info;
    if let Some(decoder) = decoder() {
        let regions: Vec<_> = slice(copy_info.p_regions, copy_info.region_count)
            .iter()
            .map(|region| vk::BufferImageCopy {
                buffer_offset: region.buffer_offset,
                buffer_row_length: region.buffer_row_length,
                buffer_image_height: region.buffer_image_height,
                image_subresource: region.image_subresource,
                image_offset: region.image_offset,
                image_extent: region.image_extent,
            })
            .collect();
        if decoder.upload(
            commands,
            copy_info.src_buffer,
            copy_info.dst_image,
            copy_info.dst_image_layout,
            &regions,
        ) {
            return;
        }
    }
    let copy = cached_host_call!(c"vkCmdCopyBufferToImage2", vk::PFN_vkCmdCopyBufferToImage2)
        .or_else(|| {
            cached_host_call!(
                c"vkCmdCopyBufferToImage2KHR",
                vk::PFN_vkCmdCopyBufferToImage2
            )
        });
    if let Some(copy) = copy {
        copy(commands, copy_info);
    }
}

/// Decoded texels are larger than the blocks Roblox made room for, so reading
/// an emulated image back would write past its buffer.
unsafe fn refuses_readback(image: vk::Image) -> bool {
    let refuses = decoder().is_some_and(|decoder| lock(&decoder.state).images.contains_key(&image));
    if refuses {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| warn("Reading back an ETC2 texture is not supported; skipped"));
    }
    refuses
}

unsafe extern "system" fn copy_image_to_buffer(
    commands: vk::CommandBuffer,
    image: vk::Image,
    layout: vk::ImageLayout,
    destination: vk::Buffer,
    count: u32,
    regions: *const vk::BufferImageCopy,
) {
    if refuses_readback(image) {
        return;
    }
    if let Some(copy) = cached_host_call!(c"vkCmdCopyImageToBuffer", vk::PFN_vkCmdCopyImageToBuffer)
    {
        copy(commands, image, layout, destination, count, regions);
    }
}

unsafe extern "system" fn copy_image_to_buffer2(
    commands: vk::CommandBuffer,
    copy_info: *const vk::CopyImageToBufferInfo2,
) {
    if refuses_readback((*copy_info).src_image) {
        return;
    }
    let copy = cached_host_call!(c"vkCmdCopyImageToBuffer2", vk::PFN_vkCmdCopyImageToBuffer2)
        .or_else(|| {
            cached_host_call!(
                c"vkCmdCopyImageToBuffer2KHR",
                vk::PFN_vkCmdCopyImageToBuffer2
            )
        });
    if let Some(copy) = copy {
        copy(commands, copy_info);
    }
}

unsafe extern "system" fn queue_submit(
    queue: vk::Queue,
    count: u32,
    submits: *const vk::SubmitInfo,
    fence: vk::Fence,
) -> vk::Result {
    let Some(submit) = cached_host_call!(c"vkQueueSubmit", vk::PFN_vkQueueSubmit) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let decoder = match decoder() {
        Some(decoder) if decoder.tracked.load(Ordering::Acquire) != 0 => decoder,
        _ => return submit(queue, count, submits, fence),
    };
    let mut host: Vec<_> = slice(submits, count).to_vec();
    let mut lists = Vec::with_capacity(host.len());
    {
        let mut state = lock(&decoder.state);
        for batch in &host {
            let mut list = Vec::new();
            for commands in slice(batch.p_command_buffers, batch.command_buffer_count) {
                if let Err(error) = decoder.companions_of(&mut state, *commands, &mut list) {
                    return error;
                }
                list.push(*commands);
            }
            lists.push(list);
        }
    }
    for (batch, list) in host.iter_mut().zip(&lists) {
        batch.command_buffer_count = list.len() as u32;
        batch.p_command_buffers = list.as_ptr();
    }
    submit(queue, count, host.as_ptr(), fence)
}

unsafe extern "system" fn queue_submit2(
    queue: vk::Queue,
    count: u32,
    submits: *const vk::SubmitInfo2,
    fence: vk::Fence,
) -> vk::Result {
    let submit = cached_host_call!(c"vkQueueSubmit2", vk::PFN_vkQueueSubmit2)
        .or_else(|| cached_host_call!(c"vkQueueSubmit2KHR", vk::PFN_vkQueueSubmit2));
    let Some(submit) = submit else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let decoder = match decoder() {
        Some(decoder) if decoder.tracked.load(Ordering::Acquire) != 0 => decoder,
        _ => return submit(queue, count, submits, fence),
    };
    let mut host: Vec<_> = slice(submits, count).to_vec();
    let mut lists = Vec::with_capacity(host.len());
    {
        let mut state = lock(&decoder.state);
        for batch in &host {
            let mut list = Vec::new();
            for commands in slice(
                batch.p_command_buffer_infos,
                batch.command_buffer_info_count,
            ) {
                let mut companions = Vec::new();
                if let Err(error) =
                    decoder.companions_of(&mut state, commands.command_buffer, &mut companions)
                {
                    return error;
                }
                list.extend(companions.into_iter().map(|companion| {
                    vk::CommandBufferSubmitInfo::default()
                        .command_buffer(companion)
                        .device_mask(commands.device_mask)
                }));
                list.push(*commands);
            }
            lists.push(list);
        }
    }
    for (batch, list) in host.iter_mut().zip(&lists) {
        batch.command_buffer_info_count = list.len() as u32;
        batch.p_command_buffer_infos = list.as_ptr();
    }
    submit(queue, count, host.as_ptr(), fence)
}

pub(super) unsafe extern "system" fn destroy_device(
    device: vk::Device,
    allocator: *const vk::AllocationCallbacks,
) {
    if decoder().is_some_and(|decoder| decoder.device.handle() == device) {
        if let Some(decoder) = replace_decoder(None) {
            decoder.destroy();
        }
    }
    if let Some(destroy) = cached_host_call!(c"vkDestroyDevice", vk::PFN_vkDestroyDevice) {
        destroy(device, allocator);
    }
}

unsafe extern "system" fn get_features(
    physical_device: vk::PhysicalDevice,
    output: *mut vk::PhysicalDeviceFeatures,
) {
    if let Some(query) = cached_host_call!(
        c"vkGetPhysicalDeviceFeatures",
        vk::PFN_vkGetPhysicalDeviceFeatures
    ) {
        query(physical_device, output);
        (*output).texture_compression_etc2 = vk::TRUE;
    }
}

unsafe extern "system" fn get_features2(
    physical_device: vk::PhysicalDevice,
    output: *mut vk::PhysicalDeviceFeatures2,
) {
    type Query = vk::PFN_vkGetPhysicalDeviceFeatures2;
    let query = cached_host_call!(c"vkGetPhysicalDeviceFeatures2", Query)
        .or_else(|| cached_host_call!(c"vkGetPhysicalDeviceFeatures2KHR", Query));
    if let Some(query) = query {
        query(physical_device, output);
        (*output).features.texture_compression_etc2 = vk::TRUE;
    }
}

/// The features of an uncompressed format that a compressed one also has.
fn compressed_features(features: vk::FormatFeatureFlags) -> vk::FormatFeatureFlags {
    use vk::FormatFeatureFlags as F;
    features
        & (F::SAMPLED_IMAGE
            | F::SAMPLED_IMAGE_FILTER_LINEAR
            | F::BLIT_SRC
            | F::TRANSFER_SRC
            | F::TRANSFER_DST)
}

fn compressed_properties(host: vk::FormatProperties) -> vk::FormatProperties {
    vk::FormatProperties {
        optimal_tiling_features: compressed_features(host.optimal_tiling_features),
        ..Default::default()
    }
}

unsafe extern "system" fn get_format_properties(
    physical_device: vk::PhysicalDevice,
    format: vk::Format,
    output: *mut vk::FormatProperties,
) {
    let Some(query) = cached_host_call!(
        c"vkGetPhysicalDeviceFormatProperties",
        vk::PFN_vkGetPhysicalDeviceFormatProperties
    ) else {
        return;
    };
    match emulated_format(format) {
        Some(emulated) if needs_emulation(physical_device) => {
            query(physical_device, emulated.host, output);
            *output = compressed_properties(*output);
        }
        _ => query(physical_device, format, output),
    }
}

unsafe extern "system" fn get_format_properties2(
    physical_device: vk::PhysicalDevice,
    format: vk::Format,
    output: *mut vk::FormatProperties2,
) {
    type Query = vk::PFN_vkGetPhysicalDeviceFormatProperties2;
    let query = cached_host_call!(c"vkGetPhysicalDeviceFormatProperties2", Query)
        .or_else(|| cached_host_call!(c"vkGetPhysicalDeviceFormatProperties2KHR", Query));
    let Some(query) = query else { return };
    match emulated_format(format) {
        Some(emulated) if needs_emulation(physical_device) => {
            query(physical_device, emulated.host, output);
            (*output).format_properties = compressed_properties((*output).format_properties);
            if let Some(extended) = find_in_chain::<vk::FormatProperties3>(
                (*output).p_next,
                vk::StructureType::FORMAT_PROPERTIES_3,
            ) {
                let optimal = (*output).format_properties.optimal_tiling_features;
                (*extended).linear_tiling_features = vk::FormatFeatureFlags2::empty();
                (*extended).buffer_features = vk::FormatFeatureFlags2::empty();
                (*extended).optimal_tiling_features &=
                    vk::FormatFeatureFlags2::from_raw(optimal.as_raw().into());
            }
        }
        _ => query(physical_device, format, output),
    }
}

unsafe extern "system" fn get_image_format_properties(
    physical_device: vk::PhysicalDevice,
    format: vk::Format,
    kind: vk::ImageType,
    tiling: vk::ImageTiling,
    usage: vk::ImageUsageFlags,
    flags: vk::ImageCreateFlags,
    output: *mut vk::ImageFormatProperties,
) -> vk::Result {
    let Some(query) = cached_host_call!(
        c"vkGetPhysicalDeviceImageFormatProperties",
        vk::PFN_vkGetPhysicalDeviceImageFormatProperties
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    match emulated_format(format) {
        Some(emulated) if needs_emulation(physical_device) => {
            if tiling != vk::ImageTiling::OPTIMAL || kind != vk::ImageType::TYPE_2D {
                return vk::Result::ERROR_FORMAT_NOT_SUPPORTED;
            }
            let flags = flags & !vk::ImageCreateFlags::BLOCK_TEXEL_VIEW_COMPATIBLE;
            query(
                physical_device,
                emulated.host,
                kind,
                tiling,
                usage,
                flags,
                output,
            )
        }
        _ => query(physical_device, format, kind, tiling, usage, flags, output),
    }
}

unsafe extern "system" fn get_image_format_properties2(
    physical_device: vk::PhysicalDevice,
    format_info: *const vk::PhysicalDeviceImageFormatInfo2,
    output: *mut vk::ImageFormatProperties2,
) -> vk::Result {
    type Query = vk::PFN_vkGetPhysicalDeviceImageFormatProperties2;
    let query = cached_host_call!(c"vkGetPhysicalDeviceImageFormatProperties2", Query)
        .or_else(|| cached_host_call!(c"vkGetPhysicalDeviceImageFormatProperties2KHR", Query));
    let Some(query) = query else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let mut host = *format_info;
    if let Some(emulated) = emulated_format(host.format) {
        if needs_emulation(physical_device) {
            if host.tiling != vk::ImageTiling::OPTIMAL || host.ty != vk::ImageType::TYPE_2D {
                return vk::Result::ERROR_FORMAT_NOT_SUPPORTED;
            }
            host.format = emulated.host;
            host.flags &= !vk::ImageCreateFlags::BLOCK_TEXEL_VIEW_COMPATIBLE;
        }
    }
    query(physical_device, &host, output)
}

/// How many leading queue families can run the decode shader. A transfer-only
/// queue cannot, so Roblox must not upload through one.
fn usable_families(families: impl Iterator<Item = vk::QueueFlags>) -> usize {
    families
        .take_while(|flags| flags.contains(vk::QueueFlags::COMPUTE))
        .count()
}

unsafe extern "system" fn get_queue_families(
    physical_device: vk::PhysicalDevice,
    count: *mut u32,
    output: *mut vk::QueueFamilyProperties,
) {
    let Some(query) = cached_host_call!(
        c"vkGetPhysicalDeviceQueueFamilyProperties",
        vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties
    ) else {
        return;
    };
    let families = read_list::<vk::QueueFamilyProperties>(|count, output| {
        query(physical_device, count, output);
        vk::Result::SUCCESS
    });
    let families = families.unwrap_or_default();
    let usable = usable_families(families.iter().map(|family| family.queue_flags));
    if usable == 0 || !needs_emulation(physical_device) {
        return query(physical_device, count, output);
    }
    let _ = write_list(&families[..usable], count, output);
}

unsafe extern "system" fn get_queue_families2(
    physical_device: vk::PhysicalDevice,
    count: *mut u32,
    output: *mut vk::QueueFamilyProperties2,
) {
    type Query = vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties2;
    let query = cached_host_call!(c"vkGetPhysicalDeviceQueueFamilyProperties2", Query)
        .or_else(|| cached_host_call!(c"vkGetPhysicalDeviceQueueFamilyProperties2KHR", Query));
    let Some(query) = query else { return };
    let mut usable = 0;
    get_queue_families(physical_device, &mut usable, std::ptr::null_mut());
    if !output.is_null() {
        // Asking for fewer than there are is allowed and keeps the pNext chains.
        *count = usable.min(*count);
        return query(physical_device, count, output);
    }
    *count = usable;
}

/// Replacements for physical-device functions, for GPUs without ETC2.
pub fn instance_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkGetPhysicalDeviceFeatures" => {
            get_features as vk::PFN_vkGetPhysicalDeviceFeatures as usize
        }
        b"vkGetPhysicalDeviceFeatures2" | b"vkGetPhysicalDeviceFeatures2KHR" => {
            get_features2 as vk::PFN_vkGetPhysicalDeviceFeatures2 as usize
        }
        b"vkGetPhysicalDeviceFormatProperties" => {
            get_format_properties as vk::PFN_vkGetPhysicalDeviceFormatProperties as usize
        }
        b"vkGetPhysicalDeviceFormatProperties2" | b"vkGetPhysicalDeviceFormatProperties2KHR" => {
            get_format_properties2 as vk::PFN_vkGetPhysicalDeviceFormatProperties2 as usize
        }
        b"vkGetPhysicalDeviceImageFormatProperties" => {
            get_image_format_properties as vk::PFN_vkGetPhysicalDeviceImageFormatProperties as usize
        }
        b"vkGetPhysicalDeviceImageFormatProperties2"
        | b"vkGetPhysicalDeviceImageFormatProperties2KHR" => {
            get_image_format_properties2 as vk::PFN_vkGetPhysicalDeviceImageFormatProperties2
                as usize
        }
        b"vkGetPhysicalDeviceQueueFamilyProperties" => {
            get_queue_families as vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties as usize
        }
        b"vkGetPhysicalDeviceQueueFamilyProperties2"
        | b"vkGetPhysicalDeviceQueueFamilyProperties2KHR" => {
            get_queue_families2 as vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties2 as usize
        }
        _ => return None,
    };
    Some(function)
}

/// Replacements for device functions. A device that needs none of this gets the
/// driver's own functions instead.
pub fn device_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkCreateImage" => create_image as vk::PFN_vkCreateImage as usize,
        b"vkDestroyImage" => destroy_image as vk::PFN_vkDestroyImage as usize,
        b"vkGetDeviceImageMemoryRequirements" | b"vkGetDeviceImageMemoryRequirementsKHR" => {
            get_device_image_requirements as vk::PFN_vkGetDeviceImageMemoryRequirements as usize
        }
        b"vkCreateImageView" => create_image_view as vk::PFN_vkCreateImageView as usize,
        b"vkCreateBuffer" => create_buffer as vk::PFN_vkCreateBuffer as usize,
        b"vkCreateCommandPool" => create_command_pool as vk::PFN_vkCreateCommandPool as usize,
        b"vkDestroyCommandPool" => destroy_command_pool as vk::PFN_vkDestroyCommandPool as usize,
        b"vkResetCommandPool" => reset_command_pool as vk::PFN_vkResetCommandPool as usize,
        b"vkAllocateCommandBuffers" => {
            allocate_command_buffers as vk::PFN_vkAllocateCommandBuffers as usize
        }
        b"vkFreeCommandBuffers" => free_command_buffers as vk::PFN_vkFreeCommandBuffers as usize,
        b"vkBeginCommandBuffer" => begin_command_buffer as vk::PFN_vkBeginCommandBuffer as usize,
        b"vkResetCommandBuffer" => reset_command_buffer as vk::PFN_vkResetCommandBuffer as usize,
        b"vkCmdExecuteCommands" => execute_commands as vk::PFN_vkCmdExecuteCommands as usize,
        b"vkCmdCopyBufferToImage" => {
            copy_buffer_to_image as vk::PFN_vkCmdCopyBufferToImage as usize
        }
        b"vkCmdCopyBufferToImage2" | b"vkCmdCopyBufferToImage2KHR" => {
            copy_buffer_to_image2 as vk::PFN_vkCmdCopyBufferToImage2 as usize
        }
        b"vkCmdCopyImageToBuffer" => {
            copy_image_to_buffer as vk::PFN_vkCmdCopyImageToBuffer as usize
        }
        b"vkCmdCopyImageToBuffer2" | b"vkCmdCopyImageToBuffer2KHR" => {
            copy_image_to_buffer2 as vk::PFN_vkCmdCopyImageToBuffer2 as usize
        }
        b"vkQueueSubmit" => queue_submit as vk::PFN_vkQueueSubmit as usize,
        b"vkQueueSubmit2" | b"vkQueueSubmit2KHR" => {
            queue_submit2 as vk::PFN_vkQueueSubmit2 as usize
        }
        b"vkDestroyDevice" => destroy_device as vk::PFN_vkDestroyDevice as usize,
        _ => return None,
    };
    Some(function)
}

/// Like `device_adapter`, but only while a device is being emulated.
pub fn active_device_adapter(name: &CStr) -> Option<HostFunction> {
    decoder()?;
    device_adapter(name)
        .map(|address| unsafe { std::mem::transmute::<usize, HostFunction>(address) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(width: u32, height: u32) -> vk::BufferImageCopy {
        vk::BufferImageCopy {
            buffer_offset: 64,
            image_subresource: vk::ImageSubresourceLayers {
                layer_count: 1,
                ..Default::default()
            },
            image_extent: vk::Extent3D {
                width,
                height,
                depth: 1,
            },
            ..Default::default()
        }
    }

    #[test]
    fn every_etc2_and_eac_format_is_emulated_and_nothing_else() {
        let emulated: Vec<_> = (0..200)
            .filter(|format| emulated_format(vk::Format::from_raw(*format)).is_some())
            .collect();
        assert_eq!(emulated, (147..=156).collect::<Vec<_>>());
        let srgb = emulated_format(vk::Format::ETC2_R8G8B8A8_SRGB_BLOCK).unwrap();
        assert_eq!(srgb.host, vk::Format::R8G8B8A8_SRGB);
    }

    #[test]
    fn a_small_mip_still_reads_and_writes_whole_blocks() {
        let format = emulated_format(vk::Format::ETC2_R8G8B8_UNORM_BLOCK).unwrap();
        let region = region(5, 1);
        let job = Job::new(format, &region).unwrap();
        assert_eq!((job.blocks_wide, job.blocks_high), (2, 1));
        assert_eq!((job.source_start, job.source_end), (64, 64 + 16));
        assert_eq!(job.decoded_bytes(), 2 * 16 * 4);
        let copy = job.decoded_copy(&region, 32);
        assert_eq!((copy.buffer_offset, copy.buffer_row_length), (32, 8));
        assert_eq!((copy.buffer_image_height, copy.image_extent.width), (4, 5));
    }

    #[test]
    fn padded_rows_and_layers_are_skipped_in_the_source_only() {
        let format = emulated_format(vk::Format::EAC_R11G11_UNORM_BLOCK).unwrap();
        let mut region = region(8, 8);
        region.buffer_row_length = 16;
        region.buffer_image_height = 12;
        region.image_subresource.layer_count = 3;
        let job = Job::new(format, &region).unwrap();
        assert_eq!((job.source_row_blocks, job.source_layer_blocks), (4, 12));
        assert_eq!(job.source_end, 64 + (2 * 12 + 4 + 2) * 16);
        assert_eq!(job.decoded_bytes(), 3 * 8 * 8 * 4);
        region.image_extent.width = 0;
        assert_eq!(Job::new(format, &region), None);
    }

    #[test]
    fn transfer_only_queues_are_hidden() {
        use vk::QueueFlags as Q;
        let nvidia = [Q::GRAPHICS | Q::COMPUTE, Q::TRANSFER, Q::COMPUTE];
        assert_eq!(usable_families(nvidia.into_iter()), 1);
        assert_eq!(usable_families([Q::TRANSFER].into_iter()), 0);
    }

    #[test]
    fn the_device_is_created_without_etc2_and_the_request_is_restored() {
        let mut chained = vk::PhysicalDeviceFeatures2::default();
        chained.features.texture_compression_etc2 = vk::TRUE;
        chained.features.sampler_anisotropy = vk::TRUE;
        let create_info = vk::DeviceCreateInfo {
            p_next: (&raw const chained).cast(),
            ..Default::default()
        };
        let read = |create_info: &vk::DeviceCreateInfo| unsafe {
            let chained = create_info.p_next.cast::<vk::PhysicalDeviceFeatures2>();
            let features = (*chained).features;
            (
                features.texture_compression_etc2,
                features.sampler_anisotropy,
            )
        };
        let result = unsafe {
            without_etc2_feature(&create_info, |host| {
                assert_eq!(read(host), (vk::FALSE, vk::TRUE));
                vk::Result::SUCCESS
            })
        };
        assert_eq!(result, vk::Result::SUCCESS);
        assert_eq!(read(&create_info), (vk::TRUE, vk::TRUE));
    }
}
