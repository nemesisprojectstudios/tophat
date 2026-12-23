// SPDX-License-Identifier: Apache-2.0

//! Bionic once, rwlock and semaphore guest-word implementations.

use super::bionic_pthread::current_tid as tid;
use super::errno;
use super::vulkan_slow::{changes_soon, wait, wakes, Work};
#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

const RWLOCK_SIZE: usize = 56;
const SEM_SIZE: usize = 16;
const RWLOCK_WRITER: i32 = 1 << 31;
const RWLOCK_PENDING_WRITERS: i32 = 1 << 1;
const RWLOCK_PENDING_READERS: i32 = 1;
const RWLOCK_READER_STEP: i32 = 1 << 2;
const RWLOCK_PENDING_MASK: i32 = RWLOCK_PENDING_WRITERS | RWLOCK_PENDING_READERS;
const SEM_VALUE_MASK: u32 = 0xffff_fffe;
const SEM_ONE: u32 = 2;
const SEM_MINUS_ONE: u32 = SEM_VALUE_MASK;
const SEM_VALUE_MAX: i32 = i32::MAX;
const FUTEX_WAIT_PRIVATE: c_int = libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG;

unsafe fn invalid(pointer: *const c_void) -> bool {
    pointer.is_null() || (pointer as usize) < 4096
}

unsafe fn load_i32(pointer: *mut c_void) -> i32 {
    (&*pointer.cast::<AtomicI32>()).load(Ordering::Relaxed)
}

unsafe fn store_i32(pointer: *mut c_void, value: i32, ordering: Ordering) {
    (&*pointer.cast::<AtomicI32>()).store(value, ordering);
}

unsafe fn cas_i32(
    pointer: *mut c_void,
    expected: &mut i32,
    desired: i32,
    success: Ordering,
    failure: Ordering,
) -> bool {
    match (&*pointer.cast::<AtomicI32>()).compare_exchange(*expected, desired, success, failure) {
        Ok(_) => true,
        Err(actual) => {
            *expected = actual;
            false
        }
    }
}

unsafe fn fetch_and_i32(pointer: *mut c_void, value: i32, ordering: Ordering) -> i32 {
    (&*pointer.cast::<AtomicI32>()).fetch_and(value, ordering)
}

unsafe fn fetch_sub_i32(pointer: *mut c_void, value: i32, ordering: Ordering) -> i32 {
    (&*pointer.cast::<AtomicI32>()).fetch_sub(value, ordering)
}

unsafe fn load_u32(pointer: *mut c_void) -> u32 {
    (&*pointer.cast::<AtomicU32>()).load(Ordering::Relaxed)
}

unsafe fn store_u32(pointer: *mut c_void, value: u32, ordering: Ordering) {
    (&*pointer.cast::<AtomicU32>()).store(value, ordering);
}

