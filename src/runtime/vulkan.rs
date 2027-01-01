// SPDX-License-Identifier: Apache-2.0

//! Android's Vulkan loader on top of the host's, ported from Nightcap's
//! bionic_vulkan_loader_adapter.cc and android_vulkan_wsi_adapter.cc.
//!
//! Only calls that differ between Android and Linux are wrapped: extension
//! names, the window surface, and the results and sizes a swapchain reports.
//! Everything else is the driver's own function, so drawing costs nothing extra.

#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ash::vk;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle};

#[cfg(windows)]
use super::vulkan_minimized;
use super::vulkan_slow::{self, Work, SLOW_FRAMES};
use super::{display_size, opengl, vulkan_etc2, vulkan_keep, vulkan_text};
use crate::logger::{info, warn};

#[cfg(unix)]
const LOADER: &CStr = c"libvulkan.so.1";
#[cfg(windows)]
const LOADER: &CStr = c"vulkan-1.dll";
const ANDROID_SURFACE: &CStr = c"VK_KHR_android_surface";
const ANDROID_SURFACE_VERSION: u32 = 6;

#[derive(Clone, Copy)]
pub(super) enum Window {
    #[cfg(unix)]
    Wayland { display: usize, surface: usize },
    #[cfg(unix)]
    Xlib {
        display: usize,
        window: libc::c_ulong,
        visual: libc::c_ulong,
    },
    #[cfg(windows)]
    Win32 { instance: usize, window: usize },
}

impl Window {
    fn extension(self) -> &'static CStr {
        match self {
            #[cfg(unix)]
            Window::Wayland { .. } => c"VK_KHR_wayland_surface",
            #[cfg(unix)]
            Window::Xlib { .. } => c"VK_KHR_xlib_surface",
            #[cfg(windows)]
            Window::Win32 { .. } => c"VK_KHR_win32_surface",
        }
    }
}

const WINDOW_EXTENSIONS: [&CStr; 4] = [
    c"VK_KHR_win32_surface",
    c"VK_KHR_wayland_surface",
    c"VK_KHR_xlib_surface",
    c"VK_KHR_xcb_surface",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pacing {
    Vsync,
    /// `auto` with a limit above the display's rate, which FIFO would undercut.
    #[cfg(windows)]
    AboveDisplay,
    Unthrottled,
}

impl Pacing {
    /// Nightcap's rule: `vsync` decides, and `auto` follows the frame limit.
    pub fn from_config(vsync: Option<&str>, frame_rate_limit: Option<&str>) -> Pacing {
        match vsync {
            Some("on" | "true" | "1") => Pacing::Vsync,
            Some("off" | "false" | "0") => Pacing::Unthrottled,
            _ if frame_rate_limit == Some("unlimited") => Pacing::Unthrottled,
            #[cfg(windows)]
            _ if super::performance::exceeds_display(frame_rate_limit) => Pacing::AboveDisplay,
            _ => Pacing::Vsync,
        }
    }

    /// The best mode the driver has. MAILBOX shows the newest frame at each
    /// refresh, where FIFO would make a late frame wait for another one.
    fn choose(self, supported: &[vk::PresentModeKHR]) -> Option<vk::PresentModeKHR> {
        use vk::PresentModeKHR as Mode;
        let preferred = match self {
            Pacing::Vsync => [Mode::MAILBOX, Mode::FIFO_RELAXED, Mode::FIFO],
            #[cfg(windows)]
            Pacing::AboveDisplay => [Mode::MAILBOX, Mode::IMMEDIATE, Mode::FIFO],
            Pacing::Unthrottled => [Mode::IMMEDIATE, Mode::MAILBOX, Mode::FIFO],
        };
        preferred.into_iter().find(|mode| supported.contains(mode))
    }

    /// Enough images that neither the GPU nor the display waits for the other.
    fn image_count(self, requested: u32, capabilities: &vk::SurfaceCapabilitiesKHR) -> u32 {
        let wanted = match self {
            Pacing::Vsync => 4,
            #[cfg(windows)]
            Pacing::AboveDisplay => 4,
            Pacing::Unthrottled => 5,
        };
        let count = requested.max(wanted).max(capabilities.min_image_count + 2);
        match capabilities.max_image_count {
            0 => count,
            maximum => count.min(maximum),
        }
    }
}

/// Roblox's way to a function of the driver or of an adapter.
#[cfg(windows)]
use super::vulkan_abi::for_guest;
#[cfg(unix)]
fn for_guest(_name: &CStr, function: usize) -> usize {
    function
}

pub(super) type HostFunction = unsafe extern "system" fn();

struct Host {
    library: usize,
    get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
}

struct Target {
    window: Window,
    pacing: Pacing,
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);
// Roblox renders with one instance at a time. The loader's instance-level
// functions work for every device of it, so no per-device lookup is needed.
pub(super) static INSTANCE: AtomicUsize = AtomicUsize::new(0);
pub(super) static PHYSICAL_DEVICE: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
// Holding this while a placeholder is drawn keeps it from landing on a surface
// that already belongs to Vulkan, which Wayland treats as a fatal error.
static SURFACE_OWNED: Mutex<bool> = Mutex::new(false);

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn host() -> Option<&'static Host> {
    static HOST: OnceLock<Option<Host>> = OnceLock::new();
    HOST.get_or_init(|| unsafe {
        let library = libc::dlopen(LOADER.as_ptr(), libc::RTLD_NOW);
        if library.is_null() {
            return None;
        }
        let address = libc::dlsym(library, c"vkGetInstanceProcAddr".as_ptr());
        if address.is_null() {
            return None;
        }
        Some(Host {
            library: library as usize,
            get_instance_proc_addr: std::mem::transmute::<*mut c_void, vk::PFN_vkGetInstanceProcAddr>(
                address,
            ),
        })
    })
    .as_ref()
}

