// SPDX-License-Identifier: Apache-2.0

//! Name resolution with Android's structures and numbers, ported from
//! Nightcap's bionic_dns_runtime.cc.
//!
//! Bionic's `addrinfo` has the name before the address where glibc has the
//! address first, so handing Roblox glibc's result gives it no address at all.

#[cfg(windows)]
use super::winlibc as libc;
use std::alloc::{alloc, dealloc, Layout};
use std::ffi::{c_char, c_int, CStr, CString};

#[repr(C)]
pub struct BionicAddrInfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: libc::socklen_t,
    canonname: *mut c_char,
    addr: *mut u8,
    next: *mut BionicAddrInfo,
}

const _: () = assert!(std::mem::size_of::<BionicAddrInfo>() == 48);

const BIONIC_BAD_FLAGS: c_int = 3;
const BIONIC_FAILURE: c_int = 4;
const BIONIC_NAME_NOT_FOUND: c_int = 8;

const LOOKUP_FLAGS: [(c_int, c_int); 5] = [
    (0x001, libc::AI_PASSIVE),
    (0x002, libc::AI_CANONNAME),
    (0x004, libc::AI_NUMERICHOST),
    (0x008, libc::AI_NUMERICSERV),
    (0x400, libc::AI_ADDRCONFIG),
];

const NAME_FLAGS: [(c_int, c_int); 5] = [
    (0x01, libc::NI_NOFQDN),
    (0x02, libc::NI_NUMERICHOST),
    (0x04, libc::NI_NAMEREQD),
    (0x08, libc::NI_NUMERICSERV),
    (0x10, libc::NI_DGRAM),
];

// Crash uploads describe a modified environment, so they are never sent.
const BLOCKED_HOSTS: [&str; 3] = ["crashes.rbxinfra.com", "backtrace.rbx.com", "backtrace.io"];

fn host_flags(table: &[(c_int, c_int)], bionic: c_int) -> c_int {
    table
        .iter()
        .filter(|(flag, _)| bionic & flag != 0)
        .fold(0, |flags, (_, host)| flags | host)
}

fn bionic_flags(table: &[(c_int, c_int)], host: c_int) -> c_int {
    table
        .iter()
        .filter(|(_, flag)| host & flag != 0)
        .fold(0, |flags, (bionic, _)| flags | bionic)
}

fn bionic_error(host: c_int) -> c_int {
    match host {
        0 => 0,
        libc::EAI_AGAIN => 2,
        libc::EAI_BADFLAGS => BIONIC_BAD_FLAGS,
        libc::EAI_FAIL => BIONIC_FAILURE,
        libc::EAI_FAMILY => 5,
        libc::EAI_MEMORY => 6,
        libc::EAI_NODATA => 7,
        libc::EAI_NONAME => BIONIC_NAME_NOT_FOUND,
        libc::EAI_SERVICE => 9,
        libc::EAI_SOCKTYPE => 10,
        libc::EAI_SYSTEM => 11,
        libc::EAI_OVERFLOW => 14,
        _ => BIONIC_FAILURE,
    }
}

