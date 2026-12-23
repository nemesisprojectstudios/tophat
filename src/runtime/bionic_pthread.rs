// SPDX-License-Identifier: Apache-2.0

//! Bionic pthread attributes, thread creation and TLS keys.
//!
//! Scalar pthread handles remain host handles. Guest attribute buffers and
//! TLS keys use Bionic's layouts and are translated at this boundary.

#[cfg(unix)]
use super::errno;
use super::guest_lifecycle::{self, GuestOwner};
#[cfg(windows)]
use super::winlibc as libc;
use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};

pub const BIONIC_DEFAULT_THREAD_STACK_SIZE: usize = 1024 * 1024 - 32 * 1024;
#[cfg(unix)]
const BIONIC_FALLBACK_THREAD_STACK_SIZE: usize = 2 * 1024 * 1024;
const ATTR_FLAG_DETACHED: u32 = 1;
const ATTR_FLAG_USER_STACK: u32 = 2;
const KEY_COUNT: usize = 130;
const KEY_VALID_FLAG: u32 = 1 << 31;
const SEQUENCE_IN_USE: u64 = 1;
const DESTRUCTOR_ITERATIONS: usize = 4;

#[repr(C)]
pub struct BionicPthreadAttr {
    flags: u32,
    stack_base: *mut c_void,
    stack_size: usize,
    guard_size: usize,
    sched_policy: i32,
    sched_priority: i32,
    reserved: [u8; 16],
}

#[cfg(unix)]
unsafe extern "sysv64" {
    #[link_name = "pthread_create"]
    fn host_pthread_create(
        thread: *mut libc::pthread_t,
        attr: *const libc::pthread_attr_t,
        start: Option<unsafe extern "sysv64-unwind" fn(*mut c_void) -> *mut c_void>,
        argument: *mut c_void,
    ) -> c_int;
    #[link_name = "pthread_attr_setguardsize"]
    fn host_pthread_attr_setguardsize(attr: *mut libc::pthread_attr_t, size: usize) -> c_int;
    #[link_name = "pthread_attr_setschedpolicy"]
    fn host_pthread_attr_setschedpolicy(attr: *mut libc::pthread_attr_t, policy: c_int) -> c_int;
    #[link_name = "pthread_attr_setschedparam"]
    fn host_pthread_attr_setschedparam(
        attr: *mut libc::pthread_attr_t,
        parameters: *const libc::sched_param,
    ) -> c_int;
    #[link_name = "pthread_attr_setinheritsched"]
    fn host_pthread_attr_setinheritsched(attr: *mut libc::pthread_attr_t, inherit: c_int) -> c_int;
    #[link_name = "pthread_attr_getstack"]
    fn host_pthread_attr_getstack(
        attr: *const libc::pthread_attr_t,
        stack_base: *mut *mut c_void,
        stack_size: *mut usize,
    ) -> c_int;
    #[link_name = "pthread_attr_getguardsize"]
    fn host_pthread_attr_getguardsize(attr: *const libc::pthread_attr_t, size: *mut usize)
        -> c_int;
    #[link_name = "pthread_attr_getdetachstate"]
    fn host_pthread_attr_getdetachstate(
        attr: *const libc::pthread_attr_t,
        state: *mut c_int,
    ) -> c_int;
    #[link_name = "pthread_getattr_np"]
    fn host_pthread_getattr_np(thread: libc::pthread_t, attr: *mut libc::pthread_attr_t) -> c_int;
    #[link_name = "pthread_getschedparam"]
    fn host_pthread_getschedparam(
        thread: libc::pthread_t,
        policy: *mut c_int,
        parameters: *mut libc::sched_param,
    ) -> c_int;
    #[link_name = "pthread_setschedparam"]
    fn host_pthread_setschedparam(
        thread: libc::pthread_t,
        policy: c_int,
        parameters: *const libc::sched_param,
    ) -> c_int;
}

