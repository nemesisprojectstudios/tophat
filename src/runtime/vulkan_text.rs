// SPDX-License-Identifier: Apache-2.0

//! Draws the focused text box's picture onto Roblox's finished frame, as
//! Nightcap's vulkan_text_overlay_compositor.cc does. The picture is a list of
//! rectangles rather than a texture, so one instanced draw is all it takes, and
//! frames without a focused box cost a single atomic load.

use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ash::vk;

use super::text_overlay::Rectangle;
use super::vulkan::{cached_host_call, host_function, instance, lock, INSTANCE};
use super::vulkan_keep;
use crate::logger::warn;

const VERTEX_SHADER: &[u8] = include_bytes!("shaders/text_vert.spv");
const FRAGMENT_SHADER: &[u8] = include_bytes!("shaders/text_frag.spv");
const SHOWN_COLORS: vk::ColorComponentFlags = vk::ColorComponentFlags::RGBA;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PICTURE: Mutex<Option<Arc<Vec<Rectangle>>>> = Mutex::new(None);
static CHAIN: Mutex<Option<Chain>> = Mutex::new(None);
static RENDERER: Mutex<Option<Renderer>> = Mutex::new(None);
/// Queues Roblox fetched, with their families.
static QUEUES: Mutex<Vec<(vk::Queue, u32)>> = Mutex::new(Vec::new());

/// Shows a picture from the next frame on, or nothing.
pub fn show(picture: Option<Vec<Rectangle>>) {
    let active = picture.is_some();
    *lock(&PICTURE) = picture.map(Arc::new);
    ACTIVE.store(active, Ordering::Release);
}

/// What to draw onto the next frame.
pub(super) fn picture() -> Option<Arc<Vec<Rectangle>>> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    lock(&PICTURE).clone().filter(|picture| !picture.is_empty())
}

/// The video memory this process uses, if the driver tells.
pub fn video_memory() -> Option<u64> {
    let physical_device = lock(&CHAIN).as_ref()?.physical_device;
    type Query = vk::PFN_vkGetPhysicalDeviceMemoryProperties2;
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut memory = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    unsafe {
        let query = cached_host_call!(c"vkGetPhysicalDeviceMemoryProperties2", Query)
            .or_else(|| cached_host_call!(c"vkGetPhysicalDeviceMemoryProperties2KHR", Query))?;
        query(physical_device, &mut memory);
    }
    let properties = memory.memory_properties;
    let heaps = &properties.memory_heaps[..properties.memory_heap_count as usize];
    let used: u64 = heaps
        .iter()
        .zip(budget.heap_usage)
        .filter(|(heap, _)| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|(_, used)| used)
        .sum();
    // Drivers without the extension leave the numbers alone.
    (used > 0).then_some(used)
}

#[derive(Clone, Copy)]
struct Chain {
    physical_device: vk::PhysicalDevice,
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
}

pub(super) fn set_swapchain(
    physical_device: vk::PhysicalDevice,
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    create_info: &vk::SwapchainCreateInfoKHR,
) {
    *lock(&CHAIN) = Some(Chain {
        physical_device,
        device,
        swapchain,
        format: create_info.image_format,
        extent: create_info.image_extent,
    });
}

#[derive(Default)]
struct Frame {
    view: vk::ImageView,
    framebuffer: vk::Framebuffer,
    commands: vk::CommandBuffer,
    submitted: vk::Fence,
    finished: vk::Semaphore,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    capacity: usize,
    /// What the buffer holds.
    picture: Option<Arc<Vec<Rectangle>>>,
}

struct Renderer {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    chain: Chain,
    family: u32,
    pool: vk::CommandPool,
    render_pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    frames: Vec<Frame>,
    failed: bool,
}

// Raw Vulkan handles; every use holds the lock.
unsafe impl Send for Renderer {}

impl Renderer {
    unsafe fn new(chain: Chain, family: u32) -> Result<Renderer, vk::Result> {
        let missing = vk::Result::ERROR_INITIALIZATION_FAILED;
        let load = cached_host_call!(c"vkGetDeviceProcAddr", vk::PFN_vkGetDeviceProcAddr)
            .ok_or(missing)?;
        let device = ash::Device::load_with(
            |name| {
                load(chain.device, name.as_ptr())
                    .map_or(std::ptr::null(), |function| function as *const c_void)
            },
            chain.device,
        );
        let mut memory = vk::PhysicalDeviceMemoryProperties::default();
        cached_host_call!(
            c"vkGetPhysicalDeviceMemoryProperties",
            vk::PFN_vkGetPhysicalDeviceMemoryProperties
        )
        .ok_or(missing)?(chain.physical_device, &mut memory);
        // Whatever was made before a failure is released with the renderer.
        let mut renderer = Renderer {
            device,
            memory,
            chain,
            family,
            pool: vk::CommandPool::null(),
            render_pass: vk::RenderPass::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            frames: Vec::new(),
            failed: false,
        };
        renderer.build()?;
        Ok(renderer)
    }

