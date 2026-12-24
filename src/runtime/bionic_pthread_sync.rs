// SPDX-License-Identifier: Apache-2.0

//! Bionic futex-backed mutex and condition-variable ABI.

use super::bionic_pthread::current_tid as tid;
use super::errno;
use super::vulkan_slow::{wait, wakes, Work};
#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicU16, AtomicU32, Ordering};

const MUTEX_SIZE: usize = 40;
const COND_SIZE: usize = 48;
const MUTEX_DESTROYED: u16 = 0xffff;
const MUTEX_TYPE_SHIFT: u16 = 14;
const MUTEX_TYPE_MASK: u16 = 0x3;
const MUTEX_SHARED: u16 = 1 << 13;
const MUTEX_STATE_MASK: u16 = 0x3;
const MUTEX_UNLOCKED: u16 = 0;
const MUTEX_LOCKED: u16 = 1;
const MUTEX_CONTENDED: u16 = 2;
const MUTEX_COUNTER_MASK: u16 = 0x1ffc;
const MUTEX_COUNTER_ONE: u16 = 1 << 2;
const MUTEX_TYPE_FIELD_MASK: u16 = MUTEX_TYPE_MASK << MUTEX_TYPE_SHIFT;
const MUTEX_TYPE_NORMAL: u16 = 0;
const MUTEX_TYPE_RECURSIVE: u16 = 1 << MUTEX_TYPE_SHIFT;
const MUTEX_TYPE_ERRORCHECK: u16 = 2 << MUTEX_TYPE_SHIFT;
const MUTEX_TYPE_PI: u16 = MUTEX_TYPE_FIELD_MASK;
const MUTEX_ATTR_TYPE_MASK: i64 = 0x0f;
const COND_SHARED: u32 = 1;
const COND_CLOCK: u32 = 2;
const COND_STEP: u32 = 4;
const COND_FLAGS: u32 = COND_SHARED | COND_CLOCK;
const COND_DESTROYED: u32 = 0xdeadc04d;
const CONDATTR_DESTROYED: u32 = 0xdeada11d;
const FUTEX_WAKE_PRIVATE: c_int = libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_WAIT_PRIVATE: c_int = libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG;
/// Reads before a park: Roblox oversubscribes the CPU, where a park's syscall
/// and context switch cost more than briefly watching a short critical section.
const LOCK_SPINS: usize = 64;

unsafe fn invalid(pointer: *const c_void) -> bool {
    pointer.is_null() || (pointer as usize) < 4096
}

unsafe fn load16(pointer: *mut c_void) -> u16 {
    (&*pointer.cast::<AtomicU16>()).load(Ordering::Relaxed)
}

unsafe fn store16(pointer: *mut c_void, value: u16, ordering: Ordering) {
    (&*pointer.cast::<AtomicU16>()).store(value, ordering);
}

unsafe fn exchange16(pointer: *mut c_void, value: u16, ordering: Ordering) -> u16 {
    (&*pointer.cast::<AtomicU16>()).swap(value, ordering)
}

unsafe fn add16(pointer: *mut c_void, value: u16, ordering: Ordering) -> u16 {
    (&*pointer.cast::<AtomicU16>()).fetch_add(value, ordering)
}

unsafe fn sub16(pointer: *mut c_void, value: u16, ordering: Ordering) -> u16 {
    (&*pointer.cast::<AtomicU16>()).fetch_sub(value, ordering)
}

unsafe fn cas16(
    pointer: *mut c_void,
    expected: &mut u16,
    desired: u16,
    success: Ordering,
    failure: Ordering,
) -> bool {
    match (&*pointer.cast::<AtomicU16>()).compare_exchange(*expected, desired, success, failure) {
        Ok(_) => true,
        Err(actual) => {
            *expected = actual;
            false
        }
    }
}

unsafe fn load32(pointer: *mut c_void) -> u32 {
    (&*pointer.cast::<AtomicU32>()).load(Ordering::Relaxed)
}

unsafe fn store32(pointer: *mut c_void, value: u32, ordering: Ordering) {
    (&*pointer.cast::<AtomicU32>()).store(value, ordering);
}

unsafe fn add32(pointer: *mut c_void, value: u32, ordering: Ordering) -> u32 {
    (&*pointer.cast::<AtomicU32>()).fetch_add(value, ordering)
}

