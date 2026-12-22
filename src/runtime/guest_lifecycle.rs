// SPDX-License-Identifier: Apache-2.0

#[cfg(windows)]
use super::winlibc as libc;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestDestructor {
    pub function: usize,
    pub argument: usize,
    pub with_argument: bool,
}

struct LifecycleState {
    ranges: Vec<(u64, u64)>,
    destructors: Vec<GuestDestructor>,
}

pub struct LifecycleInner {
    loaded: AtomicBool,
    state: Mutex<LifecycleState>,
}

static LIFECYCLES: OnceLock<Mutex<HashMap<usize, Weak<LifecycleInner>>>> = OnceLock::new();

fn lifecycles() -> &'static Mutex<HashMap<usize, Weak<LifecycleInner>>> {
    LIFECYCLES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct GuestLifecycle {
    inner: Arc<LifecycleInner>,
}

impl GuestLifecycle {
    pub fn new(ranges: Vec<(u64, u64)>) -> Result<GuestLifecycle, String> {
        let inner = Arc::new(LifecycleInner {
            loaded: AtomicBool::new(true),
            state: Mutex::new(LifecycleState {
                ranges,
                destructors: Vec::new(),
            }),
        });
        let id = Arc::as_ptr(&inner) as usize;
        lifecycles()
            .lock()
            .map_err(|_| "guest lifecycle registry lock failed".to_string())?
            .insert(id, Arc::downgrade(&inner));
        Ok(GuestLifecycle { inner })
    }

    pub fn add_ranges(&self, ranges: Vec<(u64, u64)>) -> Result<(), String> {
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| "guest lifecycle lock failed".to_string())?;
        state.ranges.extend(ranges);
        Ok(())
    }

    pub(crate) fn next_destructor(&self) -> Option<GuestDestructor> {
        self.inner.state.lock().ok()?.destructors.pop()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner
            .state
            .lock()
            .map(|state| state.destructors.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn push(&self, destructor: GuestDestructor) -> Result<(), c_int> {
        Self::push_inner(&self.inner, destructor)
    }

    fn push_inner(inner: &LifecycleInner, destructor: GuestDestructor) -> Result<(), c_int> {
        let mut state = inner.state.lock().map_err(|_| libc::EINVAL)?;
        state.destructors.push(destructor);
        Ok(())
    }
}

impl Drop for GuestLifecycle {
    fn drop(&mut self) {
        self.inner.loaded.store(false, Ordering::Release);
        let id = Arc::as_ptr(&self.inner) as usize;
        if let Ok(mut registry) = lifecycles().lock() {
            registry.remove(&id);
        }
    }
}

fn contains(inner: &LifecycleInner, address: usize) -> bool {
    let Ok(state) = inner.state.lock() else {
        return false;
    };
    let address = address as u64;
    state
        .ranges
        .iter()
        .any(|(start, end)| address >= *start && address < *end)
}

fn owner(function: usize, dso_handle: usize) -> Option<Arc<LifecycleInner>> {
    let candidates = {
        let registry = lifecycles().lock().ok()?;
        registry
            .values()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>()
    };
    if dso_handle != 0 {
        if let Some(inner) = candidates.iter().find(|inner| contains(inner, dso_handle)) {
            return Some(inner.clone());
        }
    }
    candidates
        .into_iter()
        .find(|inner| contains(inner, function))
}

/// Weak link from a registration to the guest whose code it points into.
pub enum GuestOwner {
    Host,
    Guest(Weak<LifecycleInner>),
}

impl GuestOwner {
    pub fn is_loaded(&self) -> bool {
        match self {
            GuestOwner::Host => true,
            // Lookups hold brief strong references, so liveness is not enough.
            GuestOwner::Guest(guest) => guest
                .upgrade()
                .is_some_and(|guest| guest.loaded.load(Ordering::Acquire)),
        }
    }
}

pub fn owner_of(function: usize, dso_handle: usize) -> GuestOwner {
    match owner(function, dso_handle) {
        Some(inner) => GuestOwner::Guest(Arc::downgrade(&inner)),
        None => GuestOwner::Host,
    }
}

fn register(
    function: usize,
    argument: usize,
    dso_handle: usize,
    with_argument: bool,
) -> Result<(), c_int> {
    if function == 0 {
        return Err(libc::EINVAL);
    }
    let inner = owner(function, dso_handle).ok_or(libc::EINVAL)?;
    GuestLifecycle::push_inner(
        &inner,
        GuestDestructor {
            function,
            argument,
            with_argument,
        },
    )
}

pub unsafe extern "sysv64" fn atexit_ffi(function: Option<unsafe extern "sysv64" fn()>) -> c_int {
    let Some(function) = function else {
        return libc::EINVAL;
    };
    match register(function as usize, 0, 0, false) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

pub unsafe extern "sysv64" fn cxa_atexit_ffi(
    function: Option<unsafe extern "sysv64" fn(*mut c_void)>,
    argument: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    let Some(function) = function else {
        return libc::EINVAL;
    };
    match register(
        function as usize,
        argument as usize,
        dso_handle as usize,
        true,
    ) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "sysv64" fn first() {}
    unsafe extern "sysv64" fn second() {}

    #[test]
    fn destructor_queue_is_lifo() {
        let lifecycle = GuestLifecycle::new(Vec::new()).unwrap();
        lifecycle
            .push(GuestDestructor {
                function: 1,
                argument: 0,
                with_argument: false,
            })
            .unwrap();
        lifecycle
            .push(GuestDestructor {
                function: 2,
                argument: 0,
                with_argument: false,
            })
            .unwrap();
        assert_eq!(lifecycle.next_destructor().unwrap().function, 2);
        assert_eq!(lifecycle.next_destructor().unwrap().function, 1);
        assert!(lifecycle.next_destructor().is_none());
    }

    #[test]
    fn ffi_registration_uses_the_guest_mapping_owner() {
        let address = first as *const () as usize;
        let lifecycle = GuestLifecycle::new(vec![(address as u64, address as u64 + 1)]).unwrap();
        assert_eq!(unsafe { atexit_ffi(Some(first)) }, 0);
        assert_eq!(lifecycle.len(), 1);
        let destructor = lifecycle.next_destructor().unwrap();
        assert_eq!(destructor.function, address);
        assert!(!destructor.with_argument);
        drop(lifecycle);
        assert_eq!(unsafe { atexit_ffi(Some(first)) }, libc::EINVAL);
    }

    #[test]
    fn cxa_registration_uses_the_dso_handle() {
        unsafe extern "sysv64" fn destructor(_: *mut c_void) {}
        let function = destructor as *const () as usize;
        let dso = second as *const () as usize;
        let lifecycle = GuestLifecycle::new(vec![
            (function as u64, function as u64 + 1),
            (dso as u64, dso as u64 + 1),
        ])
        .unwrap();
        assert_eq!(
            unsafe { cxa_atexit_ffi(Some(destructor), 0x1234 as *mut c_void, dso as *mut c_void) },
            0
        );
        let destructor = lifecycle.next_destructor().unwrap();
        assert_eq!(destructor.argument, 0x1234);
        assert!(destructor.with_argument);
    }

    #[test]
    fn large_guests_can_register_every_static_destructor() {
        let lifecycle = GuestLifecycle::new(Vec::new()).unwrap();
        for function in 0..10_000 {
            lifecycle
                .push(GuestDestructor {
                    function,
                    argument: 0,
                    with_argument: false,
                })
                .unwrap();
        }
        assert_eq!(lifecycle.len(), 10_000);
    }
}
