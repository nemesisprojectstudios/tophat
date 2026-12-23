// SPDX-License-Identifier: Apache-2.0

//! The process, its environment and the computer it runs on.

use std::ffi::{c_int, c_void, CString};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use super::*;

pub const _SC_ARG_MAX: c_int = 0;
pub const _SC_CHILD_MAX: c_int = 1;
pub const _SC_OPEN_MAX: c_int = 4;
pub const _SC_PAGESIZE: c_int = 30;
pub const _SC_IOV_MAX: c_int = 60;
pub const _SC_NPROCESSORS_CONF: c_int = 83;
pub const _SC_NPROCESSORS_ONLN: c_int = 84;
pub const _SC_PHYS_PAGES: c_int = 85;
pub const _SC_AVPHYS_PAGES: c_int = 86;
pub const RUSAGE_SELF: c_int = 0;

fn memory_status() -> MEMORYSTATUSEX {
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut status) };
    status
}

/// # Safety
/// Always safe; `unsafe` like the function of libc.
pub unsafe fn sysconf(name: c_int) -> c_long {
    let threads = || std::thread::available_parallelism().map_or(1, |count| count.get() as c_long);
    match name {
        _SC_ARG_MAX => 32_767,
        _SC_CHILD_MAX => 1024,
        _SC_OPEN_MAX => 32_768,
        _SC_IOV_MAX => 1024,
        _SC_PAGESIZE => memory::PAGE as c_long,
        _SC_NPROCESSORS_CONF | _SC_NPROCESSORS_ONLN => threads(),
        _SC_PHYS_PAGES => (memory_status().ullTotalPhys / memory::PAGE as u64) as c_long,
        _SC_AVPHYS_PAGES => (memory_status().ullAvailPhys / memory::PAGE as u64) as c_long,
        _ => fail(EINVAL),
    }
}

#[repr(C)]
pub struct sysinfo {
    pub uptime: c_long,
    pub loads: [c_ulong; 3],
    pub totalram: c_ulong,
    pub freeram: c_ulong,
    pub sharedram: c_ulong,
    pub bufferram: c_ulong,
    pub totalswap: c_ulong,
    pub freeswap: c_ulong,
    pub procs: u16,
    pub totalhigh: c_ulong,
    pub freehigh: c_ulong,
    pub mem_unit: u32,
}

pub unsafe fn guest_sysinfo(info: *mut sysinfo) -> c_int {
    let Some(info) = info.as_mut() else {
        return fail(EFAULT);
    };
    let status = memory_status();
    *info = std::mem::zeroed();
    info.uptime = (GetTickCount64() / 1000) as c_long;
    info.totalram = status.ullTotalPhys;
    info.freeram = status.ullAvailPhys;
    info.totalswap = status.ullTotalPageFile.saturating_sub(status.ullTotalPhys);
    info.freeswap = status
        .ullAvailPageFile
        .saturating_sub(status.ullAvailPhys)
        .min(info.totalswap);
    info.mem_unit = 1;
    0
}
pub use guest_sysinfo as sysinfo;

#[repr(C)]
pub struct utsname {
    pub sysname: [c_char; 65],
    pub nodename: [c_char; 65],
    pub release: [c_char; 65],
    pub version: [c_char; 65],
    pub machine: [c_char; 65],
    pub domainname: [c_char; 65],
}

pub unsafe fn uname(name: *mut utsname) -> c_int {
    let Some(name) = name.as_mut() else {
        return fail(EFAULT);
    };
    *name = std::mem::zeroed();
    let put = |target: &mut [c_char; 65], text: &str| {
        for (to, from) in target.iter_mut().take(64).zip(text.bytes()) {
            *to = from as c_char;
        }
    };
    put(&mut name.sysname, "Windows");
    put(&mut name.nodename, "localhost");
    put(&mut name.release, "10.0");
    put(&mut name.version, "Tophat");
    put(&mut name.machine, "x86_64");
    0
}

