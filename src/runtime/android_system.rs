// SPDX-License-Identifier: Apache-2.0

//! Android system properties, assertions and stack-check ABI symbols.

#![allow(non_snake_case, non_upper_case_globals)]

#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::{c_char, c_int, CStr, CString};
use std::ptr;
use std::sync::{Mutex, OnceLock};

pub static mut __stack_chk_guard: usize = 0x595e9fbd94fda766;

fn environment_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn property(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    match name.as_ref() {
        "ro.build.version.sdk" => "35".to_string(),
        "ro.build.version.release" => "15".to_string(),
        "ro.product.cpu.abi" | "ro.product.cpu.abilist" | "ro.product.cpu.abilist64" => {
            if cfg!(target_arch = "aarch64") {
                "arm64-v8a".to_string()
            } else {
                "x86_64".to_string()
            }
        }
        "ro.product.cpu.abilist32" => String::new(),
        "ro.product.manufacturer" => environment_or("MOCKTAIL_DEVICE_MANUFACTURER", "Mocktail"),
        "ro.product.model" => environment_or("MOCKTAIL_DEVICE_MODEL", "Mocktail Linux"),
        "ro.product.brand" => environment_or("MOCKTAIL_DEVICE_BRAND", "google"),
        "ro.product.device" => environment_or("MOCKTAIL_DEVICE_CODE", "mocktail"),
        "ro.hardware" => "ranchu".to_string(),
        "debug.hwui.renderer" => "skiagl".to_string(),
        _ => String::new(),
    }
}

pub unsafe extern "sysv64" fn __system_property_get(
    name: *const c_char,
    value: *mut c_char,
) -> c_int {
    if value.is_null() {
        return 0;
    }
    let result = property(name);
    let length = result.len().min(91);
    ptr::write_bytes(value.cast::<u8>(), 0, 92);
    ptr::copy_nonoverlapping(result.as_ptr().cast(), value, length);
    length as c_int
}

fn abort_message() -> &'static Mutex<CString> {
    static MESSAGE: OnceLock<Mutex<CString>> = OnceLock::new();
    MESSAGE.get_or_init(|| Mutex::new(CString::new("").unwrap()))
}

pub unsafe extern "sysv64" fn android_set_abort_message(message: *const c_char) {
    let message = if message.is_null() {
        CString::new("").unwrap()
    } else {
        CStr::from_ptr(message).to_owned()
    };
    *abort_message()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = message;
}

pub unsafe extern "sysv64" fn __assert(
    file: *const c_char,
    line: c_int,
    expression: *const c_char,
) -> ! {
    let file = if file.is_null() {
        "(unknown)".into()
    } else {
        CStr::from_ptr(file).to_string_lossy()
    };
    let expression = if expression.is_null() {
        "(unknown)".into()
    } else {
        CStr::from_ptr(expression).to_string_lossy()
    };
    eprintln!("Bionic assertion failed: {file}:{line}: {expression}");
    libc::abort()
}

pub unsafe extern "sysv64" fn __assert2(
    file: *const c_char,
    line: c_int,
    function: *const c_char,
    expression: *const c_char,
) -> ! {
    let file = if file.is_null() {
        "(unknown)".into()
    } else {
        CStr::from_ptr(file).to_string_lossy()
    };
    let function = if function.is_null() {
        "(unknown)".into()
    } else {
        CStr::from_ptr(function).to_string_lossy()
    };
    let expression = if expression.is_null() {
        "(unknown)".into()
    } else {
        CStr::from_ptr(expression).to_string_lossy()
    };
    crate::logger::error(&format!(
        "Bionic assertion failed: {file}:{line}: {function}: {expression}"
    ));
    libc::abort()
}

pub extern "sysv64" fn __stack_chk_fail_ffi() -> ! {
    crate::logger::error("Roblox's stack is damaged");
    unsafe { libc::abort() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_are_bounded_and_have_nightcap_defaults() {
        unsafe {
            let mut value = [0_u8; 92];
            let length =
                __system_property_get(c"ro.build.version.sdk".as_ptr(), value.as_mut_ptr().cast());
            assert_eq!(length, 2);
            assert_eq!(&value[..3], b"35\0");
            let length = __system_property_get(c"unknown".as_ptr(), value.as_mut_ptr().cast());
            assert_eq!(length, 0);
            assert_eq!(value[0], 0);
        }
    }

    #[test]
    fn abort_message_accepts_null_and_text() {
        unsafe {
            android_set_abort_message(c"failure".as_ptr());
            assert_eq!(abort_message().lock().unwrap().as_bytes(), b"failure");
            android_set_abort_message(ptr::null());
            assert!(abort_message().lock().unwrap().as_bytes().is_empty());
        }
    }
}