unsafe fn cas_u32(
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

unsafe fn futex(address: *mut u32, operation: c_int, value: u32, private: bool) -> c_int {
    let operation = if private {
        operation | libc::FUTEX_PRIVATE_FLAG
    } else {
        operation
    };
    libc::syscall(
        libc::SYS_futex,
        address as usize,
        operation as usize,
        value as usize,
        0_usize,
        0_usize,
        0_usize,
    ) as c_int
}

pub unsafe extern "sysv64" fn bionic_pthread_once_ffi(
    once: *mut c_void,
    initializer: Option<unsafe extern "sysv64" fn()>,
) -> c_int {
    let Some(initializer) = initializer else {
        return libc::EINVAL;
    };
    if invalid(once) {
        return libc::EINVAL;
    }
    let word = once.cast::<u32>();
    let mut old = (&*once.cast::<AtomicU32>()).load(Ordering::Acquire);
    loop {
        if old == 2 {
            return 0;
        }
        if !cas_u32(once, &mut old, 1, Ordering::Acquire, Ordering::Acquire) {
            continue;
        }
        if old == 0 {
            initializer();
            store_u32(once, 2, Ordering::Release);
            futex(word, libc::FUTEX_WAKE, i32::MAX as u32, true);
            return 0;
        }
        futex(word, FUTEX_WAIT_PRIVATE, old, true);
        old = (&*once.cast::<AtomicU32>()).load(Ordering::Acquire);
    }
}

unsafe fn rwlock_state(rwlock: *mut c_void) -> *mut c_void {
    rwlock
}

unsafe fn rwlock_writer(rwlock: *mut c_void) -> *mut c_void {
    rwlock.cast::<u8>().add(4).cast()
}

unsafe fn owned_by_writer(state: i32) -> bool {
    state < 0
}

unsafe fn owned_by_readers(state: i32) -> bool {
    state >= RWLOCK_READER_STEP
}

unsafe fn try_rdlock(state: *mut c_void) -> c_int {
    let mut old = load_i32(state);
    while !owned_by_writer(old) {
        let new = old + RWLOCK_READER_STEP;
        if !owned_by_readers(new) {
            return libc::EAGAIN;
        }
        if cas_i32(state, &mut old, new, Ordering::Acquire, Ordering::Relaxed) {
            return 0;
        }
    }
    libc::EBUSY
}

unsafe fn try_wrlock(rwlock: *mut c_void) -> c_int {
    let state = rwlock_state(rwlock);
    let mut old = load_i32(state);
    while !owned_by_writer(old) && !owned_by_readers(old) {
        let new = old | RWLOCK_WRITER;
        if cas_i32(state, &mut old, new, Ordering::Acquire, Ordering::Relaxed) {
            store_i32(rwlock_writer(rwlock), tid(), Ordering::Relaxed);
            return 0;
        }
    }
    libc::EBUSY
}

pub unsafe extern "sysv64" fn bionic_pthread_rwlock_init_ffi(
    rwlock: *mut c_void,
    _attr: *const c_void,
) -> c_int {
    if invalid(rwlock) {
        return libc::EINVAL;
    }
    ptr::write_bytes(rwlock.cast::<u8>(), 0, RWLOCK_SIZE);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_rwlock_destroy_ffi(rwlock: *mut c_void) -> c_int {
    if rwlock.is_null() {
        return libc::EINVAL;
    }
    let state = load_i32(rwlock_state(rwlock));
    if state & !RWLOCK_PENDING_MASK != 0 {
        libc::EBUSY
    } else {
        0
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_rwlock_rdlock_ffi(rwlock: *mut c_void) -> c_int {
    if invalid(rwlock) {
        return libc::EINVAL;
    }
    let state = rwlock_state(rwlock);
    if try_rdlock(state) == 0 {
        return 0;
    }
    loop {
        let result = try_rdlock(state);
        if result == 0 || result == libc::EAGAIN {
            return result;
        }
        let mut old = load_i32(state);
        if !owned_by_writer(old) {
            continue;
        }
        let pending = old | RWLOCK_PENDING_READERS;
        if !cas_i32(
            state,
            &mut old,
            pending,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            continue;
        }
        wait(state as usize, Work::Locks, || {
            futex(state.cast(), libc::FUTEX_WAIT, pending as u32, true)
        });
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_rwlock_wrlock_ffi(rwlock: *mut c_void) -> c_int {
    if invalid(rwlock) {
        return libc::EINVAL;
    }
    if load_i32(rwlock_writer(rwlock)) == tid() {
        return libc::EDEADLK;
    }
    if try_wrlock(rwlock) == 0 {
        return 0;
    }
    let state = rwlock_state(rwlock);
    loop {
        if try_wrlock(rwlock) == 0 {
            return 0;
        }
        let mut old = load_i32(state);
        if !owned_by_writer(old) && !owned_by_readers(old) {
            continue;
        }
        let pending = old | RWLOCK_PENDING_WRITERS;
        if !cas_i32(
            state,
            &mut old,
            pending,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            continue;
        }
        wait(state as usize, Work::Locks, || {
            futex(state.cast(), libc::FUTEX_WAIT, pending as u32, true)
        });
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_rwlock_unlock_ffi(rwlock: *mut c_void) -> c_int {
    if invalid(rwlock) {
        return libc::EINVAL;
    }
    let state = rwlock_state(rwlock);
    let mut old = load_i32(state);
    if owned_by_writer(old) {
        if load_i32(rwlock_writer(rwlock)) != tid() {
            return libc::EPERM;
        }
        store_i32(rwlock_writer(rwlock), 0, Ordering::Relaxed);
        old = fetch_and_i32(state, !RWLOCK_WRITER, Ordering::Release);
    } else if owned_by_readers(old) {
        old = fetch_sub_i32(state, RWLOCK_READER_STEP, Ordering::Release);
        if old >> 2 != 1 {
            return 0;
        }
    } else {
        return libc::EPERM;
    }
    // Waiters only publish a pending bit while the lock is owned, so the final
    // unlock sees every sleeper. Clearing before the wake makes late ones retry.
    if old & RWLOCK_PENDING_MASK != 0 {
        fetch_and_i32(state, !RWLOCK_PENDING_MASK, Ordering::Relaxed);
        wakes(state as usize);
        futex(state.cast(), libc::FUTEX_WAKE, i32::MAX as u32, true);
    }
    0
}

unsafe fn sem_count(semaphore: *mut c_void) -> *mut c_void {
    semaphore.cast()
}

fn sem_value(encoded: u32) -> i32 {
    (encoded as i32) >> 1
}

fn sem_encode(value: u32) -> u32 {
    (value << 1) & SEM_VALUE_MASK
}

unsafe fn sem_dec(count: *mut c_void) -> i32 {
    let mut old = load_u32(count);
    loop {
        if sem_value(old) < 0 {
            break;
        }
        let desired = old.wrapping_sub(SEM_ONE) & SEM_VALUE_MASK;
        if cas_u32(
            count,
            &mut old,
            desired,
            Ordering::SeqCst,
            Ordering::Relaxed,
        ) {
            break;
        }
    }
    sem_value(old)
}

unsafe fn sem_inc(count: *mut c_void) -> i32 {
    let mut old = load_u32(count);
    let mut new;
    loop {
        let value = sem_value(old);
        if value == SEM_VALUE_MAX {
            break;
        }
        new = if value < 0 {
            SEM_ONE
        } else {
            (old + SEM_ONE) & SEM_VALUE_MASK
        };
        if cas_u32(count, &mut old, new, Ordering::SeqCst, Ordering::Relaxed) {
            break;
        }
    }
    sem_value(old)
}

/// Passes everything on. Roblox's own locks wait through this call.
pub unsafe extern "sysv64" fn bionic_syscall_ffi(
    number: libc::c_long,
    first: usize,
    second: usize,
    third: usize,
    fourth: usize,
    fifth: usize,
    sixth: usize,
) -> libc::c_long {
    let run = || libc::syscall(number, first, second, third, fourth, fifth, sixth);
    if number != libc::SYS_futex {
        return run();
    }
    match second as c_int & libc::FUTEX_CMD_MASK {
        libc::FUTEX_WAIT | libc::FUTEX_WAIT_BITSET => wait(first, Work::Others, || {
            if changes_soon(first as *const u32, third as u32) {
                // What the kernel answers when the word changed before the wait.
                errno::set(libc::EAGAIN);
                return -1;
            }
            run()
        }),
        libc::FUTEX_WAKE | libc::FUTEX_WAKE_BITSET => {
            wakes(first);
            run()
        }
        _ => run(),
    }
}

pub unsafe extern "sysv64" fn bionic_nanosleep_ffi(
    time: *const libc::timespec,
    remaining: *mut libc::timespec,
) -> c_int {
    wait(0, Work::Others, || libc::nanosleep(time, remaining))
}

pub unsafe extern "sysv64" fn bionic_sem_init_ffi(
    semaphore: *mut c_void,
    process_shared: c_int,
    value: u32,
) -> c_int {
    if semaphore.is_null() || process_shared != 0 || value as i64 > SEM_VALUE_MAX as i64 {
        errno::set(libc::EINVAL);
        return -1;
    }
    store_u32(sem_count(semaphore), sem_encode(value), Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_sem_destroy_ffi(semaphore: *mut c_void) -> c_int {
    if semaphore.is_null() {
        errno::set(libc::EINVAL);
        -1
    } else {
        0
    }
}

pub unsafe extern "sysv64" fn bionic_sem_wait_ffi(semaphore: *mut c_void) -> c_int {
    if semaphore.is_null() {
        errno::set(libc::EINVAL);
        return -1;
    }
    let count = sem_count(semaphore);
    loop {
        if sem_dec(count) > 0 {
            return 0;
        }
        let rc = wait(count as usize, Work::Others, || {
            futex(count.cast(), libc::FUTEX_WAIT, SEM_MINUS_ONE, true)
        });
        if rc != 0 && errno::last() == libc::EINTR {
            continue;
        }
    }
}

pub unsafe extern "sysv64" fn bionic_sem_post_ffi(semaphore: *mut c_void) -> c_int {
    if semaphore.is_null() {
        errno::set(libc::EINVAL);
        return -1;
    }
    let count = sem_count(semaphore);
    let old = sem_inc(count);
    if old < 0 {
        wakes(count as usize);
        futex(count.cast(), libc::FUTEX_WAKE, i32::MAX as u32, true);
    } else if old == SEM_VALUE_MAX {
        errno::set(libc::EOVERFLOW);
        return -1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_calls_keep_their_result_and_error() {
        unsafe {
            let pid = bionic_syscall_ffi(libc::SYS_getpid, 0, 0, 0, 0, 0, 0);
            assert_eq!(pid, libc::c_long::from(libc::getpid()));
            // The word is not 1, so the kernel refuses to wait.
            let word = 0_u32;
            let address = &word as *const u32 as usize;
            let wait = FUTEX_WAIT_PRIVATE as usize;
            assert_eq!(
                bionic_syscall_ffi(libc::SYS_futex, address, wait, 1, 0, 0, 0),
                -1
            );
            assert_eq!(errno::last(), libc::EAGAIN);
        }
    }

    #[test]
    fn once_runs_only_the_first_initializer() {
        unsafe extern "sysv64" fn initialize() {}
        unsafe {
            let mut once = 0_u32;
            let pointer = (&mut once as *mut u32).cast();
            assert_eq!(bionic_pthread_once_ffi(pointer, Some(initialize)), 0);
            assert_eq!(once, 2);
            assert_eq!(bionic_pthread_once_ffi(pointer, Some(initialize)), 0);
        }
    }

    #[test]
    fn rwlock_supports_reader_and_writer_transitions() {
        unsafe {
            let mut storage = [0_u8; RWLOCK_SIZE];
            let pointer = storage.as_mut_ptr().cast();
            assert_eq!(bionic_pthread_rwlock_init_ffi(pointer, ptr::null()), 0);
            assert_eq!(bionic_pthread_rwlock_rdlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_rwlock_rdlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_rwlock_unlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_rwlock_unlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_rwlock_wrlock_ffi(pointer), 0);
            assert_eq!(bionic_pthread_rwlock_wrlock_ffi(pointer), libc::EDEADLK);
            assert_eq!(bionic_pthread_rwlock_unlock_ffi(pointer), 0);
        }
    }

    #[test]
    fn semaphore_count_is_encoded_and_post_restores_it() {
        unsafe {
            let mut storage = [0_u8; SEM_SIZE];
            let pointer = storage.as_mut_ptr().cast();
            assert_eq!(bionic_sem_init_ffi(pointer, 0, 1), 0);
            assert_eq!(sem_value(load_u32(sem_count(pointer))), 1);
            assert_eq!(bionic_sem_wait_ffi(pointer), 0);
            assert_eq!(sem_value(load_u32(sem_count(pointer))), 0);
            assert_eq!(bionic_sem_post_ffi(pointer), 0);
            assert_eq!(sem_value(load_u32(sem_count(pointer))), 1);
            assert_eq!(bionic_sem_destroy_ffi(pointer), 0);
        }
    }

    #[test]
    fn semaphore_decrement_from_zero_records_a_waiter() {
        unsafe {
            let mut storage = [0_u8; SEM_SIZE];
            let pointer = storage.as_mut_ptr().cast();
            assert_eq!(bionic_sem_init_ffi(pointer, 0, 0), 0);
            let count = sem_count(pointer);
            assert_eq!(sem_dec(count), 0);
            assert_eq!(sem_value(load_u32(count)), -1);
            assert_eq!(bionic_sem_post_ffi(pointer), 0);
            assert_eq!(sem_value(load_u32(count)), 1);
        }
    }

    struct Shared(std::cell::UnsafeCell<[u64; 8]>);
    unsafe impl Sync for Shared {}

    impl Shared {
        fn new() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self(std::cell::UnsafeCell::new([0; 8])))
        }

        fn pointer(&self) -> *mut c_void {
            self.0.get().cast()
        }
    }

    #[test]
    fn racing_once_callers_all_return_after_one_initialization() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "sysv64" fn initialize() {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        for round in 1..=200 {
            let once = Shared::new();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    let (once, barrier) = (once.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        unsafe { bionic_pthread_once_ffi(once.pointer(), Some(initialize)) }
                    })
                })
                .collect();
            for thread in threads {
                assert_eq!(thread.join().unwrap(), 0);
            }
            assert_eq!(CALLS.load(Ordering::Relaxed), round);
        }
    }

    #[test]
    fn contended_rwlock_and_semaphore_make_progress() {
        const ROUNDS: usize = 20_000;
        let lock = Shared::new();
        let counter = Shared::new();
        let semaphore = Shared::new();
        let threads: Vec<_> = (0..4)
            .map(|index| {
                let (lock, counter, semaphore) = (lock.clone(), counter.clone(), semaphore.clone());
                std::thread::spawn(move || unsafe {
                    let value = counter.pointer().cast::<u64>();
                    for _ in 0..ROUNDS {
                        if index < 2 {
                            assert_eq!(bionic_pthread_rwlock_wrlock_ffi(lock.pointer()), 0);
                            *value += 1;
                            assert_eq!(bionic_pthread_rwlock_unlock_ffi(lock.pointer()), 0);
                            assert_eq!(bionic_sem_post_ffi(semaphore.pointer()), 0);
                        } else {
                            assert_eq!(bionic_pthread_rwlock_rdlock_ffi(lock.pointer()), 0);
                            std::hint::black_box(*value);
                            assert_eq!(bionic_pthread_rwlock_unlock_ffi(lock.pointer()), 0);
                            assert_eq!(bionic_sem_wait_ffi(semaphore.pointer()), 0);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        unsafe {
            assert_eq!(*counter.pointer().cast::<u64>(), 2 * ROUNDS as u64);
            assert_eq!(sem_value(load_u32(semaphore.pointer())), 0);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_uncontended_rwlock() {
        let lock = Shared::new();
        let start = std::time::Instant::now();
        for _ in 0..2_000_000 {
            unsafe {
                bionic_pthread_rwlock_rdlock_ffi(lock.pointer());
                bionic_pthread_rwlock_unlock_ffi(lock.pointer());
            }
        }
        println!("rwlock read pair: {:?}/op", start.elapsed() / 2_000_000);
    }
}
