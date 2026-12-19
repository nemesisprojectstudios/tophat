// SPDX-License-Identifier: Apache-2.0

//! Minimal host errno access for C ABI adapters.

#![cfg(unix)]

pub fn set(error: i32) {
    #[cfg(target_os = "linux")]
    unsafe {
        *libc::__errno_location() = error;
    }
    #[cfg(target_os = "macos")]
    unsafe {
        *libc::__error() = error;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = error;
}

pub fn last() -> i32 {
    #[cfg(target_os = "linux")]
    {
        unsafe { *libc::__errno_location() }
    }
    #[cfg(target_os = "macos")]
    {
        unsafe { *libc::__error() }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

#[cfg(target_os = "linux")]
pub extern "C" fn bionic_errno_ffi() -> *mut i32 {
    unsafe { libc::__errno_location() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_reads_host_errno() {
        set(libc::EINVAL);
        assert_eq!(last(), libc::EINVAL);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bionic_errno_uses_the_host_thread_location() {
        unsafe {
            let location = bionic_errno_ffi();
            assert!(!location.is_null());
            *location = libc::ERANGE;
            assert_eq!(last(), libc::ERANGE);
        }
    }
}
