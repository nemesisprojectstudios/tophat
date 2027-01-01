// SPDX-License-Identifier: Apache-2.0

//! Threads that can run Roblox's code.
//!
//! Such a thread needs two things that Windows does not set up: a stack that
//! is there as a whole, because Android's compiler does not touch it page by
//! page, and a stack protector value in the slot where Roblox looks for it
//! (see `fault.rs`). Roblox's own threads get exactly the size they ask for.
//! Below that, the stack grows Windows' way for the graphics driver and others.

use std::cell::{Cell, OnceCell};
use std::ffi::{c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::*;

use super::*;
use crate::runtime::bionic_pthread::{BionicPthreadAttr, BIONIC_DEFAULT_THREAD_STACK_SIZE};

pub type pthread_t = u64;
pub type pthread_key_t = u32;
pub const PTHREAD_CREATE_JOINABLE: c_int = 0;
pub const PTHREAD_CREATE_DETACHED: c_int = 1;
pub const PTHREAD_STACK_MIN: usize = 16_384;
pub const SCHED_OTHER: c_int = 0;
pub const SCHED_RESET_ON_FORK: c_int = 0x4000_0000;
/// Thread-local values of the block at `%gs`.
const PROTECTOR_SLOT: usize = 0x28;
/// What Windows' own functions and the crash report may need on top.
const SPARE_STACK: usize = 64 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sched_param {
    pub sched_priority: c_int,
}

struct Thread {
    handle: HANDLE,
    id: AtomicU32,
    result: AtomicPtr<c_void>,
    is_detached: AtomicBool,
}
unsafe impl Send for Thread {}
unsafe impl Sync for Thread {}

impl Drop for Thread {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

thread_local! {
    static CURRENT: OnceCell<Arc<Thread>> = const { OnceCell::new() };
    static IS_READY: Cell<bool> = const { Cell::new(false) };
    /// The size Roblox asked for; 0 for threads that Roblox did not start.
    static STACK_SIZE: Cell<usize> = const { Cell::new(0) };
}

fn names() -> std::sync::MutexGuard<'static, std::collections::HashMap<i32, String>> {
    static NAMES: OnceLock<Mutex<std::collections::HashMap<i32, String>>> = OnceLock::new();
    NAMES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// What Roblox calls the thread.
pub fn thread_name(id: i32) -> Option<String> {
    names().get(&id).cloned()
}

/// Processor time in nanoseconds and name of each thread that Roblox named.
pub fn thread_times() -> Vec<(i32, u64, String)> {
    let names = names().clone();
    let times = names.into_iter().filter_map(|(id, name)| {
        let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id as u32) };
        if handle.is_null() {
            return None;
        }
        let nanos = time::cpu_nanos(Some(handle)) as u64;
        unsafe { CloseHandle(handle) };
        Some((id, nanos, name))
    });
    times.collect()
}

unsafe fn read_block(offset: usize) -> usize {
    let value;
    std::arch::asm!("mov {}, gs:[{}]", out(reg) value, in(reg) offset, options(nostack, readonly));
    value
}

/// Call before running Roblox's code on a thread that Tophat started.
pub fn prepare_thread() {
    if IS_READY.replace(true) {
        return;
    }
    unsafe {
        let mut protector = 0_usize;
        getrandom((&raw mut protector).cast(), 8, 0);
        std::arch::asm!("mov gs:[{}], {}", in(reg) PROTECTOR_SLOT, in(reg) protector, options(nostack));
        if STACK_SIZE.get() > 0 {
            return;
        }
        // Windows adds a page to the stack only when the one next to it is
        // touched, so this has to go down in order. The rest is for its own use
        // when the stack is full.
        let lowest = read_block(0x1478) + 16 * memory::PAGE;
        let mut at = read_block(0x10);
        while at > lowest {
            at -= memory::PAGE;
            (at as *const u8).read_volatile();
        }
    }
}

struct Start {
    run: unsafe extern "sysv64-unwind" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
    thread: Arc<Thread>,
    stack_size: usize,
}

// pthread_exit leaves this frame behind, so it must own nothing by then.
unsafe extern "system" fn run_thread(raw: *mut c_void) -> u32 {
    let Start {
        run,
        argument,
        thread,
        stack_size,
    } = *Box::from_raw(raw.cast::<Start>());
    CURRENT.with(|current| current.set(thread).ok());
    STACK_SIZE.set(stack_size);
    prepare_thread();
    let result = run(argument);
    finish(result);
    0
}

