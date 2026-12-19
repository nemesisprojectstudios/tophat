// SPDX-License-Identifier: Apache-2.0

//! Small Bionic/host libc ABI adapters from Nightcap's host runtime.

#![cfg(target_os = "linux")]

use super::bionic_stdio::ScopedBionicCLocale;
use super::errno;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::io::Read;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Default)]
pub struct BionicMallinfoSnapshot {
    pub arena: usize,
    pub ordblks: usize,
    pub smblks: usize,
    pub hblks: usize,
    pub hblkhd: usize,
    pub usmblks: usize,
    pub fsmblks: usize,
    pub uordblks: usize,
    pub fordblks: usize,
    pub keepcost: usize,
}

#[repr(C)]
pub struct BionicMessageHeader {
    pub msg_name: *mut c_void,
    pub msg_namelen: u32,
    pub msg_iov: *mut libc::iovec,
    pub msg_iovlen: usize,
    pub msg_control: *mut c_void,
    pub msg_controllen: usize,
    pub msg_flags: c_int,
}

#[repr(C)]
pub struct BionicControlMessageHeader {
    pub cmsg_len: usize,
    pub cmsg_level: c_int,
    pub cmsg_type: c_int,
}

unsafe fn host_cxa_thread_atexit(
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    argument: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"__cxa_thread_atexit".as_ptr());
    if symbol.is_null() {
        return libc::ENOSYS;
    }
    let function: unsafe extern "C" fn(
        Option<unsafe extern "C" fn(*mut c_void)>,
        *mut c_void,
        *mut c_void,
    ) -> c_int = std::mem::transmute(symbol);
    function(destructor, argument, dso_handle)
}

pub extern "C" fn bionic_getuid_ffi() -> libc::uid_t {
    normalize_uid(unsafe { libc::getuid() })
}

pub extern "C" fn bionic_geteuid_ffi() -> libc::uid_t {
    normalize_uid(unsafe { libc::geteuid() })
}

fn normalize_uid(uid: libc::uid_t) -> libc::uid_t {
    if uid == 0 {
        1000
    } else {
        uid
    }
}

pub unsafe extern "C" fn bionic_sysinfo_ffi(info: *mut libc::sysinfo) -> c_int {
    let result = libc::sysinfo(info);
    if result == 0 && !info.is_null() {
        let high_bit = (1 as libc::c_ulong) << (std::mem::size_of::<libc::c_ulong>() * 8 - 1);
        if (*info).totalswap & high_bit != 0
            || (*info).freeswap & high_bit != 0
            || (*info).freeswap > (*info).totalswap
        {
            (*info).totalswap = 0;
            (*info).freeswap = 0;
        }
    }
    result
}

pub unsafe extern "C" fn bionic_uname_ffi(name: *mut libc::utsname) -> c_int {
    let result = libc::uname(name);
    if result != 0 || name.is_null() {
        return result;
    }
    let saved = errno::last();
    if let Ok(version) = std::fs::read("/proc/sys/kernel/version") {
        let version = version
            .into_iter()
            .rev()
            .skip_while(|byte| matches!(byte, b'\n' | b'\r'))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>();
        let host_name = CStr::from_ptr((*name).sysname.as_ptr()).to_bytes();
        let host_version = CStr::from_ptr((*name).version.as_ptr()).to_bytes();
        if host_name == b"Linux"
            && (host_version
                .windows(b"FreeBSD".len())
                .any(|window| window == b"FreeBSD")
                || host_version
                    .windows(b"freebsd.org".len())
                    .any(|window| window == b"freebsd.org"))
            && version.len() < (*name).version.len()
        {
            ptr::write_bytes(
                (*name).version.as_mut_ptr().cast::<u8>(),
                0,
                (*name).version.len(),
            );
            ptr::copy_nonoverlapping(
                version.as_ptr().cast(),
                (*name).version.as_mut_ptr(),
                version.len(),
            );
        }
    }
    errno::set(saved);
    result
}