pub(super) unsafe fn host_function(instance: vk::Instance, name: &CStr) -> Option<usize> {
    let function = (host()?.get_instance_proc_addr)(instance, name.as_ptr())?;
    Some(function as usize)
}

/// Looks up a host function once per call site type. `$type` must be the
/// Vulkan prototype of `$name`.
macro_rules! host_call {
    ($instance:expr, $name:literal, $type:ty) => {
        host_function($instance, $name).map(|address| std::mem::transmute::<usize, $type>(address))
    };
}

/// Caches a hot function per process; Roblox calls these every frame.
macro_rules! cached_host_call {
    ($name:literal, $type:ty) => {{
        static ADDRESS: AtomicUsize = AtomicUsize::new(0);
        static FOR_INSTANCE: AtomicUsize = AtomicUsize::new(0);
        let current = INSTANCE.load(Ordering::Acquire);
        let mut address = ADDRESS.load(Ordering::Acquire);
        if address == 0 || FOR_INSTANCE.load(Ordering::Acquire) != current {
            address = host_function(instance(), $name).unwrap_or(0);
            ADDRESS.store(address, Ordering::Release);
            FOR_INSTANCE.store(current, Ordering::Release);
        }
        (address != 0).then(|| std::mem::transmute::<usize, $type>(address))
    }};
}
pub(super) use cached_host_call;

pub(super) fn instance() -> vk::Instance {
    vk::Handle::from_raw(INSTANCE.load(Ordering::Acquire) as u64)
}

/// Chooses the window Roblox renders to, and OpenGL if the player wants it or
/// there is no Vulkan. Fails when neither can be used.
pub fn attach(
    window: &winit::window::Window,
    pacing: Pacing,
    wants_opengl: bool,
) -> Result<(), String> {
    if wants_opengl {
        info("OpenGL is chosen in the settings, so Vulkan is hidden from Roblox");
        opengl::activate()?;
    } else if host().is_none() {
        warn(&format!(
            "Cannot load {}; install your graphics card's driver for better speed",
            LOADER.to_string_lossy()
        ));
        opengl::activate()?;
    }
    let display = window
        .display_handle()
        .map_err(|error| format!("the display is unavailable: {error}"))?;
    let handle = window
        .window_handle()
        .map_err(|error| format!("the window is unavailable: {error}"))?;
    let window = match (display.as_raw(), handle.as_raw()) {
        #[cfg(unix)]
        (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) => Window::Wayland {
            display: display.display.as_ptr() as usize,
            surface: window.surface.as_ptr() as usize,
        },
        #[cfg(unix)]
        (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(window)) => Window::Xlib {
            display: display
                .display
                .map_or(0, |display| display.as_ptr() as usize),
            window: window.window as _,
            visual: window.visual_id as _,
        },
        #[cfg(windows)]
        (RawDisplayHandle::Windows(_), RawWindowHandle::Win32(window)) => Window::Win32 {
            instance: window.hinstance.map_or(0, isize::from) as usize,
            window: isize::from(window.hwnd) as usize,
        },
        _ => return Err("Roblox cannot draw on this display system".to_string()),
    };
    #[cfg(windows)]
    {
        let Window::Win32 { window, .. } = window;
        vulkan_minimized::prepare(window);
    }
    *lock(&TARGET) = Some(Target { window, pacing });
    Ok(())
}

pub fn is_available() -> bool {
    !opengl::is_active() && host().is_some() && lock(&TARGET).is_some()
}

/// The window Roblox renders to, and how frames are paced.
pub(super) fn target() -> Option<(Window, Pacing)> {
    lock(&TARGET)
        .as_ref()
        .map(|target| (target.window, target.pacing))
}

/// Ends the placeholder, because Roblox draws from now on.
pub(super) fn own_surface() {
    *lock(&SURFACE_OWNED) = true;
}

/// Runs `draw` unless Roblox already renders to the window.
pub fn draw_placeholder(draw: impl FnOnce()) -> bool {
    let owned = lock(&SURFACE_OWNED);
    if !*owned {
        draw();
    }
    !*owned
}

/// How long frames took, in steps of a quarter millisecond.
struct FrameTimes {
    last: Mutex<Option<Instant>>,
    counts: [AtomicU32; 400],
    /// The latest ones in microseconds, written at `timed` modulo its length.
    recent: [AtomicU32; 8192],
    timed: AtomicU64,
}

static FRAME_TIMES: FrameTimes = FrameTimes::new();

impl FrameTimes {
    const fn new() -> FrameTimes {
        FrameTimes {
            last: Mutex::new(None),
            counts: [const { AtomicU32::new(0) }; 400],
            recent: [const { AtomicU32::new(0) }; 8192],
            timed: AtomicU64::new(0),
        }
    }