unsafe fn cas32(
    pointer: *mut c_void,
    expected: &mut u32,
    desired: u32,
    success: Ordering,
    failure: Ordering,
) -> bool {
    match (&*pointer.cast::<AtomicU32>()).compare_exchange(*expected, desired, success, failure) {
        Ok(_) => true,
        Err(actual) => {
            *expected = actual;
            false
        }
    }
}

unsafe fn load_owner(pointer: *mut c_void) -> i32 {
    (&*pointer.cast::<AtomicI32>()).load(Ordering::Relaxed)
}

unsafe fn store_owner(pointer: *mut c_void, value: i32) {
    (&*pointer.cast::<AtomicI32>()).store(value, Ordering::Relaxed);
}

unsafe fn mutex_state(mutex: *mut c_void) -> *mut c_void {
    mutex
}

unsafe fn mutex_owner(mutex: *mut c_void) -> *mut c_void {
    mutex.cast::<u8>().add(4).cast()
}

unsafe fn futex(
    address: *mut u32,
    operation: c_int,
    value: u32,
    timeout: *const libc::timespec,
    bitset: u32,
) -> c_int {
    libc::syscall(
        libc::SYS_futex,
        address as usize,
        operation as usize,
        value as usize,
        timeout as usize,
        0_usize,
        bitset as usize,
    ) as c_int
}

unsafe fn mutex_futex(mutex: *mut c_void, operation: c_int, expected: u16, shared: bool) -> c_int {
    let operation = if shared {
        operation
    } else {
        operation | libc::FUTEX_PRIVATE_FLAG
    };
    futex(mutex.cast(), operation, expected as u32, ptr::null(), 0)
}

unsafe fn normal_trylock(state: *mut c_void, shared: u16) -> c_int {
    let mut expected = shared;
    if cas16(
        state,
        &mut expected,
        shared | MUTEX_LOCKED,
        Ordering::Acquire,
        Ordering::Relaxed,
    ) {
        0
    } else {
        libc::EBUSY
    }
}

unsafe fn normal_lock(mutex: *mut c_void, shared: u16) -> c_int {
    let state = mutex_state(mutex);
    if normal_trylock(state, shared) == 0 {
        return 0;
    }
    // Test-and-test-and-set, so a spinning waiter only writes the line once it
    // reads the lock free, instead of bouncing it between cores on every try.
    for _ in 0..LOCK_SPINS {
        if load16(state) == shared && normal_trylock(state, shared) == 0 {
            return 0;
        }
        std::hint::spin_loop();
    }
    let unlocked = shared;
    let contended = shared | MUTEX_CONTENDED;
    wait(mutex as usize, Work::Locks, || loop {
        let old = exchange16(state, contended, Ordering::Acquire);
        if old == unlocked {
            return 0;
        }
        mutex_futex(mutex, libc::FUTEX_WAIT, contended, shared != 0);
    })
}

unsafe fn normal_unlock(mutex: *mut c_void, shared: u16) {
    let state = mutex_state(mutex);
    let unlocked = shared;
    let contended = shared | MUTEX_CONTENDED;
    let old = exchange16(state, unlocked, Ordering::Release);
    if old == contended {
        wakes(mutex as usize);
        mutex_futex(mutex, libc::FUTEX_WAKE, 1, shared != 0);
    }
}

unsafe fn recursive_increment(state: *mut c_void, old: u16) -> c_int {
    if old & MUTEX_COUNTER_MASK == MUTEX_COUNTER_MASK {
        return libc::EAGAIN;
    }
    add16(state, MUTEX_COUNTER_ONE, Ordering::Relaxed);
    0
}

unsafe fn owned_lock(mutex: *mut c_void, mut old: u16) -> c_int {
    let state = mutex_state(mutex);
    let owner = mutex_owner(mutex);
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    let shared = old & MUTEX_SHARED;
    let tid = tid();
    if tid == load_owner(owner) {
        if kind == MUTEX_TYPE_ERRORCHECK {
            return libc::EDEADLK;
        }
        return recursive_increment(state, old);
    }
    let unlocked = kind | shared;
    let locked = kind | shared | MUTEX_LOCKED;
    let contended = kind | shared | MUTEX_CONTENDED;
    if old == unlocked
        && cas16(
            state,
            &mut old,
            locked,
            Ordering::Acquire,
            Ordering::Relaxed,
        )
    {
        store_owner(owner, tid);
        return 0;
    }
    loop {
        if old == unlocked {
            if cas16(
                state,
                &mut old,
                contended,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                store_owner(owner, tid);
                return 0;
            }
            continue;
        }
        if old & MUTEX_STATE_MASK == MUTEX_LOCKED {
            let desired = old ^ (MUTEX_CONTENDED ^ MUTEX_LOCKED);
            if !cas16(
                state,
                &mut old,
                desired,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                continue;
            }
            old = desired;
        }
        wait(mutex as usize, Work::Locks, || {
            mutex_futex(mutex, libc::FUTEX_WAIT, old, shared != 0)
        });
        old = load16(state);
    }
}