/// Tophat's allocator keeps no such numbers.
#[repr(C)]
#[derive(Default)]
pub struct mallinfo2 {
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
pub unsafe fn guest_mallinfo2() -> mallinfo2 {
    mallinfo2::default()
}
pub use guest_mallinfo2 as mallinfo2;

#[repr(C)]
pub struct rusage {
    pub ru_utime: timeval,
    pub ru_stime: timeval,
    /// Kilobytes, as on Linux.
    pub ru_maxrss: c_long,
}

pub unsafe fn getrusage(_who: c_int, usage: *mut rusage) -> c_int {
    let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size);
    let micros = now_nanos(CLOCK_PROCESS_CPUTIME_ID) / 1000;
    *usage = rusage {
        ru_utime: timeval {
            tv_sec: micros / 1_000_000,
            tv_usec: micros % 1_000_000,
        },
        ru_stime: timeval {
            tv_sec: 0,
            tv_usec: 0,
        },
        ru_maxrss: (counters.PeakWorkingSetSize / 1024) as c_long,
    };
    0
}

/// Bytes in RAM, and bytes that need RAM or the page file.
pub fn memory_in_use() -> (u64, u64) {
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (
        counters.WorkingSetSize as u64,
        counters.PagefileUsage as u64,
    )
}

/// # Safety
/// Always safe; `unsafe` like the function of libc.
pub unsafe extern "sysv64" fn getpid() -> pid_t {
    std::process::id() as pid_t
}
pub(super) extern "sysv64" fn getppid() -> pid_t {
    1
}
/// Windows has no user numbers. This is the first one of a person on Linux.
/// # Safety
/// Always safe; `unsafe` like the function of libc.
pub unsafe extern "sysv64" fn getuid() -> uid_t {
    1000
}
pub use getuid as geteuid;
pub(super) extern "sysv64" fn getpagesize() -> c_int {
    memory::PAGE as c_int
}

pub(super) extern "sysv64" fn getauxval(kind: c_ulong) -> c_ulong {
    const PAGE_SIZE: c_ulong = 6;
    const CAPABILITIES: c_ulong = 16;
    match kind {
        PAGE_SIZE => memory::PAGE as c_ulong,
        CAPABILITIES => std::arch::x86_64::__cpuid(1).edx.into(),
        _ => fail::<i64>(ENOENT).max(0) as c_ulong,
    }
}

type Variables = std::collections::HashMap<Vec<u8>, &'static CString>;

/// Pointers must stay valid, so a value is kept for good once it was asked for.
pub(super) unsafe extern "sysv64" fn getenv(name: *const c_char) -> *const c_char {
    static CACHE: OnceLock<Mutex<Variables>> = OnceLock::new();
    let name = bytes(name);
    let Some(value) = std::str::from_utf8(name)
        .ok()
        .filter(|name| !name.is_empty())
        .and_then(std::env::var_os)
    else {
        return null();
    };
    let Ok(value) = CString::new(value.to_string_lossy().into_owned()) else {
        return null();
    };
    let mut cache = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = cache.get(name).filter(|known| ***known == value) {
        return known.as_ptr().cast();
    }
    let value: &'static CString = Box::leak(Box::new(value));
    cache.insert(name.to_vec(), value);
    value.as_ptr().cast()
}

/// Ends the process at once: Roblox's threads cannot be asked to stop.
pub(super) fn quit(code: u32) -> ! {
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    std::process::abort()
}

/// # Safety
/// Nothing is cleaned up.
pub unsafe extern "sysv64" fn _exit(code: c_int) -> ! {
    quit(code as u32)
}
/// # Safety
/// Nothing is cleaned up.
pub unsafe extern "sysv64" fn abort() -> ! {
    crate::logger::error(&format!("Roblox ended itself (abort): {}", last_words()));
    crate::logger::info(&memory_report());
    quit(134)
}

