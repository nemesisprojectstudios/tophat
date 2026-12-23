// SPDX-License-Identifier: Apache-2.0

//! `thread_local!` for values that Roblox reads in its inner loops.
//!
//! Rust's MinGW toolchain for Windows makes several system calls for each
//! access to a `thread_local!`. This one makes a single cheap one there, and is
//! the usual macro everywhere else. The type must not need to be dropped.

#[cfg(not(all(windows, target_env = "gnu")))]
macro_rules! thread_value {
    (static $name:ident: $type:ty = $value:expr;) => {
        thread_local!(static $name: $type = const { $value });
    };
}

#[cfg(all(windows, target_env = "gnu"))]
macro_rules! thread_value {
    (static $name:ident: $type:ty = $value:expr;) => {
        static $name: $crate::runtime::thread_value::ThreadValue<$type> =
            $crate::runtime::thread_value::ThreadValue::new(|| $value);
    };
}
pub(crate) use thread_value;

#[cfg(all(windows, target_env = "gnu"))]
pub struct ThreadValue<T: 'static> {
    key: std::sync::OnceLock<u32>,
    make: fn() -> T,
}

#[cfg(all(windows, target_env = "gnu"))]
impl<T> ThreadValue<T> {
    pub const fn new(make: fn() -> T) -> ThreadValue<T> {
        ThreadValue {
            key: std::sync::OnceLock::new(),
            make,
        }
    }

    pub fn with<R>(&self, run: impl FnOnce(&T) -> R) -> R {
        use windows_sys::Win32::System::Threading::{FlsAlloc, FlsGetValue, FlsSetValue};
        unsafe extern "system" fn free<T>(value: *const std::ffi::c_void) {
            if !value.is_null() {
                drop(Box::from_raw(value.cast_mut().cast::<T>()));
            }
        }
        const { assert!(!std::mem::needs_drop::<T>()) };
        let key = *self
            .key
            .get_or_init(|| unsafe { FlsAlloc(Some(free::<T>)) });
        let mut value = unsafe { FlsGetValue(key) }.cast::<T>();
        if value.is_null() {
            value = Box::into_raw(Box::new((self.make)()));
            unsafe { FlsSetValue(key, value.cast()) };
        }
        run(unsafe { &*value })
    }
}
