// SPDX-License-Identifier: Apache-2.0

//! Futexes and the other system calls Roblox makes by number.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use windows_sys::Win32::System::Threading::{WakeByAddressAll, WakeByAddressSingle};

use super::*;

pub const SYS_getpid: c_long = 39;
pub const SYS_gettid: c_long = 186;
pub const SYS_futex: c_long = 202;
const SYS_SCHED_YIELD: c_long = 24;
const SYS_MADVISE: c_long = 28;
const SYS_GETCPU: c_long = 309;
const SYS_GETRANDOM: c_long = 318;
// Roblox's integrity check reads /proc/self/maps straight through these,
// around libc, so they reach the same descriptors open() hands out.
const SYS_read: c_long = 0;
const SYS_close: c_long = 3;
const SYS_fstat: c_long = 5;
const SYS_lseek: c_long = 8;
const SYS_pread64: c_long = 17;
const SYS_statfs: c_long = 137;
const SYS_fstatfs: c_long = 138;
const SYS_openat: c_long = 257;
const AT_FDCWD: c_int = -100;

pub const FUTEX_WAIT: c_int = 0;
pub const FUTEX_WAKE: c_int = 1;
const FUTEX_REQUEUE: c_int = 3;
const FUTEX_CMP_REQUEUE: c_int = 4;
pub const FUTEX_WAIT_BITSET: c_int = 9;
pub const FUTEX_WAKE_BITSET: c_int = 10;
pub const FUTEX_PRIVATE_FLAG: c_int = 128;
pub const FUTEX_CLOCK_REALTIME: c_int = 256;
pub const FUTEX_CMD_MASK: c_int = !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
pub const FUTEX_BITSET_MATCH_ANY: c_int = -1;

// `WaitOnAddress` calls this, but only takes whole milliseconds.
#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn RtlWaitOnAddress(
        address: *const c_void,
        expected: *const c_void,
        size: usize,
        timeout: *const i64,
    ) -> i32;
}

fn nanos(time: timespec) -> i64 {
    time.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(time.tv_nsec)
}

unsafe fn futex_wait(address: *mut u32, expected: u32, nanos: Option<i64>) -> c_long {
    let word = &*address.cast::<AtomicU32>();
    if word.load(Ordering::SeqCst) != expected {
        return fail(EAGAIN);
    }
    let deadline = nanos.map(|nanos| now_nanos(CLOCK_MONOTONIC).saturating_add(nanos));
    loop {
        // Windows may end a wait a little early, which would make a caller
        // with a deadline spin.
        let left = deadline.map(|deadline| deadline - now_nanos(CLOCK_MONOTONIC));
        if left.is_some_and(|left| left <= 0) {
            return fail(ETIMEDOUT);
        }
        // Negative means from now on, in steps of 100 ns.
        let timeout = left.map(|left| -left.div_euclid(100) - 1);
        let timeout = timeout
            .as_ref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        if RtlWaitOnAddress(address.cast(), (&raw const expected).cast(), 4, timeout) == 0 {
            return 0;
        }
    }
}

/// How many system calls Roblox makes, to size the per-call cost a hypervisor
/// backend would pay as a VMEXIT (see `docs/windows-hypervisor.md`, Gate B).
static SYSCALLS: AtomicU64 = AtomicU64::new(0);
static FUTEX_WAITS: AtomicU64 = AtomicU64::new(0);
static FUTEX_WAKES: AtomicU64 = AtomicU64::new(0);

fn syscall_start() -> &'static Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now)
}

/// The syscall rate over the run, for the Gate B hypervisor estimate.
pub fn syscall_calls() -> String {
    let elapsed = syscall_start().elapsed().as_secs_f64().max(1e-3);
    let total = SYSCALLS.load(Ordering::Relaxed);
    let (waits, wakes) = (
        FUTEX_WAITS.load(Ordering::Relaxed),
        FUTEX_WAKES.load(Ordering::Relaxed),
    );
    format!(
        "Guest system calls: {total} in {elapsed:.0} s ({:.0}/s); futex {waits} wait + {wakes} wake = {} ({:.0}/s)",
        total as f64 / elapsed,
        waits + wakes,
        (waits + wakes) as f64 / elapsed,
    )
}

unsafe fn futex(
    address: *mut u32,
    operation: c_int,
    value: u32,
    timeout: *const timespec,
) -> c_long {
    match operation & FUTEX_CMD_MASK {
        FUTEX_WAIT | FUTEX_WAIT_BITSET => &FUTEX_WAITS,
        _ => &FUTEX_WAKES,
    }
    .fetch_add(1, Ordering::Relaxed);
    if address.is_null() {
        return fail(EFAULT);
    }
    let timeout = timeout.as_ref().map(|time| nanos(*time));
    match operation & FUTEX_CMD_MASK {
        FUTEX_WAIT => futex_wait(address, value, timeout),
        FUTEX_WAIT_BITSET => {
            let clock = if operation & FUTEX_CLOCK_REALTIME != 0 {
                CLOCK_REALTIME
            } else {
                CLOCK_MONOTONIC
            };
            futex_wait(
                address,
                value,
                timeout.map(|deadline| deadline.saturating_sub(now_nanos(clock))),
            )
        }
        FUTEX_WAKE | FUTEX_WAKE_BITSET if value <= 1 => {
            WakeByAddressSingle(address.cast());
            c_long::from(value)
        }
        // Windows cannot move waiters to another address. Waking them all is
        // allowed: they check their condition again.
        FUTEX_WAKE | FUTEX_WAKE_BITSET | FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
            WakeByAddressAll(address.cast());
            1
        }
        _ => fail(ENOSYS),
    }
}