fn last_error_lock() -> &'static Mutex<Vec<u8>> {
    static TEXT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    &TEXT
}

/// What Roblox wrote to `stderr` last. Never waits, as a crash may have
/// interrupted the writing.
pub(super) fn last_words() -> String {
    last_error_lock().try_lock().map_or_else(
        |_| String::new(),
        |text| String::from_utf8_lossy(&text).trim().to_string(),
    )
}

/// Keeps the end of what Roblox writes to `stderr`, which a windowed program
/// does not have, to log it if Roblox ends itself.
pub(super) fn note_error(text: &[u8]) {
    const KEPT: usize = 1000;
    let mut last = last_error_lock()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    last.extend_from_slice(text);
    let excess = last.len().saturating_sub(KEPT);
    last.drain(..excess);
}

/// The part of `/proc/meminfo` that programs read.
pub(super) fn memory_information() -> String {
    let status = memory_status();
    let (total, free) = (status.ullTotalPhys >> 10, status.ullAvailPhys >> 10);
    format!("MemTotal: {total:15} kB\nMemFree: {free:16} kB\nMemAvailable: {free:11} kB\n")
}

pub(super) fn memory_report() -> String {
    const MEGABYTE: u64 = 1 << 20;
    let status = memory_status();
    format!(
        "Free memory: {} of {} MB RAM, {} of {} MB with the page file; Roblox took {} MB",
        status.ullAvailPhys / MEGABYTE,
        status.ullTotalPhys / MEGABYTE,
        status.ullAvailPageFile / MEGABYTE,
        status.ullTotalPageFile / MEGABYTE,
        memory_in_use().1 / MEGABYTE,
    )
}

pub const SIGINT: c_int = 2;
pub const SIGTERM: c_int = 15;
const SIGABRT: c_int = 6;

/// Windows sends no signals, so handlers are accepted and never run.
pub(super) unsafe extern "sysv64" fn sigaction(
    _signal: c_int,
    _new: *const c_void,
    old: *mut [u64; 4],
) -> c_int {
    if let Some(old) = old.as_mut() {
        *old = [0; 4];
    }
    0
}
pub(super) extern "sysv64" fn signal(_signal: c_int, _handler: usize) -> usize {
    0
}
pub(super) unsafe extern "sysv64" fn raise(signal: c_int) -> c_int {
    if matches!(signal, SIGABRT | SIGINT | SIGTERM) {
        abort();
    }
    fail(ENOSYS)
}
pub(super) unsafe extern "sysv64" fn sigaltstack(_new: *const c_void, old: *mut [u64; 3]) -> c_int {
    if let Some(old) = old.as_mut() {
        // Disabled.
        *old = [0, 2, 0];
    }
    0
}
pub(super) unsafe extern "sysv64" fn sigemptyset(set: *mut u64) -> c_int {
    *set = 0;
    0
}
pub(super) unsafe extern "sysv64" fn sigfillset(set: *mut u64) -> c_int {
    *set = u64::MAX;
    0
}
pub(super) unsafe extern "sysv64" fn pthread_sigmask(
    _how: c_int,
    _new: *const u64,
    old: *mut u64,
) -> c_int {
    if let Some(old) = old.as_mut() {
        *old = 0;
    }
    0
}

/// `fork`, `execve`, `waitpid`, `ptrace` and `prctl`'s Linux features.
pub(super) extern "sysv64" fn unsupported() -> c_long {
    fail(ENOSYS)
}

pub(super) unsafe extern "sysv64" fn prctl(option: c_int, argument: usize) -> c_int {
    const SET_NAME: c_int = 15;
    const GET_NAME: c_int = 16;
    match option {
        SET_NAME => {
            let mut name = [0 as c_char; 16];
            let given = bytes(argument as *const c_char);
            for (to, from) in name.iter_mut().take(15).zip(given) {
                *to = *from as c_char;
            }
            threads::pthread_setname_np(threads::pthread_self(), name.as_ptr())
        }
        GET_NAME => {
            let name = thread_name(gettid()).unwrap_or_default();
            let target = argument as *mut u8;
            std::ptr::write_bytes(target, 0, 16);
            std::ptr::copy_nonoverlapping(name.as_ptr(), target, name.len().min(15));
            0
        }
        _ => fail(EINVAL),
    }
}