fn finish(result: *mut c_void) {
    // While the thread still has its own values, which it may lose before
    // Windows runs the function for this.
    if let Some(run) = AT_THREAD_EXIT.get() {
        unsafe { run(null_mut()) };
    }
    CURRENT.with(|current| {
        if let Some(thread) = current.get() {
            thread.result.store(result, Ordering::Release);
        }
    });
    names().remove(&unsafe { gettid() });
}

fn current() -> *const Thread {
    unsafe fn fresh() -> Arc<Thread> {
        let process = GetCurrentProcess();
        let mut handle = null_mut();
        windows_sys::Win32::Foundation::DuplicateHandle(
            process,
            GetCurrentThread(),
            process,
            &mut handle,
            0,
            0,
            2,
        );
        let thread = Arc::new(Thread {
            handle,
            id: AtomicU32::new(GetCurrentThreadId()),
            result: AtomicPtr::new(null_mut()),
            is_detached: AtomicBool::new(true),
        });
        // Roblox may keep the number of a thread it did not start.
        std::mem::forget(thread.clone());
        thread
    }
    // A guest thread-local destructor can call pthread_self after Rust has torn
    // down this thread's CURRENT; a fresh handle beats a panic across the C ABI.
    CURRENT
        .try_with(|current| Arc::as_ptr(current.get_or_init(|| unsafe { fresh() })))
        .unwrap_or_else(|_| Arc::as_ptr(&unsafe { fresh() }))
}