    fn note(&self, now: Instant) -> Option<u32> {
        if let Some(last) = lock(&self.last).replace(now) {
            let micros = now.duration_since(last).as_micros() as u32;
            let step = micros as usize / 250;
            self.counts[step.min(self.counts.len() - 1)].fetch_add(1, Ordering::Relaxed);
            let timed = self.timed.load(Ordering::Relaxed);
            self.recent[timed as usize % self.recent.len()].store(micros, Ordering::Relaxed);
            self.timed.store(timed + 1, Ordering::Release);
            return Some(micros);
        }
        None
    }

    fn latest(&self, first: u64, history: Duration) -> Vec<u32> {
        let timed = self.timed.load(Ordering::Acquire);
        let first = first.max(timed.saturating_sub(self.recent.len() as u64));
        let mut spent = Duration::ZERO;
        (first..timed)
            .rev()
            .map(|at| self.recent[at as usize % self.recent.len()].load(Ordering::Relaxed))
            .take_while(|micros| {
                spent += Duration::from_micros(u64::from(*micros));
                spent <= history
            })
            .collect()
    }

    /// The milliseconds that one in a hundred frames exceeded, since the last
    /// call.
    fn take_slowest(&self) -> Option<f64> {
        *lock(&self.last) = None;
        let counts = self
            .counts
            .each_ref()
            .map(|count| count.swap(0, Ordering::Relaxed));
        let total: u32 = counts.iter().sum();
        let mut slower = 0;
        let step = (0..counts.len()).rev().find(|step| {
            slower += counts[*step];
            slower * 100 >= total
        })?;
        (total > 0).then_some(step as f64 / 4.0)
    }
}

pub fn take_slowest_frame() -> Option<f64> {
    FRAME_TIMES.take_slowest()
}

/// What the slow frames since the last call were spent on.
pub fn take_slow_frames() -> Option<String> {
    SLOW_FRAMES.take()
}

/// How many frame times were taken so far.
pub fn frames_timed() -> u64 {
    FRAME_TIMES.timed.load(Ordering::Acquire)
}

/// Frame times in microseconds, newest first: those after the `first` one that
/// were taken during the last `history`.
pub fn recent_frames(first: u64, history: Duration) -> Vec<u32> {
    FRAME_TIMES.latest(first, history)
}

/// Counts and times a frame that Roblox showed.
pub(super) fn note_frame(is_shown: bool) {
    if let Some(micros) = FRAME_TIMES.note(Instant::now()) {
        SLOW_FRAMES.frame(u64::from(micros));
    }
    if is_shown && FRAMES.fetch_add(1, Ordering::Relaxed) == 0 {
        crate::startup::reached(crate::startup::Step::FirstFrame);
    }
}

/// Frames presented so far.
pub fn frame_count() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// Copies a list the way Vulkan's two-call enumeration expects.
pub(super) unsafe fn write_list<T: Copy>(
    values: &[T],
    count: *mut u32,
    output: *mut T,
) -> vk::Result {
    if output.is_null() {
        *count = values.len() as u32;
        return vk::Result::SUCCESS;
    }
    let copied = values.len().min(*count as usize);
    std::ptr::copy_nonoverlapping(values.as_ptr(), output, copied);
    *count = copied as u32;
    if copied < values.len() {
        vk::Result::INCOMPLETE
    } else {
        vk::Result::SUCCESS
    }
}

pub(super) unsafe fn read_list<T: Clone + Default>(
    mut call: impl FnMut(*mut u32, *mut T) -> vk::Result,
) -> Result<Vec<T>, vk::Result> {
    let mut count = 0;
    call(&mut count, std::ptr::null_mut()).result()?;
    let mut values = vec![T::default(); count as usize];
    match call(&mut count, values.as_mut_ptr()) {
        vk::Result::SUCCESS | vk::Result::INCOMPLETE => {
            values.truncate(count as usize);
            Ok(values)
        }
        error => Err(error),
    }
}

/// Replaces the desktop window extensions with Android's.
fn android_extensions(host: Vec<vk::ExtensionProperties>) -> Vec<vk::ExtensionProperties> {
    let mut visible: Vec<_> = host
        .into_iter()
        .filter(|extension| {
            extension
                .extension_name_as_c_str()
                .is_ok_and(|name| !WINDOW_EXTENSIONS.contains(&name) && name != ANDROID_SURFACE)
        })
        .collect();
    let mut android = vk::ExtensionProperties {
        spec_version: ANDROID_SURFACE_VERSION,
        ..Default::default()
    };
    for (target, byte) in android
        .extension_name
        .iter_mut()
        .zip(ANDROID_SURFACE.to_bytes())
    {
        *target = *byte as c_char;
    }
    visible.push(android);
    visible
}