pub(super) unsafe extern "sysv64" fn getentropy(buffer: *mut c_void, size: usize) -> c_int {
    if size > 256 {
        return fail(EIO);
    }
    if getrandom(buffer, size, 0) < 0 {
        -1
    } else {
        0
    }
}

static SEED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
pub(super) extern "sysv64" fn srand(seed: u32) {
    SEED.store(seed, std::sync::atomic::Ordering::Relaxed);
}
pub(super) extern "sysv64" fn rand() -> c_int {
    use std::sync::atomic::Ordering::Relaxed;
    let step = |seed: u32| seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    let seed = SEED.load(Relaxed);
    SEED.store(step(step(seed)), Relaxed);
    ((step(seed) >> 1 & 0x7fff_0000) | step(step(seed)) >> 16) as c_int
}

/// The registers a function has to keep. Windows' own version would also
/// unwind, which Roblox's code has no tables for.
#[unsafe(naked)]
pub(super) unsafe extern "sysv64" fn setjmp(_buffer: *mut c_void) -> c_int {
    std::arch::naked_asm!(
        "mov [rdi], rbx",
        "mov [rdi + 8], rbp",
        "mov [rdi + 16], r12",
        "mov [rdi + 24], r13",
        "mov [rdi + 32], r14",
        "mov [rdi + 40], r15",
        "lea rax, [rsp + 8]",
        "mov [rdi + 48], rax",
        "mov rax, [rsp]",
        "mov [rdi + 56], rax",
        "xor eax, eax",
        "ret",
    )
}
#[unsafe(naked)]
pub(super) unsafe extern "sysv64" fn longjmp(_buffer: *mut c_void, _value: c_int) -> ! {
    std::arch::naked_asm!(
        "mov eax, esi",
        "test eax, eax",
        "jne 2f",
        "inc eax",
        "2:",
        "mov rbx, [rdi]",
        "mov rbp, [rdi + 8]",
        "mov r12, [rdi + 16]",
        "mov r13, [rdi + 24]",
        "mov r14, [rdi + 32]",
        "mov r15, [rdi + 40]",
        "mov rsp, [rdi + 48]",
        "jmp [rdi + 56]",
    )
}

/// Texts of the error numbers that this libc uses.
pub unsafe extern "sysv64" fn strerror(error: c_int) -> *const c_char {
    let text = match error {
        0 => c"Success",
        EPERM => c"Operation not permitted",
        ENOENT => c"No such file or directory",
        ESRCH => c"No such process",
        EINTR => c"Interrupted system call",
        EIO => c"I/O error",
        EBADF => c"Bad file descriptor",
        ECHILD => c"No child processes",
        EAGAIN => c"Try again",
        ENOMEM => c"Out of memory",
        EACCES => c"Permission denied",
        EFAULT => c"Bad address",
        EBUSY => c"Device or resource busy",
        EEXIST => c"File exists",
        EXDEV => c"Cross-device link",
        ENOTDIR => c"Not a directory",
        EISDIR => c"Is a directory",
        EINVAL => c"Invalid argument",
        EMFILE => c"Too many open files",
        ENOTTY => c"Inappropriate ioctl for device",
        ENOSPC => c"No space left on device",
        ESPIPE => c"Illegal seek",
        EPIPE => c"Broken pipe",
        ERANGE => c"Math result not representable",
        EDEADLK => c"Resource deadlock would occur",
        ENAMETOOLONG => c"File name too long",
        ENOSYS => c"Function not implemented",
        ENOTEMPTY => c"Directory not empty",
        EOVERFLOW => c"Value too large for defined data type",
        EILSEQ => c"Illegal byte sequence",
        ENOTSOCK => c"Socket operation on non-socket",
        EMSGSIZE => c"Message too long",
        ENOPROTOOPT => c"Protocol not available",
        EOPNOTSUPP => c"Operation not supported",
        EAFNOSUPPORT => c"Address family not supported by protocol",
        EADDRINUSE => c"Address already in use",
        EADDRNOTAVAIL => c"Cannot assign requested address",
        ENETDOWN => c"Network is down",
        ENETUNREACH => c"Network is unreachable",
        ECONNABORTED => c"Software caused connection abort",
        ECONNRESET => c"Connection reset by peer",
        ENOBUFS => c"No buffer space available",
        EISCONN => c"Transport endpoint is already connected",
        ENOTCONN => c"Transport endpoint is not connected",
        ETIMEDOUT => c"Connection timed out",
        ECONNREFUSED => c"Connection refused",
        EHOSTUNREACH => c"No route to host",
        EALREADY => c"Operation already in progress",
        EINPROGRESS => c"Operation now in progress",
        _ => c"Unknown error",
    };
    text.as_ptr().cast()
}

