// SPDX-License-Identifier: Apache-2.0

//! ETC2 and EAC textures for desktop GPUs, which cannot sample them.
//!
//! The format rules and shader come from Nightcap's vulkan_etc2_emulation.cc;
//! the scheduling does not. A compute shader turns each upload into a format
//! the GPU can sample: BC7, BC4 or BC5 where it can, which take little more
//! video memory than ETC2, or else uncompressed texels. Those dispatches go into
//! a companion command buffer that is submitted right before the one holding the
//! upload, so Roblox's own compute state stays untouched and the CPU never waits
//! for or copies a texture. Only `vulkan_textures.rs` does, if it is in use.

use std::collections::HashMap;
use std::ffi::{c_void, CStr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use ash::vk;

use super::vulkan::{cached_host_call, host_function, instance, lock, read_list, write_list};
use super::vulkan::{HostFunction, INSTANCE};
use super::vulkan_keep;
use super::vulkan_textures::{self, overrides, Picture};
use crate::logger::{info, warn};

const BLOCK_BYTES: u64 = 16 * 1024 * 1024;
const IDLE_BLOCKS: usize = 4;
const SETS_PER_POOL: u32 = 64;
// The largest value a driver may ask for.
const STORAGE_ALIGNMENT: u64 = 256;
const GROUP_BLOCKS: u32 = 8;
const COMPILER_STACK: usize = 16 * 1024 * 1024;
// Nightcap measured 9 ns to compress a block on an RTX 4090. At these rates a
// card several times slower spends at most about a tenth of its time on it.
const BLOCKS_PER_SECOND: f64 = 1_000_000.0;
const BURST_BLOCKS: f64 = 256.0 * 1024.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Format {
    host: vk::Format,
    /// The number the shader knows the encoding by.
    encoding: u32,
    block_bytes: u64,
    /// Bytes a block takes in the host's format.
    host_block_bytes: u64,
    is_compressed: bool,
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
        host_block_bytes: 16 * texel_bytes,
        is_compressed: false,
    })
}

/// The same, for images that stay compressed.
fn compressed_format(format: vk::Format) -> Option<Format> {
    use vk::Format as F;
    let decoded = emulated_format(format)?;
    let (host, host_block_bytes) = match decoded.host {
        F::R8G8B8A8_UNORM => (F::BC7_UNORM_BLOCK, 16),
        F::R8G8B8A8_SRGB => (F::BC7_SRGB_BLOCK, 16),
        F::R16_UNORM => (F::BC4_UNORM_BLOCK, 8),
        F::R16_SNORM => (F::BC4_SNORM_BLOCK, 8),
        F::R16G16_UNORM => (F::BC5_UNORM_BLOCK, 16),
        F::R16G16_SNORM => (F::BC5_SNORM_BLOCK, 16),
        _ => return None,
    };
    Some(Format {
        host,
        host_block_bytes,
        is_compressed: true,
        ..decoded
    })
}

/// Whether an image is only used in ways a compressed one allows.
fn is_compressible(create_info: &vk::ImageCreateInfo) -> bool {
    let usage = vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::TRANSFER_DST
        | vk::ImageUsageFlags::SAMPLED;
    create_info.image_type == vk::ImageType::TYPE_2D
        && create_info.tiling == vk::ImageTiling::OPTIMAL
        && create_info.samples == vk::SampleCountFlags::TYPE_1
        && usage.contains(create_info.usage)
        && !create_info
            .flags
            .contains(vk::ImageCreateFlags::MUTABLE_FORMAT)
}

/// Limits careful compression while many textures load, so frames stay smooth.
struct Budget {
    blocks: f64,
    updated: Instant,
}

impl Budget {
    fn new(now: Instant) -> Budget {
        Budget {
            blocks: BURST_BLOCKS,
            updated: now,
        }
    }

