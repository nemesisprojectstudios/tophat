// SPDX-License-Identifier: Apache-2.0

//! Minimal host errno access for C ABI adapters.

#[cfg(windows)]
use super::winlibc as libc;

pub fn set(error: i32) {
    unsafe { *libc::__errno_location() = error };
}

pub fn last() -> i32 {
    unsafe { *libc::__errno_location() }
}

pub extern "sysv64" fn bionic_errno_ffi() -> *mut i32 {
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