/// Unknown calls fail as on a kernel without them.
///
/// # Safety
/// The arguments must be what Linux expects for this number.
pub unsafe extern "sysv64" fn syscall(
    number: c_long,
    first: usize,
    second: usize,
    third: usize,
    fourth: usize,
    _fifth: usize,
    _sixth: usize,
) -> c_long {
    syscall_start();
    SYSCALLS.fetch_add(1, Ordering::Relaxed);
    match number {
        SYS_futex => futex(first as _, second as c_int, third as u32, fourth as _),
        SYS_openat | SYS_read | SYS_pread64 | SYS_lseek | SYS_fstat | SYS_statfs | SYS_fstatfs
        | SYS_close => integrity_syscall(number, first, second, third, fourth),
        SYS_getpid => c_long::from(getpid()),
        SYS_gettid => c_long::from(gettid()),
        SYS_GETRANDOM => getrandom(first as _, second, third as u32) as c_long,
        SYS_MADVISE => c_long::from(madvise(first as _, second, third as c_int)),
        SYS_SCHED_YIELD => c_long::from(sched_yield()),
        SYS_GETCPU => {
            if let Some(cpu) = (first as *mut u32).as_mut() {
                *cpu = sched_getcpu() as u32;
            }
            if let Some(node) = (second as *mut u32).as_mut() {
                *node = 0;
            }
            0
        }
        _ => {
            report_unknown(number);
            fail(ENOSYS)
        }
    }
}

/// The file calls the integrity check makes straight to the kernel, around
/// libc. Nothing else reaches these by number, so each is logged with what it
/// touched and what it got, to show what the check reads before it kicks.
///
/// # Safety
/// The arguments must be what Linux expects for this number.
unsafe fn integrity_syscall(
    number: c_long,
    first: usize,
    second: usize,
    third: usize,
    fourth: usize,
) -> c_long {
    let name = |path: *const c_char| String::from_utf8_lossy(bytes(path)).into_owned();
    let (detail, result) = match number {
        SYS_openat => {
            let path = second as *const c_char;
            let absolute = !path.is_null() && *path == b'/' as c_char;
            let fd = if first as c_int == AT_FDCWD || absolute {
                c_long::from(open(path, third as c_int, fourth as mode_t))
            } else {
                fail(ENOSYS)
            };
            (format!("openat {:?}", name(path)), fd)
        }
        SYS_read => (
            format!("read fd {}, {third} bytes", first as c_int),
            read(first as c_int, second as *mut c_void, third) as c_long,
        ),
        SYS_pread64 => (
            format!(
                "pread fd {} at {}, {third} bytes",
                first as c_int, fourth as off_t
            ),
            pread(
                first as c_int,
                second as *mut c_void,
                third,
                fourth as off_t,
            ) as c_long,
        ),
        SYS_lseek => (
            format!(
                "lseek fd {} to {} whence {}",
                first as c_int, second as off_t, third as c_int
            ),
            lseek(first as c_int, second as off_t, third as c_int),
        ),
        SYS_fstat => (
            format!("fstat fd {}", first as c_int),
            c_long::from(super::files::fstat(first as c_int, second as *mut stat)),
        ),
        SYS_statfs => (
            format!("statfs {:?}", name(first as *const c_char)),
            c_long::from(guest_statfs(first as *const c_char, second as *mut statfs)),
        ),
        SYS_fstatfs => (
            format!("fstatfs fd {}", first as c_int),
            c_long::from(super::files::fstatfs(first as c_int, second as *mut statfs)),
        ),
        _ => (
            format!("close fd {}", first as c_int),
            c_long::from(close(first as c_int)),
        ),
    };
    crate::logger::info(&format!("Integrity check: {detail} = {result}"));
    result
}

fn report_unknown(number: c_long) {
    static SEEN: std::sync::Mutex<Vec<c_long>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !seen.contains(&number) {
        seen.push(number);
        crate::logger::info(&format!(
            "Roblox used Linux system call {number}, which Windows lacks"
        ));
    }
}

/// # Safety
/// `buffer` has `length` bytes.
pub unsafe extern "sysv64" fn getrandom(buffer: *mut c_void, length: usize, _flags: u32) -> isize {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    let length = length.min(1 << 30);
    let result = BCryptGenRandom(
        std::ptr::null_mut(),
        buffer.cast(),
        length as u32,
        BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    );
    if result < 0 {
        return fail::<i64>(EIO) as isize;
    }
    length as isize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn futexes_check_the_word_wait_and_wake() {
        unsafe {
            let word = AtomicU32::new(1);
            let address = word.as_ptr() as usize;
            let short = timespec {
                tv_sec: 0,
                tv_nsec: 2_000_000,
            };
            let wait = |value, time: *const timespec| {
                syscall(
                    SYS_futex,
                    address,
                    FUTEX_WAIT as usize,
                    value,
                    time as usize,
                    0,
                    0,
                )
            };
            assert_eq!(wait(2, std::ptr::null()), -1);
            assert_eq!(*__errno_location(), EAGAIN);
            let start = std::time::Instant::now();
            assert_eq!(wait(1, &short), -1);
            assert_eq!(*__errno_location(), ETIMEDOUT);
            assert!(start.elapsed() >= std::time::Duration::from_millis(2));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while word.load(Ordering::SeqCst) == 1 {
                        wait(1, std::ptr::null());
                    }
                });
                std::thread::sleep(std::time::Duration::from_millis(5));
                word.store(2, Ordering::SeqCst);
                syscall(SYS_futex, address, FUTEX_WAKE as usize, 1, 0, 0, 0);
            });
            assert_eq!(syscall(9999, 0, 0, 0, 0, 0, 0), -1);
            assert_eq!(*__errno_location(), ENOSYS);
        }
    }
}