unsafe fn thread<'a>(number: pthread_t) -> Option<&'a Thread> {
    (number as *const Thread).as_ref()
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn bionic_pthread_create_ffi(
    result: *mut pthread_t,
    attributes: *const BionicPthreadAttr,
    start: Option<unsafe extern "sysv64-unwind" fn(*mut c_void) -> *mut c_void>,
    argument: *mut c_void,
) -> c_int {
    let (Some(run), Some(result)) = (start, result.as_mut()) else {
        return EINVAL;
    };
    let attributes = attributes.as_ref();
    let size = attributes.map_or(
        BIONIC_DEFAULT_THREAD_STACK_SIZE,
        BionicPthreadAttr::stack_size,
    );
    let is_detached = attributes.is_some_and(BionicPthreadAttr::is_detached);
    // The thread itself needs its handle, so it waits until that is known.
    let mut thread = Arc::new(Thread {
        handle: null_mut(),
        id: AtomicU32::new(0),
        result: AtomicPtr::new(null_mut()),
        is_detached: AtomicBool::new(is_detached),
    });
    let slot: *mut Start = Box::into_raw(Box::<Start>::new_uninit()).cast();
    let mut id = 0;
    // Without a flag, the size is committed and not only reserved.
    let handle = CreateThread(
        null(),
        size.saturating_add(SPARE_STACK),
        Some(run_thread),
        slot.cast(),
        CREATE_SUSPENDED,
        &mut id,
    );
    if handle.is_null() {
        drop(Box::from_raw(slot.cast::<std::mem::MaybeUninit<Start>>()));
        return EAGAIN;
    }
    if let Some(thread) = Arc::get_mut(&mut thread) {
        thread.handle = handle;
        thread.id = AtomicU32::new(id);
    }
    slot.write(Start {
        run,
        argument,
        thread: thread.clone(),
        stack_size: size,
    });
    // The creator's own share. Joining or detaching gives it back.
    *result = if is_detached {
        Arc::as_ptr(&thread) as pthread_t
    } else {
        Arc::into_raw(thread.clone()) as pthread_t
    };
    ResumeThread(handle);
    0
}

pub unsafe extern "sysv64" fn pthread_join(number: pthread_t, result: *mut *mut c_void) -> c_int {
    let Some(target) = thread(number) else {
        return ESRCH;
    };
    if target.id.load(Ordering::Relaxed) == GetCurrentThreadId() {
        return EDEADLK;
    }
    if target.is_detached.swap(true, Ordering::AcqRel) {
        return EINVAL;
    }
    WaitForSingleObject(target.handle, INFINITE);
    let target = Arc::from_raw(number as *const Thread);
    if let Some(result) = result.as_mut() {
        *result = target.result.load(Ordering::Acquire);
    }
    0
}

pub(super) unsafe extern "sysv64" fn pthread_detach(number: pthread_t) -> c_int {
    let Some(target) = thread(number) else {
        return ESRCH;
    };
    if target.is_detached.swap(true, Ordering::AcqRel) {
        return EINVAL;
    }
    drop(Arc::from_raw(number as *const Thread));
    0
}

pub(super) unsafe extern "sysv64" fn pthread_exit(result: *mut c_void) -> ! {
    finish(result);
    ExitThread(0)
}

pub(super) extern "sysv64" fn pthread_self() -> pthread_t {
    current() as pthread_t
}
pub(super) extern "sysv64" fn pthread_equal(a: pthread_t, b: pthread_t) -> c_int {
    (a == b).into()
}

pub(super) unsafe extern "sysv64" fn pthread_setname_np(
    number: pthread_t,
    name: *const c_char,
) -> c_int {
    let Some(target) = thread(number) else {
        return ESRCH;
    };
    let name = String::from_utf8_lossy(bytes(name)).into_owned();
    if name.len() > 15 {
        return ERANGE;
    }
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    SetThreadDescription(target.handle, wide.as_ptr());
    names().insert(target.id.load(Ordering::Relaxed) as i32, name);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_getattr_np_ffi(
    number: pthread_t,
    attributes: *mut BionicPthreadAttr,
) -> c_int {
    if attributes.is_null() {
        return EINVAL;
    }
    // Only the calling thread's block can be read this way, and only that
    // thread is ever asked about by stack walkers.
    if number != pthread_self() {
        return ESRCH;
    }
    let (mut low, mut high) = (0, 0);
    GetCurrentThreadStackLimits(&mut low, &mut high);
    if STACK_SIZE.get() > 0 {
        low = low.max(high.saturating_sub(STACK_SIZE.get()));
    }
    attributes.write(BionicPthreadAttr::with_stack(
        low as *mut c_void,
        high - low,
        memory::PAGE,
    ));
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_setschedparam_ffi(
    number: pthread_t,
    policy: c_int,
    _parameters: *const sched_param,
) -> c_int {
    if thread(number).is_none() {
        return ESRCH;
    }
    if policy & !SCHED_RESET_ON_FORK == SCHED_OTHER {
        0
    } else {
        EPERM
    }
}
pub(super) unsafe extern "sysv64" fn pthread_getschedparam(
    number: pthread_t,
    policy: *mut c_int,
    parameters: *mut sched_param,
) -> c_int {
    if thread(number).is_none() {
        return ESRCH;
    }
    *policy = SCHED_OTHER;
    *parameters = sched_param { sched_priority: 0 };
    0
}
pub unsafe extern "sysv64" fn bionic_sched_setscheduler_ffi(
    _pid: pid_t,
    policy: c_int,
    _parameters: *const sched_param,
) -> c_int {
    if policy & !SCHED_RESET_ON_FORK == SCHED_OTHER {
        0
    } else {
        fail(EPERM)
    }
}
pub(super) extern "sysv64" fn sched_getscheduler(_pid: pid_t) -> c_int {
    SCHED_OTHER
}
pub(super) unsafe extern "sysv64" fn sched_getparam(
    _pid: pid_t,
    parameters: *mut sched_param,
) -> c_int {
    *parameters = sched_param { sched_priority: 0 };
    0
}
pub(super) extern "sysv64" fn sched_priority_limit(_policy: c_int) -> c_int {
    0
}
pub(super) extern "sysv64" fn sched_yield() -> c_int {
    unsafe { SwitchToThread() };
    0
}
pub(super) extern "sysv64" fn sched_getcpu() -> c_int {
    unsafe { GetCurrentProcessorNumber() as c_int }
}

/// # Safety
/// Always safe; `unsafe` like the function of libc.
pub unsafe extern "sysv64" fn gettid() -> pid_t {
    unsafe { GetCurrentThreadId() as pid_t }
}

/// Linux gives every thread a "nice" value under its own number.
pub(super) unsafe extern "sysv64" fn setpriority(which: c_int, who: u32, nice: c_int) -> c_int {
    const PRIO_PROCESS: c_int = 0;
    if which != PRIO_PROCESS {
        return fail(EINVAL);
    }
    let id = if who == 0 { GetCurrentThreadId() } else { who };
    let handle = OpenThread(THREAD_SET_INFORMATION, 0, id);
    if handle.is_null() {
        return fail(ESRCH);
    }
    let priority = match nice {
        ..=-10 => THREAD_PRIORITY_HIGHEST,
        -9..=-1 => THREAD_PRIORITY_ABOVE_NORMAL,
        0..=4 => THREAD_PRIORITY_NORMAL,
        5..=14 => THREAD_PRIORITY_BELOW_NORMAL,
        _ => THREAD_PRIORITY_LOWEST,
    };
    let result = SetThreadPriority(handle, priority);
    CloseHandle(handle);
    if result == 0 {
        fail(EACCES)
    } else {
        0
    }
}
pub(super) unsafe extern "sysv64" fn getpriority(_which: c_int, who: u32) -> c_int {
    *__errno_location() = 0;
    if who != 0 && who != GetCurrentThreadId() {
        return 0;
    }
    match GetThreadPriority(GetCurrentThread()) {
        THREAD_PRIORITY_HIGHEST => -10,
        THREAD_PRIORITY_ABOVE_NORMAL => -4,
        THREAD_PRIORITY_BELOW_NORMAL => 10,
        THREAD_PRIORITY_LOWEST => 19,
        _ => 0,
    }
}

type AtExit = unsafe extern "C" fn(*mut c_void);
static AT_THREAD_EXIT: OnceLock<AtExit> = OnceLock::new();

unsafe extern "system" fn run_at_thread_exit(value: *const c_void) {
    if let (Some(run), false) = (AT_THREAD_EXIT.get(), value.is_null()) {
        run(value.cast_mut());
    }
}

/// Only for Tophat, which has one such key.
pub unsafe fn pthread_key_create(key: &mut pthread_key_t, run: Option<AtExit>) -> c_int {
    if let Some(run) = run {
        AT_THREAD_EXIT.get_or_init(|| run);
    }
    *key = FlsAlloc(Some(run_at_thread_exit));
    if *key == u32::MAX {
        EAGAIN
    } else {
        0
    }
}
pub unsafe fn pthread_setspecific(key: pthread_key_t, value: *const c_void) -> c_int {
    if FlsSetValue(key, value) == 0 {
        ENOMEM
    } else {
        0
    }
}
/// Windows has no `fork`.
pub unsafe fn pthread_atfork(
    _: Option<unsafe extern "C" fn()>,
    _: Option<unsafe extern "C" fn()>,
    _: Option<unsafe extern "C" fn()>,
) -> c_int {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "sysv64-unwind" fn double(argument: *mut c_void) -> *mut c_void {
        (argument as usize * 2) as *mut c_void
    }
    unsafe extern "sysv64-unwind" fn leave(argument: *mut c_void) -> *mut c_void {
        pthread_setname_np(pthread_self(), c"leaver".as_ptr());
        assert_eq!(thread_name(gettid()).as_deref(), Some("leaver"));
        // A frame as large as this skips the page that makes a stack grow.
        let far = (&raw const argument).cast::<u8>().sub(700 * 1024);
        let _ = far.read_volatile();
        pthread_exit(argument)
    }

    #[test]
    fn a_named_thread_shows_its_processor_time() {
        let busy = std::thread::spawn(|| unsafe {
            pthread_setname_np(pthread_self(), c"busy".as_ptr());
            while now_nanos(CLOCK_THREAD_CPUTIME_ID) < 50_000_000 {}
            let own = gettid();
            thread_times().into_iter().find(|(id, ..)| *id == own)
        });
        let (_, nanos, name) = busy.join().unwrap().unwrap();
        assert!(nanos >= 50_000_000 && name == "busy", "{name}: {nanos} ns");
    }

    #[test]
    fn threads_return_exit_and_have_their_whole_stack() {
        unsafe {
            for (run, expected) in [
                (double as unsafe extern "sysv64-unwind" fn(_) -> _, 42),
                (leave, 21),
            ] {
                let mut number = 0;
                let mut result = null_mut();
                assert_eq!(
                    bionic_pthread_create_ffi(&mut number, null(), Some(run), 21 as *mut c_void),
                    0
                );
                assert_eq!(pthread_join(number, &mut result), 0);
                assert_eq!(result as usize, expected);
            }
            assert_eq!(pthread_self(), pthread_self());
        }
    }
}
