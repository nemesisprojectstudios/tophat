// SPDX-License-Identifier: Apache-2.0

//! Gives Roblox something to draw to while its window is minimized.
//!
//! Windows says that a minimized window has no size and refuses pictures for
//! it, which Android never does, and Roblox ends itself over that. Meanwhile it
//! draws to a window that is never shown, so a game goes on.
//!
//! Roblox replaces an outdated swapchain only if the size is another one. So the
//! stand-in is a line lower than the window, and it also helps out when a driver
//! calls a swapchain outdated although the size is still the same.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use ash::vk;
use vk::Handle;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClientRect, IsIconic, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::display_size::DisplaySize;
use super::vulkan::{host_function, lock};
use super::vulkan_keep;
use crate::logger::{info, warn};

static WINDOW: AtomicUsize = AtomicUsize::new(0);
static STAND_IN: AtomicUsize = AtomicUsize::new(0);
/// The stand-in's surface, and the instance it belongs to.
static SURFACE: Mutex<Option<(vk::Instance, vk::SurfaceKHR)>> = Mutex::new(None);
/// Roblox's swapchain, if it is one for the stand-in.
static SWAPCHAIN: AtomicU64 = AtomicU64::new(0);
/// How often in a row the driver called a swapchain for the window outdated.
static REFUSALS: AtomicU32 = AtomicU32::new(0);
/// Sends Roblox to the stand-in and back, for a new swapchain of the same size.
static NEEDS_DETOUR: AtomicBool = AtomicBool::new(false);

/// Creates the stand-in. Only for the main thread, because windows belong to
/// the thread that made them and need its attention.
pub fn prepare(window: usize) {
    WINDOW.store(window, Ordering::Release);
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let stand_in = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1280,
            720,
            null_mut(),
            null_mut(),
            null_mut(),
            std::ptr::null(),
        )
    };
    if stand_in.is_null() {
        warn("Roblox may stop when its window is minimized: there is no stand-in window");
    }
    STAND_IN.store(stand_in as usize, Ordering::Release);
}

/// Follows the size of the window. Only for the main thread.
pub fn resize(size: DisplaySize) {
    let stand_in = STAND_IN.load(Ordering::Acquire);
    if stand_in != 0 {
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER;
        let (width, height) = (size.width, (size.height - 1).max(1));
        unsafe { SetWindowPos(stand_in as _, null_mut(), 0, 0, width, height, flags) };
    }
}

fn is_minimized() -> bool {
    let window = WINDOW.load(Ordering::Acquire) as _;
    let mut area = unsafe { std::mem::zeroed() };
    unsafe {
        IsIconic(window) != 0
            || (GetClientRect(window, &mut area) != 0 && (area.right <= 0 || area.bottom <= 0))
    }
}

unsafe fn stand_in(instance: vk::Instance) -> Option<vk::SurfaceKHR> {
    let mut surface = lock(&SURFACE);
    if let Some((owner, surface)) = *surface {
        if owner == instance {
            return Some(surface);
        }
    }
    let window = STAND_IN.load(Ordering::Acquire);
    if window == 0 {
        return None;
    }
    let create = host_function(instance, c"vkCreateWin32SurfaceKHR")?;
    let create: vk::PFN_vkCreateWin32SurfaceKHR = std::mem::transmute(create);
    let create_info = vk::Win32SurfaceCreateInfoKHR {
        hwnd: window as _,
        ..Default::default()
    };
    let mut created = vk::SurfaceKHR::null();
    let result = create(instance, &create_info, std::ptr::null(), &mut created);
    if result != vk::Result::SUCCESS {
        warn(&format!("There is no stand-in surface: {result:?}"));
        return None;
    }
    *surface = Some((instance, created));
    Some(created)
}

/// The surface to use in place of the window's own `surface` right now.
///
/// # Safety
/// `surface` belongs to `instance`.
pub unsafe fn current(instance: vk::Instance, surface: vk::SurfaceKHR) -> vk::SurfaceKHR {
    if is_minimized() || NEEDS_DETOUR.load(Ordering::Relaxed) {
        stand_in(instance).unwrap_or(surface)
    } else {
        surface
    }
}

fn is_stand_in(surface: vk::SurfaceKHR) -> bool {
    lock(&SURFACE).is_some_and(|(_, stand_in)| stand_in == surface)
}

