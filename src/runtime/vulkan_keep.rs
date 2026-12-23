// SPDX-License-Identifier: Apache-2.0

//! Keeps the window's Vulkan objects while Roblox moves between its app and
//! games, ported from Nightcap's swapchain_retirement.cc,
//! vulkan_object_reuse.cc and deferred_teardown.cc.
//!
//! Roblox destroys and creates them again. NVIDIA's driver can take many
//! seconds for that and shows nothing meanwhile, and does not take two surfaces
//! for one window well.

use std::collections::HashMap;
use std::ffi::{c_char, CStr};
use std::mem::offset_of;
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Instant;

use ash::vk;
use vk::Handle;

use crate::logger::info;

/// What makes two swapchains interchangeable.
#[derive(Clone, Debug, PartialEq)]
struct Shape {
    device: vk::Device,
    surface: vk::SurfaceKHR,
    flags: vk::SwapchainCreateFlagsKHR,
    images: u32,
    format: vk::Format,
    color_space: vk::ColorSpaceKHR,
    extent: vk::Extent2D,
    layers: u32,
    usage: vk::ImageUsageFlags,
    transform: vk::SurfaceTransformFlagsKHR,
    alpha: vk::CompositeAlphaFlagsKHR,
    mode: vk::PresentModeKHR,
    clipped: vk::Bool32,
}

impl Shape {
    fn of(device: vk::Device, info: &vk::SwapchainCreateInfoKHR) -> Option<Shape> {
        let is_simple =
            info.p_next.is_null() && info.image_sharing_mode == vk::SharingMode::EXCLUSIVE;
        is_simple.then_some(Shape {
            device,
            surface: info.surface,
            flags: info.flags,
            images: info.min_image_count,
            format: info.image_format,
            color_space: info.image_color_space,
            extent: info.image_extent,
            layers: info.image_array_layers,
            usage: info.image_usage,
            transform: info.pre_transform,
            alpha: info.composite_alpha,
            mode: info.present_mode,
            clipped: info.clipped,
        })
    }
}

struct Swapchain {
    device: vk::Device,
    shape: Option<Shape>,
    /// Images Roblox took and has not shown yet, as bits.
    acquired: u64,
    is_stale: bool,
    /// How often Roblox must destroy it before it is gone.
    uses: u32,
}

impl Swapchain {
    fn matches(&self, shape: &Shape) -> bool {
        !self.is_stale && self.acquired == 0 && self.shape.as_ref() == Some(shape)
    }
}

