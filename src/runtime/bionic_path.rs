// SPDX-License-Identifier: Apache-2.0

//! Android path translation and libc file-API adapters.

use super::paths::RuntimePaths;
#[cfg(windows)]
use super::winlibc as libc;
use super::ProcessEnvironment;
use std::ffi::{c_char, c_int, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{OnceLock, RwLock};

type Mapping = (Vec<u8>, Vec<u8>);
static MAPPINGS: OnceLock<RwLock<Vec<Mapping>>> = OnceLock::new();

// Roblox looks for its certificates in several places. All of them lead to the
// system's, which are kept up to date.
#[cfg(unix)]
const HOST_CA_BUNDLES: &[&str] = &["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt"];
// Windows keeps only the certificates it has needed so far, so there Roblox's
// own have to do. Anyone may create such a folder there, too.
#[cfg(windows)]
const HOST_CA_BUNDLES: &[&str] = &[];
const CA_BUNDLE_ALIASES: [&str; 8] = [
    "/data/user/0/com.roblox.client/files/exe/cacert.pem",
    "/data/data/com.roblox.client/files/exe/cacert.pem",
    "/data/user/0/com.roblox.client/files/exe/ssl/cacert.pem",
    "/data/data/com.roblox.client/files/exe/ssl/cacert.pem",
    "ssl/cacert.pem",
    "content/ssl/cacert.pem",
    "rbx_bin/assets/ssl/cacert.pem",
    "rbx_bin/assets/content/ssl/cacert.pem",
];

fn bytes(path: &Path) -> Vec<u8> {
    super::guest_path(path).into_bytes()
}

fn default_mappings() -> Vec<Mapping> {
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    let mut mappings = Vec::new();
    let mut register = |android: &str, host: PathBuf| {
        mappings.push((android.as_bytes().to_vec(), bytes(&host)));
    };
    register(
        "/data/user/0/com.roblox.client/cache",
        paths.android_cache_root.clone(),
    );
    register(
        "/data/data/com.roblox.client/cache",
        paths.android_cache_root.clone(),
    );
    register(
        "/data/user/0/com.roblox.client",
        paths.android_data_root.clone(),
    );
    register(
        "/data/data/com.roblox.client",
        paths.android_data_root.clone(),
    );
    register(
        "/sdcard/Android/data/com.roblox.client",
        paths
            .android_data_root
            .join("sdcard/Android/data/com.roblox.client"),
    );
    register(
        "/storage/emulated/0/Android/data/com.roblox.client",
        paths
            .android_data_root
            .join("sdcard/Android/data/com.roblox.client"),
    );
    register("rbx_bin", paths.data_root.join("rbx_bin"));
    let active = paths.resolve_active_payload();
    if active.active {
        register("rbx_bin/assets/content", active.assets_content.clone());
        register("rbx_bin/assets", active.root.join("assets"));
        register("content", active.assets_content.clone());
        // Windows asks for special rights to make links, so there are none.
        #[cfg(windows)]
        for name in ["assets", "sober_apk", "libroblox.so"] {
            let target = active.root.join(name);
            register(&format!("rbx_bin/{name}"), target.clone());
            let link = paths.data_root.join("rbx_bin").join(name);
            register(&super::guest_path(&link), target);
        }
    }
    let own_bundle = active.root.join("assets/ssl/cacert.pem");
    if let Some(bundle) = HOST_CA_BUNDLES
        .iter()
        .map(PathBuf::from)
        .chain(active.active.then_some(own_bundle))
        .find(|path| path.is_file())
    {
        for alias in CA_BUNDLE_ALIASES {
            register(alias, bundle.clone());
        }
        if active.active {
            for directory in [active.assets_content, active.root.join("assets")] {
                let alias = directory.join("ssl/cacert.pem");
                register(&super::guest_path(&alias), bundle.clone());
            }
        }
    }
    mappings
}

fn mappings() -> &'static RwLock<Vec<Mapping>> {
    MAPPINGS.get_or_init(|| RwLock::new(default_mappings()))
}

pub fn refresh_mappings() {
    *mappings()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = default_mappings();
}

fn prefix_matches(path: &[u8], prefix: &[u8]) -> bool {
    path.starts_with(prefix)
        && (path.len() == prefix.len() || path.get(prefix.len()) == Some(&b'/'))
}

fn translate_with(mappings: &[(Vec<u8>, Vec<u8>)], path: &[u8]) -> Vec<u8> {
    let mut matches: Vec<_> = mappings
        .iter()
        .filter(|(prefix, _)| prefix_matches(path, prefix))
        .collect();
    matches.sort_by_key(|entry| std::cmp::Reverse(entry.0.len()));
    if let Some((prefix, host)) = matches.first() {
        let mut translated = host.clone();
        translated.extend_from_slice(&path[prefix.len()..]);
        translated
    } else {
        path.to_vec()
    }
}

