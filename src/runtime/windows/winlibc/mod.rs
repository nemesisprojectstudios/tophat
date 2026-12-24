// SPDX-License-Identifier: Apache-2.0

//! The parts of Linux's libc that Roblox and Tophat's runtime use, on Windows.
//!
//! The runtime modules import this module as `libc`, so names, numbers and
//! structures are those of x86-64 Linux. Everything Roblox calls itself is
//! `extern "sysv64"` and is found by name through [`exports`]. What Windows
//! cannot do fails with the matching error number; nothing is pretended.

#![allow(non_camel_case_types, non_upper_case_globals)]

mod convert;
mod exports;
mod fault;
mod files;
mod format;
mod locale;
mod maps;
mod math;
mod memory;
mod net;
mod process;
mod scan;
mod stdio;
mod strings;
mod sync;
mod threads;
mod time;

pub use exports::exports;
pub use fault::{adapt_guest_code, install_fault_handler};
pub use files::*;
pub use format::vsnprintf;
pub use memory::*;
pub use net::*;
pub use process::*;
pub use stdio::*;
pub use strings::*;
pub use sync::*;
pub use threads::*;
pub use time::*;

use std::cell::Cell;
use std::ffi::c_void;

pub type c_char = i8;
pub type c_long = i64;
pub type c_ulong = u64;
pub type off_t = i64;
pub type off64_t = i64;
pub type mode_t = u32;
pub type ssize_t = isize;
pub type pid_t = i32;
pub type uid_t = u32;
pub type clockid_t = i32;
pub type time_t = i64;
pub type socklen_t = u32;
pub type nfds_t = u64;
pub type wchar_t = i32;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct timespec {
    pub tv_sec: time_t,
    pub tv_nsec: c_long,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct timeval {
    pub tv_sec: time_t,
    pub tv_usec: c_long,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct iovec {
    pub iov_base: *mut c_void,
    pub iov_len: usize,
}

pub const EPERM: i32 = 1;
pub const ENOENT: i32 = 2;
pub const ESRCH: i32 = 3;
pub const EINTR: i32 = 4;
pub const EIO: i32 = 5;
pub const EBADF: i32 = 9;
pub const ECHILD: i32 = 10;
pub const EAGAIN: i32 = 11;
pub const ENOMEM: i32 = 12;
pub const EACCES: i32 = 13;
pub const EFAULT: i32 = 14;
pub const EBUSY: i32 = 16;
pub const EEXIST: i32 = 17;
pub const EXDEV: i32 = 18;
pub const ENOTDIR: i32 = 20;
pub const EISDIR: i32 = 21;
pub const EINVAL: i32 = 22;
pub const EMFILE: i32 = 24;
pub const ENOTTY: i32 = 25;
pub const ENOSPC: i32 = 28;
pub const ESPIPE: i32 = 29;
pub const EPIPE: i32 = 32;
pub const ERANGE: i32 = 34;
pub const EDEADLK: i32 = 35;
pub const ENAMETOOLONG: i32 = 36;
pub const ENOSYS: i32 = 38;
pub const ENOTEMPTY: i32 = 39;
pub const EILSEQ: i32 = 84;
pub const EOVERFLOW: i32 = 75;
pub const ENOTSOCK: i32 = 88;
pub const EDESTADDRREQ: i32 = 89;
pub const EMSGSIZE: i32 = 90;
pub const EPROTOTYPE: i32 = 91;
pub const ENOPROTOOPT: i32 = 92;
pub const EPROTONOSUPPORT: i32 = 93;
pub const EOPNOTSUPP: i32 = 95;
pub const EAFNOSUPPORT: i32 = 97;
pub const EADDRINUSE: i32 = 98;
pub const EADDRNOTAVAIL: i32 = 99;
pub const ENETDOWN: i32 = 100;
pub const ENETUNREACH: i32 = 101;
pub const ENETRESET: i32 = 102;
pub const ECONNABORTED: i32 = 103;
pub const ECONNRESET: i32 = 104;
pub const ENOBUFS: i32 = 105;
pub const EISCONN: i32 = 106;
pub const ENOTCONN: i32 = 107;
pub const ETIMEDOUT: i32 = 110;
pub const ECONNREFUSED: i32 = 111;
pub const EHOSTUNREACH: i32 = 113;
pub const EALREADY: i32 = 114;
pub const EINPROGRESS: i32 = 115;

super::thread_value::thread_value! {
    static ERRNO: Cell<i32> = Cell::new(0);
}

/// # Safety
/// The pointer is only valid on this thread.
pub unsafe fn __errno_location() -> *mut i32 {
    ERRNO.with(Cell::as_ptr)
}

/// Reports a failure the way libc does.
fn fail<T: From<i8>>(error: i32) -> T {
    ERRNO.with(|errno| errno.set(error));
    T::from(-1)
}

/// Linux's number for what the last Win32 call reported.
fn last_error() -> i32 {
    error_number(&std::io::Error::last_os_error())
}

fn error_number(error: &std::io::Error) -> i32 {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Networking::WinSock::*;
    let Some(code) = error.raw_os_error() else {
        return EIO;
    };
    match code as u32 {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_NAME | ERROR_BAD_PATHNAME
        | ERROR_INVALID_DRIVE | ERROR_BAD_NETPATH | ERROR_BAD_NET_NAME => return ENOENT,
        ERROR_ACCESS_DENIED
        | ERROR_SHARING_VIOLATION
        | ERROR_LOCK_VIOLATION
        | ERROR_USER_MAPPED_FILE => return EACCES,
        ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => return EEXIST,
        ERROR_INVALID_HANDLE => return EBADF,
        ERROR_NOT_ENOUGH_MEMORY | ERROR_OUTOFMEMORY | ERROR_COMMITMENT_LIMIT => return ENOMEM,
        ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL => return ENOSPC,
        ERROR_DIR_NOT_EMPTY => return ENOTEMPTY,
        ERROR_DIRECTORY => return ENOTDIR,
        ERROR_BROKEN_PIPE | ERROR_NO_DATA => return EPIPE,
        ERROR_NOT_SAME_DEVICE => return EXDEV,
        ERROR_NOACCESS => return EFAULT,
        ERROR_TOO_MANY_OPEN_FILES => return EMFILE,
        ERROR_FILENAME_EXCED_RANGE => return ENAMETOOLONG,
        ERROR_INVALID_PARAMETER => return EINVAL,
        _ => {}
    }
    match code {
        WSAEWOULDBLOCK => EAGAIN,
        WSAEINTR => EINTR,
        WSAEBADF => EBADF,
        WSAEACCES => EACCES,
        WSAEFAULT => EFAULT,
        WSAEINVAL | WSA_INVALID_PARAMETER => EINVAL,
        WSAEMFILE => EMFILE,
        WSAEINPROGRESS => EINPROGRESS,
        WSAEALREADY => EALREADY,
        WSAENOTSOCK => ENOTSOCK,
        WSAEDESTADDRREQ => EDESTADDRREQ,
        WSAEMSGSIZE => EMSGSIZE,
        WSAEPROTOTYPE => EPROTOTYPE,
        WSAENOPROTOOPT => ENOPROTOOPT,
        WSAEPROTONOSUPPORT => EPROTONOSUPPORT,
        WSAEOPNOTSUPP => EOPNOTSUPP,
        WSAEAFNOSUPPORT => EAFNOSUPPORT,
        WSAEADDRINUSE => EADDRINUSE,
        WSAEADDRNOTAVAIL => EADDRNOTAVAIL,
        WSAENETDOWN => ENETDOWN,
        WSAENETUNREACH => ENETUNREACH,
        WSAENETRESET => ENETRESET,
        WSAECONNABORTED => ECONNABORTED,
        WSAECONNRESET => ECONNRESET,
        WSAENOBUFS => ENOBUFS,
        WSAEISCONN => EISCONN,
        WSAENOTCONN => ENOTCONN,
        WSAESHUTDOWN => EPIPE,
        WSAETIMEDOUT => ETIMEDOUT,
        WSAECONNREFUSED => ECONNREFUSED,
        WSAEHOSTUNREACH | WSAEHOSTDOWN => EHOSTUNREACH,
        _ => EIO,
    }
}

/// # Safety
/// `text` is null or a C string.
unsafe fn bytes<'a>(text: *const c_char) -> &'a [u8] {
    if text.is_null() {
        return &[];
    }
    std::ffi::CStr::from_ptr(text).to_bytes()
}

/// A path as Roblox writes it: `C:\Users` is `/C:/Users`, so that it starts
/// with a slash like every absolute path on Android.
pub fn guest_path(path: &std::path::Path) -> String {
    let text = path.to_string_lossy();
    let text = text
        .strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .replace('\\', "/");
    if text.as_bytes().get(1) == Some(&b':') {
        return format!("/{text}");
    }
    text
}

/// The opposite of [`guest_path`]. Windows' own paths pass unchanged.
pub fn host_path(path: &[u8]) -> std::path::PathBuf {
    let path = match path {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &path[1..],
        b"/dev/null" => b"NUL",
        // A network folder.
        [b'/', b'/', ..] => path,
        // Linux's own folders. Windows would look for them on the current drive,
        // where anyone may have put something.
        [b'/', ..] => {
            let name = String::from_utf8_lossy(path);
            return format!(r"\\.\tophat-has-no{}", name.replace('/', "\\")).into();
        }
        _ => path,
    };
    String::from_utf8_lossy(path).into_owned().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_keep_their_place_across_the_boundary() {
        let host = std::path::Path::new(r"\\?\C:\Users\someone\a b");
        assert_eq!(guest_path(host), "/C:/Users/someone/a b");
        let back = host_path(b"/C:/Users/someone/a b");
        assert_eq!(back, std::path::Path::new("C:/Users/someone/a b"));
        assert!(host_path(b"C:/Windows").exists());
        let missing = std::fs::File::open(host_path(b"/Windows/win.ini")).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }
}