fn host_mallinfo() -> BionicMallinfoSnapshot {
    let info = unsafe { libc::mallinfo2() };
    BionicMallinfoSnapshot {
        arena: info.arena,
        ordblks: info.ordblks,
        smblks: info.smblks,
        hblks: info.hblks,
        hblkhd: info.hblkhd,
        usmblks: info.usmblks,
        fsmblks: info.fsmblks,
        uordblks: info.uordblks,
        fordblks: info.fordblks,
        keepcost: info.keepcost,
    }
}

pub extern "C" fn bionic_mallinfo_ffi() -> BionicMallinfoSnapshot {
    static CACHE: OnceLock<Mutex<(Instant, BionicMallinfoSnapshot)>> = OnceLock::new();
    let cache = CACHE
        .get_or_init(|| Mutex::new((Instant::now() - Duration::from_secs(1), Default::default())));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.0.elapsed() >= Duration::from_secs(1) {
        cache.1 = host_mallinfo();
        cache.0 = Instant::now();
    }
    BionicMallinfoSnapshot {
        arena: cache.1.arena,
        ordblks: cache.1.ordblks,
        smblks: cache.1.smblks,
        hblks: cache.1.hblks,
        hblkhd: cache.1.hblkhd,
        usmblks: cache.1.usmblks,
        fsmblks: cache.1.fsmblks,
        uordblks: cache.1.uordblks,
        fordblks: cache.1.fordblks,
        keepcost: cache.1.keepcost,
    }
}

fn error_message(error: c_int) -> Option<Vec<u8>> {
    if !(0..=133).contains(&error) || error == 41 || error == 58 {
        return None;
    }
    let message = unsafe { libc::strerror(error) };
    if message.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(message) }.to_bytes().to_vec())
    }
}

fn copy_message(buffer: *mut c_char, buffer_size: usize, message: &[u8]) -> c_int {
    if buffer.is_null() || buffer_size == 0 || message.len() >= buffer_size {
        errno::set(libc::ERANGE);
        return -1;
    }
    unsafe {
        ptr::copy_nonoverlapping(message.as_ptr().cast(), buffer, message.len());
        *buffer.add(message.len()) = 0;
    }
    0
}

pub unsafe extern "C" fn bionic_strerror_r_ffi(
    error: c_int,
    buffer: *mut c_char,
    buffer_size: usize,
) -> c_int {
    let saved = errno::last();
    let message =
        error_message(error).unwrap_or_else(|| format!("Unknown error {error}").into_bytes());
    let result = copy_message(buffer, buffer_size, &message);
    if result == 0 {
        errno::set(saved);
    }
    result
}

pub unsafe extern "C" fn bionic_gnu_strerror_r_ffi(
    error: c_int,
    buffer: *mut c_char,
    buffer_size: usize,
) -> *mut c_char {
    if buffer.is_null() || buffer_size == 0 {
        errno::set(libc::ERANGE);
        return buffer;
    }
    let message =
        error_message(error).unwrap_or_else(|| format!("Unknown error {error}").into_bytes());
    let length = message.len().min(buffer_size - 1);
    ptr::copy_nonoverlapping(message.as_ptr().cast(), buffer, length);
    *buffer.add(length) = 0;
    buffer
}

pub unsafe extern "C" fn bionic_arc4random_buf_ffi(buffer: *mut c_void, size: usize) {
    if size == 0 {
        return;
    }
    if buffer.is_null() {
        libc::abort();
    }
    let output = buffer.cast::<u8>();
    let mut completed = 0;
    let mut supported = true;
    while completed < size {
        let request = (size - completed).min(isize::MAX as usize);
        let result = libc::getrandom(output.add(completed).cast(), request, 0);
        if result > 0 {
            completed += result as usize;
            continue;
        }
        if result < 0 && errno::last() == libc::EINTR {
            continue;
        }
        if result < 0 && matches!(errno::last(), libc::ENOSYS | libc::EPERM | libc::EACCES) {
            supported = false;
            break;
        }
        libc::abort();
    }
    if supported {
        return;
    }
    let mut file = match std::fs::File::open("/dev/urandom") {
        Ok(file) => file,
        Err(_) => unsafe { libc::abort() },
    };
    completed = 0;
    while completed < size {
        match file.read(std::slice::from_raw_parts_mut(
            output.add(completed),
            size - completed,
        )) {
            Ok(0) => unsafe { libc::abort() },
            Ok(read) => completed += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => unsafe { libc::abort() },
        }
    }
}