/// Host location of a path as the guest names it.
pub fn host_location(android_path: &str) -> PathBuf {
    let mappings = mappings()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = translate_with(&mappings, android_path.as_bytes());
    #[cfg(windows)]
    return libc::host_path(&path);
    #[cfg(unix)]
    <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path).into()
}

fn host_path(path: *const c_char) -> Option<CString> {
    if path.is_null() {
        return None;
    }
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    let mappings = mappings()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    CString::new(translate_with(&mappings, path)).ok()
}

pub unsafe extern "sysv64" fn bionic_open_ffi(
    path: *const c_char,
    flags: c_int,
    mode: libc::mode_t,
) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::open(path.as_ptr(), flags, mode)
}

pub unsafe extern "sysv64" fn bionic_open_2_ffi(path: *const c_char, flags: c_int) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    if flags & libc::O_CREAT != 0 {
        libc::open(path.as_ptr(), flags, 0o600)
    } else {
        libc::open(path.as_ptr(), flags, 0)
    }
}

pub unsafe extern "sysv64" fn bionic_fopen_ffi(
    path: *const c_char,
    mode: *const c_char,
) -> *mut libc::FILE {
    let Some(path) = host_path(path) else {
        return ptr::null_mut();
    };
    libc::fopen(path.as_ptr(), mode)
}

pub unsafe extern "sysv64" fn bionic_access_ffi(path: *const c_char, mode: c_int) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::access(path.as_ptr(), mode)
}

pub unsafe extern "sysv64" fn bionic_stat_ffi(
    path: *const c_char,
    output: *mut libc::stat,
) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::stat(path.as_ptr(), output)
}

pub unsafe extern "sysv64" fn bionic_lstat_ffi(
    path: *const c_char,
    output: *mut libc::stat,
) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::lstat(path.as_ptr(), output)
}

pub unsafe extern "sysv64" fn bionic_statvfs_ffi(
    path: *const c_char,
    output: *mut libc::statvfs,
) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::statvfs(path.as_ptr(), output)
}

pub unsafe extern "sysv64" fn bionic_statfs_ffi(
    path: *const c_char,
    output: *mut libc::statfs,
) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::statfs(path.as_ptr(), output)
}

pub unsafe extern "sysv64" fn bionic_mkdir_ffi(path: *const c_char, mode: libc::mode_t) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::mkdir(path.as_ptr(), mode)
}

pub unsafe extern "sysv64" fn bionic_opendir_ffi(path: *const c_char) -> *mut libc::DIR {
    let Some(path) = host_path(path) else {
        return ptr::null_mut();
    };
    libc::opendir(path.as_ptr())
}

pub unsafe extern "sysv64" fn bionic_rename_ffi(
    old_path: *const c_char,
    new_path: *const c_char,
) -> c_int {
    let (Some(old_path), Some(new_path)) = (host_path(old_path), host_path(new_path)) else {
        return -1;
    };
    libc::rename(old_path.as_ptr(), new_path.as_ptr())
}

pub unsafe extern "sysv64" fn bionic_unlink_ffi(path: *const c_char) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::unlink(path.as_ptr())
}

pub unsafe extern "sysv64" fn bionic_rmdir_ffi(path: *const c_char) -> c_int {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::rmdir(path.as_ptr())
}

pub unsafe extern "sysv64" fn bionic_realpath_ffi(
    path: *const c_char,
    resolved: *mut c_char,
) -> *mut c_char {
    let Some(path) = host_path(path) else {
        return ptr::null_mut();
    };
    libc::realpath(path.as_ptr(), resolved)
}

pub unsafe extern "sysv64" fn bionic_readlink_ffi(
    path: *const c_char,
    buffer: *mut c_char,
    size: usize,
) -> libc::ssize_t {
    let Some(path) = host_path(path) else {
        return -1;
    };
    libc::readlink(path.as_ptr(), buffer, size)
}

pub unsafe extern "sysv64" fn bionic_readlink_chk_ffi(
    path: *const c_char,
    buffer: *mut c_char,
    length: usize,
    buffer_size: usize,
) -> libc::ssize_t {
    if length > isize::MAX as usize || length > buffer_size {
        libc::abort();
    }
    bionic_readlink_ffi(path, buffer, length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_translation_preserves_unmapped_paths() {
        let mappings = vec![
            (b"/data".to_vec(), b"/host/data".to_vec()),
            (b"/data/special".to_vec(), b"/host/special".to_vec()),
        ];
        assert_eq!(
            translate_with(&mappings, b"/data/special/file"),
            b"/host/special/file"
        );
        assert_eq!(translate_with(&mappings, b"/other/file"), b"/other/file");
        assert_eq!(translate_with(&mappings, b"/database"), b"/database");
    }

    #[test]
    fn readlink_wrapper_delegates_to_host() {
        unsafe {
            let path = c"/proc/self/exe";
            let mut buffer = [0_u8; 256];
            let length =
                bionic_readlink_ffi(path.as_ptr(), buffer.as_mut_ptr().cast(), buffer.len());
            assert!(length > 0);
            assert!(std::str::from_utf8(&buffer[..length as usize]).is_ok());
        }
    }
}