unsafe fn owned_trylock(mutex: *mut c_void, mut old: u16) -> c_int {
    let state = mutex_state(mutex);
    let owner = mutex_owner(mutex);
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    let tid = tid();
    if tid == load_owner(owner) {
        if kind == MUTEX_TYPE_ERRORCHECK {
            return libc::EBUSY;
        }
        return recursive_increment(state, old);
    }
    let shared = old & MUTEX_SHARED;
    let unlocked = kind | shared;
    let locked = kind | shared | MUTEX_LOCKED;
    old = unlocked;
    if cas16(
        state,
        &mut old,
        locked,
        Ordering::Acquire,
        Ordering::Relaxed,
    ) {
        store_owner(owner, tid);
        return 0;
    }
    libc::EBUSY
}

unsafe fn owned_unlock(mutex: *mut c_void, old: u16) -> c_int {
    let state = mutex_state(mutex);
    let owner = mutex_owner(mutex);
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    let shared = old & MUTEX_SHARED;
    if tid() != load_owner(owner) {
        return libc::EPERM;
    }
    if old & MUTEX_COUNTER_MASK != 0 {
        sub16(state, MUTEX_COUNTER_ONE, Ordering::Relaxed);
        return 0;
    }
    store_owner(owner, 0);
    let unlocked = kind | shared;
    let previous = exchange16(state, unlocked, Ordering::Release);
    if previous & MUTEX_STATE_MASK == MUTEX_CONTENDED {
        wakes(mutex as usize);
        mutex_futex(mutex, libc::FUTEX_WAKE, 1, shared != 0);
    }
    0
}