pub unsafe extern "C" fn bionic_cxa_thread_atexit_impl_ffi(
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    argument: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    if destructor.is_none() {
        return libc::EINVAL;
    }
    host_cxa_thread_atexit(destructor, argument, dso_handle)
}

pub unsafe extern "C" fn bionic_cmsg_nxthdr_ffi(
    message: *mut BionicMessageHeader,
    current: *mut BionicControlMessageHeader,
) -> *mut BionicControlMessageHeader {
    if message.is_null() || current.is_null() || (*message).msg_control.is_null() {
        return ptr::null_mut();
    }
    let control = (*message).msg_control as usize;
    let current_address = current as usize;
    let Some(control_end) = control.checked_add((*message).msg_controllen) else {
        return ptr::null_mut();
    };
    if current_address < control
        || current_address > control_end
        || std::mem::size_of::<BionicControlMessageHeader>() > control_end - current_address
        || (*current).cmsg_len < std::mem::size_of::<BionicControlMessageHeader>()
    {
        return ptr::null_mut();
    }
    let alignment = std::mem::size_of::<libc::c_ulong>();
    let Some(aligned_length) = (*current)
        .cmsg_len
        .checked_add(alignment - 1)
        .map(|length| length & !(alignment - 1))
    else {
        return ptr::null_mut();
    };
    if aligned_length < (*current).cmsg_len {
        return ptr::null_mut();
    }
    let Some(next) = current_address.checked_add(aligned_length) else {
        return ptr::null_mut();
    };
    if next > control_end || std::mem::size_of::<BionicControlMessageHeader>() > control_end - next
    {
        return ptr::null_mut();
    }
    next as *mut BionicControlMessageHeader
}

pub unsafe extern "C" fn bionic_strtoll_l_ffi(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
    _locale: *mut c_void,
) -> i64 {
    let _locale = ScopedBionicCLocale::new();
    libc::strtoll(text, end, base)
}

pub unsafe extern "C" fn bionic_strtoull_l_ffi(
    text: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
    _locale: *mut c_void,
) -> u64 {
    let _locale = ScopedBionicCLocale::new();
    libc::strtoull(text, end, base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_and_uid_normalization_match_bionic() {
        assert_eq!(std::mem::size_of::<BionicMessageHeader>(), 56);
        assert_eq!(std::mem::size_of::<BionicControlMessageHeader>(), 16);
        assert_eq!(std::mem::size_of::<BionicMallinfoSnapshot>(), 80);
        assert_eq!(normalize_uid(0), 1000);
        assert_eq!(normalize_uid(1001), 1001);
    }

    #[test]
    fn control_message_walk_rejects_truncation() {
        unsafe {
            let mut control = [0_u8; 32];
            let header = BionicControlMessageHeader {
                cmsg_len: 16,
                cmsg_level: 0,
                cmsg_type: 0,
            };
            ptr::write(control.as_mut_ptr().cast(), header);
            let mut message = BionicMessageHeader {
                msg_name: ptr::null_mut(),
                msg_namelen: 0,
                msg_iov: ptr::null_mut(),
                msg_iovlen: 0,
                msg_control: control.as_mut_ptr().cast(),
                msg_controllen: control.len(),
                msg_flags: 0,
            };
            let next = bionic_cmsg_nxthdr_ffi(&mut message, control.as_mut_ptr().cast());
            assert!(!next.is_null());
            message.msg_controllen = 16;
            assert!(bionic_cmsg_nxthdr_ffi(&mut message, control.as_mut_ptr().cast()).is_null());
        }
    }

    #[test]
    fn random_bytes_are_filled() {
        unsafe {
            let mut bytes = [0_u8; 32];
            bionic_arc4random_buf_ffi(bytes.as_mut_ptr().cast(), bytes.len());
            assert!(bytes.iter().any(|byte| *byte != 0));
        }
    }
}
