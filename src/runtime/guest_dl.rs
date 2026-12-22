// SPDX-License-Identifier: Apache-2.0

//! `dlopen` and friends for Roblox.
//!
//! Android system libraries are answered from the shim registry and Vulkan from
//! its adapter. Nothing falls through to a host library of the same name, whose
//! ABI would differ.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Mutex, OnceLock};

use super::linker::{HostSymbolResolver, LinkerRegistry};
use super::vulkan;
use crate::logger::info;

// Libraries that are plain host libc on Linux.
const LIBC_LIBRARIES: [&str; 3] = ["libc.so", "libdl.so", "libm.so"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Library {
    /// The search order of Roblox itself, for a null name or handle.
    Global,
    Libc,
    Vulkan,
    Shim(&'static str),
}

// A handle is the address of its entry, which is never freed.
static HANDLES: Mutex<Vec<&'static Library>> = Mutex::new(Vec::new());

thread_local! {
    static ERROR: RefCell<(Option<CString>, Option<CString>)> = const { RefCell::new((None, None)) };
}

/// The process-wide registry, shared by relocation and `dlsym`.
pub fn registry() -> &'static LinkerRegistry {
    static REGISTRY: OnceLock<LinkerRegistry> = OnceLock::new();
    REGISTRY.get_or_init(LinkerRegistry::new)
}

fn fail(message: String) {
    ERROR.with(|error| error.borrow_mut().0 = CString::new(message).ok());
}

fn find_library(name: &str) -> Option<Library> {
    let name = name.rsplit('/').next().unwrap_or(name);
    if name == "libvulkan.so" || name == "libvulkan.so.1" {
        return vulkan::is_available().then_some(Library::Vulkan);
    }
    if LIBC_LIBRARIES.contains(&name) {
        return Some(Library::Libc);
    }
    registry().library_name(name).map(Library::Shim)
}

fn handle_for(library: Library) -> *mut c_void {
    let mut handles = HANDLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = match handles.iter().find(|entry| ***entry == library) {
        Some(entry) => *entry,
        None => {
            let entry: &'static Library = Box::leak(Box::new(library));
            handles.push(entry);
            entry
        }
    };
    (entry as *const Library).cast_mut().cast()
}

fn library_of(handle: *mut c_void) -> Option<Library> {
    if handle.is_null() {
        return Some(Library::Global);
    }
    HANDLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|entry| std::ptr::addr_eq(**entry as *const Library, handle))
        .map(|entry| **entry)
}

fn find_symbol(library: Library, name: &str) -> Option<usize> {
    let search = |soname: &str| {
        registry().resolve_symbol_with(soname, name, true, |name| HostSymbolResolver.resolve(name))
    };
    match library {
        Library::Global => search("libroblox.so"),
        Library::Libc => search("libc.so"),
        Library::Vulkan => vulkan::exported_symbol(name),
        Library::Shim(soname) => registry().library_symbol(soname, name),
    }
}

pub unsafe extern "sysv64" fn dlopen_ffi(name: *const c_char, _flags: c_int) -> *mut c_void {
    if name.is_null() {
        return handle_for(Library::Global);
    }
    let name = CStr::from_ptr(name).to_string_lossy();
    match find_library(&name) {
        Some(library) => handle_for(library),
        None => {
            info(&format!("Roblox asked for {name}, which is not available"));
            fail(format!("dlopen failed: library \"{name}\" not found"));
            std::ptr::null_mut()
        }
    }
}

pub unsafe extern "sysv64" fn dlsym_ffi(handle: *mut c_void, name: *const c_char) -> *mut c_void {
    if name.is_null() {
        fail("dlsym failed: no symbol name".to_string());
        return std::ptr::null_mut();
    }
    let name = CStr::from_ptr(name).to_string_lossy();
    let Some(library) = library_of(handle) else {
        fail(format!("dlsym failed: invalid handle {handle:p}"));
        return std::ptr::null_mut();
    };
    match find_symbol(library, &name) {
        Some(address) => address as *mut c_void,
        None => {
            fail(format!("undefined symbol: {name}"));
            std::ptr::null_mut()
        }
    }
}

pub extern "sysv64" fn dlclose_ffi(handle: *mut c_void) -> c_int {
    if handle.is_null() || library_of(handle).is_none() {
        fail(format!("dlclose failed: invalid handle {handle:p}"));
        return -1;
    }
    0
}

/// Returns the last error once; the text stays valid until the next call.
pub extern "sysv64" fn dlerror_ffi() -> *mut c_char {
    ERROR.with(|error| {
        let mut error = error.borrow_mut();
        error.1 = error.0.take();
        error
            .1
            .as_ref()
            .map_or(std::ptr::null_mut(), |text| text.as_ptr().cast_mut())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_libraries_open_by_name_and_only_export_their_own_symbols() {
        unsafe {
            let android = dlopen_ffi(c"libandroid.so".as_ptr(), 2);
            assert!(!android.is_null());
            assert_eq!(
                dlopen_ffi(c"/system/lib64/libandroid.so".as_ptr(), 2),
                android
            );
            assert!(!dlsym_ffi(android, c"AAssetManager_open".as_ptr()).is_null());
            assert!(dlsym_ffi(android, c"eglGetDisplay".as_ptr()).is_null());
            assert!(dlsym_ffi(android, c"malloc".as_ptr()).is_null());
            let error = CStr::from_ptr(dlerror_ffi()).to_str().unwrap();
            assert_eq!(error, "undefined symbol: malloc");
            assert!(dlerror_ffi().is_null());
            assert_eq!(dlclose_ffi(android), 0);
            assert_eq!(dlclose_ffi(8 as *mut c_void), -1);
        }
    }

    #[test]
    fn unknown_libraries_fail_and_libc_prefers_the_shims() {
        unsafe {
            assert!(dlopen_ffi(c"libdoesnotexist.so".as_ptr(), 2).is_null());
            assert!(!dlerror_ffi().is_null());
            let libc_handle = dlopen_ffi(c"libc.so".as_ptr(), 2);
            let open = dlsym_ffi(libc_handle, c"open".as_ptr()) as usize;
            assert_eq!(
                open,
                crate::runtime::bionic_path::bionic_open_ffi as *const () as usize
            );
            assert!(!dlsym_ffi(std::ptr::null_mut(), c"strlen".as_ptr()).is_null());
            assert!(dlsym_ffi(4096 as *mut c_void, c"strlen".as_ptr()).is_null());
        }
    }
}