    unsafe fn build(&mut self) -> Result<(), vk::Result> {
        let device = &self.device;
        self.pool = device.create_command_pool(
            &vk::CommandPoolCreateInfo::default()
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                .queue_family_index(self.family),
            None,
        )?;
        let attachments = [vk::AttachmentDescription::default()
            .format(self.chain.format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::LOAD)
            .store_op(vk::AttachmentStoreOp::STORE)
            .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
            .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
            .initial_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .final_layout(vk::ImageLayout::PRESENT_SRC_KHR)];
        let color = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpasses = [vk::SubpassDescription::default().color_attachments(&color)];
        let output = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        let access =
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE;
        let dependencies = [vk::SubpassDependency::default()
            .src_subpass(vk::SUBPASS_EXTERNAL)
            .src_stage_mask(output)
            .dst_stage_mask(output)
            .dst_access_mask(access)];
        self.render_pass = device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(&subpasses)
                .dependencies(&dependencies),
            None,
        )?;
        let constants = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::VERTEX,
            offset: 0,
            size: 12,
        }];
        self.layout = device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&constants),
            None,
        )?;
        self.pipeline = self.create_pipeline()?;

        let get_images =
            cached_host_call!(c"vkGetSwapchainImagesKHR", vk::PFN_vkGetSwapchainImagesKHR)
                .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
        let images = super::vulkan::read_list(|count, images| {
            get_images(self.chain.device, self.chain.swapchain, count, images)
        })?;
        for image in images {
            self.frames.push(Frame::default());
            self.build_frame(image)?;
        }
        Ok(())
    }

    unsafe fn create_pipeline(&self) -> Result<vk::Pipeline, vk::Result> {
        let device = &self.device;
        let module = |code: &[u8]| {
            let code = ash::util::read_spv(&mut std::io::Cursor::new(code))
                .map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
        };
        let vertex = module(VERTEX_SHADER)?;
        let fragment = match module(FRAGMENT_SHADER) {
            Ok(fragment) => fragment,
            Err(error) => {
                device.destroy_shader_module(vertex, None);
                return Err(error);
            }
        };
        let stage = |stage, module| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(stage)
                .module(module)
                .name(c"main")
        };
        let stages = [
            stage(vk::ShaderStageFlags::VERTEX, vertex),
            stage(vk::ShaderStageFlags::FRAGMENT, fragment),
        ];
        let bindings = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: std::mem::size_of::<Rectangle>() as u32,
            input_rate: vk::VertexInputRate::INSTANCE,
        }];
        let attribute = |location, format, offset: usize| vk::VertexInputAttributeDescription {
            location,
            binding: 0,
            format,
            offset: offset as u32,
        };
        let attributes = [
            attribute(
                0,
                vk::Format::R16G16_SINT,
                std::mem::offset_of!(Rectangle, position),
            ),
            attribute(
                1,
                vk::Format::R16G16_UINT,
                std::mem::offset_of!(Rectangle, size),
            ),
            attribute(
                2,
                vk::Format::R8G8B8A8_UNORM,
                std::mem::offset_of!(Rectangle, color),
            ),
        ];
        let input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
        let extent = self.chain.extent;
        let viewports = [vk::Viewport {
            width: extent.width as f32,
            height: extent.height as f32,
            max_depth: 1.0,
            ..Default::default()
        }];
        let scissors = [vk::Rect2D {
            extent,
            ..Default::default()
        }];
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewports(&viewports)
            .scissors(&scissors);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blends = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_write_mask(SHOWN_COLORS)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends);
        let create_info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .layout(self.layout)
            .render_pass(self.render_pass);
        let result =
            device.create_graphics_pipelines(vk::PipelineCache::null(), &[create_info], None);
        device.destroy_shader_module(vertex, None);
        device.destroy_shader_module(fragment, None);
        result
            .map(|pipelines| pipelines[0])
            .map_err(|(_, error)| error)
    }

    /// Fills the last frame, which `release` can free at any stage.
    unsafe fn build_frame(&mut self, image: vk::Image) -> Result<(), vk::Result> {
        let device = &self.device;
        let frame = self.frames.last_mut().expect("a frame was just added");
        frame.view = device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(self.chain.format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    level_count: 1,
                    layer_count: 1,
                    ..Default::default()
                }),
            None,
        )?;
        let views = [frame.view];
        frame.framebuffer = device.create_framebuffer(
            &vk::FramebufferCreateInfo::default()
                .render_pass(self.render_pass)
                .attachments(&views)
                .width(self.chain.extent.width)
                .height(self.chain.extent.height)
                .layers(1),
            None,
        )?;
        frame.commands = device.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1),
        )?[0];
        frame.submitted = device.create_fence(
            &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
            None,
        )?;
        frame.finished = device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?;
        Ok(())
    }

    /// Copies the picture into the frame's buffer, which the GPU is done with.
    unsafe fn upload(
        &mut self,
        index: usize,
        picture: &Arc<Vec<Rectangle>>,
    ) -> Result<(), vk::Result> {
        let device = &self.device;
        let frame = &mut self.frames[index];
        if frame
            .picture
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(held, picture))
        {
            return Ok(());
        }
        frame.picture = None;
        if picture.len() > frame.capacity {
            device.destroy_buffer(std::mem::take(&mut frame.buffer), None);
            device.free_memory(std::mem::take(&mut frame.memory), None);
            frame.capacity = 0;
            let capacity = picture.len().next_power_of_two().max(1024);
            frame.buffer = device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size((capacity * std::mem::size_of::<Rectangle>()) as u64)
                    .usage(vk::BufferUsageFlags::VERTEX_BUFFER),
                None,
            )?;
            let requirements = device.get_buffer_memory_requirements(frame.buffer);
            let wanted =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let kind = (0..self.memory.memory_type_count)
                .find(|kind| {
                    requirements.memory_type_bits & (1 << kind) != 0
                        && self.memory.memory_types[*kind as usize]
                            .property_flags
                            .contains(wanted)
                })
                .ok_or(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)?;
            frame.memory = device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(kind),
                None,
            )?;
            device.bind_buffer_memory(frame.buffer, frame.memory, 0)?;
            frame.capacity = capacity;
        }
        if !picture.is_empty() {
            let bytes = std::mem::size_of_val(picture.as_slice());
            let flags = vk::MemoryMapFlags::empty();
            let target = device.map_memory(frame.memory, 0, bytes as u64, flags)?;
            std::ptr::copy_nonoverlapping(picture.as_ptr().cast::<u8>(), target.cast(), bytes);
            device.unmap_memory(frame.memory);
        }
        frame.picture = Some(picture.clone());
        Ok(())
    }

    unsafe fn draw(
        &mut self,
        queue: vk::Queue,
        index: usize,
        waits: &[vk::Semaphore],
        picture: &Arc<Vec<Rectangle>>,
    ) -> Result<vk::Semaphore, vk::Result> {
        let submitted = self.frames[index].submitted;
        self.device.wait_for_fences(&[submitted], true, u64::MAX)?;
        self.upload(index, picture)?;
        let device = &self.device;
        let frame = &self.frames[index];
        let commands = frame.commands;
        device.begin_command_buffer(
            commands,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;
        let extent = self.chain.extent;
        device.cmd_begin_render_pass(
            commands,
            &vk::RenderPassBeginInfo::default()
                .render_pass(self.render_pass)
                .framebuffer(frame.framebuffer)
                .render_area(vk::Rect2D {
                    extent,
                    ..Default::default()
                }),
            vk::SubpassContents::INLINE,
        );
        device.cmd_bind_pipeline(commands, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
        device.cmd_bind_vertex_buffers(commands, 0, &[frame.buffer], &[0]);
        let constants = [
            2.0 / extent.width as f32,
            2.0 / extent.height as f32,
            gamma(self.chain.format),
        ];
        let constants: Vec<u8> = constants.into_iter().flat_map(f32::to_ne_bytes).collect();
        let vertex = vk::ShaderStageFlags::VERTEX;
        device.cmd_push_constants(commands, self.layout, vertex, 0, &constants);
        device.cmd_draw(commands, 4, picture.len() as u32, 0, 0);
        device.cmd_end_render_pass(commands);
        device.end_command_buffer(commands)?;

        let stages = vec![vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT; waits.len()];
        let commands = [commands];
        let finished = [frame.finished];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(waits)
            .wait_dst_stage_mask(&stages)
            .command_buffers(&commands)
            .signal_semaphores(&finished);
        device.reset_fences(&[submitted])?;
        if let Err(error) = device.queue_submit(queue, &[submit], submitted) {
            // The fence will never signal now.
            self.failed = true;
            return Err(error);
        }
        Ok(frame.finished)
    }

    unsafe fn release(self) {
        let device = &self.device;
        let fences: Vec<_> = self
            .frames
            .iter()
            .map(|frame| frame.submitted)
            .filter(|fence| *fence != vk::Fence::null())
            .collect();
        if !self.failed && !fences.is_empty() {
            let _ = device.wait_for_fences(&fences, true, 1_000_000_000);
        }
        for frame in &self.frames {
            device.destroy_buffer(frame.buffer, None);
            device.free_memory(frame.memory, None);
            device.destroy_semaphore(frame.finished, None);
            device.destroy_fence(frame.submitted, None);
            device.destroy_framebuffer(frame.framebuffer, None);
            device.destroy_image_view(frame.view, None);
        }
        device.destroy_pipeline(self.pipeline, None);
        device.destroy_pipeline_layout(self.layout, None);
        device.destroy_render_pass(self.render_pass, None);
        device.destroy_command_pool(self.pool, None);
    }
}

/// An sRGB image stores linear light, which text colors are not.
fn gamma(format: vk::Format) -> f32 {
    let encodes = matches!(
        format,
        vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB | vk::Format::A8B8G8R8_SRGB_PACK32
    );
    if encodes {
        2.2
    } else {
        1.0
    }
}

/// Draws the picture onto the image being presented. The presentation must then
/// wait for the returned semaphore instead of Roblox's.
pub(super) unsafe fn draw(
    queue: vk::Queue,
    present_info: &vk::PresentInfoKHR,
) -> Option<vk::Semaphore> {
    let picture = picture().filter(|_| present_info.swapchain_count == 1)?;
    let chain = (*lock(&CHAIN)).filter(|chain| chain.swapchain == *present_info.p_swapchains)?;
    let family = lock(&QUEUES)
        .iter()
        .find(|(known, _)| *known == queue)
        .map(|(_, family)| *family)?;
    let mut current = lock(&RENDERER);
    let matches = current
        .as_ref()
        .is_some_and(|held| held.chain.swapchain == chain.swapchain && held.family == family);
    if !matches {
        if let Some(old) = current.take() {
            old.release();
        }
        match Renderer::new(chain, family) {
            Ok(renderer) => *current = Some(renderer),
            Err(error) => {
                warn(&format!("Cannot draw typed text: {error:?}"));
                ACTIVE.store(false, Ordering::Release);
                return None;
            }
        }
    }
    let renderer = current.as_mut().filter(|renderer| !renderer.failed)?;
    let waits = if present_info.wait_semaphore_count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(
            present_info.p_wait_semaphores,
            present_info.wait_semaphore_count as usize,
        )
    };
    let index = *present_info.p_image_indices as usize;
    renderer
        .draw(queue, index, waits, &picture)
        .inspect_err(|error| {
            warn(&format!("Cannot draw typed text: {error:?}"));
            ACTIVE.store(false, Ordering::Release);
        })
        .ok()
}