#[cfg(windows)]
pub use super::winlibc::{
    bionic_pthread_create_ffi, bionic_pthread_getattr_np_ffi, bionic_pthread_setschedparam_ffi,
    bionic_sched_setscheduler_ffi,
};

#[cfg(windows)]
impl BionicPthreadAttr {
    pub fn stack_size(&self) -> usize {
        if self.stack_size == 0 {
            BIONIC_DEFAULT_THREAD_STACK_SIZE
        } else {
            self.stack_size
        }
    }

    pub fn is_detached(&self) -> bool {
        self.flags & ATTR_FLAG_DETACHED != 0
    }

    pub fn with_stack(stack_base: *mut c_void, stack_size: usize, guard_size: usize) -> Self {
        BionicPthreadAttr {
            flags: 0,
            stack_base,
            stack_size,
            guard_size,
            sched_policy: libc::SCHED_OTHER,
            sched_priority: 0,
            reserved: [0; 16],
        }
    }
}

fn invalid_pointer(pointer: *const c_void) -> bool {
    pointer.is_null() || (pointer as usize) < 4096
}

#[cfg(unix)]
fn reject_realtime_scheduling(policy: c_int) -> bool {
    let base = policy & !libc::SCHED_RESET_ON_FORK;
    base == libc::SCHED_FIFO || base == libc::SCHED_RR
}

#[cfg(unix)]
fn guest_stack_size(attr: &BionicPthreadAttr) -> usize {
    if attr.stack_size == 0 {
        BIONIC_DEFAULT_THREAD_STACK_SIZE
    } else {
        attr.stack_size
    }
}

#[cfg(unix)]
fn guest_detach_state(attr: &BionicPthreadAttr) -> c_int {
    if attr.flags & ATTR_FLAG_DETACHED != 0 {
        libc::PTHREAD_CREATE_DETACHED
    } else {
        libc::PTHREAD_CREATE_JOINABLE
    }
}

#[cfg(unix)]
unsafe fn copy_supported_attributes(
    source: &BionicPthreadAttr,
    destination: *mut libc::pthread_attr_t,
) -> c_int {
    let mut result = libc::pthread_attr_setdetachstate(destination, guest_detach_state(source));
    if result != 0 {
        return result;
    }
    result = host_pthread_attr_setguardsize(destination, source.guard_size);
    if result != 0 {
        return result;
    }
    result = libc::pthread_attr_setstacksize(destination, guest_stack_size(source));
    if result != 0 {
        return result;
    }
    if reject_realtime_scheduling(source.sched_policy) {
        return libc::EPERM;
    }
    if source.sched_policy != libc::SCHED_OTHER {
        result = host_pthread_attr_setschedpolicy(destination, source.sched_policy);
        if result != 0 {
            return result;
        }
        let parameters = libc::sched_param {
            sched_priority: source.sched_priority,
        };
        result = host_pthread_attr_setschedparam(destination, &parameters);
        if result != 0 {
            return result;
        }
        return host_pthread_attr_setinheritsched(destination, libc::PTHREAD_EXPLICIT_SCHED);
    }
    host_pthread_attr_setinheritsched(destination, libc::PTHREAD_INHERIT_SCHED)
}

#[cfg(unix)]
unsafe fn copy_required_attributes(
    source: &BionicPthreadAttr,
    destination: *mut libc::pthread_attr_t,
) -> c_int {
    let result = libc::pthread_attr_setdetachstate(destination, guest_detach_state(source));
    if result != 0 {
        return result;
    }
    libc::pthread_attr_setstacksize(destination, guest_stack_size(source))
}

#[cfg(unix)]
unsafe fn configure_safe_fallback(
    source: Option<&BionicPthreadAttr>,
    destination: *mut libc::pthread_attr_t,
) -> c_int {
    let guest_size = if let Some(source) = source {
        let result = libc::pthread_attr_setdetachstate(destination, guest_detach_state(source));
        if result != 0 {
            return result;
        }
        guest_stack_size(source)
    } else {
        0
    };
    let mut host_default = 0;
    let result = libc::pthread_attr_getstacksize(destination, &mut host_default);
    if result != 0 {
        return result;
    }
    let floor = guest_size.max(BIONIC_FALLBACK_THREAD_STACK_SIZE);
    libc::pthread_attr_setstacksize(destination, host_default.max(floor))
}

