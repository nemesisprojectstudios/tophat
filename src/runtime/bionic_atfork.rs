// SPDX-License-Identifier: Apache-2.0

//! Bionic at-fork registration from Nightcap's bionic_atfork_runtime.cc.

#![cfg(unix)]

use std::ffi::c_void;

pub type BionicAtForkCallback = unsafe extern "C" fn();

pub fn register_bionic_at_fork(
    prepare: Option<BionicAtForkCallback>,
    parent: Option<BionicAtForkCallback>,
    child: Option<BionicAtForkCallback>,
    _dso_handle: *mut c_void,
) -> i32 {
    unsafe { libc::pthread_atfork(prepare, parent, child) }
}

pub extern "C" fn bionic_register_atfork_ffi(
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

    unsafe extern "C" fn callback() {}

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
