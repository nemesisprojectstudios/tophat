// SPDX-License-Identifier: Apache-2.0

//! Minimal headless Android NDK compatibility shims.
//!
//! The looper preserves per-thread identity and poll result conventions. FD
//! registration is explicitly unsupported until the runtime event bridge is
//! ported; it never silently substitutes host Android libraries.

#![allow(non_snake_case)]

use super::guest_abi::VaList;
#[cfg(windows)]
use super::winlibc as libc;
use crate::guest_variadic;
use std::cell::RefCell;
use std::ffi::{c_char, c_void};

use super::{display_size, errno};

pub const ALOOPER_POLL_WAKE: i32 = -1;
pub const ALOOPER_POLL_CALLBACK: i32 = -2;
pub const ALOOPER_POLL_TIMEOUT: i32 = -3;
pub const ALOOPER_POLL_ERROR: i32 = -4;

struct Looper {
    references: usize,
    options: i32,
}

thread_local! {
    static THREAD_LOOPER: RefCell<Option<Box<Looper>>> = const { RefCell::new(None) };
}

fn existing_looper() -> *mut Looper {
    THREAD_LOOPER.with(|slot| {
        slot.borrow()
            .as_deref()
            .map(|looper| looper as *const Looper as *mut Looper)
            .unwrap_or(std::ptr::null_mut())
    })
}

fn prepare_looper(options: i32) -> *mut Looper {
    THREAD_LOOPER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(Box::new(Looper {
                references: 1,
                options,
            }));
        }
        slot.as_deref_mut()
            .map(|looper| looper as *mut Looper)
            .unwrap_or(std::ptr::null_mut())
    })
}

pub extern "sysv64" fn ALooper_forThread() -> *mut c_void {
    existing_looper().cast()
}

pub extern "sysv64" fn ALooper_prepare(options: i32) -> *mut c_void {
    prepare_looper(options).cast()
}

pub unsafe extern "sysv64" fn ALooper_acquire(looper: *mut c_void) {
    if !looper.is_null() {
        (*looper.cast::<Looper>()).references += 1;
    }
}

pub unsafe extern "sysv64" fn ALooper_release(looper: *mut c_void) {
    if let Some(looper) = looper.cast::<Looper>().as_mut() {
        looper.references = looper.references.saturating_sub(1);
    }
}

pub extern "sysv64" fn ALooper_addFd(
    _looper: *mut c_void,
    _fd: i32,
    _ident: i32,
    _events: i32,
    _callback: Option<unsafe extern "sysv64" fn(i32, i32, *mut c_void) -> i32>,
    _data: *mut c_void,
) -> i32 {
    errno::set(libc::ENOSYS);
    -1
}

pub extern "sysv64" fn ALooper_removeFd(_looper: *mut c_void, _fd: i32) -> i32 {
    errno::set(libc::ENOSYS);
    -1
}

pub extern "sysv64" fn ALooper_pollOnce(
    _timeout_ms: i32,
    out_fd: *mut i32,
    out_events: *mut i32,
    out_data: *mut *mut c_void,
) -> i32 {
    if !out_fd.is_null() {
        unsafe { *out_fd = 0 };
    }
    if !out_events.is_null() {
        unsafe { *out_events = 0 };
    }
    if !out_data.is_null() {
        unsafe { *out_data = std::ptr::null_mut() };
    }
    if existing_looper().is_null() {
        ALOOPER_POLL_ERROR
    } else {
        ALOOPER_POLL_TIMEOUT
    }
}

pub extern "sysv64" fn ALooper_pollAll(
    timeout_ms: i32,
    out_fd: *mut i32,
    out_events: *mut i32,
    out_data: *mut *mut c_void,
) -> i32 {
    ALooper_pollOnce(timeout_ms, out_fd, out_events, out_data)
}

pub extern "sysv64" fn ALooper_wake(_looper: *mut c_void) {}