#[cfg(unix)]
struct ThreadStartContext {
    start: unsafe extern "sysv64-unwind" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
}

#[cfg(unix)]
// pthread_exit unwinds through this frame, so it must own nothing by then.
unsafe extern "sysv64-unwind" fn run_guest_thread(raw: *mut c_void) -> *mut c_void {
    let ThreadStartContext { start, argument } = *Box::from_raw(raw.cast::<ThreadStartContext>());
    start(argument)
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_init_ffi(attr: *mut BionicPthreadAttr) -> c_int {
    if invalid_pointer(attr.cast()) {
        return libc::EINVAL;
    }
    let page_size = libc::sysconf(libc::_SC_PAGESIZE);
    ptr::write(
        attr,
        BionicPthreadAttr {
            flags: 0,
            stack_base: ptr::null_mut(),
            stack_size: BIONIC_DEFAULT_THREAD_STACK_SIZE,
            guard_size: if page_size > 0 { page_size as usize } else { 0 },
            sched_policy: libc::SCHED_OTHER,
            sched_priority: 0,
            reserved: [0; 16],
        },
    );
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_destroy_ffi(
    _attr: *mut BionicPthreadAttr,
) -> c_int {
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_setstacksize_ffi(
    attr: *mut BionicPthreadAttr,
    stack_size: usize,
) -> c_int {
    if invalid_pointer(attr.cast()) || stack_size < libc::PTHREAD_STACK_MIN {
        return libc::EINVAL;
    }
    (*attr).stack_size = stack_size;
    (*attr).flags &= !ATTR_FLAG_USER_STACK;
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_setdetachstate_ffi(
    attr: *mut BionicPthreadAttr,
    detach_state: c_int,
) -> c_int {
    if invalid_pointer(attr.cast())
        || (detach_state != libc::PTHREAD_CREATE_DETACHED
            && detach_state != libc::PTHREAD_CREATE_JOINABLE)
    {
        return libc::EINVAL;
    }
    if detach_state == libc::PTHREAD_CREATE_DETACHED {
        (*attr).flags |= ATTR_FLAG_DETACHED;
    } else {
        (*attr).flags &= !ATTR_FLAG_DETACHED;
    }
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_setschedparam_ffi(
    attr: *mut BionicPthreadAttr,
    parameters: *const libc::sched_param,
) -> c_int {
    if invalid_pointer(attr.cast()) || parameters.is_null() {
        return libc::EINVAL;
    }
    (*attr).sched_priority = (*parameters).sched_priority;
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_attr_getstack_ffi(
    attr: *const BionicPthreadAttr,
    stack_base: *mut *mut c_void,
    stack_size: *mut usize,
) -> c_int {
    if invalid_pointer(attr.cast()) {
        return libc::EINVAL;
    }
    if !stack_base.is_null() {
        *stack_base = (*attr).stack_base;
    }
    if !stack_size.is_null() {
        *stack_size = (*attr).stack_size;
    }
    0
}

#[cfg(unix)]
pub unsafe extern "sysv64" fn bionic_pthread_getattr_np_ffi(
    thread: libc::pthread_t,
    attr: *mut BionicPthreadAttr,
) -> c_int {
    if invalid_pointer(attr.cast()) {
        return libc::EINVAL;
    }
    let mut host_attr: libc::pthread_attr_t = std::mem::zeroed();
    let mut result = host_pthread_getattr_np(thread, &mut host_attr);
    let mut stack_base = ptr::null_mut();
    let mut stack_size = 0;
    let mut guard_size = 0;
    let mut detach_state = libc::PTHREAD_CREATE_JOINABLE;
    let mut policy = libc::SCHED_OTHER;
    let mut parameters = libc::sched_param { sched_priority: 0 };
    if result == 0 {
        result = host_pthread_attr_getstack(&host_attr, &mut stack_base, &mut stack_size);
    }
    if result == 0 {
        result = host_pthread_attr_getguardsize(&host_attr, &mut guard_size);
    }
    if result == 0 {
        result = host_pthread_attr_getdetachstate(&host_attr, &mut detach_state);
    }
    if result == 0 {
        result = host_pthread_getschedparam(thread, &mut policy, &mut parameters);
    }
    libc::pthread_attr_destroy(&mut host_attr);
    if result != 0 {
        return result;
    }
    ptr::write(
        attr,
        BionicPthreadAttr {
            flags: if detach_state == libc::PTHREAD_CREATE_DETACHED {
                ATTR_FLAG_DETACHED
            } else {
                0
            },
            stack_base,
            stack_size,
            guard_size,
            sched_policy: policy,
            sched_priority: parameters.sched_priority,
            reserved: [0; 16],
        },
    );
    0
}

#[cfg(unix)]
pub unsafe extern "sysv64" fn bionic_pthread_create_ffi(
    thread: *mut libc::pthread_t,
    attr: *const BionicPthreadAttr,
    start: Option<unsafe extern "sysv64-unwind" fn(*mut c_void) -> *mut c_void>,
    argument: *mut c_void,
) -> c_int {
    let Some(start) = start else {
        return libc::EINVAL;
    };
    if thread.is_null() || invalid_pointer(attr.cast()) && !attr.is_null() {
        return libc::EINVAL;
    }
    let context = Box::new(ThreadStartContext { start, argument });
    let mut context_pointer = Box::into_raw(context);
    let mut host_attr: libc::pthread_attr_t = std::mem::zeroed();
    let mut initialized = false;
    let mut result = libc::pthread_attr_init(&mut host_attr);
    if result == 0 {
        initialized = true;
        result = if attr.is_null() {
            libc::pthread_attr_setstacksize(&mut host_attr, BIONIC_DEFAULT_THREAD_STACK_SIZE)
        } else {
            copy_supported_attributes(&*attr, &mut host_attr)
        };
    }
    if result == 0 {
        result = host_pthread_create(
            thread,
            &host_attr,
            Some(run_guest_thread),
            context_pointer.cast(),
        );
        if result == 0 {
            context_pointer = ptr::null_mut();
        }
    }
    if initialized {
        libc::pthread_attr_destroy(&mut host_attr);
    }
    if result == libc::EINVAL {
        let mut portable: libc::pthread_attr_t = std::mem::zeroed();
        result = libc::pthread_attr_init(&mut portable);
        if result == 0 {
            result = if attr.is_null() {
                configure_safe_fallback(None, &mut portable)
            } else {
                copy_required_attributes(&*attr, &mut portable)
            };
            if result == 0 {
                result = host_pthread_create(
                    thread,
                    &portable,
                    Some(run_guest_thread),
                    context_pointer.cast(),
                );
                if result == 0 {
                    context_pointer = ptr::null_mut();
                }
            }
            libc::pthread_attr_destroy(&mut portable);
        }
    }
    if result == libc::EINVAL && !attr.is_null() {
        let mut fallback: libc::pthread_attr_t = std::mem::zeroed();
        result = libc::pthread_attr_init(&mut fallback);
        if result == 0 {
            result = configure_safe_fallback(Some(&*attr), &mut fallback);
            if result == 0 {
                result = host_pthread_create(
                    thread,
                    &fallback,
                    Some(run_guest_thread),
                    context_pointer.cast(),
                );
                if result == 0 {
                    context_pointer = ptr::null_mut();
                }
            }
            libc::pthread_attr_destroy(&mut fallback);
        }
    }
    if !context_pointer.is_null() {
        drop(Box::from_raw(context_pointer));
    }
    result
}

#[cfg(unix)]
pub unsafe extern "sysv64" fn bionic_pthread_setschedparam_ffi(
    thread: libc::pthread_t,
    policy: c_int,
    parameters: *const libc::sched_param,
) -> c_int {
    if reject_realtime_scheduling(policy) {
        return libc::EPERM;
    }
    host_pthread_setschedparam(thread, policy, parameters)
}

#[cfg(unix)]
pub unsafe extern "sysv64" fn bionic_sched_setscheduler_ffi(
    pid: libc::pid_t,
    policy: c_int,
    parameters: *const libc::sched_param,
) -> c_int {
    if reject_realtime_scheduling(policy) {
        errno::set(libc::EPERM);
        return -1;
    }
    libc::sched_setscheduler(pid, policy, parameters)
}

struct KeySlot {
    sequence: AtomicU64,
    destructor: AtomicPtr<c_void>,
}

impl KeySlot {
    const fn new(sequence: u64) -> Self {
        Self {
            sequence: AtomicU64::new(sequence),
            destructor: AtomicPtr::new(ptr::null_mut()),
        }
    }
}

// Bionic reserves the first two keys for libc and its allocator.
static KEY_SLOTS: [KeySlot; KEY_COUNT] = {
    let mut slots = [const { KeySlot::new(0) }; KEY_COUNT];
    slots[0] = KeySlot::new(SEQUENCE_IN_USE);
    slots[1] = KeySlot::new(SEQUENCE_IN_USE);
    slots
};
static KEY_ALLOCATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
struct KeyValue {
    sequence: u64,
    value: *mut c_void,
}

struct ThreadDestructor {
    function: unsafe extern "sysv64" fn(*mut c_void),
    argument: *mut c_void,
    owner: GuestOwner,
    next: *mut ThreadDestructor,
}

struct ThreadState {
    values: [Cell<KeyValue>; KEY_COUNT],
    destructors: Cell<*mut ThreadDestructor>,
    cleanup_armed: Cell<bool>,
    tid: Cell<i32>,
}

// Roblox reads keys in its inner loops and from destructors, so this must stay
// free of drop glue: Rust then neither registers nor tears it down.
const _: () = assert!(!std::mem::needs_drop::<ThreadState>());

super::thread_value::thread_value! {
    static THREAD: ThreadState = ThreadState {
        values: [const { Cell::new(KeyValue { sequence: 0, value: ptr::null_mut() }) }; KEY_COUNT],
        destructors: Cell::new(ptr::null_mut()),
        cleanup_armed: Cell::new(false),
        tid: Cell::new(0),
    };
}

pub fn current_tid() -> i32 {
    THREAD.with(|thread| {
        let cached = thread.tid.get();
        if cached != 0 {
            return cached;
        }
        unsafe extern "C" fn forget_parent_tid() {
            THREAD.with(|thread| thread.tid.set(0));
        }
        static FORK_HANDLER: Once = Once::new();
        FORK_HANDLER.call_once(|| unsafe {
            libc::pthread_atfork(None, None, Some(forget_parent_tid));
        });
        let tid = unsafe { libc::gettid() };
        thread.tid.set(tid);
        tid
    })
}

/// Host key whose destructor runs guest cleanup on every thread exit path,
/// after the host's own C++ and Rust thread-local destructors.
fn arm_thread_cleanup(thread: &ThreadState) -> bool {
    if thread.cleanup_armed.get() {
        return true;
    }
    static HOST_KEY: OnceLock<Option<libc::pthread_key_t>> = OnceLock::new();
    let key = *HOST_KEY.get_or_init(|| {
        let mut key = 0;
        (unsafe { libc::pthread_key_create(&mut key, Some(clean_exiting_thread)) } == 0)
            .then_some(key)
    });
    let armed = key.is_some_and(|key| unsafe {
        libc::pthread_setspecific(key, ptr::NonNull::<c_void>::dangling().as_ptr()) == 0
    });
    thread.cleanup_armed.set(armed);
    armed
}

unsafe extern "C" fn clean_exiting_thread(_: *mut c_void) {
    for _ in 0..DESTRUCTOR_ITERATIONS {
        run_thread_destructors();
        if !clean_thread_keys() {
            break;
        }
    }
    run_thread_destructors();
}

/// Runs the calling thread's guest `thread_local` destructors, newest first.
pub fn run_thread_destructors() {
    THREAD.with(|thread| loop {
        let head = thread.destructors.get();
        if head.is_null() {
            return;
        }
        let entry = unsafe { Box::from_raw(head) };
        thread.destructors.set(entry.next);
        // The code is gone if its guest was unloaded before this thread exited.
        if entry.owner.is_loaded() {
            unsafe { (entry.function)(entry.argument) };
        }
    });
}

pub unsafe extern "sysv64" fn bionic_cxa_thread_atexit_impl_ffi(
    destructor: Option<unsafe extern "sysv64" fn(*mut c_void)>,
    argument: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    let Some(function) = destructor else {
        return libc::EINVAL;
    };
    let owner = guest_lifecycle::owner_of(function as usize, dso_handle as usize);
    THREAD.with(|thread| {
        if !arm_thread_cleanup(thread) {
            return libc::ENOMEM;
        }
        let entry = Box::new(ThreadDestructor {
            function,
            argument,
            owner,
            next: thread.destructors.get(),
        });
        thread.destructors.set(Box::into_raw(entry));
        0
    })
}

fn decode_key(key: libc::pthread_key_t) -> Option<usize> {
    if key & KEY_VALID_FLAG == 0 {
        return None;
    }
    let index = (key & !KEY_VALID_FLAG) as usize;
    (index < KEY_COUNT).then_some(index)
}

fn clean_thread_keys() -> bool {
    let mut called = false;
    THREAD.with(|thread| {
        for (slot, cell) in KEY_SLOTS.iter().zip(&thread.values) {
            let sequence = slot.sequence.load(Ordering::Acquire);
            let current = cell.get();
            if sequence & SEQUENCE_IN_USE == 0
                || current.sequence != sequence
                || current.value.is_null()
            {
                continue;
            }
            let destructor = slot.destructor.load(Ordering::Relaxed);
            if destructor.is_null() || sequence != slot.sequence.load(Ordering::Acquire) {
                continue;
            }
            cell.set(KeyValue {
                sequence,
                value: ptr::null_mut(),
            });
            let destructor: unsafe extern "sysv64" fn(*mut c_void) =
                unsafe { std::mem::transmute(destructor) };
            unsafe { destructor(current.value) };
            called = true;
        }
    });
    called
}

pub unsafe extern "sysv64" fn bionic_pthread_key_create_ffi(
    key: *mut libc::pthread_key_t,
    destructor: Option<unsafe extern "sysv64" fn(*mut c_void)>,
) -> c_int {
    if key.is_null() {
        return libc::EINVAL;
    }
    let destructor = destructor
        .map(|function| function as *mut c_void)
        .unwrap_or(ptr::null_mut());
    let _allocation = KEY_ALLOCATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (index, slot) in KEY_SLOTS.iter().enumerate() {
        let sequence = slot.sequence.load(Ordering::Relaxed);
        if sequence & SEQUENCE_IN_USE != 0 {
            continue;
        }
        slot.destructor.store(destructor, Ordering::Relaxed);
        slot.sequence.store(sequence + 1, Ordering::Release);
        *key = KEY_VALID_FLAG | index as u32;
        return 0;
    }
    libc::EAGAIN
}

pub unsafe extern "sysv64" fn bionic_pthread_key_delete_ffi(key: libc::pthread_key_t) -> c_int {
    let Some(index) = decode_key(key) else {
        return libc::EINVAL;
    };
    let _allocation = KEY_ALLOCATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot = &KEY_SLOTS[index];
    let sequence = slot.sequence.load(Ordering::Relaxed);
    if sequence & SEQUENCE_IN_USE == 0 {
        return libc::EINVAL;
    }
    slot.sequence.store(sequence + 1, Ordering::Release);
    slot.destructor.store(ptr::null_mut(), Ordering::Relaxed);
    0
}

pub unsafe extern "sysv64" fn bionic_pthread_getspecific_ffi(
    key: libc::pthread_key_t,
) -> *mut c_void {
    let Some(index) = decode_key(key) else {
        return ptr::null_mut();
    };
    let sequence = KEY_SLOTS[index].sequence.load(Ordering::Acquire);
    let current = THREAD.with(|thread| thread.values[index].get());
    if sequence & SEQUENCE_IN_USE != 0 && current.sequence == sequence {
        current.value
    } else {
        ptr::null_mut()
    }
}

pub unsafe extern "sysv64" fn bionic_pthread_setspecific_ffi(
    key: libc::pthread_key_t,
    value: *const c_void,
) -> c_int {
    let Some(index) = decode_key(key) else {
        return libc::EINVAL;
    };
    let sequence = KEY_SLOTS[index].sequence.load(Ordering::Acquire);
    if sequence & SEQUENCE_IN_USE == 0 {
        return libc::EINVAL;
    }
    THREAD.with(|thread| {
        if !value.is_null() && !arm_thread_cleanup(thread) {
            return libc::ENOMEM;
        }
        thread.values[index].set(KeyValue {
            sequence,
            value: value as *mut c_void,
        });
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_layout_and_defaults_match_bionic() {
        unsafe {
            assert_eq!(std::mem::size_of::<BionicPthreadAttr>(), 56);
            let mut attr: BionicPthreadAttr = std::mem::zeroed();
            assert_eq!(bionic_pthread_attr_init_ffi(&mut attr), 0);
            assert_eq!(attr.stack_size, BIONIC_DEFAULT_THREAD_STACK_SIZE);
            assert_eq!(attr.sched_policy, libc::SCHED_OTHER);
            assert_eq!(
                bionic_pthread_attr_setstacksize_ffi(&mut attr, 2 * 1024 * 1024),
                0
            );
            assert_eq!(
                bionic_pthread_attr_setdetachstate_ffi(&mut attr, libc::PTHREAD_CREATE_DETACHED),
                0
            );
            assert_ne!(attr.flags & ATTR_FLAG_DETACHED, 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn realtime_scheduling_is_rejected() {
        assert!(reject_realtime_scheduling(libc::SCHED_FIFO));
        assert!(reject_realtime_scheduling(libc::SCHED_RR));
        assert!(!reject_realtime_scheduling(libc::SCHED_OTHER));
    }

    #[test]
    fn keys_are_encoded_and_values_are_thread_local() {
        unsafe extern "sysv64" fn destructor(_: *mut c_void) {}
        unsafe {
            let mut key = 0;
            assert_eq!(bionic_pthread_key_create_ffi(&mut key, Some(destructor)), 0);
            assert_ne!(key & KEY_VALID_FLAG, 0);
            let value = 0x1234_usize as *mut c_void;
            assert_eq!(bionic_pthread_setspecific_ffi(key, value), 0);
            assert_eq!(bionic_pthread_getspecific_ffi(key), value);
            assert_eq!(bionic_pthread_key_delete_ffi(key), 0);
            assert!(bionic_pthread_getspecific_ffi(key).is_null());
        }
    }

    #[test]
    #[cfg_attr(
        all(windows, target_env = "gnu"),
        ignore = "this toolchain frees thread-locals first; the MSVC one does not"
    )]
    fn key_destructors_can_run_during_thread_tls_cleanup() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "sysv64" fn destructor(value: *mut c_void) {
            CALLED.fetch_add(1, Ordering::Relaxed);
            let key = value as libc::pthread_key_t;
            assert!(bionic_pthread_getspecific_ffi(key).is_null());
            assert_eq!(bionic_pthread_setspecific_ffi(key, ptr::null_mut()), 0);
        }

        unsafe {
            let mut key = 0;
            assert_eq!(bionic_pthread_key_create_ffi(&mut key, Some(destructor)), 0);
            std::thread::spawn(move || {
                assert_eq!(bionic_pthread_setspecific_ffi(key, key as *mut c_void), 0);
            })
            .join()
            .unwrap();
            assert_eq!(CALLED.load(Ordering::Relaxed), 1);
            assert_eq!(bionic_pthread_key_delete_ffi(key), 0);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_getspecific_on_four_threads() {
        const CALLS: u32 = 1_000_000;
        let mut key = 0;
        unsafe {
            assert_eq!(bionic_pthread_key_create_ffi(&mut key, None), 0);
            let start = std::time::Instant::now();
            let threads: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        bionic_pthread_setspecific_ffi(key, 0x10 as *const c_void);
                        for _ in 0..CALLS {
                            std::hint::black_box(bionic_pthread_getspecific_ffi(key));
                        }
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
            println!("getspecific, 4 threads: {:?}/op", start.elapsed() / CALLS);
            assert_eq!(bionic_pthread_key_delete_ffi(key), 0);
        }
    }

    static ORDER: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    unsafe extern "sysv64" fn record(argument: *mut c_void) {
        ORDER.lock().unwrap().push(argument as usize);
    }

    #[test]
    fn thread_destructors_run_newest_first_before_key_destructors_on_every_exit() {
        #[cfg(unix)]
        unsafe extern "sysv64-unwind" {
            fn pthread_exit(value: *mut c_void) -> !;
        }
        #[cfg(windows)]
        unsafe fn pthread_exit(value: *mut c_void) -> ! {
            let exit: unsafe extern "sysv64" fn(*mut c_void) -> ! =
                unsafe { std::mem::transmute(libc::exports()["pthread_exit"]) };
            unsafe { exit(value) }
        }
        unsafe extern "sysv64-unwind" fn guest_thread(argument: *mut c_void) -> *mut c_void {
            let key = argument as usize as libc::pthread_key_t;
            unsafe {
                assert_eq!(bionic_pthread_setspecific_ffi(key, 3 as *const c_void), 0);
                for value in [1_usize, 2] {
                    assert_eq!(
                        bionic_cxa_thread_atexit_impl_ffi(
                            Some(record),
                            value as *mut c_void,
                            ptr::null_mut()
                        ),
                        0
                    );
                }
                pthread_exit(ptr::null_mut())
            }
        }
        unsafe {
            let mut key = 0;
            assert_eq!(bionic_pthread_key_create_ffi(&mut key, Some(record)), 0);
            let mut thread = 0;
            assert_eq!(
                bionic_pthread_create_ffi(
                    &mut thread,
                    ptr::null(),
                    Some(guest_thread),
                    key as usize as *mut c_void
                ),
                0
            );
            assert_eq!(libc::pthread_join(thread, ptr::null_mut()), 0);
            assert_eq!(bionic_pthread_key_delete_ffi(key), 0);
            assert_eq!(*ORDER.lock().unwrap(), [2, 1, 3]);
            assert_eq!(
                bionic_cxa_thread_atexit_impl_ffi(None, ptr::null_mut(), ptr::null_mut()),
                libc::EINVAL
            );
        }
    }

    #[test]
    fn thread_destructors_of_an_unloaded_guest_are_skipped() {
        use std::sync::atomic::AtomicUsize;
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "sysv64" fn destructor(_: *mut c_void) {
            CALLED.fetch_add(1, Ordering::Relaxed);
        }
        let address = destructor as *const () as u64;
        let guest = guest_lifecycle::GuestLifecycle::new(vec![(address, address + 1)]).unwrap();
        let register = || unsafe {
            bionic_cxa_thread_atexit_impl_ffi(Some(destructor), ptr::null_mut(), ptr::null_mut())
        };
        assert_eq!(register(), 0);
        run_thread_destructors();
        assert_eq!(CALLED.load(Ordering::Relaxed), 1);
        assert_eq!(register(), 0);
        drop(guest);
        run_thread_destructors();
        assert_eq!(CALLED.load(Ordering::Relaxed), 1);
    }
}
