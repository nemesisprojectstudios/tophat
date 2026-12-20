// SPDX-License-Identifier: Apache-2.0

//! Bionic pthread attributes, thread creation and TLS keys.
//!
//! Scalar pthread handles remain host handles. Guest attribute buffers and
//! TLS keys use Bionic's layouts and are translated at this boundary.

#![cfg(target_os = "linux")]

use super::errno;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const BIONIC_DEFAULT_THREAD_STACK_SIZE: usize = 1024 * 1024 - 32 * 1024;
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

unsafe extern "C" {
    #[link_name = "pthread_create"]
    fn host_pthread_create(
        thread: *mut libc::pthread_t,
        attr: *const libc::pthread_attr_t,
        start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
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

fn invalid_pointer(pointer: *const c_void) -> bool {
    pointer.is_null() || (pointer as usize) < 4096
}

fn reject_realtime_scheduling(policy: c_int) -> bool {
    let base = policy & !libc::SCHED_RESET_ON_FORK;
    base == libc::SCHED_FIFO || base == libc::SCHED_RR
}

fn guest_stack_size(attr: &BionicPthreadAttr) -> usize {
    if attr.stack_size == 0 {
        BIONIC_DEFAULT_THREAD_STACK_SIZE
    } else {
        attr.stack_size
    }
}

fn guest_detach_state(attr: &BionicPthreadAttr) -> c_int {
    if attr.flags & ATTR_FLAG_DETACHED != 0 {
        libc::PTHREAD_CREATE_DETACHED
    } else {
        libc::PTHREAD_CREATE_JOINABLE
    }
}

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

struct ThreadStartContext {
    start: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    argument: *mut c_void,
}

unsafe extern "C" fn run_guest_thread(raw: *mut c_void) -> *mut c_void {
    let context = Box::from_raw(raw.cast::<ThreadStartContext>());
    (context.start)(context.argument)
}

pub unsafe extern "C" fn bionic_pthread_attr_init_ffi(attr: *mut BionicPthreadAttr) -> c_int {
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

pub unsafe extern "C" fn bionic_pthread_attr_destroy_ffi(_attr: *mut BionicPthreadAttr) -> c_int {
    0
}

pub unsafe extern "C" fn bionic_pthread_attr_setstacksize_ffi(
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

pub unsafe extern "C" fn bionic_pthread_attr_setdetachstate_ffi(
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

pub unsafe extern "C" fn bionic_pthread_attr_setschedparam_ffi(
    attr: *mut BionicPthreadAttr,
    parameters: *const libc::sched_param,
) -> c_int {
    if invalid_pointer(attr.cast()) || parameters.is_null() {
        return libc::EINVAL;
    }
    (*attr).sched_priority = (*parameters).sched_priority;
    0
}

pub unsafe extern "C" fn bionic_pthread_attr_getstack_ffi(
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

pub unsafe extern "C" fn bionic_pthread_getattr_np_ffi(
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

pub unsafe extern "C" fn bionic_pthread_create_ffi(
    thread: *mut libc::pthread_t,
    attr: *const BionicPthreadAttr,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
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

pub unsafe extern "C" fn bionic_pthread_setschedparam_ffi(
    thread: libc::pthread_t,
    policy: c_int,
    parameters: *const libc::sched_param,
) -> c_int {
    if reject_realtime_scheduling(policy) {
        return libc::EPERM;
    }
    host_pthread_setschedparam(thread, policy, parameters)
}

pub unsafe extern "C" fn bionic_sched_setscheduler_ffi(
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

struct KeyRegistry {
    slots: [KeySlot; KEY_COUNT],
}

impl KeyRegistry {
    fn new() -> Self {
        let slots: [KeySlot; KEY_COUNT] = std::array::from_fn(|_| KeySlot {
            sequence: AtomicU64::new(0),
            destructor: AtomicPtr::new(ptr::null_mut()),
        });
        slots[0].sequence.store(SEQUENCE_IN_USE, Ordering::Relaxed);
        slots[1].sequence.store(SEQUENCE_IN_USE, Ordering::Relaxed);
        Self { slots }
    }
}

static KEY_REGISTRY: OnceLock<Mutex<KeyRegistry>> = OnceLock::new();

fn key_registry() -> &'static Mutex<KeyRegistry> {
    KEY_REGISTRY.get_or_init(|| Mutex::new(KeyRegistry::new()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, KeyRegistry> {
    key_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static CLEANING_DATA: OnceLock<Mutex<HashMap<libc::pthread_t, usize>>> = OnceLock::new();

fn cleaning_data() -> &'static Mutex<HashMap<libc::pthread_t, usize>> {
    CLEANING_DATA.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Copy)]
struct KeyValue {
    sequence: u64,
    value: *mut c_void,
}

struct ThreadKeyData {
    values: [KeyValue; KEY_COUNT],
}

type CleaningData = RefCell<[KeyValue; KEY_COUNT]>;

fn with_cleaning_data<R>(callback: impl FnOnce(&CleaningData) -> R) -> Option<R> {
    let thread = unsafe { libc::pthread_self() };
    let pointer = cleaning_data()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&thread)
        .copied()?;
    let data = unsafe { &*(pointer as *const CleaningData) };
    Some(callback(data))
}

impl Drop for ThreadKeyData {
    fn drop(&mut self) {
        let values = RefCell::new(std::mem::replace(
            &mut self.values,
            [KeyValue {
                sequence: 0,
                value: ptr::null_mut(),
            }; KEY_COUNT],
        ));
        let thread = unsafe { libc::pthread_self() };
        cleaning_data()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread, &values as *const CleaningData as usize);
        cleanup_thread_keys(&values);
        cleaning_data()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&thread);
    }
}

thread_local! {
    static THREAD_KEY_DATA: RefCell<ThreadKeyData> = const { RefCell::new(ThreadKeyData {
        values: [KeyValue { sequence: 0, value: ptr::null_mut() }; KEY_COUNT],
    }) };
}

fn decode_key(key: libc::pthread_key_t) -> Option<usize> {
    let encoded = key;
    if encoded & KEY_VALID_FLAG == 0 {
        return None;
    }
    let index = (encoded & !KEY_VALID_FLAG) as usize;
    (index < KEY_COUNT).then_some(index)
}

fn cleanup_thread_keys(data: &CleaningData) {
    for _ in 0..DESTRUCTOR_ITERATIONS {
        let mut pending: [Option<(usize, u64, *mut c_void, *mut c_void)>; KEY_COUNT] =
            [None; KEY_COUNT];
        let mut called = 0;
        {
            let registry = lock_registry();
            let mut values = data.borrow_mut();
            for (index, slot) in registry.slots.iter().enumerate() {
                let sequence = slot.sequence.load(Ordering::Acquire);
                let value = values[index];
                if sequence & SEQUENCE_IN_USE == 0
                    || value.sequence != sequence
                    || value.value.is_null()
                {
                    continue;
                }
                let destructor = slot.destructor.load(Ordering::Relaxed);
                if sequence != slot.sequence.load(Ordering::Acquire) || destructor.is_null() {
                    continue;
                }
                values[index].value = ptr::null_mut();
                pending[index] = Some((index, sequence, value.value, destructor));
                called += 1;
            }
        }
        if called == 0 {
            return;
        }
        for entry in pending.into_iter().flatten() {
            let (_, _, value, destructor) = entry;
            let destructor: unsafe extern "C" fn(*mut c_void) =
                unsafe { std::mem::transmute(destructor) };
            unsafe { destructor(value) };
        }
    }
}

pub unsafe extern "C" fn bionic_pthread_key_create_ffi(
    key: *mut libc::pthread_key_t,
    destructor: Option<unsafe extern "C" fn(*mut c_void)>,
) -> c_int {
    if key.is_null() {
        return libc::EINVAL;
    }
    let destructor = destructor
        .map(|function| function as *mut c_void)
        .unwrap_or(ptr::null_mut());
    let registry = lock_registry();
    for (index, slot) in registry.slots.iter().enumerate() {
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

pub unsafe extern "C" fn bionic_pthread_key_delete_ffi(key: libc::pthread_key_t) -> c_int {
    let Some(index) = decode_key(key) else {
        return libc::EINVAL;
    };
    let registry = lock_registry();
    let slot = &registry.slots[index];
    let sequence = slot.sequence.load(Ordering::Relaxed);
    if sequence & SEQUENCE_IN_USE == 0 {
        return libc::EINVAL;
    }
    slot.sequence.store(sequence + 1, Ordering::Release);
    slot.destructor.store(ptr::null_mut(), Ordering::Relaxed);
    0
}

pub unsafe extern "C" fn bionic_pthread_getspecific_ffi(key: libc::pthread_key_t) -> *mut c_void {
    let Some(index) = decode_key(key) else {
        return ptr::null_mut();
    };
    if let Some(value) = with_cleaning_data(|data| {
        let registry = lock_registry();
        let sequence = registry.slots[index].sequence.load(Ordering::Acquire);
        let value = data.borrow()[index];
        if sequence & SEQUENCE_IN_USE != 0 && value.sequence == sequence {
            value.value
        } else {
            ptr::null_mut()
        }
    }) {
        return value;
    }
    THREAD_KEY_DATA
        .try_with(|data| {
            let registry = lock_registry();
            let sequence = registry.slots[index].sequence.load(Ordering::Acquire);
            let value = data.borrow().values[index];
            if sequence & SEQUENCE_IN_USE != 0 && value.sequence == sequence {
                value.value
            } else {
                ptr::null_mut()
            }
        })
        .unwrap_or(ptr::null_mut())
}

pub unsafe extern "C" fn bionic_pthread_setspecific_ffi(
    key: libc::pthread_key_t,
    value: *const c_void,
) -> c_int {
    let Some(index) = decode_key(key) else {
        return libc::EINVAL;
    };
    if let Some(result) = with_cleaning_data(|data| {
        let registry = lock_registry();
        let sequence = registry.slots[index].sequence.load(Ordering::Acquire);
        if sequence & SEQUENCE_IN_USE == 0 {
            return libc::EINVAL;
        }
        data.borrow_mut()[index] = KeyValue {
            sequence,
            value: value as *mut c_void,
        };
        0
    }) {
        return result;
    }
    THREAD_KEY_DATA
        .try_with(|data| {
            let registry = lock_registry();
            let sequence = registry.slots[index].sequence.load(Ordering::Acquire);
            if sequence & SEQUENCE_IN_USE == 0 {
                return libc::EINVAL;
            }
            data.borrow_mut().values[index] = KeyValue {
                sequence,
                value: value as *mut c_void,
            };
            0
        })
        .unwrap_or(libc::EINVAL)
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

    #[test]
    fn realtime_scheduling_is_rejected() {
        assert!(reject_realtime_scheduling(libc::SCHED_FIFO));
        assert!(reject_realtime_scheduling(libc::SCHED_RR));
        assert!(!reject_realtime_scheduling(libc::SCHED_OTHER));
    }

    #[test]
    fn keys_are_encoded_and_values_are_thread_local() {
        unsafe extern "C" fn destructor(_: *mut c_void) {}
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
    fn key_destructors_can_run_during_thread_tls_cleanup() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn destructor(value: *mut c_void) {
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
}