pub extern "sysv64" fn ALooper_isPolling(_looper: *mut c_void) -> u8 {
    0
}

static FALLBACK_NATIVE_WINDOW: u8 = 0;

pub extern "sysv64" fn ANativeWindow_acquire(_window: *mut c_void) {}

pub extern "sysv64" fn ANativeWindow_release(_window: *mut c_void) {}

pub extern "sysv64" fn ANativeWindow_fromSurface(
    _env: *mut c_void,
    surface: *mut c_void,
) -> *mut c_void {
    if surface.is_null() {
        (&FALLBACK_NATIVE_WINDOW as *const u8).cast_mut().cast()
    } else {
        surface
    }
}

pub extern "sysv64" fn ANativeWindow_getWidth(_window: *mut c_void) -> i32 {
    display_size::window_size().width
}

pub extern "sysv64" fn ANativeWindow_getHeight(_window: *mut c_void) -> i32 {
    display_size::window_size().height
}

pub extern "sysv64" fn AHardwareBuffer_acquire(_buffer: *mut c_void) {}

pub extern "sysv64" fn AHardwareBuffer_release(_buffer: *mut c_void) {}

struct Configuration;

static LANGUAGE: &[u8] = b"en\0";
static COUNTRY: &[u8] = b"US\0";
pub extern "sysv64" fn AConfiguration_new() -> *mut c_void {
    Box::into_raw(Box::new(Configuration)).cast()
}

pub unsafe extern "sysv64" fn AConfiguration_delete(configuration: *mut c_void) {
    if !configuration.is_null() {
        drop(Box::from_raw(configuration.cast::<Configuration>()));
    }
}

pub extern "sysv64" fn AConfiguration_fromAssetManager(_manager: *mut c_void) -> *mut c_void {
    AConfiguration_new()
}

pub extern "sysv64" fn AConfiguration_getCountry(_configuration: *const c_void) -> *const c_char {
    COUNTRY.as_ptr().cast()
}

pub extern "sysv64" fn AConfiguration_getLanguage(_configuration: *const c_void) -> *const c_char {
    LANGUAGE.as_ptr().cast()
}

pub extern "sysv64" fn AConfiguration_getNavHidden(_configuration: *const c_void) -> i32 {
    0
}

pub extern "sysv64" fn AConfiguration_getScreenHeightDp(_configuration: *const c_void) -> i32 {
    display_size::window_size().height
}

pub extern "sysv64" fn AConfiguration_getScreenWidthDp(_configuration: *const c_void) -> i32 {
    display_size::window_size().width
}

pub unsafe extern "sysv64" fn AConfiguration_getScreenSize(
    _configuration: *const c_void,
    width: *mut i32,
    height: *mut i32,
) {
    let size = display_size::window_size();
    if !width.is_null() {
        *width = size.width;
    }
    if !height.is_null() {
        *height = size.height;
    }
}

// The headless logger ignores variadic arguments on the supported C ABIs.
pub unsafe extern "sysv64" fn __android_log_assert(
    _condition: *const c_char,
    _tag: *const c_char,
    _format: *const c_char,
) {
    libc::abort()
}

unsafe extern "sysv64" fn log_vprint(
    _priority: i32,
    _tag: *const c_char,
    format: *const c_char,
    arguments: VaList,
) -> i32 {
    if format.is_null() {
        return 0;
    }
    let mut line = [0 as c_char; 2048];
    #[cfg(unix)]
    use super::bionic_locale::bionic_vsnprintf_ffi as vsnprintf;
    #[cfg(windows)]
    use super::winlibc::vsnprintf;
    vsnprintf(line.as_mut_ptr(), line.len(), format, arguments);
    observe_log(line.as_ptr());
    0
}

guest_variadic!(
    /// Roblox writes most of its log this way. Longer lines are cut off.
    pub fn __android_log_print(i32, *const c_char, *const c_char) -> i32, "24", "rcx", log_vprint
);