#[derive(Default)]
struct Kept {
    surface: Option<(vk::Instance, vk::SurfaceKHR)>,
    instance: Option<(vk::Instance, Vec<u8>)>,
    latest_instance_key: Vec<u8>,
    device: Option<(vk::Device, Vec<u8>)>,
    device_keys: HashMap<vk::Device, Vec<u8>>,
    swapchains: HashMap<vk::SwapchainKHR, Swapchain>,
    /// Destroyed by Roblox, but not yet for real.
    held: Option<(vk::SwapchainKHR, Swapchain)>,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
static BACKGROUND: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with<R>(work: impl FnOnce(&mut Kept) -> R) -> R {
    work(lock(&KEPT).get_or_insert_default())
}

pub fn surface(instance: vk::Instance) -> Option<vk::SurfaceKHR> {
    with(|kept| {
        kept.surface
            .filter(|(owner, _)| *owner == instance)
            .map(|(_, surface)| surface)
    })
}

pub fn keep_surface(instance: vk::Instance, surface: vk::SurfaceKHR) {
    with(|kept| kept.surface = Some((instance, surface)));
}

pub fn keeps_surface(surface: vk::SurfaceKHR) -> bool {
    with(|kept| kept.surface.is_some_and(|(_, kept)| kept == surface))
}

/// A swapchain like the one asked for that can go on instead of a new one.
pub fn reuse(device: vk::Device, info: &vk::SwapchainCreateInfoKHR) -> Option<vk::SwapchainKHR> {
    let shape = Shape::of(device, info)?;
    with(|kept| {
        if !info.old_swapchain.is_null() {
            let old = kept.swapchains.get_mut(&info.old_swapchain)?;
            return old.matches(&shape).then(|| {
                old.uses += 1;
                info.old_swapchain
            });
        }
        let (handle, mut swapchain) = kept.held.take_if(|(_, held)| held.matches(&shape))?;
        swapchain.uses = 1;
        kept.swapchains.insert(handle, swapchain);
        Some(handle)
    })
}

/// The swapchain that a new one on this device replaces. `finish_replacing`
/// must follow.
pub fn replaced(device: vk::Device, surface: vk::SurfaceKHR) -> Option<vk::SwapchainKHR> {
    with(|kept| {
        let (handle, held) = kept.held.as_ref()?;
        let is_same = held.device == device
            && (held.shape.as_ref()).is_none_or(|shape| shape.surface == surface);
        is_same.then_some(*handle)
    })
}

/// Lets go of a swapchain once Roblox destroys it.
#[cfg(windows)]
pub fn retire(handle: vk::SwapchainKHR) {
    with(|kept| {
        if let Some(swapchain) = kept.swapchains.get_mut(&handle) {
            swapchain.is_stale = true;
        }
    });
}

pub fn finish_replacing(destroy: vk::PFN_vkDestroySwapchainKHR) {
    if let Some((handle, swapchain)) = with(|kept| kept.held.take()) {
        destroy_later(swapchain.device, handle, destroy);
    }
}

pub fn created(device: vk::Device, handle: vk::SwapchainKHR, info: &vk::SwapchainCreateInfoKHR) {
    let swapchain = Swapchain {
        device,
        shape: Shape::of(device, info),
        acquired: 0,
        is_stale: false,
        uses: 1,
    };
    with(|kept| {
        if let Some(old) = kept.swapchains.get_mut(&info.old_swapchain) {
            old.is_stale = true;
        }
        kept.swapchains.insert(handle, swapchain);
    });
}

/// Whether Roblox still uses a swapchain it just destroyed under another name.
pub fn drop_use(handle: vk::SwapchainKHR) -> bool {
    with(|kept| match kept.swapchains.get_mut(&handle) {
        Some(swapchain) if swapchain.uses > 1 => {
            swapchain.uses -= 1;
            true
        }
        _ => false,
    })
}

/// Holds on to a swapchain instead of destroying it.
pub fn destroyed(
    device: vk::Device,
    handle: vk::SwapchainKHR,
    destroy: vk::PFN_vkDestroySwapchainKHR,
) {
    let gone = with(|kept| {
        let swapchain = kept.swapchains.remove(&handle);
        match swapchain {
            Some(swapchain) if !swapchain.is_stale => kept
                .held
                .replace((handle, swapchain))
                .map(|(handle, swapchain)| (swapchain.device, handle)),
            _ => Some((device, handle)),
        }
    });
    if let Some((device, handle)) = gone {
        destroy_later(device, handle, destroy);
    }
}

fn destroy_later(
    device: vk::Device,
    handle: vk::SwapchainKHR,
    destroy: vk::PFN_vkDestroySwapchainKHR,
) {
    run_later(move || {
        let started = Instant::now();
        unsafe { destroy(device, handle, std::ptr::null()) };
        let took = started.elapsed().as_millis();
        if took >= 100 {
            info(&format!("An old swapchain took {took} ms to destroy"));
        }
    });
}

fn run_later(work: impl FnOnce() + Send + 'static) {
    let mut background = lock(&BACKGROUND);
    background.retain(|thread| !thread.is_finished());
    background.push(std::thread::spawn(work));
}

/// Returns false if nothing was left to wait for.
pub fn finish_background() -> bool {
    let threads = std::mem::take(&mut *lock(&BACKGROUND));
    let had_work = !threads.is_empty();
    for thread in threads {
        let _ = thread.join();
    }
    had_work
}

pub fn note_acquired(handle: vk::SwapchainKHR, index: u32, result: vk::Result) {
    with(|kept| {
        let Some(swapchain) = kept.swapchains.get_mut(&handle) else {
            return;
        };
        swapchain.note(result);
        if matches!(result, vk::Result::SUCCESS | vk::Result::SUBOPTIMAL_KHR) {
            swapchain.acquired |= 1_u64.checked_shl(index).unwrap_or(1);
        }
    });
}

pub fn note_presented(handle: vk::SwapchainKHR, index: u32, result: vk::Result) {
    with(|kept| {
        if let Some(swapchain) = kept.swapchains.get_mut(&handle) {
            swapchain.note(result);
            swapchain.acquired &= !1_u64.checked_shl(index).unwrap_or(0);
        }
    });
}

impl Swapchain {
    fn note(&mut self, result: vk::Result) {
        self.is_stale |= matches!(
            result,
            vk::Result::SUBOPTIMAL_KHR
                | vk::Result::ERROR_OUT_OF_DATE_KHR
                | vk::Result::ERROR_SURFACE_LOST_KHR
        );
    }
}

fn append<T: Copy>(key: &mut Vec<u8>, value: &T) {
    let bytes = (value as *const T).cast::<u8>();
    key.extend(unsafe { std::slice::from_raw_parts(bytes, std::mem::size_of::<T>()) });
}

unsafe fn append_names(key: &mut Vec<u8>, names: *const *const c_char, count: u32) {
    let mut sorted: Vec<&[u8]> = (0..count as usize)
        .map(|index| CStr::from_ptr(*names.add(index)).to_bytes_with_nul())
        .collect();
    sorted.sort_unstable();
    append(key, &count);
    key.extend(sorted.concat());
}

/// Where the last field of a known feature list ends. What follows may be
/// uninitialized.
fn end_of_features(kind: vk::StructureType) -> Option<usize> {
    macro_rules! ends {
        ($($kind:ident $list:ident $last:ident),* $(,)?) => {
            match kind {
                $(vk::StructureType::$kind => Some(offset_of!(vk::$list, $last) + 4),)*
                vk::StructureType::PHYSICAL_DEVICE_FEATURES_2 => {
                    let start = offset_of!(vk::PhysicalDeviceFeatures2, features);
                    Some(start + std::mem::size_of::<vk::PhysicalDeviceFeatures>())
                }
                _ => None,
            }
        };
    }
    ends!(
        PHYSICAL_DEVICE_VULKAN_1_1_FEATURES PhysicalDeviceVulkan11Features shader_draw_parameters,
        PHYSICAL_DEVICE_VULKAN_1_2_FEATURES PhysicalDeviceVulkan12Features subgroup_broadcast_dynamic_id,
        PHYSICAL_DEVICE_VULKAN_1_3_FEATURES PhysicalDeviceVulkan13Features maintenance4,
        PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES PhysicalDeviceTimelineSemaphoreFeatures timeline_semaphore,
        PHYSICAL_DEVICE_HOST_QUERY_RESET_FEATURES PhysicalDeviceHostQueryResetFeatures host_query_reset,
        PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES PhysicalDeviceSynchronization2Features synchronization2,
        PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES PhysicalDeviceDynamicRenderingFeatures dynamic_rendering,
        PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES PhysicalDeviceDescriptorIndexingFeatures runtime_descriptor_array,
        PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES PhysicalDeviceBufferDeviceAddressFeatures buffer_device_address_multi_device,
        PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES PhysicalDevice16BitStorageFeatures storage_input_output16,
        PHYSICAL_DEVICE_8BIT_STORAGE_FEATURES PhysicalDevice8BitStorageFeatures storage_push_constant8,
        PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES PhysicalDeviceShaderFloat16Int8Features shader_int8,
        PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES PhysicalDeviceSamplerYcbcrConversionFeatures sampler_ycbcr_conversion,
        PHYSICAL_DEVICE_MULTIVIEW_FEATURES PhysicalDeviceMultiviewFeatures multiview_tessellation_shader,
        PHYSICAL_DEVICE_SHADER_DRAW_PARAMETERS_FEATURES PhysicalDeviceShaderDrawParametersFeatures shader_draw_parameters,
    )
}

pub unsafe fn instance_key(info: &vk::InstanceCreateInfo) -> Vec<u8> {
    let mut key = Vec::new();
    append(&mut key, &info.flags);
    let application = info.p_application_info.as_ref();
    append(&mut key, &application.map_or(0, |app| app.api_version));
    append_names(
        &mut key,
        info.pp_enabled_layer_names,
        info.enabled_layer_count,
    );
    append_names(
        &mut key,
        info.pp_enabled_extension_names,
        info.enabled_extension_count,
    );
    key
}

/// Equal for two requests that get interchangeable devices.
pub unsafe fn device_key(
    physical_device: vk::PhysicalDevice,
    info: &vk::DeviceCreateInfo,
) -> Vec<u8> {
    let mut key = Vec::new();
    append(&mut key, &physical_device);
    append(&mut key, &info.flags);
    append_names(
        &mut key,
        info.pp_enabled_extension_names,
        info.enabled_extension_count,
    );
    append(&mut key, &info.queue_create_info_count);
    for index in 0..info.queue_create_info_count as usize {
        let queue = &*info.p_queue_create_infos.add(index);
        append(&mut key, &queue.flags);
        append(&mut key, &queue.queue_family_index);
        append(&mut key, &queue.queue_count);
        for priority in 0..queue.queue_count as usize {
            append(&mut key, &*queue.p_queue_priorities.add(priority));
        }
    }
    if let Some(features) = info.p_enabled_features.as_ref() {
        append(&mut key, features);
    }
    let mut link = info.p_next.cast::<vk::BaseInStructure>();
    while let Some(list) = link.as_ref() {
        append(&mut key, &list.s_type);
        if let Some(end) = end_of_features(list.s_type) {
            let start = std::mem::size_of::<vk::BaseInStructure>();
            let bytes = link.cast::<u8>();
            key.extend(std::slice::from_raw_parts(bytes.add(start), end - start));
        }
        link = list.p_next;
    }
    key
}

pub fn take_instance(key: &[u8]) -> Option<vk::Instance> {
    with(|kept| {
        kept.latest_instance_key = key.to_vec();
        let (instance, _) = kept.instance.take_if(|(_, kept)| kept == key)?;
        Some(instance)
    })
}

/// Instances are never destroyed: NVIDIA's driver crashes if an older one goes
/// after a newer one exists.
pub fn keep_instance(instance: vk::Instance) {
    with(|kept| kept.instance = Some((instance, kept.latest_instance_key.clone())));
}

pub enum KeptDevice {
    Same(vk::Device),
    /// It cannot serve this request and must go.
    Other(vk::Device),
    None,
}

pub fn take_device(key: &[u8]) -> KeptDevice {
    with(|kept| match kept.device.take() {
        Some((device, kept_key)) if kept_key == key => {
            kept.device_keys.insert(device, kept_key);
            KeptDevice::Same(device)
        }
        Some((device, _)) => KeptDevice::Other(device),
        None => KeptDevice::None,
    })
}

pub fn created_device(device: vk::Device, key: Vec<u8>) {
    with(|kept| kept.device_keys.insert(device, key));
}

/// Whether an idle device was kept for the next request.
pub fn keep_device(device: vk::Device) -> bool {
    with(|kept| {
        if kept.device.is_some() {
            return false;
        }
        let Some(key) = kept.device_keys.remove(&device) else {
            return false;
        };
        kept.device = Some((device, key));
        true
    })
}

/// Destroys a device once its swapchains are gone.
pub fn destroy_device_later(
    device: vk::Device,
    destroy_swapchain: Option<vk::PFN_vkDestroySwapchainKHR>,
    destroy: impl FnOnce() + Send + 'static,
) {
    let held = with(|kept| {
        kept.held
            .take_if(|(_, swapchain)| swapchain.device == device)
    });
    if let (Some((handle, _)), Some(destroy)) = (held, destroy_swapchain) {
        destroy_later(device, handle, destroy);
    }
    let earlier = std::mem::take(&mut *lock(&BACKGROUND));
    run_later(move || {
        for thread in earlier {
            let _ = thread.join();
        }
        destroy();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    static ORDER: Mutex<()> = Mutex::new(());

    unsafe extern "system" fn destroy(
        _: vk::Device,
        handle: vk::SwapchainKHR,
        _: *const vk::AllocationCallbacks,
    ) {
        lock(&GONE).push(handle.as_raw());
    }

    static GONE: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    fn asked(width: u32) -> vk::SwapchainCreateInfoKHR<'static> {
        vk::SwapchainCreateInfoKHR::default().image_extent(vk::Extent2D { width, height: 9 })
    }

    #[test]
    fn only_a_healthy_swapchain_of_the_same_shape_goes_on() {
        let _order = lock(&ORDER);
        let device = vk::Device::from_raw(0xA1);
        let handle = vk::SwapchainKHR::from_raw;
        created(device, handle(1), &asked(10));
        // Still has an image that was not shown.
        note_acquired(handle(1), 0, vk::Result::SUCCESS);
        destroyed(device, handle(1), destroy);
        assert_eq!(reuse(device, &asked(10)), None);
        with(|kept| kept.held.as_mut().unwrap().1.acquired = 0);
        assert_eq!(reuse(device, &asked(11)), None);
        assert_eq!(reuse(vk::Device::from_raw(0xA2), &asked(10)), None);
        assert_eq!(reuse(device, &asked(10)), Some(handle(1)));

        // Named as its own predecessor, it outlives the first destroy.
        let again = asked(10).old_swapchain(handle(1));
        assert_eq!(reuse(device, &again), Some(handle(1)));
        assert!(drop_use(handle(1)) && !drop_use(handle(1)));

        note_presented(handle(1), 0, vk::Result::ERROR_OUT_OF_DATE_KHR);
        destroyed(device, handle(1), destroy);
        assert_eq!(replaced(device, vk::SurfaceKHR::null()), None);
        assert!(finish_background());
        assert_eq!(std::mem::take(&mut *lock(&GONE)), [1]);
    }

    #[test]
    fn a_device_is_kept_for_an_equal_request_only() {
        let _order = lock(&ORDER);
        let priorities = [1.0];
        let queue = [vk::DeviceQueueCreateInfo::default().queue_priorities(&priorities)];
        let key = |feature: bool| {
            let mut features =
                vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(feature);
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue)
                .push_next(&mut features);
            unsafe { device_key(vk::PhysicalDevice::null(), &info) }
        };
        let device = vk::Device::from_raw(0xB1);
        assert!(!keep_device(device));
        created_device(device, key(true));
        assert!(keep_device(device));
        assert!(matches!(take_device(&key(true)), KeptDevice::Same(same) if same == device));
        assert!(keep_device(device));
        assert!(matches!(take_device(&key(false)), KeptDevice::Other(_)));
        assert!(matches!(take_device(&key(true)), KeptDevice::None));
    }
}
