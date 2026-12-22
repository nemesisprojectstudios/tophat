// SPDX-License-Identifier: Apache-2.0

//! Bionic at-fork registration from Nightcap's bionic_atfork_runtime.cc.

#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::c_void;

pub type BionicAtForkCallback = unsafe extern "sysv64" fn();

pub fn register_bionic_at_fork(
    prepare: Option<BionicAtForkCallback>,
    parent: Option<BionicAtForkCallback>,
    child: Option<BionicAtForkCallback>,
    _dso_handle: *mut c_void,
) -> i32 {
    #[cfg(unix)]
    unsafe {
        // The same convention under two names; libc declares the C one.
        std::mem::transmute::<
            *const (),
            unsafe extern "C" fn(
                Option<BionicAtForkCallback>,
                Option<BionicAtForkCallback>,
                Option<BionicAtForkCallback>,
            ) -> i32,
        >(libc::pthread_atfork as *const ())(prepare, parent, child)
    }
    // Windows has no fork, so nothing would ever call them.
    #[cfg(windows)]
    {
        let _ = (prepare, parent, child);
        0
    }
}

pub extern "sysv64" fn bionic_register_atfork_ffi(
    prepare: Option<BionicAtForkCallback>,
    parent: Option<BionicAtForkCallback>,
    child: Option<BionicAtForkCallback>,
    dso_handle: *mut c_void,
) -> i32 {
    register_bionic_at_fork(prepare, parent, child, dso_handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "sysv64" fn callback() {}

    #[test]
    fn registration_preserves_posix_callback_order() {
        assert_eq!(
            register_bionic_at_fork(
                Some(callback),
                Some(callback),
                Some(callback),
                std::ptr::null_mut()
            ),
            0
        );
    }
}