fn is_blocked(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    BLOCKED_HOSTS.iter().any(|blocked| {
        host.strip_suffix(blocked)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

unsafe fn is_blocked_name(name: *const c_char) -> bool {
    !name.is_null() && is_blocked(&CStr::from_ptr(name).to_string_lossy())
}

fn address_layout(length: libc::socklen_t) -> Layout {
    Layout::from_size_align(length as usize, 8).unwrap()
}

unsafe fn to_bionic(host: *const libc::addrinfo) -> *mut BionicAddrInfo {
    let Some(host) = host.as_ref() else {
        return std::ptr::null_mut();
    };
    let mut addr = std::ptr::null_mut();
    if !host.ai_addr.is_null() && host.ai_addrlen > 0 {
        let layout = address_layout(host.ai_addrlen);
        addr = alloc(layout);
        if addr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        std::ptr::copy_nonoverlapping(host.ai_addr.cast(), addr, layout.size());
    }
    let canonname = if host.ai_canonname.is_null() {
        std::ptr::null_mut()
    } else {
        CString::from(CStr::from_ptr(host.ai_canonname)).into_raw()
    };
    Box::into_raw(Box::new(BionicAddrInfo {
        flags: bionic_flags(&LOOKUP_FLAGS, host.ai_flags),
        family: host.ai_family,
        socktype: host.ai_socktype,
        protocol: host.ai_protocol,
        addrlen: host.ai_addrlen,
        canonname,
        addr,
        next: to_bionic(host.ai_next),
    }))
}

pub unsafe extern "sysv64" fn bionic_getaddrinfo_ffi(
    node: *const c_char,
    service: *const c_char,
    hints: *const BionicAddrInfo,
    result: *mut *mut BionicAddrInfo,
) -> c_int {
    if result.is_null() {
        return BIONIC_FAILURE;
    }
    *result = std::ptr::null_mut();
    if is_blocked_name(node) {
        return BIONIC_NAME_NOT_FOUND;
    }
    let mut host_hints: libc::addrinfo = std::mem::zeroed();
    if let Some(hints) = hints.as_ref() {
        let known = LOOKUP_FLAGS.iter().fold(0, |flags, (flag, _)| flags | flag);
        if hints.flags & !known != 0 {
            return BIONIC_BAD_FLAGS;
        }
        host_hints.ai_flags = host_flags(&LOOKUP_FLAGS, hints.flags);
        host_hints.ai_family = hints.family;
        host_hints.ai_socktype = hints.socktype;
        host_hints.ai_protocol = hints.protocol;
    }
    let host_hints = if hints.is_null() {
        std::ptr::null()
    } else {
        &raw const host_hints
    };
    let mut host_result = std::ptr::null_mut();
    let error = libc::getaddrinfo(node, service, host_hints, &mut host_result);
    if error != 0 {
        return bionic_error(error);
    }
    *result = to_bionic(host_result);
    libc::freeaddrinfo(host_result);
    0
}

pub unsafe extern "sysv64" fn bionic_freeaddrinfo_ffi(mut info: *mut BionicAddrInfo) {
    while !info.is_null() {
        let entry = Box::from_raw(info);
        if !entry.canonname.is_null() {
            drop(CString::from_raw(entry.canonname));
        }
        if !entry.addr.is_null() {
            dealloc(entry.addr, address_layout(entry.addrlen));
        }
        info = entry.next;
    }
}

pub unsafe extern "sysv64" fn bionic_getnameinfo_ffi(
    address: *const libc::sockaddr,
    address_length: libc::socklen_t,
    host: *mut c_char,
    host_length: libc::socklen_t,
    service: *mut c_char,
    service_length: libc::socklen_t,
    flags: c_int,
) -> c_int {
    bionic_error(libc::getnameinfo(
        address,
        address_length,
        host,
        host_length,
        service,
        service_length,
        host_flags(&NAME_FLAGS, flags),
    ))
}

pub unsafe extern "sysv64" fn bionic_gai_strerror_ffi(error: c_int) -> *const c_char {
    let text = match error {
        0 => c"Success",
        2 => c"Temporary failure in name resolution",
        5 => c"Address family not supported",
        7 | BIONIC_NAME_NOT_FOUND => c"Name or service not known",
        11 => c"System error",
        _ => c"Name resolution failed",
    };
    text.as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_numeric_lookup_returns_androids_layout() {
        let hints = BionicAddrInfo {
            flags: 0x4 | 0x8,
            family: libc::AF_INET,
            socktype: libc::SOCK_STREAM,
            protocol: 0,
            addrlen: 0,
            canonname: std::ptr::null_mut(),
            addr: std::ptr::null_mut(),
            next: std::ptr::null_mut(),
        };
        let mut result = std::ptr::null_mut();
        unsafe {
            let error =
                bionic_getaddrinfo_ffi(c"127.0.0.1".as_ptr(), c"443".as_ptr(), &hints, &mut result);
            assert_eq!(error, 0);
            // Read it by Android's byte offsets, as Roblox does.
            let addr = result.cast::<u8>().add(32).cast::<*const u8>().read();
            let bytes = std::slice::from_raw_parts(addr, 8);
            assert_eq!(bytes[2..], [1, 187, 127, 0, 0, 1]);
            assert_eq!((*result).family, libc::AF_INET);
            bionic_freeaddrinfo_ffi(result);
        }
    }

    #[test]
    fn errors_use_androids_numbers() {
        let mut result = std::ptr::null_mut();
        let mut lookup = |node: &CStr, flags| unsafe {
            let hints = BionicAddrInfo {
                flags,
                ..std::mem::zeroed()
            };
            bionic_getaddrinfo_ffi(node.as_ptr(), std::ptr::null(), &hints, &mut result)
        };
        assert_eq!(lookup(c"not-a-number", 0x4), BIONIC_NAME_NOT_FOUND);
        assert_eq!(lookup(c"127.0.0.1", 0x10_0000), BIONIC_BAD_FLAGS);
        assert_eq!(lookup(c"127.0.0.1", 0x4), 0);
        unsafe { bionic_freeaddrinfo_ffi(result) };
    }

    #[test]
    fn only_crash_upload_hosts_are_blocked() {
        assert!(is_blocked("backtrace.io"));
        assert!(is_blocked("Submit.Backtrace.IO."));
        assert!(!is_blocked("notbacktrace.io"));
        assert!(!is_blocked("apis.roblox.com"));
    }

    #[test]
    fn numeric_names_do_not_become_reverse_lookups() {
        assert_eq!(host_flags(&NAME_FLAGS, 0x02), libc::NI_NUMERICHOST);
        assert_eq!(host_flags(&NAME_FLAGS, 0x08), libc::NI_NUMERICSERV);
    }
}