fn mutex_kind_from_attr(attr: *const i64) -> i32 {
    if attr.is_null() {
        return 0;
    }
    let attributes = unsafe { *attr };
    let kind = (attributes & MUTEX_ATTR_TYPE_MASK) as i32;
    if (0..=2).contains(&kind) {
        kind
    } else {
        -1
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_mutexattr_init_ffi(attr: *mut i64) -> c_int {
    if invalid(attr.cast()) {
        return libc::EINVAL;
    }
    *attr = 0;
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_mutexattr_destroy_ffi(attr: *mut i64) -> c_int {
    if invalid(attr.cast()) {
        return libc::EINVAL;
    }
    *attr = -1;
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_mutexattr_settype_ffi(
    attr: *mut i64,
    kind: c_int,
) -> c_int {
    if invalid(attr.cast()) || !(0..=2).contains(&kind) {
        return libc::EINVAL;
    }
    *attr = (*attr & !MUTEX_ATTR_TYPE_MASK) | kind as i64;
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_mutex_init_ffi(
    mutex: *mut c_void,
    attr: *const i64,
) -> c_int {
    if invalid(mutex) {
        return if mutex.is_null() { libc::EINVAL } else { 0 };
    }
    if !attr.is_null() && invalid(attr.cast()) {
        return libc::EINVAL;
    }
    let kind = mutex_kind_from_attr(attr);
    if kind < 0 {
        return libc::EINVAL;
    }
    ptr::write_bytes(mutex.cast::<u8>(), 0, MUTEX_SIZE);
    store16(
        mutex_state(mutex),
        ((kind as u16) & MUTEX_TYPE_MASK) << MUTEX_TYPE_SHIFT,
        Ordering::Relaxed,
    );
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_mutex_destroy_ffi(mutex: *mut c_void) -> c_int {
    if invalid(mutex) {
        return if mutex.is_null() { libc::EINVAL } else { 0 };
    }
    let state = mutex_state(mutex);
    let mut old = load16(state);
    if old == MUTEX_DESTROYED || old & MUTEX_STATE_MASK != MUTEX_UNLOCKED {
        return libc::EBUSY;
    }
    if cas16(
        state,
        &mut old,
        MUTEX_DESTROYED,
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        0
    } else {
        libc::EBUSY
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_mutex_lock_ffi(mutex: *mut c_void) -> c_int {
    if invalid(mutex) {
        return if mutex.is_null() { libc::EINVAL } else { 0 };
    }
    let state = mutex_state(mutex);
    let old = load16(state);
    if old == MUTEX_DESTROYED {
        return libc::EBUSY;
    }
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    if kind == MUTEX_TYPE_PI {
        return libc::EINVAL;
    }
    if kind == MUTEX_TYPE_NORMAL {
        normal_lock(mutex, old & MUTEX_SHARED)
    } else {
        owned_lock(mutex, old)
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_mutex_trylock_ffi(mutex: *mut c_void) -> c_int {
    if invalid(mutex) {
        return if mutex.is_null() { libc::EINVAL } else { 0 };
    }
    let state = mutex_state(mutex);
    let old = load16(state);
    if old == MUTEX_DESTROYED {
        return libc::EBUSY;
    }
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    if kind == MUTEX_TYPE_PI {
        return libc::EINVAL;
    }
    if kind == MUTEX_TYPE_NORMAL {
        normal_trylock(state, old & MUTEX_SHARED)
    } else {
        owned_trylock(mutex, old)
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_mutex_unlock_ffi(mutex: *mut c_void) -> c_int {
    if invalid(mutex) {
        return 0;
    }
    let state = mutex_state(mutex);
    let old = load16(state);
    if old == MUTEX_DESTROYED {
        return libc::EBUSY;
    }
    let kind = old & MUTEX_TYPE_FIELD_MASK;
    if kind == MUTEX_TYPE_PI {
        return libc::EINVAL;
    }
    if kind == MUTEX_TYPE_NORMAL {
        normal_unlock(mutex, old & MUTEX_SHARED);
        0
    } else {
        owned_unlock(mutex, old)
    }
}

unsafe fn cond_state(cond: *mut c_void) -> *mut c_void {
    cond
}

unsafe fn cond_pulse(cond: *mut c_void, waiters: c_int) -> c_int {
    let state = cond_state(cond);
    wakes(cond as usize);
    let previous = add32(state, COND_STEP, Ordering::Relaxed);
    let operation = if previous & COND_SHARED != 0 {
        libc::FUTEX_WAKE
    } else {
        FUTEX_WAKE_PRIVATE
    };
    futex(state.cast(), operation, waiters as u32, ptr::null(), 0);
    0
}

unsafe fn cond_timedwait(
    cond: *mut c_void,
    mutex: *mut c_void,
    realtime: bool,
    deadline: *const libc::timespec,
) -> c_int {
    let state = cond_state(cond);
    let old = load32(state);
    let unlock_result = bionic_pthread_mutex_unlock_ffi(mutex);
    if unlock_result != 0 {
        return unlock_result;
    }
    let shared = old & COND_SHARED != 0;
    let result = loop {
        let (operation, bitset): (c_int, u32) = if deadline.is_null() {
            (
                if shared {
                    libc::FUTEX_WAIT
                } else {
                    FUTEX_WAIT_PRIVATE
                },
                0,
            )
        } else {
            let mut operation = if shared {
                libc::FUTEX_WAIT_BITSET
            } else {
                libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG
            };
            if realtime {
                operation |= libc::FUTEX_CLOCK_REALTIME;
            }
            (operation, libc::FUTEX_BITSET_MATCH_ANY as u32)
        };
        let rc = wait(cond as usize, Work::Others, || {
            futex(state.cast(), operation, old, deadline, bitset)
        });
        if rc == 0 || errno::last() == libc::EAGAIN {
            break 0;
        }
        if errno::last() == libc::EINTR {
            continue;
        }
        break if errno::last() == libc::ETIMEDOUT {
            libc::ETIMEDOUT
        } else if errno::last() != 0 {
            errno::last()
        } else {
            libc::EINVAL
        };
    };
    let lock_result = bionic_pthread_mutex_lock_ffi(mutex);
    if lock_result != 0 {
        return lock_result;
    }
    result
}

pub unsafe extern "sysv64" fn bionic_pthread_condattr_init_ffi(attr: *mut c_void) -> c_int {
    if invalid(attr) {
        return libc::EINVAL;
    }
    ptr::write_bytes(attr.cast::<u8>(), 0, 8);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_condattr_destroy_ffi(attr: *mut c_void) -> c_int {
    if invalid(attr) {
        return libc::EINVAL;
    }
    ptr::write_bytes(attr.cast::<u8>(), 0, 8);
    store32(attr, CONDATTR_DESTROYED, Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_condattr_setclock_ffi(
    attr: *mut c_void,
    clock: libc::clockid_t,
) -> c_int {
    if invalid(attr) || (clock != libc::CLOCK_MONOTONIC && clock != libc::CLOCK_REALTIME) {
        return libc::EINVAL;
    }
    let flags = (load32(attr) & !COND_CLOCK) | ((clock as u32) << 1);
    store32(attr, flags, Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_init_ffi(
    cond: *mut c_void,
    attr: *const c_void,
) -> c_int {
    if invalid(cond) {
        return if cond.is_null() { libc::EINVAL } else { 0 };
    }
    if !attr.is_null() && invalid(attr) {
        return libc::EINVAL;
    }
    let flags = if attr.is_null() {
        0
    } else {
        load32(attr as *mut c_void) & COND_FLAGS
    };
    ptr::write_bytes(cond.cast::<u8>(), 0, COND_SIZE);
    store32(cond_state(cond), flags, Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_destroy_ffi(cond: *mut c_void) -> c_int {
    if invalid(cond) {
        return if cond.is_null() { libc::EINVAL } else { 0 };
    }
    store32(cond_state(cond), COND_DESTROYED, Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_signal_ffi(cond: *mut c_void) -> c_int {
    if invalid(cond) {
        return if cond.is_null() { libc::EINVAL } else { 0 };
    }
    cond_pulse(cond, 1)
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_broadcast_ffi(cond: *mut c_void) -> c_int {
    if invalid(cond) {
        return if cond.is_null() { libc::EINVAL } else { 0 };
    }
    cond_pulse(cond, c_int::MAX)
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_wait_ffi(
    cond: *mut c_void,
    mutex: *mut c_void,
) -> c_int {
    if invalid(cond) || invalid(mutex) {
        return 0;
    }
    cond_timedwait(cond, mutex, false, ptr::null())
}

pub unsafe extern "sysv64" fn bionic_pthread_cond_timedwait_ffi(
    cond: *mut c_void,
    mutex: *mut c_void,
    deadline: *const libc::timespec,
) -> c_int {
    if invalid(cond) || invalid(mutex) {
        return libc::ETIMEDOUT;
    }
    if deadline.is_null() {
        return libc::EINVAL;
    }
    let realtime = load32(cond_state(cond)) & COND_CLOCK == 0;
    cond_timedwait(cond, mutex, realtime, deadline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_supports_normal_and_recursive_modes() {
        unsafe {
            let mut mutex = [0_u8; MUTEX_SIZE];
            let pointer = mutex.as_mut_ptr().cast();
            assert_eq!(bionic_pthread_mutex_init_ffi(pointer, ptr::null()), 0);
            assert_eq!(bionic_pthread_mutex_lock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_mutex_trylock_ffi(pointer), libc::EBUSY);
            assert_eq!(bionic_pthread_mutex_unlock_ffi(pointer), 0);
            let attr = 1_i64;
            assert_eq!(bionic_pthread_mutex_init_ffi(pointer, &attr), 0);
            assert_eq!(bionic_pthread_mutex_lock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_mutex_lock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_mutex_unlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_mutex_unlock_ffi(pointer), 0);
        }
    }

    #[test]
    fn condition_variables_use_guest_state_words() {
        unsafe {
            let mut cond = [0_u8; COND_SIZE];
            let pointer = cond.as_mut_ptr().cast();
            assert_eq!(bionic_pthread_cond_init_ffi(pointer, ptr::null()), 0);
            assert_eq!(load32(cond_state(pointer)), 0);
            assert_eq!(bionic_pthread_cond_signal_ffi(pointer), 0);
            assert_eq!(load32(cond_state(pointer)), COND_STEP);
            assert_eq!(bionic_pthread_cond_broadcast_ffi(pointer), 0);
            assert_eq!(load32(cond_state(pointer)), COND_STEP * 2);
            assert_eq!(bionic_pthread_cond_destroy_ffi(pointer), 0);
            assert_eq!(load32(cond_state(pointer)), COND_DESTROYED);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_uncontended_recursive_mutex() {
        let mut storage = [0_u64; MUTEX_SIZE / 8];
        let mutex = storage.as_mut_ptr().cast();
        let attr = 1_i64;
        unsafe {
            assert_eq!(bionic_pthread_mutex_init_ffi(mutex, &attr), 0);
            let start = std::time::Instant::now();
            for _ in 0..2_000_000 {
                bionic_pthread_mutex_lock_ffi(mutex);
                bionic_pthread_mutex_unlock_ffi(mutex);
            }
            println!("recursive mutex pair: {:?}/op", start.elapsed() / 2_000_000);
        }
    }
}