    /// Whether there is time to compress these blocks carefully.
    fn take(&mut self, blocks: f64, now: Instant) -> bool {
        let earned = now.duration_since(self.updated).as_secs_f64() * BLOCKS_PER_SECOND;
        self.blocks = (self.blocks + earned).min(BURST_BLOCKS);
        self.updated = now;
        let is_enough = self.blocks >= blocks;
        // The quick way still costs half.
        let cost = if is_enough { blocks } else { blocks / 2.0 };
        self.blocks = (self.blocks - cost).max(-BURST_BLOCKS);
        is_enough
    }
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
    host_layer_bytes: u64,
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
            host_layer_bytes: u64::from(blocks_wide)
                * u64::from(blocks_high)
                * format.host_block_bytes,
        })
    }

    fn host_bytes(&self) -> u64 {
        // Copies need offsets aligned to the texel or block and four bytes.
        (self.host_layer_bytes * u64::from(self.layers)).next_multiple_of(16)
    }

    fn blocks(&self) -> f64 {
        f64::from(self.blocks_wide) * f64::from(self.blocks_high) * f64::from(self.layers)
    }

    /// The same region, read from the converted texture at `offset`.
    fn host_copy(&self, region: &vk::BufferImageCopy, offset: u64) -> vk::BufferImageCopy {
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

/// One whole mip of a texture that the player may have replaced.
struct Checked {
    image: vk::Image,
    level: u32,
    width: u32,
    height: u32,
    is_opaque: bool,
    job: Job,
    block_bytes: u64,
    source: vk::Buffer,
    scratch: vk::Buffer,
    offset: u64,
}

impl Checked {
    /// Bytes from one decoded row to the next.
    fn stride(&self) -> usize {
        self.job.blocks_wide as usize * 16
    }

    fn bytes(&self) -> u64 {
        self.job.host_layer_bytes
    }

    /// The texture's name in the player's folder.
    unsafe fn hash(&self, overrides: &vulkan_textures::Overrides) -> Option<u64> {
        let job = &self.job;
        let source = overrides.bytes(self.source, job.source_start, job.source_end)?;
        let row = job.source_row_blocks as usize * self.block_bytes as usize;
        let used = job.blocks_wide as usize * self.block_bytes as usize;
        let rows = source
            .chunks(row)
            .flat_map(|row| &row[..used.min(row.len())]);
        Some(vulkan_textures::hash(rows.copied()))
    }
}

/// A decoded texture on its way to a file.
struct Saved {
    block: Block,
    file: PathBuf,
    width: u32,
    height: u32,
    stride: usize,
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
    checked: Vec<Checked>,
    /// Replacements that the GPU copies from.
    replacements: Vec<Block>,
    saved: Vec<Saved>,
}

struct Commands {
    pool: vk::CommandPool,
    companion: Option<Companion>,
    secondaries: Vec<vk::CommandBuffer>,
}

struct Image {
    format: Format,
    bytes: u64,
    size: vk::Extent3D,
    is_checked: bool,
    replacement: Option<u64>,
}

struct State {
    images: HashMap<vk::Image, Image>,
    image_bytes: u64,
    budget: Budget,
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
    decode_pipeline: vk::Pipeline,
    /// None if the GPU cannot sample BC formats. Empty until it is compiled.
    compress_pipeline: Option<OnceLock<Option<vk::Pipeline>>>,
    state: Mutex<State>,
    /// Command buffers that need work before they are submitted or reused.
    /// Zero lets the per-frame calls skip the lock.
    tracked: AtomicUsize,
}

static PEAK_IMAGE_BYTES: AtomicU64 = AtomicU64::new(0);
static DECODER: RwLock<Option<Arc<Decoder>>> = RwLock::new(None);

fn decoder() -> Option<Arc<Decoder>> {
    DECODER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The most video memory emulated textures took, in bytes.
pub fn peak_image_bytes() -> u64 {
    PEAK_IMAGE_BYTES.load(Ordering::Relaxed)
}

fn replace_decoder(decoder: Option<Arc<Decoder>>) -> Option<Arc<Decoder>> {
    std::mem::replace(
        &mut DECODER
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        decoder,
    )
}

unsafe fn features_of(physical_device: vk::PhysicalDevice) -> Option<vk::PhysicalDeviceFeatures> {
    let query = cached_host_call!(
        c"vkGetPhysicalDeviceFeatures",
        vk::PFN_vkGetPhysicalDeviceFeatures
    )?;
    let mut features = vk::PhysicalDeviceFeatures::default();
    query(physical_device, &mut features);
    Some(features)
}

pub unsafe fn needs_emulation(physical_device: vk::PhysicalDevice) -> bool {
    features_of(physical_device)
        .is_some_and(|features| features.texture_compression_etc2 == vk::FALSE)
}

/// Compressing textures hangs Intel's Ivy Bridge, Haswell, Bay Trail and Cherry
/// View GPUs, which are recognised by their device IDs.
fn hangs_on_compression(vendor: u32, device: u32) -> bool {
    vendor == 0x8086
        && (matches!(device >> 8, 0x04 | 0x0a | 0x0c | 0x0d)
            || matches!(device >> 4, 0x15 | 0x16 | 0xf3 | 0x22b))
}

unsafe fn can_compress(physical_device: vk::PhysicalDevice) -> bool {
    let has_formats = features_of(physical_device)
        .is_some_and(|features| features.texture_compression_bc == vk::TRUE);
    let Some(describe) = cached_host_call!(
        c"vkGetPhysicalDeviceProperties",
        vk::PFN_vkGetPhysicalDeviceProperties
    ) else {
        return false;
    };
    let mut properties = vk::PhysicalDeviceProperties::default();
    describe(physical_device, &mut properties);
    has_formats && !hangs_on_compression(properties.vendor_id, properties.device_id)
}

/// Prepares a new device for emulation.
pub unsafe fn attach(physical_device: vk::PhysicalDevice, device: vk::Device) {
    let decoder = match Decoder::new(physical_device, device) {
        Ok(decoder) => Arc::new(decoder),
        Err(error) => return warn(&format!("ETC2 textures will not work: {error:?}")),
    };
    replace_decoder(Some(decoder.clone()));
    if decoder.compress_pipeline.is_none() {
        return info("Decoding ETC2 textures on the GPU, uncompressed");
    }
    info("Decoding ETC2 textures on the GPU, kept compressed as BC7, BC4 and BC5");
    // Compiling takes seconds on some drivers the first time.
    let compiler = std::thread::Builder::new()
        .name("etc2-compiler".to_string())
        .stack_size(COMPILER_STACK);
    let _ = compiler.spawn(move || decoder.compressor());
}

unsafe fn create_pipeline(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    shader: &[u8],
) -> Result<vk::Pipeline, vk::Result> {
    let code = ash::util::read_spv(&mut std::io::Cursor::new(shader))
        .map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
    let module =
        device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
    let pipelines = device.create_compute_pipelines(
        vk::PipelineCache::null(),
        &[vk::ComputePipelineCreateInfo::default()
            .layout(layout)
            .stage(
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::COMPUTE)
                    .module(module)
                    .name(c"main"),
            )],
        None,
    );
    device.destroy_shader_module(module, None);
    Ok(pipelines.map_err(|(_, error)| error)?[0])
}

impl State {
    fn new() -> State {
        State {
            images: HashMap::new(),
            image_bytes: 0,
            budget: Budget::new(Instant::now()),
            pool_families: HashMap::new(),
            commands: HashMap::new(),
            idle_companions: Vec::new(),
            idle_blocks: Vec::new(),
        }
    }
}

impl Decoder {
    /// The pipeline that compresses, after waiting for it if needed.
    fn compressor(&self) -> Option<vk::Pipeline> {
        *self.compress_pipeline.as_ref()?.get_or_init(|| {
            let shader = include_bytes!("shaders/etc2_transcode.spv");
            unsafe { create_pipeline(&self.device, self.pipeline_layout, shader) }
                .inspect_err(|error| warn(&format!("Textures stay uncompressed: {error:?}")))
                .ok()
        })
    }

    /// How the host stores an image Roblox asks for, if it is emulated.
    fn image_format(&self, create_info: &vk::ImageCreateInfo) -> Option<Format> {
        let decoded = emulated_format(create_info.format)?;
        if is_checked(create_info, decoded) {
            return Some(decoded);
        }
        // Until the compiler is done, textures are kept as they are.
        let can_compress = self.compress_pipeline.as_ref().and_then(OnceLock::get);
        if is_compressible(create_info) && can_compress.is_some_and(Option::is_some) {
            return compressed_format(create_info.format);
        }
        Some(decoded)
    }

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
            .size(36)];
        let layouts = [set_layout];
        let pipeline_layout = device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts)
                .push_constant_ranges(&constants),
            None,
        )?;
        let decode_pipeline = create_pipeline(
            &device,
            pipeline_layout,
            include_bytes!("shaders/etc2_decode.spv"),
        )?;
        Ok(Decoder {
            device,
            memory,
            set_layout,
            pipeline_layout,
            decode_pipeline,
            compress_pipeline: can_compress(physical_device).then(OnceLock::new),
            state: Mutex::new(State::new()),
            tracked: AtomicUsize::new(0),
        })
    }

    /// Memory only the GPU uses, or memory the CPU can also reach.
    unsafe fn create_block(&self, size: u64, for_cpu: bool) -> Result<Block, vk::Result> {
        use vk::MemoryPropertyFlags as Memory;
        let buffer = self.device.create_buffer(
            &vk::BufferCreateInfo::default().size(size).usage(
                vk::BufferUsageFlags::STORAGE_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST,
            ),
            None,
        )?;
        let requirements = self.device.get_buffer_memory_requirements(buffer);
        let usable = |index: &u32| requirements.memory_type_bits & (1 << index) != 0;
        let wanted = if for_cpu {
            Memory::HOST_VISIBLE | Memory::HOST_COHERENT
        } else {
            Memory::DEVICE_LOCAL
        };
        let is_wanted = |index: &u32| {
            self.memory.memory_types[*index as usize]
                .property_flags
                .contains(wanted)
        };
        let types = 0..self.memory.memory_type_count;
        let memory_type = types
            .clone()
            .find(|index| usable(index) && is_wanted(index))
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
            checked: Vec::new(),
            replacements: Vec::new(),
            saved: Vec::new(),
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
                None => self.create_block(bytes.max(BLOCK_BYTES), false)?,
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
        let Some(known) = state.images.get(&image) else {
            return false;
        };
        let (format, size, is_checked) = (known.format, known.size, known.is_checked);
        match self.decode(&mut state, commands, source, format, regions) {
            Ok(Some((buffer, copies))) => {
                if is_checked {
                    let target = (image, format, size);
                    check_later(
                        &mut state,
                        commands,
                        source,
                        target,
                        (buffer, &copies),
                        regions,
                    );
                }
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
        let bytes = jobs.iter().map(|(_, job)| job.host_bytes()).sum();

        let State {
            commands: tracked,
            idle_companions,
            idle_blocks,
            pool_families,
            budget,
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

        let mut pipeline = self.decode_pipeline;
        let mut is_fast = false;
        if format.is_compressed {
            pipeline = self.compressor().ok_or(vk::Result::ERROR_UNKNOWN)?;
            let blocks = jobs.iter().map(|(_, job)| job.blocks()).sum();
            is_fast = !budget.take(blocks, Instant::now());
        }
        self.device
            .cmd_bind_pipeline(companion.commands, vk::PipelineBindPoint::COMPUTE, pipeline);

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
                (job.host_layer_bytes / 4) as u32,
                u32::from(is_fast),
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
            copies.push(job.host_copy(region, offset));
            offset += job.host_bytes();
        }
        Ok(Some((scratch, copies)))
    }

    /// Swaps in the player's textures and saves Roblox's. Runs when the upload is
    /// submitted, because only then its source has to be filled.
    unsafe fn check(
        &self,
        images: &mut HashMap<vk::Image, Image>,
        companion: &mut Companion,
    ) -> Result<(), vk::Result> {
        let mut checked = std::mem::take(&mut companion.checked);
        let Some(overrides) = overrides().filter(|_| !checked.is_empty()) else {
            return Ok(());
        };
        // The largest mip decides about the others.
        checked.sort_by_key(|texture| texture.level);
        let barrier = |source: (_, _), target: (_, _)| {
            let memory = [vk::MemoryBarrier::default()
                .src_access_mask(source.1)
                .dst_access_mask(target.1)];
            let flags = vk::DependencyFlags::empty();
            self.device.cmd_pipeline_barrier(
                companion.commands,
                source.0,
                target.0,
                flags,
                &memory,
                &[],
                &[],
            );
        };
        use vk::{AccessFlags as Access, PipelineStageFlags as Stage};
        let transfer = Access::TRANSFER_READ | Access::TRANSFER_WRITE;
        barrier(
            (Stage::COMPUTE_SHADER, Access::SHADER_WRITE),
            (Stage::TRANSFER, transfer),
        );
        let mut overrides = lock(overrides);
        for texture in checked {
            let Some(image) = images.get_mut(&texture.image) else {
                continue;
            };
            let mut file = None;
            if texture.level == 0 {
                let hash = texture.hash(&overrides);
                image.replacement = hash.filter(|hash| overrides.find(*hash).is_some());
                if let (Some(hash), None) = (hash, image.replacement) {
                    file = overrides.save_as(hash, texture.width, texture.height);
                }
            }
            let region = |source_offset, target_offset| {
                [vk::BufferCopy::default()
                    .src_offset(source_offset)
                    .dst_offset(target_offset)
                    .size(texture.bytes())]
            };
            if let Some(picture) = image.replacement.and_then(|hash| overrides.find(hash)) {
                let block = self.create_block(texture.bytes(), true)?;
                let (buffer, memory) = (block.buffer, block.memory);
                companion.replacements.push(block);
                let pixels = self.cpu_bytes(memory, texture.bytes())?;
                picture.resample(texture.width, texture.height, texture.stride(), pixels);
                if texture.is_opaque {
                    pixels
                        .iter_mut()
                        .skip(3)
                        .step_by(4)
                        .for_each(|alpha| *alpha = 255);
                }
                self.device.unmap_memory(memory);
                let regions = region(0, texture.offset);
                self.device
                    .cmd_copy_buffer(companion.commands, buffer, texture.scratch, &regions);
            } else if let Some(file) = file {
                let block = self.create_block(texture.bytes(), true)?;
                let regions = region(texture.offset, 0);
                self.device.cmd_copy_buffer(
                    companion.commands,
                    texture.scratch,
                    block.buffer,
                    &regions,
                );
                companion.saved.push(Saved {
                    block,
                    file,
                    width: texture.width,
                    height: texture.height,
                    stride: texture.stride(),
                });
            }
        }
        barrier(
            (Stage::TRANSFER, Access::TRANSFER_WRITE),
            (
                Stage::TRANSFER | Stage::HOST,
                Access::TRANSFER_READ | Access::HOST_READ,
            ),
        );
        Ok(())
    }

    /// Maps a block that was made for the CPU.
    unsafe fn cpu_bytes<'a>(
        &self,
        memory: vk::DeviceMemory,
        size: u64,
    ) -> Result<&'a mut [u8], vk::Result> {
        let flags = vk::MemoryMapFlags::empty();
        let address = self.device.map_memory(memory, 0, size, flags)?;
        Ok(std::slice::from_raw_parts_mut(
            address.cast(),
            size as usize,
        ))
    }

    /// Sends a texture the GPU is done with to its file.
    unsafe fn save(&self, saved: Saved) {
        let size = saved.stride as u64 * u64::from(saved.height.next_multiple_of(4));
        if let Ok(bytes) = self.cpu_bytes(saved.block.memory, size) {
            let used = saved.width as usize * 4;
            let rows = bytes.chunks(saved.stride).take(saved.height as usize);
            let pixels = rows.flat_map(|row| &row[..used]).copied().collect();
            vulkan_textures::save(
                saved.file,
                Picture {
                    width: saved.width,
                    height: saved.height,
                    pixels,
                },
            );
        }
        // Freeing the memory also unmaps it.
        self.destroy_block(saved.block);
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
        companion.checked.clear();
        for block in companion.replacements.drain(..) {
            self.destroy_block(block);
        }
        for saved in companion.saved.drain(..) {
            self.save(saved);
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
        let saved = companion.saved.into_iter().map(|saved| saved.block);
        let blocks = companion.blocks.into_iter().chain(companion.replacements);
        for block in blocks.chain(saved) {
            self.destroy_block(block);
        }
    }

    unsafe fn destroy(&self) {
        let state = std::mem::replace(&mut *lock(&self.state), State::new());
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
        self.device.destroy_pipeline(self.decode_pipeline, None);
        // Also waits for the thread that may still compile it.
        if let Some(pipeline) = self.compressor() {
            self.device.destroy_pipeline(pipeline, None);
        }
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
        let State {
            commands: tracked,
            images,
            ..
        } = state;
        let Some(record) = tracked.get_mut(&commands) else {
            return Ok(());
        };
        if let Some(companion) = &mut record.companion {
            if companion.recording {
                self.check(images, companion)?;
            }
            self.finish(companion)?;
            output.push(companion.commands);
        }
        for secondary in record.secondaries.clone() {
            self.companions_of(state, secondary, output)?;
        }
        Ok(())
    }
}