/// Roblox's log can name accounts and servers, so it is only shown on request,
/// and never saved.
unsafe fn observe_log(text: *const c_char) {
    static SHOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if text.is_null() {
        return;
    }
    let text = std::ffi::CStr::from_ptr(text).to_string_lossy();
    {
        super::fullscreen::observe_log(&text);
        super::server_info::observe_log(&text);
        super::games::observe_log(&text);
    }
    if *SHOWN.get_or_init(|| std::env::var_os("TOPHAT_ROBLOX_LOG").is_some()) {
        eprintln!("[roblox] {text}");
    }
}

pub unsafe extern "sysv64" fn __android_log_write(
    _priority: i32,
    _tag: *const c_char,
    text: *const c_char,
) -> i32 {
    observe_log(text);
    0
}

pub unsafe extern "sysv64" fn __android_log_buf_write(
    _buffer: i32,
    _priority: i32,
    _tag: *const c_char,
    text: *const c_char,
) -> i32 {
    observe_log(text);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    #[test]
    fn looper_identity_poll_and_unsupported_fd_are_explicit() {
        let looper = ALooper_prepare(7);
        assert!(!looper.is_null());
        assert_eq!(ALooper_forThread(), looper);
        unsafe {
            ALooper_acquire(looper);
            ALooper_release(looper);
        }
        let mut fd = 99;
        let mut events = 99;
        let mut data = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            ALooper_pollOnce(0, &mut fd, &mut events, &mut data),
            ALOOPER_POLL_TIMEOUT
        );
        assert_eq!((fd, events, data), (0, 0, std::ptr::null_mut()));
        assert_eq!(
            ALooper_addFd(looper, 1, 1, 1, None, std::ptr::null_mut()),
            -1
        );
        assert_eq!(errno::last(), libc::ENOSYS);
        assert_eq!(ALooper_removeFd(looper, 1), -1);
        assert_eq!(ALooper_isPolling(looper), 0);
    }

    #[test]
    fn native_window_identity_and_headless_dimensions_are_stable() {
        let surface = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            ANativeWindow_fromSurface(std::ptr::null_mut(), surface),
            surface
        );
        assert!(!ANativeWindow_fromSurface(std::ptr::null_mut(), std::ptr::null_mut()).is_null());
        assert_eq!(
            ANativeWindow_getWidth(surface),
            display_size::window_size().width
        );
        assert_eq!(
            ANativeWindow_getHeight(surface),
            display_size::window_size().height
        );
        ANativeWindow_acquire(surface);
        ANativeWindow_release(surface);
        AHardwareBuffer_acquire(surface);
        AHardwareBuffer_release(surface);
    }

    #[test]
    fn configuration_and_asset_failures_are_explicit() {
        let configuration = AConfiguration_new();
        assert!(!configuration.is_null());
        assert_eq!(
            unsafe { CStr::from_ptr(AConfiguration_getLanguage(configuration)) }.to_bytes(),
            b"en"
        );
        assert_eq!(
            unsafe { CStr::from_ptr(AConfiguration_getCountry(configuration)) }.to_bytes(),
            b"US"
        );
        let mut width = 1;
        let mut height = 1;
        unsafe { AConfiguration_getScreenSize(configuration, &mut width, &mut height) };
        let size = display_size::window_size();
        assert_eq!((width, height), (size.width, size.height));
        unsafe { AConfiguration_delete(configuration) };

        assert_eq!(
            unsafe { __android_log_print(0, c"tag".as_ptr(), c"message".as_ptr()) },
            0
        );
        assert_eq!(
            unsafe { __android_log_write(0, c"tag".as_ptr(), c"message".as_ptr()) },
            0
        );
        assert_eq!(
            unsafe { __android_log_buf_write(0, 0, c"tag".as_ptr(), c"message".as_ptr()) },
            0
        );
    }
}
