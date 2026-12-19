// SPDX-License-Identifier: Apache-2.0

//! Bionic-to-glibc sigaction layout translation.

#![cfg(target_os = "linux")]

use std::ffi::{c_int, c_void};
use std::ptr;

#[repr(C)]
pub struct BionicSigaction {
    pub flags: c_int,
    pub padding: c_int,
    pub callback: *mut c_void,
    pub mask: u64,
    pub restorer: *mut c_void,
}

#[repr(C)]
struct HostSigSet {
    words: [u64; 16],
}

#[repr(C)]
struct HostSigaction {
    callback: *mut c_void,
    mask: HostSigSet,
    flags: c_int,
    padding: c_int,
    restorer: *mut c_void,
}

unsafe extern "C" {
    #[link_name = "sigaction"]
    fn host_sigaction(
        signal: c_int,
        action: *const HostSigaction,
        old_action: *mut HostSigaction,
    ) -> c_int;
    #[link_name = "sigemptyset"]
    fn host_sigemptyset(set: *mut HostSigSet) -> c_int;
    #[link_name = "sigaddset"]
    fn host_sigaddset(set: *mut HostSigSet, signal: c_int) -> c_int;
    #[link_name = "sigismember"]
    fn host_sigismember(set: *const HostSigSet, signal: c_int) -> c_int;
}

unsafe fn guest_mask_to_host(mask: u64, host: *mut HostSigSet) {
    host_sigemptyset(host);
    for signal in 1..=64 {
        if mask & (1_u64 << (signal - 1)) != 0 {
            host_sigaddset(host, signal);
        }
    }
}

unsafe fn host_mask_to_guest(host: *const HostSigSet) -> u64 {
    let mut mask = 0;
    for signal in 1..=64 {
        if host_sigismember(host, signal) == 1 {
            mask |= 1_u64 << (signal - 1);
        }
    }
    mask
}

pub unsafe extern "C" fn bionic_sigaction_ffi(
    signal: c_int,
    action: *const BionicSigaction,
    old_action: *mut BionicSigaction,
) -> c_int {
    let mut host_action: HostSigaction = std::mem::zeroed();
    let mut host_old: HostSigaction = std::mem::zeroed();
    let action_pointer = if action.is_null() {
        ptr::null()
    } else {
        host_action.flags = (*action).flags;
        host_action.callback = (*action).callback;
        guest_mask_to_host((*action).mask, &mut host_action.mask);
        host_action.restorer = (*action).restorer;
        &host_action
    };
    let old_pointer = if old_action.is_null() {
        ptr::null_mut()
    } else {
        &mut host_old
    };
    let result = host_sigaction(signal, action_pointer, old_pointer);
    if result != 0 || old_action.is_null() {
        return result;
    }
    ptr::write_bytes(
        old_action.cast::<u8>(),
        0,
        std::mem::size_of::<BionicSigaction>(),
    );
    (*old_action).flags = host_old.flags;
    (*old_action).callback = host_old.callback;
    (*old_action).mask = host_mask_to_guest(&host_old.mask);
    (*old_action).restorer = host_old.restorer;
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_c_probe() {
        assert_eq!(std::mem::size_of::<BionicSigaction>(), 32);
        assert_eq!(std::mem::size_of::<HostSigSet>(), 128);
        assert_eq!(std::mem::size_of::<HostSigaction>(), 152);
        assert_eq!(std::mem::offset_of!(HostSigaction, mask), 8);
        assert_eq!(std::mem::offset_of!(HostSigaction, flags), 136);
        assert_eq!(std::mem::offset_of!(HostSigaction, restorer), 144);
    }

    #[test]
    fn mask_conversion_round_trips_all_64_signals() {
        unsafe {
            let guest = u64::MAX & !((1_u64 << 31) | (1_u64 << 32));
            let mut host: HostSigSet = std::mem::zeroed();
            guest_mask_to_host(guest, &mut host);
            assert_eq!(host_mask_to_guest(&host), guest);
        }
    }
}