/// Whether an image may be one that the player replaced, or that is to be saved.
fn is_checked(create_info: &vk::ImageCreateInfo, format: Format) -> bool {
    let is_picture = matches!(
        format.host,
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB
    );
    let size = create_info.extent;
    is_picture
        && create_info.image_type == vk::ImageType::TYPE_2D
        && create_info.array_layers == 1
        && overrides().is_some_and(|overrides| lock(overrides).may_use(size.width, size.height))
}

/// Remembers the whole mips of an upload until it is submitted.
fn check_later(
    state: &mut State,
    commands: vk::CommandBuffer,
    source: vk::Buffer,
    (image, format, size): (vk::Image, Format, vk::Extent3D),
    (scratch, copies): (vk::Buffer, &[vk::BufferImageCopy]),
    regions: &[vk::BufferImageCopy],
) {
    let record = state.commands.get_mut(&commands);
    let Some(companion) = record.and_then(|record| record.companion.as_mut()) else {
        return;
    };
    let jobs = regions
        .iter()
        .filter_map(|region| Some((region, Job::new(format, region)?)));
    for ((region, job), copy) in jobs.zip(copies) {
        let level = region.image_subresource.mip_level;
        let whole = |size: u32| (size >> level).max(1);
        let extent = region.image_extent;
        if region.image_offset == vk::Offset3D::default()
            && (extent.width, extent.height) == (whole(size.width), whole(size.height))
        {
            companion.checked.push(Checked {
                image,
                level,
                width: extent.width,
                height: extent.height,
                is_opaque: format.encoding == 0,
                job,
                block_bytes: format.block_bytes,
                source,
                scratch,
                offset: copy.buffer_offset,
            });
        }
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

/// Calls `create` without asking the driver for ETC2 support it lacks, but for
/// the BC support that replaces it.
pub unsafe fn with_host_features(
    physical_device: vk::PhysicalDevice,
    create_info: &vk::DeviceCreateInfo,
    create: impl FnOnce(&vk::DeviceCreateInfo) -> vk::Result,
) -> vk::Result {
    with_features(can_compress(physical_device), create_info, create)
}

unsafe fn with_features(
    compress: bool,
    create_info: &vk::DeviceCreateInfo,
    create: impl FnOnce(&vk::DeviceCreateInfo) -> vk::Result,
) -> vk::Result {
    let change = |features: &mut vk::PhysicalDeviceFeatures| {
        features.texture_compression_etc2 = vk::FALSE;
        if compress {
            features.texture_compression_bc = vk::TRUE;
        }
    };
    let chained = find_in_chain::<vk::PhysicalDeviceFeatures2>(
        create_info.p_next,
        vk::StructureType::PHYSICAL_DEVICE_FEATURES_2,
    );
    if let Some(chained) = chained {
        let requested = (*chained).features;
        change(&mut (*chained).features);
        let result = create(create_info);
        (*chained).features = requested;
        return result;
    }
    let mut enabled = create_info
        .p_enabled_features
        .as_ref()
        .copied()
        .unwrap_or_default();
    change(&mut enabled);
    let mut host = *create_info;
    host.p_enabled_features = &enabled;
    create(&host)
}

/// Calls `create` with the host's version of an emulated image.
unsafe fn with_host_image<R>(
    create_info: &vk::ImageCreateInfo,
    format: Format,
    create: impl FnOnce(&vk::ImageCreateInfo) -> R,
) -> R {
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
        .map(|view| {
            let host = if format.is_compressed {
                compressed_format(*view)
            } else {
                emulated_format(*view)
            };
            host.map_or(*view, |host| host.host)
        })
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
    let emulated = decoder().and_then(|decoder| {
        let format = decoder.image_format(&*create_info)?;
        Some((decoder, format))
    });
    let Some((decoder, format)) = emulated else {
        return create(device, create_info, allocator, output);
    };
    let result = with_host_image(&*create_info, format, |host| {
        create(device, host, allocator, output)
    });
    if result == vk::Result::SUCCESS {
        let bytes = decoder.device.get_image_memory_requirements(*output).size;
        let mut state = lock(&decoder.state);
        let create_info = &*create_info;
        let image = Image {
            format,
            bytes,
            size: create_info.extent,
            is_checked: is_checked(create_info, format),
            replacement: None,
        };
        state.images.insert(*output, image);
        state.image_bytes += bytes;
        PEAK_IMAGE_BYTES.fetch_max(state.image_bytes, Ordering::Relaxed);
    }
    result
}

unsafe extern "system" fn destroy_image(
    device: vk::Device,
    image: vk::Image,
    allocator: *const vk::AllocationCallbacks,
) {
    if let Some(decoder) = decoder() {
        let mut state = lock(&decoder.state);
        if let Some(image) = state.images.remove(&image) {
            state.image_bytes -= image.bytes;
        }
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
    let create_info = &*(*requirements_info).p_create_info;
    let Some(format) = decoder().and_then(|decoder| decoder.image_format(create_info)) else {
        return query(device, requirements_info, output);
    };
    with_host_image(create_info, format, |host| {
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
    if let (Some(format), Some(decoder)) = (emulated_format(host.format), decoder()) {
        let is_compressed = lock(&decoder.state)
            .images
            .get(&host.image)
            .is_some_and(|image| image.format.is_compressed);
        let compressed = compressed_format(host.format).filter(|_| is_compressed);
        host.format = compressed.unwrap_or(format).host;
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

/// Converted blocks can be larger than the ones Roblox made room for, so reading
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
    if device == vk::Device::null() {
        return;
    }
    if let Some(wait) = cached_host_call!(c"vkDeviceWaitIdle", vk::PFN_vkDeviceWaitIdle) {
        let _ = wait(device);
    }
    if allocator.is_null() && vulkan_keep::keep_device(device) {
        return;
    }
    destroy_device_later(device);
}

/// Destroys an idle device without holding Roblox up.
pub(super) unsafe fn destroy_device_later(device: vk::Device) {
    let is_emulated = decoder().is_some_and(|decoder| decoder.device.handle() == device);
    let decoder = is_emulated.then(|| replace_decoder(None)).flatten();
    let destroy = cached_host_call!(c"vkDestroyDevice", vk::PFN_vkDestroyDevice);
    let destroy_swapchain =
        cached_host_call!(c"vkDestroySwapchainKHR", vk::PFN_vkDestroySwapchainKHR);
    vulkan_keep::destroy_device_later(device, destroy_swapchain, move || {
        if let Some(decoder) = decoder {
            decoder.destroy();
        }
        if let Some(destroy) = destroy {
            destroy(device, std::ptr::null());
        }
    });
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
        _ => return vulkan_textures::device_adapter(name),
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
        assert_eq!(job.host_bytes(), 2 * 16 * 4);
        let copy = job.host_copy(&region, 32);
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
        assert_eq!(job.host_bytes(), 3 * 8 * 8 * 4);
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
                features.texture_compression_bc,
            )
        };
        let result = unsafe {
            with_features(true, &create_info, |host| {
                assert_eq!(read(host), (vk::FALSE, vk::TRUE, vk::TRUE));
                vk::Result::SUCCESS
            })
        };
        assert_eq!(result, vk::Result::SUCCESS);
        assert_eq!(read(&create_info), (vk::TRUE, vk::TRUE, vk::FALSE));
    }

    #[test]
    fn only_plain_textures_stay_compressed() {
        let mut image = vk::ImageCreateInfo {
            image_type: vk::ImageType::TYPE_2D,
            samples: vk::SampleCountFlags::TYPE_1,
            usage: vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            ..Default::default()
        };
        assert!(is_compressible(&image));
        image.usage |= vk::ImageUsageFlags::STORAGE;
        assert!(!is_compressible(&image));
        let compressed = compressed_format(vk::Format::EAC_R11_SNORM_BLOCK).unwrap();
        assert_eq!(compressed.host, vk::Format::BC4_SNORM_BLOCK);
        let job = Job::new(compressed, &region(5, 9)).unwrap();
        assert_eq!(job.host_bytes(), (2 * 3 * 8_u64).next_multiple_of(16));
    }

    #[test]
    fn careful_compression_pauses_after_a_burst() {
        let start = Instant::now();
        let mut budget = Budget::new(start);
        assert!(budget.take(BURST_BLOCKS, start));
        assert!(!budget.take(1024.0, start));
        let later = start + std::time::Duration::from_millis(100);
        assert!(budget.take(65_536.0, later));
    }
}
