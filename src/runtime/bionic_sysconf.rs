// SPDX-License-Identifier: Apache-2.0

//! Bionic sysconf name translation from Nightcap's bionic_sysconf.cc.
//!
//! Android and glibc assign different values to these names. The C ABI
//! wrapper can map InvalidName to EINVAL and Host(errno) to the host error.

#[cfg(windows)]
use super::winlibc as libc;
use super::errno;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysconfError {
    InvalidName,
    Host(i32),
}

const ARG_MAX: i32 = 0x0000;
const CHILD_MAX: i32 = 0x0005;
const CLOCK_TICKS: i32 = 0x0006;
const OPEN_MAX: i32 = 0x000b;
const IOV_MAX: i32 = 0x0026;
const PAGE_SIZE: i32 = 0x0027;
const PAGE_SIZE_ALIAS: i32 = 0x0028;
const PROCESSORS_CONFIGURED: i32 = 0x0060;
const PROCESSORS_ONLINE: i32 = 0x0061;
const PHYSICAL_PAGES: i32 = 0x0062;
const AVAILABLE_PHYSICAL_PAGES: i32 = 0x0063;

fn host_sysconf(name: i32) -> Result<i64, SysconfError> {
    let value = unsafe { libc::sysconf(name) };
    if value == -1 {
        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EINVAL);
        return Err(SysconfError::Host(errno));
    }
    Ok(value as i64)
}

pub fn bionic_sysconf(name: i32) -> Result<i64, SysconfError> {
    match name {
        ARG_MAX => host_sysconf(libc::_SC_ARG_MAX),
        CHILD_MAX => host_sysconf(libc::_SC_CHILD_MAX),
        CLOCK_TICKS => Ok(100),
        OPEN_MAX => host_sysconf(libc::_SC_OPEN_MAX),
        IOV_MAX => host_sysconf(libc::_SC_IOV_MAX),
        PAGE_SIZE | PAGE_SIZE_ALIAS => host_sysconf(libc::_SC_PAGESIZE),
        PROCESSORS_CONFIGURED => host_sysconf(libc::_SC_NPROCESSORS_CONF),
        PROCESSORS_ONLINE => host_sysconf(libc::_SC_NPROCESSORS_ONLN),
        PHYSICAL_PAGES => host_sysconf(libc::_SC_PHYS_PAGES),
        AVAILABLE_PHYSICAL_PAGES => host_sysconf(libc::_SC_AVPHYS_PAGES),
        _ => Err(SysconfError::InvalidName),
    }
}

pub extern "sysv64" fn bionic_sysconf_ffi(name: i32) -> libc::c_long {
    match bionic_sysconf(name) {
        Ok(value) => value as libc::c_long,
        Err(SysconfError::InvalidName) => {
            errno::set(libc::EINVAL);
            -1
        }
        Err(SysconfError::Host(error)) => {
            errno::set(error);
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_matches_host(bionic_name: i32, host_name: i32) {
        assert_eq!(bionic_sysconf(bionic_name), host_sysconf(host_name));
    }

    #[test]
    fn translates_observed_names_to_host_values() {
        assert_matches_host(ARG_MAX, libc::_SC_ARG_MAX);
        assert_matches_host(CHILD_MAX, libc::_SC_CHILD_MAX);
        assert_matches_host(OPEN_MAX, libc::_SC_OPEN_MAX);
        assert_matches_host(IOV_MAX, libc::_SC_IOV_MAX);
        assert_matches_host(PAGE_SIZE, libc::_SC_PAGESIZE);
        assert_matches_host(PAGE_SIZE_ALIAS, libc::_SC_PAGESIZE);
        assert_matches_host(PROCESSORS_CONFIGURED, libc::_SC_NPROCESSORS_CONF);
        assert_matches_host(PROCESSORS_ONLINE, libc::_SC_NPROCESSORS_ONLN);
        assert_matches_host(PHYSICAL_PAGES, libc::_SC_PHYS_PAGES);
        assert_matches_host(AVAILABLE_PHYSICAL_PAGES, libc::_SC_AVPHYS_PAGES);
    }

    #[test]
    fn clock_ticks_use_android_user_hz() {
        assert_eq!(bionic_sysconf(CLOCK_TICKS), Ok(100));
    }

    #[test]
    fn rejects_unknown_bionic_names() {
        assert_eq!(bionic_sysconf(0x7fff), Err(SysconfError::InvalidName));
        assert_eq!(bionic_sysconf(-1), Err(SysconfError::InvalidName));
    }

    #[test]
    fn c_abi_preserves_values_and_errno() {
        assert_eq!(bionic_sysconf_ffi(CLOCK_TICKS), 100);
        assert_eq!(bionic_sysconf_ffi(0x7fff), -1);
        assert_eq!(errno::last(), libc::EINVAL);
    }
}