/// Whether a swapchain for `surface` can take over from `old`, which has to be
/// one for the same window.
pub fn can_replace(old: vk::SwapchainKHR, surface: vk::SurfaceKHR) -> bool {
    let was_stand_in = !old.is_null() && SWAPCHAIN.load(Ordering::Acquire) == old.as_raw();
    was_stand_in == is_stand_in(surface)
}

/// Call for every new swapchain.
pub fn created(swapchain: vk::SwapchainKHR, surface: vk::SurfaceKHR) {
    let is_stand_in = is_stand_in(surface);
    let value = if is_stand_in { swapchain.as_raw() } else { 0 };
    let was_stand_in = SWAPCHAIN.swap(value, Ordering::AcqRel) != 0;
    REFUSALS.store(0, Ordering::Relaxed);
    if NEEDS_DETOUR.swap(false, Ordering::Relaxed) {
        info("The driver wanted a new swapchain of the same size");
        return;
    }
    if is_stand_in != was_stand_in {
        info(if is_stand_in {
            "Roblox draws out of sight"
        } else {
            "Roblox draws to the window again"
        });
    }
}

/// Whether Roblox draws to the window although it is minimized, or still draws
/// out of sight although it is back.
fn is_outdated(swapchain: vk::SwapchainKHR) -> bool {
    let is_out_of_sight = SWAPCHAIN.load(Ordering::Acquire) == swapchain.as_raw();
    let can_switch = is_out_of_sight || STAND_IN.load(Ordering::Acquire) != 0;
    can_switch && is_out_of_sight != is_minimized()
}

/// Call with what the driver said about showing a picture.
pub fn note(result: vk::Result) {
    const TOO_MANY: u32 = 4;
    if result != vk::Result::ERROR_OUT_OF_DATE_KHR {
        REFUSALS.store(0, Ordering::Relaxed);
    } else if REFUSALS.fetch_add(1, Ordering::Relaxed) + 1 == TOO_MANY {
        NEEDS_DETOUR.store(true, Ordering::Relaxed);
    }
}

/// Runs `acquire` with a timeout in nanoseconds. Some drivers never have a
/// picture for a window that nobody sees, so this waits in short steps and says
/// that the swapchain is outdated once the window was minimized or came back.
pub fn acquire(
    swapchain: vk::SwapchainKHR,
    timeout: u64,
    mut acquire: impl FnMut(u64) -> vk::Result,
) -> vk::Result {
    const STEP: u64 = 50_000_000;
    let mut left = timeout;
    loop {
        if is_outdated(swapchain) {
            vulkan_keep::retire(swapchain);
            return vk::Result::ERROR_OUT_OF_DATE_KHR;
        }
        let result = acquire(left.min(STEP));
        if result != vk::Result::TIMEOUT || left <= STEP {
            if result == vk::Result::ERROR_OUT_OF_DATE_KHR {
                note(result);
            }
            return result;
        }
        if left != u64::MAX {
            left -= STEP;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driver_that_keeps_refusing_causes_one_detour() {
        let refused = vk::Result::ERROR_OUT_OF_DATE_KHR;
        for result in [refused, refused, refused, vk::Result::SUCCESS, refused] {
            note(result);
        }
        assert!(!NEEDS_DETOUR.load(Ordering::Relaxed));
        for _ in 0..3 {
            note(refused);
        }
        assert!(NEEDS_DETOUR.load(Ordering::Relaxed));
        created(vk::SwapchainKHR::from_raw(1), vk::SurfaceKHR::from_raw(2));
        assert!(!NEEDS_DETOUR.load(Ordering::Relaxed));
        assert_eq!(REFUSALS.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn waiting_for_a_picture_goes_in_steps() {
        let swapchain = vk::SwapchainKHR::from_raw(1);
        let mut waited = Vec::new();
        let result = acquire(swapchain, 120_000_000, |timeout| {
            waited.push(timeout / 1_000_000);
            vk::Result::TIMEOUT
        });
        assert_eq!(result, vk::Result::TIMEOUT);
        assert_eq!(waited, [50, 50, 20]);
        let mut left = 100;
        let result = acquire(swapchain, u64::MAX, |_| {
            left -= 1;
            if left == 0 {
                vk::Result::SUCCESS
            } else {
                vk::Result::TIMEOUT
            }
        });
        assert_eq!(result, vk::Result::SUCCESS);
    }
}