unsafe fn forget(matches: impl Fn(&Chain) -> bool) {
    let mut chain = lock(&CHAIN);
    if chain.as_ref().is_some_and(&matches) {
        *chain = None;
    }
    drop(chain);
    let mut renderer = lock(&RENDERER);
    if renderer.as_ref().is_some_and(|held| matches(&held.chain)) {
        if let Some(old) = renderer.take() {
            old.release();
        }
    }
}

unsafe extern "system" fn destroy_swapchain(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    allocator: *const vk::AllocationCallbacks,
) {
    if swapchain == vk::SwapchainKHR::null() || vulkan_keep::drop_use(swapchain) {
        return;
    }
    forget(|chain| chain.swapchain == swapchain);
    if let Some(destroy) =
        cached_host_call!(c"vkDestroySwapchainKHR", vk::PFN_vkDestroySwapchainKHR)
    {
        if allocator.is_null() {
            vulkan_keep::destroyed(device, swapchain, destroy);
        } else {
            destroy(device, swapchain, allocator);
        }
    }
}

unsafe extern "system" fn destroy_device(
    device: vk::Device,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(|chain| chain.device == device);
    lock(&QUEUES).clear();
    super::vulkan_etc2::destroy_device(device, allocator);
}

fn remember(queue: vk::Queue, family: u32) {
    let mut queues = lock(&QUEUES);
    queues.retain(|(known, _)| *known != queue);
    queues.push((queue, family));
}

unsafe extern "system" fn get_device_queue(
    device: vk::Device,
    family: u32,
    index: u32,
    output: *mut vk::Queue,
) {
    if let Some(get) = cached_host_call!(c"vkGetDeviceQueue", vk::PFN_vkGetDeviceQueue) {
        get(device, family, index, output);
        remember(*output, family);
    }
}

unsafe extern "system" fn get_device_queue2(
    device: vk::Device,
    queue_info: *const vk::DeviceQueueInfo2,
    output: *mut vk::Queue,
) {
    if let Some(get) = cached_host_call!(c"vkGetDeviceQueue2", vk::PFN_vkGetDeviceQueue2) {
        get(device, queue_info, output);
        remember(*output, (*queue_info).queue_family_index);
    }
}

pub(super) fn device_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkDestroySwapchainKHR" => destroy_swapchain as *const (),
        b"vkDestroyDevice" => destroy_device as *const (),
        b"vkGetDeviceQueue" => get_device_queue as *const (),
        b"vkGetDeviceQueue2" => get_device_queue2 as *const (),
        _ => return None,
    };
    Some(function as usize)
}