unsafe extern "system" fn enumerate_instance_extensions(
    layer: *const c_char,
    count: *mut u32,
    output: *mut vk::ExtensionProperties,
) -> vk::Result {
    let Some(enumerate) = host_call!(
        vk::Instance::null(),
        c"vkEnumerateInstanceExtensionProperties",
        vk::PFN_vkEnumerateInstanceExtensionProperties
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    if !layer.is_null() {
        return enumerate(layer, count, output);
    }
    match read_list(|count, output| enumerate(layer, count, output)) {
        Ok(extensions) => write_list(&android_extensions(extensions), count, output),
        Err(error) => error,
    }
}

unsafe extern "system" fn create_instance(
    create_info: *const vk::InstanceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Instance,
) -> vk::Result {
    let window = lock(&TARGET).as_ref().map(|target| target.window);
    let (Some(window), Some(create)) = (
        window,
        host_call!(
            vk::Instance::null(),
            c"vkCreateInstance",
            vk::PFN_vkCreateInstance
        ),
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let mut create_info = *create_info;
    let names: Vec<*const c_char> = if create_info.enabled_extension_count == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(
            create_info.pp_enabled_extension_names,
            create_info.enabled_extension_count as usize,
        )
        .iter()
        .map(|name| {
            if CStr::from_ptr(*name) == ANDROID_SURFACE {
                window.extension().as_ptr()
            } else {
                *name
            }
        })
        .collect()
    };
    create_info.pp_enabled_extension_names = names.as_ptr();
    if let Some(kept) = vulkan_keep::take_instance(&vulkan_keep::instance_key(&create_info)) {
        *output = kept;
        return vk::Result::SUCCESS;
    }
    let result = create(&create_info, allocator, output);
    if result == vk::Result::SUCCESS {
        INSTANCE.store(vk::Handle::as_raw(*output) as usize, Ordering::Release);
        #[cfg(unix)]
        // NVIDIA's driver crashes if it is unloaded while its threads exit.
        libc::dlopen(
            c"libGLX_nvidia.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_NOLOAD | libc::RTLD_NODELETE,
        );
    } else {
        warn(&format!("Vulkan instance creation failed: {result:?}"));
    }
    result
}

unsafe extern "system" fn create_device(
    physical_device: vk::PhysicalDevice,
    create_info: *const vk::DeviceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::Device,
) -> vk::Result {
    let Some(create) = host_call!(instance(), c"vkCreateDevice", vk::PFN_vkCreateDevice) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let key = vulkan_keep::device_key(physical_device, &*create_info);
    match vulkan_keep::take_device(&key) {
        vulkan_keep::KeptDevice::Same(device) => {
            info("Vulkan device: going on with the last one");
            *output = device;
            return vk::Result::SUCCESS;
        }
        vulkan_keep::KeptDevice::Other(device) => vulkan_etc2::destroy_device_later(device),
        vulkan_keep::KeptDevice::None => {}
    }
    let emulate = vulkan_etc2::needs_emulation(physical_device);
    let result = if emulate {
        vulkan_etc2::with_host_features(physical_device, &*create_info, |create_info| {
            create(physical_device, create_info, allocator, output)
        })
    } else {
        create(physical_device, create_info, allocator, output)
    };
    PHYSICAL_DEVICE.store(
        vk::Handle::as_raw(physical_device) as usize,
        Ordering::Release,
    );
    if let Some(describe) = host_call!(
        instance(),
        c"vkGetPhysicalDeviceProperties",
        vk::PFN_vkGetPhysicalDeviceProperties
    ) {
        let mut properties = vk::PhysicalDeviceProperties::default();
        describe(physical_device, &mut properties);
        info(&format!(
            "Vulkan device: {} (Vulkan {}.{}, ETC2 textures: {}), result {result:?}",
            properties
                .device_name_as_c_str()
                .unwrap_or_default()
                .to_string_lossy(),
            vk::api_version_major(properties.api_version),
            vk::api_version_minor(properties.api_version),
            !emulate,
        ));
    }
    if result == vk::Result::SUCCESS {
        vulkan_keep::created_device(*output, key);
    }
    if emulate && result == vk::Result::SUCCESS {
        vulkan_etc2::attach(physical_device, *output);
    }
    result
}

unsafe extern "system" fn create_android_surface(
    instance: vk::Instance,
    _create_info: *const c_void,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::SurfaceKHR,
) -> vk::Result {
    let Some((window, _)) = target() else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    own_surface();
    if let Some(kept) = vulkan_keep::surface(instance) {
        *output = kept;
        return vk::Result::SUCCESS;
    }
    let result = match window {
        #[cfg(unix)]
        Window::Wayland { display, surface } => host_call!(
            instance,
            c"vkCreateWaylandSurfaceKHR",
            vk::PFN_vkCreateWaylandSurfaceKHR
        )
        .map(|create| {
            let create_info = vk::WaylandSurfaceCreateInfoKHR {
                display: display as *mut _,
                surface: surface as *mut _,
                ..Default::default()
            };
            create(instance, &create_info, allocator, output)
        }),
        #[cfg(unix)]
        Window::Xlib {
            display, window, ..
        } => host_call!(
            instance,
            c"vkCreateXlibSurfaceKHR",
            vk::PFN_vkCreateXlibSurfaceKHR
        )
        .map(|create| {
            let create_info = vk::XlibSurfaceCreateInfoKHR {
                dpy: display as *mut _,
                window: window as _,
                ..Default::default()
            };
            create(instance, &create_info, allocator, output)
        }),
        #[cfg(windows)]
        Window::Win32 {
            instance: module,
            window,
        } => host_call!(
            instance,
            c"vkCreateWin32SurfaceKHR",
            vk::PFN_vkCreateWin32SurfaceKHR
        )
        .map(|create| {
            let create_info = vk::Win32SurfaceCreateInfoKHR {
                hinstance: module as _,
                hwnd: window as _,
                ..Default::default()
            };
            create(instance, &create_info, allocator, output)
        }),
    }
    .unwrap_or(vk::Result::ERROR_EXTENSION_NOT_PRESENT);
    info(&format!("Vulkan surface: {result:?}"));
    if result == vk::Result::SUCCESS && allocator.is_null() {
        vulkan_keep::keep_surface(instance, *output);
    }
    result
}

unsafe extern "system" fn destroy_surface(
    instance: vk::Instance,
    surface: vk::SurfaceKHR,
    allocator: *const vk::AllocationCallbacks,
) {
    if vulkan_keep::keeps_surface(surface) {
        return;
    }
    if let Some(destroy) = host_call!(
        instance,
        c"vkDestroySurfaceKHR",
        vk::PFN_vkDestroySurfaceKHR
    ) {
        destroy(instance, surface, allocator);
    }
}

unsafe extern "system" fn destroy_instance(
    instance: vk::Instance,
    _allocator: *const vk::AllocationCallbacks,
) {
    if instance != vk::Instance::null() {
        vulkan_keep::keep_instance(instance);
    }
}

/// Wayland leaves the size to the client; Android always reports one.
fn with_window_extent(
    mut capabilities: vk::SurfaceCapabilitiesKHR,
    window: display_size::DisplaySize,
) -> vk::SurfaceCapabilitiesKHR {
    if capabilities.current_extent.width == u32::MAX {
        let (minimum, maximum) = (capabilities.min_image_extent, capabilities.max_image_extent);
        capabilities.current_extent = vk::Extent2D {
            width: (window.width as u32).clamp(minimum.width, maximum.width),
            height: (window.height as u32).clamp(minimum.height, maximum.height),
        };
    }
    capabilities
}

unsafe fn surface_capabilities(
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
) -> Result<vk::SurfaceCapabilitiesKHR, vk::Result> {
    let query = host_call!(
        instance(),
        c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        vk::PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR
    )
    .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
    #[cfg(windows)]
    let surface = vulkan_minimized::current(physical_device, surface);
    let mut capabilities = vk::SurfaceCapabilitiesKHR::default();
    query(physical_device, surface, &mut capabilities).result()?;
    #[cfg(windows)]
    vulkan_minimized::correct(&mut capabilities, display_size::window_size());
    Ok(with_window_extent(
        capabilities,
        display_size::window_size(),
    ))
}

unsafe extern "system" fn get_surface_capabilities(
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
    output: *mut vk::SurfaceCapabilitiesKHR,
) -> vk::Result {
    match surface_capabilities(physical_device, surface) {
        Ok(capabilities) => {
            *output = capabilities;
            vk::Result::SUCCESS
        }
        Err(error) => error,
    }
}

unsafe extern "system" fn get_surface_capabilities2(
    physical_device: vk::PhysicalDevice,
    surface_info: *const vk::PhysicalDeviceSurfaceInfo2KHR,
    output: *mut vk::SurfaceCapabilities2KHR,
) -> vk::Result {
    let Some(query) = host_call!(
        instance(),
        c"vkGetPhysicalDeviceSurfaceCapabilities2KHR",
        vk::PFN_vkGetPhysicalDeviceSurfaceCapabilities2KHR
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    #[cfg(windows)]
    let surface_info = &{
        let mut info = *surface_info;
        info.surface = vulkan_minimized::current(physical_device, info.surface);
        info
    };
    let result = query(physical_device, surface_info, output);
    if result == vk::Result::SUCCESS {
        #[cfg(windows)]
        vulkan_minimized::correct(
            &mut (*output).surface_capabilities,
            display_size::window_size(),
        );
        (*output).surface_capabilities =
            with_window_extent((*output).surface_capabilities, display_size::window_size());
    }
    result
}

unsafe fn supported_modes(
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
) -> Result<Vec<vk::PresentModeKHR>, vk::Result> {
    let query = host_call!(
        instance(),
        c"vkGetPhysicalDeviceSurfacePresentModesKHR",
        vk::PFN_vkGetPhysicalDeviceSurfacePresentModesKHR
    )
    .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
    read_list(|count, output| query(physical_device, surface, count, output))
}

fn pacing() -> Pacing {
    lock(&TARGET)
        .as_ref()
        .map_or(Pacing::Vsync, |target| target.pacing)
}

unsafe extern "system" fn get_surface_present_modes(
    physical_device: vk::PhysicalDevice,
    surface: vk::SurfaceKHR,
    count: *mut u32,
    output: *mut vk::PresentModeKHR,
) -> vk::Result {
    match supported_modes(physical_device, surface) {
        Ok(modes) => match pacing().choose(&modes) {
            Some(mode) => write_list(&[mode], count, output),
            None => write_list(&modes, count, output),
        },
        Err(error) => error,
    }
}

unsafe extern "system" fn create_swapchain(
    device: vk::Device,
    create_info: *const vk::SwapchainCreateInfoKHR,
    allocator: *const vk::AllocationCallbacks,
    output: *mut vk::SwapchainKHR,
) -> vk::Result {
    let Some(create) = host_call!(
        instance(),
        c"vkCreateSwapchainKHR",
        vk::PFN_vkCreateSwapchainKHR
    ) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let requested = &*create_info;
    let physical_device: vk::PhysicalDevice =
        vk::Handle::from_raw(PHYSICAL_DEVICE.load(Ordering::Acquire) as u64);
    #[cfg(windows)]
    let requested = &{
        let mut request = *requested;
        request.surface = vulkan_minimized::current(physical_device, request.surface);
        if !vulkan_minimized::can_replace(request.old_swapchain, request.surface) {
            vulkan_keep::retire(request.old_swapchain);
            request.old_swapchain = vk::SwapchainKHR::null();
        }
        request
    };
    let mut chosen = *requested;
    // Typed text is drawn onto the finished image.
    chosen.image_usage |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
    let pacing = pacing();
    if let Ok(capabilities) = surface_capabilities(physical_device, requested.surface) {
        chosen.min_image_count = pacing.image_count(requested.min_image_count, &capabilities);
    }
    if let Some(mode) = supported_modes(physical_device, requested.surface)
        .ok()
        .and_then(|modes| pacing.choose(&modes))
    {
        chosen.present_mode = mode;
    }
    if let Some(kept) = vulkan_keep::reuse(device, &chosen) {
        *output = kept;
        #[cfg(windows)]
        vulkan_minimized::created(kept, chosen.surface, chosen.image_extent);
        vulkan_text::set_swapchain(physical_device, device, kept, &chosen);
        return vk::Result::SUCCESS;
    }
    if chosen.old_swapchain == vk::SwapchainKHR::null() {
        chosen.old_swapchain = vulkan_keep::replaced(device, chosen.surface).unwrap_or_default();
    }
    let mut result = create(device, &chosen, allocator, output);
    if result == vk::Result::ERROR_NATIVE_WINDOW_IN_USE_KHR && vulkan_keep::finish_background() {
        chosen.old_swapchain = vk::SwapchainKHR::null();
        result = create(device, &chosen, allocator, output);
    }
    if result != vk::Result::SUCCESS {
        warn(&format!(
            "Swapchain with {:?} failed: {result:?}; retrying as Roblox asked",
            chosen.present_mode
        ));
        chosen = *requested;
        // The failed attempt already retired it.
        chosen.old_swapchain = vk::SwapchainKHR::null();
        result = create(device, &chosen, allocator, output);
    }
    info(&format!(
        "Swapchain: {}x{}, {:?}, {:?}, {} images, {result:?}",
        chosen.image_extent.width,
        chosen.image_extent.height,
        chosen.image_format,
        chosen.present_mode,
        chosen.min_image_count
    ));
    if let Some(destroy) =
        cached_host_call!(c"vkDestroySwapchainKHR", vk::PFN_vkDestroySwapchainKHR)
    {
        vulkan_keep::finish_replacing(destroy);
    }
    if result == vk::Result::SUCCESS {
        #[cfg(windows)]
        vulkan_minimized::created(*output, chosen.surface, chosen.image_extent);
        vulkan_keep::created(device, *output, &chosen);
        vulkan_text::set_swapchain(physical_device, device, *output, &chosen);
    }
    result
}

/// Roblox treats a suboptimal swapchain as fatal, but its images still work.
fn usable(result: vk::Result) -> vk::Result {
    if result == vk::Result::SUBOPTIMAL_KHR {
        vk::Result::SUCCESS
    } else {
        result
    }
}

unsafe extern "system" fn acquire_next_image(
    device: vk::Device,
    swapchain: vk::SwapchainKHR,
    timeout: u64,
    semaphore: vk::Semaphore,
    fence: vk::Fence,
    index: *mut u32,
) -> vk::Result {
    match cached_host_call!(c"vkAcquireNextImageKHR", vk::PFN_vkAcquireNextImageKHR) {
        Some(acquire) => {
            let acquire = |timeout| acquire(device, swapchain, timeout, semaphore, fence, index);
            let result = SLOW_FRAMES.time(Work::Showing, || {
                #[cfg(windows)]
                return vulkan_minimized::acquire(swapchain, timeout, acquire);
                #[cfg(unix)]
                acquire(timeout)
            });
            vulkan_keep::note_acquired(swapchain, *index, result);
            usable(result)
        }
        None => vk::Result::ERROR_INITIALIZATION_FAILED,
    }
}

unsafe extern "system" fn acquire_next_image2(
    device: vk::Device,
    acquire_info: *const vk::AcquireNextImageInfoKHR,
    index: *mut u32,
) -> vk::Result {
    match cached_host_call!(c"vkAcquireNextImage2KHR", vk::PFN_vkAcquireNextImage2KHR) {
        Some(acquire) => {
            let result = SLOW_FRAMES.time(Work::Showing, || {
                #[cfg(windows)]
                {
                    let mut info = *acquire_info;
                    vulkan_minimized::acquire(info.swapchain, info.timeout, |timeout| {
                        info.timeout = timeout;
                        acquire(device, &info, index)
                    })
                }
                #[cfg(unix)]
                acquire(device, acquire_info, index)
            });
            vulkan_keep::note_acquired((*acquire_info).swapchain, *index, result);
            usable(result)
        }
        None => vk::Result::ERROR_INITIALIZATION_FAILED,
    }
}

unsafe extern "system" fn queue_present(
    queue: vk::Queue,
    present_info: *const vk::PresentInfoKHR,
) -> vk::Result {
    let Some(present) = cached_host_call!(c"vkQueuePresentKHR", vk::PFN_vkQueuePresentKHR) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let drawn = SLOW_FRAMES.time(Work::Overlay, || vulkan_text::draw(queue, &*present_info));
    let mut with_text = *present_info;
    if let Some(finished) = &drawn {
        with_text.wait_semaphore_count = 1;
        with_text.p_wait_semaphores = finished;
    }
    let result = SLOW_FRAMES.time(Work::Showing, || present(queue, &with_text));
    #[cfg(windows)]
    vulkan_minimized::note(result);
    for index in 0..(*present_info).swapchain_count as usize {
        let swapchain = *(*present_info).p_swapchains.add(index);
        let image = *(*present_info).p_image_indices.add(index);
        vulkan_keep::note_presented(swapchain, image, result);
    }
    let result = usable(result);
    note_frame(result == vk::Result::SUCCESS);
    if !(*present_info).p_results.is_null() {
        for index in 0..(*present_info).swapchain_count as usize {
            let result = (*present_info).p_results.add(index);
            *result = usable(*result);
        }
    }
    result
}

unsafe extern "system" fn get_instance_proc_addr(
    instance: vk::Instance,
    name: *const c_char,
) -> Option<HostFunction> {
    let name = CStr::from_ptr(name);
    let address = match name.to_bytes() {
        b"vkGetInstanceProcAddr" => Some(get_instance_proc_addr as *const () as usize),
        b"vkCreateInstance" => Some(create_instance as *const () as usize),
        b"vkEnumerateInstanceExtensionProperties" => {
            Some(enumerate_instance_extensions as *const () as usize)
        }
        _ if instance == vk::Instance::null() => host_function(instance, name),
        b"vkCreateAndroidSurfaceKHR" => Some(create_android_surface as *const () as usize),
        _ => host_function(instance, name).map(|host| instance_adapter(name).unwrap_or(host)),
    };
    address.map(|address| std::mem::transmute::<usize, HostFunction>(for_guest(name, address)))
}

fn instance_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkDestroyInstance" => destroy_instance as *const (),
        b"vkDestroySurfaceKHR" => destroy_surface as *const (),
        b"vkGetDeviceProcAddr" => get_device_proc_addr as *const (),
        b"vkCreateDevice" => create_device as *const (),
        b"vkGetPhysicalDeviceSurfaceCapabilitiesKHR" => get_surface_capabilities as *const (),
        b"vkGetPhysicalDeviceSurfaceCapabilities2KHR" => get_surface_capabilities2 as *const (),
        b"vkGetPhysicalDeviceSurfacePresentModesKHR" => get_surface_present_modes as *const (),
        _ => {
            return device_adapter(name)
                .or_else(|| vulkan_etc2::instance_adapter(name))
                .or_else(|| vulkan_etc2::device_adapter(name))
        }
    };
    Some(function as usize)
}