pub const RTLD_NOW: c_int = 2;

/// Opens one of Windows' own libraries for Tophat. Roblox has its own `dlopen`.
///
/// # Safety
/// Runs the library's start-up code.
pub unsafe fn dlopen(name: *const std::ffi::c_char, _flags: c_int) -> *mut c_void {
    use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExA, LOAD_LIBRARY_SEARCH_SYSTEM32};
    LoadLibraryExA(name.cast(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
}
/// # Safety
/// `library` comes from [`dlopen`].
pub unsafe fn dlsym(library: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    GetProcAddress(library, name.cast()).map_or(null_mut(), |function| function as *mut c_void)
}

/// No program options reach Roblox.
pub(super) extern "sysv64" fn getopt_long() -> c_int {
    -1
}
pub(super) extern "sysv64" fn ignored() -> c_int {
    0
}

/// `environ` is empty: what Roblox needs it asks for by name.
pub(super) static mut ENVIRON: [*mut *mut c_char; 2] = [null_mut(); 2];
pub(super) fn environment() -> usize {
    static LIST: OnceLock<usize> = OnceLock::new();
    *LIST.get_or_init(|| unsafe {
        let list = Box::leak(Box::new([null_mut::<c_char>(); 1]));
        (&raw mut ENVIRON[0]).write(list.as_mut_ptr());
        &raw const ENVIRON as usize
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_jump_returns_twice() {
        unsafe extern "sysv64" fn jumps(buffer: *mut c_void) {
            longjmp(buffer, 5)
        }
        // Rust has no functions that return twice, so the call is assembly.
        #[unsafe(naked)]
        unsafe extern "sysv64" fn run() -> c_int {
            std::arch::naked_asm!(
                "push rbx", "sub rsp, 96", "mov rdi, rsp", "call {setjmp}", "test eax, eax", "jne 2f",
                "mov rdi, rsp", "call {jumps}", "2:", "add rsp, 96", "pop rbx", "ret",
                setjmp = sym setjmp, jumps = sym jumps,
            )
        }
        assert_eq!(unsafe { run() }, 5);
    }

    #[test]
    fn the_environment_keeps_its_pointers() {
        std::env::set_var("TOPHAT_LIBC_TEST", "one");
        unsafe {
            let first = getenv(c"TOPHAT_LIBC_TEST".as_ptr());
            assert_eq!(first, getenv(c"TOPHAT_LIBC_TEST".as_ptr()));
            std::env::set_var("TOPHAT_LIBC_TEST", "two");
            assert_eq!(bytes(getenv(c"TOPHAT_LIBC_TEST".as_ptr())), b"two");
            assert_eq!(bytes(first), b"one");
            assert!(getenv(c"TOPHAT_LIBC_NONE".as_ptr()).is_null());
        }
    }
}
