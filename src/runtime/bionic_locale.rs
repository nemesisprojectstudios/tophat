// SPDX-License-Identifier: Apache-2.0

//! Bionic C-locale formatting, conversion and locale-object adapters.

use super::bionic_stdio::ScopedBionicCLocale;
use super::errno;
use super::guest_abi::VaList;
use crate::guest_variadic;
use std::ffi::{c_char, c_int, CStr};
use std::ptr;
use std::sync::OnceLock;

unsafe extern "sysv64" {
    #[link_name = "vsnprintf"]
    fn host_vsnprintf(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        arguments: VaList,
    ) -> c_int;
    #[link_name = "vprintf"]
    fn host_vprintf(format: *const c_char, arguments: VaList) -> c_int;
    #[link_name = "vsscanf"]
    fn host_vsscanf(input: *const c_char, format: *const c_char, arguments: VaList) -> c_int;
    #[link_name = "vasprintf"]
    fn host_vasprintf(result: *mut *mut c_char, format: *const c_char, arguments: VaList) -> c_int;
    #[link_name = "strtod"]
    fn host_strtod(text: *const c_char, end: *mut *mut c_char) -> f64;
    #[link_name = "strtof"]
    fn host_strtof(text: *const c_char, end: *mut *mut c_char) -> f32;
    #[link_name = "strftime"]
    fn host_strftime(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        time: *const libc::tm,
    ) -> usize;
    #[link_name = "localeconv"]
    fn host_localeconv() -> *mut libc::lconv;
    #[link_name = "newlocale"]
    fn host_newlocale(mask: c_int, name: *const c_char, base: libc::locale_t) -> libc::locale_t;
}

pub unsafe extern "sysv64" fn bionic_vsnprintf_ffi(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let _locale = ScopedBionicCLocale::new();
    host_vsnprintf(buffer, size, format, arguments)
}

guest_variadic!(pub fn bionic_snprintf_ffi(*mut c_char, usize, *const c_char) -> c_int, "24", "rcx", bionic_vsnprintf_ffi);

unsafe extern "sysv64" fn bionic_vprintf_ffi(format: *const c_char, arguments: VaList) -> c_int {
    let _locale = ScopedBionicCLocale::new();
    host_vprintf(format, arguments)
}

guest_variadic!(pub fn bionic_printf_ffi(*const c_char) -> c_int, "8", "rsi", bionic_vprintf_ffi);

pub unsafe extern "sysv64" fn bionic_vsscanf_ffi(
    input: *const c_char,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let _locale = ScopedBionicCLocale::new();
    host_vsscanf(input, format, arguments)
}

guest_variadic!(pub fn bionic_sscanf_ffi(*const c_char, *const c_char) -> c_int, "16", "rdx", bionic_vsscanf_ffi);

pub unsafe extern "sysv64" fn bionic_vasprintf_ffi(
    result: *mut *mut c_char,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let _locale = ScopedBionicCLocale::new();
    host_vasprintf(result, format, arguments)
}

pub unsafe extern "sysv64" fn bionic_strtod_ffi(text: *const c_char, end: *mut *mut c_char) -> f64 {
    let _locale = ScopedBionicCLocale::new();
    host_strtod(text, end)
}

pub unsafe extern "sysv64" fn bionic_strtof_ffi(text: *const c_char, end: *mut *mut c_char) -> f32 {
    let _locale = ScopedBionicCLocale::new();
    host_strtof(text, end)
}

pub unsafe extern "sysv64" fn bionic_atof_ffi(text: *const c_char) -> f64 {
    let _locale = ScopedBionicCLocale::new();
    host_strtod(text, ptr::null_mut())
}

pub unsafe extern "sysv64" fn bionic_strftime_ffi(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    time: *const libc::tm,
) -> usize {
    let _locale = ScopedBionicCLocale::new();
    host_strftime(buffer, size, format, time)
}

pub unsafe extern "sysv64" fn bionic_strftime_l_ffi(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    time: *const libc::tm,
    _locale: libc::locale_t,
) -> usize {
    bionic_strftime_ffi(buffer, size, format, time)
}

pub unsafe extern "sysv64" fn bionic_localeconv_ffi() -> *mut libc::lconv {
    static CONVERSION: OnceLock<usize> = OnceLock::new();
    let address = CONVERSION.get_or_init(|| {
        let _locale = ScopedBionicCLocale::new();
        let source = host_localeconv();
        if source.is_null() {
            return 0;
        }
        Box::into_raw(Box::new(ptr::read(source))) as usize
    });
    *address as *mut libc::lconv
}

pub unsafe extern "sysv64" fn bionic_newlocale_ffi(
    category_mask: c_int,
    name: *const c_char,
    _base: libc::locale_t,
) -> libc::locale_t {
    const BIONIC_LC_ALL_MASK: c_int = 0x1fbf;
    if category_mask & !BIONIC_LC_ALL_MASK != 0 || name.is_null() {
        errno::set(libc::EINVAL);
        return ptr::null_mut();
    }
    let requested = CStr::from_ptr(name).to_string_lossy();
    let utf8 = requested.is_empty() || requested.contains("UTF-8");
    if !requested.is_empty()
        && requested != "C"
        && requested != "POSIX"
        && requested != "C.UTF-8"
        && requested != "en_US.UTF-8"
    {
        errno::set(libc::ENOENT);
        return ptr::null_mut();
    }
    if utf8 {
        let saved = errno::last();
        let locale = host_newlocale(libc::LC_ALL_MASK, c"C.UTF-8".as_ptr(), ptr::null_mut());
        if !locale.is_null() {
            return locale;
        }
        errno::set(saved);
    }
    host_newlocale(libc::LC_ALL_MASK, c"C".as_ptr(), ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_and_scanning_use_c_locale() {
        unsafe {
            let mut buffer = [0_u8; 32];
            type Print = unsafe extern "sysv64" fn(*mut c_char, usize, *const c_char, ...) -> c_int;
            let print: Print = std::mem::transmute(bionic_snprintf_ffi as *const ());
            let written = print(
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                c"%.1f".as_ptr(),
                0.5_f64,
            );
            assert_eq!(written, 3);
            assert_eq!(&buffer[..3], b"0.5");
            let mut value = 0_i32;
            type Scan = unsafe extern "sysv64" fn(*const c_char, *const c_char, ...) -> c_int;
            let scan: Scan = std::mem::transmute(bionic_sscanf_ffi as *const ());
            let scanned = scan(c"42".as_ptr(), c"%d".as_ptr(), &mut value);
            assert_eq!(scanned, 1);
            assert_eq!(value, 42);
        }
    }

    #[test]
    fn locale_names_are_restricted_and_conversion_is_stable() {
        unsafe {
            assert!(bionic_newlocale_ffi(!0x1fbf, c"C".as_ptr(), ptr::null_mut()).is_null());
            assert_eq!(errno::last(), libc::EINVAL);
            let locale = bionic_newlocale_ffi(0x1fbf, c"C.UTF-8".as_ptr(), ptr::null_mut());
            assert!(!locale.is_null());
            assert!(
                bionic_newlocale_ffi(0x1fbf, c"unsupported".as_ptr(), ptr::null_mut()).is_null()
            );
            assert_eq!(errno::last(), libc::ENOENT);
            let conversion = bionic_localeconv_ffi();
            assert!(!conversion.is_null());
            assert_eq!(CStr::from_ptr((*conversion).decimal_point).to_bytes(), b".");
        }
    }
}