fn device_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkCreateSwapchainKHR" => create_swapchain as *const (),
        b"vkAcquireNextImageKHR" => acquire_next_image as *const (),
        b"vkAcquireNextImage2KHR" => acquire_next_image2 as *const (),
        b"vkQueuePresentKHR" => queue_present as *const (),
        _ => {
            return vulkan_text::device_adapter(name).or_else(|| vulkan_slow::device_adapter(name))
        }
    };
    Some(function as usize)
}

unsafe extern "system" fn get_device_proc_addr(
    device: vk::Device,
    name: *const c_char,
) -> Option<HostFunction> {
    let get = cached_host_call!(c"vkGetDeviceProcAddr", vk::PFN_vkGetDeviceProcAddr)?;
    let host = get(device, name)?;
    let name = CStr::from_ptr(name);
    let function = match device_adapter(name) {
        Some(adapter) => adapter,
        None => vulkan_etc2::active_device_adapter(name).unwrap_or(host) as usize,
    };
    Some(std::mem::transmute::<usize, HostFunction>(for_guest(
        name, function,
    )))
}

/// A symbol of Android's libvulkan.so, for `dlsym`.
pub fn exported_symbol(name: &str) -> Option<usize> {
    let name = std::ffi::CString::new(name).ok()?;
    let global = match name.to_bytes() {
        b"vkGetInstanceProcAddr" => get_instance_proc_addr as *const () as usize,
        b"vkCreateInstance" => create_instance as *const () as usize,
        b"vkEnumerateInstanceExtensionProperties" => {
            enumerate_instance_extensions as *const () as usize
        }
        b"vkCreateAndroidSurfaceKHR" => create_android_surface as *const () as usize,
        _ => 0,
    };
    if global != 0 {
        return Some(for_guest(&name, global));
    }
    let function = instance_adapter(&name).or_else(|| {
        let address = unsafe { libc::dlsym(host()?.library as *mut c_void, name.as_ptr()) };
        (!address.is_null()).then_some(address as usize)
    });
    function.map(|function| for_guest(&name, function))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slowest_hundredth_is_reported_once() {
        let times = FrameTimes::new();
        assert_eq!(times.take_slowest(), None);
        let mut now = Instant::now();
        times.note(now);
        for frame in 0..200 {
            now += std::time::Duration::from_millis(if frame % 50 == 0 { 30 } else { 4 });
            times.note(now);
        }
        assert_eq!(times.latest(0, Duration::from_millis(10)), [4_000, 4_000]);
        assert_eq!(times.latest(199, Duration::from_secs(1)), [4_000]);
        assert_eq!(times.latest(0, Duration::from_secs(9)).len(), 200);
        assert_eq!(times.take_slowest(), Some(30.0));
        assert_eq!(times.take_slowest(), None);
    }

    fn extension(name: &CStr) -> vk::ExtensionProperties {
        let mut extension = vk::ExtensionProperties::default();
        for (target, byte) in extension.extension_name.iter_mut().zip(name.to_bytes()) {
            *target = *byte as c_char;
        }
        extension
    }

    #[test]
    fn roblox_sees_android_surfaces_instead_of_desktop_ones() {
        let visible = android_extensions(
            [
                c"VK_KHR_surface",
                c"VK_KHR_wayland_surface",
                c"VK_KHR_xcb_surface",
                c"VK_KHR_xlib_surface",
                c"VK_EXT_debug_utils",
            ]
            .map(extension)
            .to_vec(),
        );
        let names: Vec<_> = visible
            .iter()
            .map(|extension| extension.extension_name_as_c_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [c"VK_KHR_surface", c"VK_EXT_debug_utils", ANDROID_SURFACE]
        );
    }

    #[test]
    fn lists_follow_the_two_call_protocol() {
        unsafe {
            let mut count = 0;
            assert_eq!(
                write_list(&[1, 2, 3], &mut count, std::ptr::null_mut()),
                vk::Result::SUCCESS
            );
            assert_eq!(count, 3);
            let mut output = [0; 3];
            count = 2;
            assert_eq!(
                write_list(&[1, 2, 3], &mut count, output.as_mut_ptr()),
                vk::Result::INCOMPLETE
            );
            assert_eq!((count, output), (2, [1, 2, 0]));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_limit_above_the_display_only_tears_without_mailbox() {
        use vk::PresentModeKHR as Mode;
        let choose = |modes: &[Mode]| Pacing::AboveDisplay.choose(modes);
        let all = [Mode::FIFO, Mode::IMMEDIATE, Mode::MAILBOX];
        assert_eq!(choose(&all), Some(Mode::MAILBOX));
        assert_eq!(choose(&all[..2]), Some(Mode::IMMEDIATE));
        assert_eq!(choose(&all[..1]), Some(Mode::FIFO));
        let above = Some("1000000");
        assert_eq!(Pacing::from_config(Some("on"), above), Pacing::Vsync);
        assert_eq!(Pacing::from_config(Some("off"), above), Pacing::Unthrottled);
    }

    #[test]
    fn pacing_follows_the_config_and_the_driver() {
        use vk::PresentModeKHR as Mode;
        assert_eq!(Pacing::from_config(Some("auto"), None), Pacing::Vsync);
        assert_eq!(
            Pacing::from_config(Some("auto"), Some("unlimited")),
            Pacing::Unthrottled
        );
        assert_eq!(
            Pacing::from_config(Some("on"), Some("unlimited")),
            Pacing::Vsync
        );
        assert_eq!(Pacing::from_config(Some("off"), None), Pacing::Unthrottled);
        let all = [Mode::FIFO, Mode::MAILBOX, Mode::IMMEDIATE];
        assert_eq!(Pacing::Vsync.choose(&all), Some(Mode::MAILBOX));
        assert_eq!(Pacing::Unthrottled.choose(&all), Some(Mode::IMMEDIATE));
        assert_eq!(Pacing::Vsync.choose(&[Mode::FIFO]), Some(Mode::FIFO));

        let mut capabilities = vk::SurfaceCapabilitiesKHR {
            min_image_count: 3,
            ..Default::default()
        };
        assert_eq!(Pacing::Vsync.image_count(2, &capabilities), 5);
        capabilities.max_image_count = 4;
        assert_eq!(Pacing::Unthrottled.image_count(2, &capabilities), 4);
    }

    #[test]
    fn only_an_undefined_extent_is_replaced_by_the_window() {
        let window = display_size::DisplaySize {
            width: 1280,
            height: 720,
        };
        let mut capabilities = vk::SurfaceCapabilitiesKHR {
            current_extent: vk::Extent2D {
                width: u32::MAX,
                height: u32::MAX,
            },
            min_image_extent: vk::Extent2D {
                width: 1,
                height: 1,
            },
            max_image_extent: vk::Extent2D {
                width: 1000,
                height: 1000,
            },
            ..Default::default()
        };
        let extent = with_window_extent(capabilities, window).current_extent;
        assert_eq!((extent.width, extent.height), (1000, 720));
        capabilities.current_extent = vk::Extent2D {
            width: 640,
            height: 480,
        };
        let extent = with_window_extent(capabilities, window).current_extent;
        assert_eq!((extent.width, extent.height), (640, 480));
    }

    #[test]
    fn suboptimal_images_stay_usable() {
        assert_eq!(usable(vk::Result::SUBOPTIMAL_KHR), vk::Result::SUCCESS);
        assert_eq!(
            usable(vk::Result::ERROR_OUT_OF_DATE_KHR),
            vk::Result::ERROR_OUT_OF_DATE_KHR
        );
    }
}
