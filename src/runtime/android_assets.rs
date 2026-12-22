// SPDX-License-Identifier: Apache-2.0

//! Android `AAssetManager` over the active payload's asset tree, ported from
//! Nightcap's libandroid_stub.cc.
//!
//! Payload files are mapped instead of copied, so large assets share the page
//! cache. Overlay files can change while Roblox runs, so those are copied.

#![allow(non_snake_case)]

#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, IntoRawFd};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use super::errno;

// Below this a copy is cheaper than setting up and tearing down a mapping.
const MAP_THRESHOLD: usize = 64 * 1024;

#[derive(Clone, Default)]
struct Roots {
    assets: PathBuf,
    overlay: Option<PathBuf>,
}

static ROOTS: RwLock<Option<Roots>> = RwLock::new(None);
static ASSET_MANAGER: u8 = 0;

/// Serves assets from `content` (`<assets>/content`) and its sibling folders,
/// with files in `overlay` taking precedence.
pub fn configure(content: &Path, overlay: Option<PathBuf>) {
    let roots = Roots {
        assets: content.parent().unwrap_or(content).to_path_buf(),
        overlay: overlay.filter(|path| !path.as_os_str().is_empty()),
    };
    *ROOTS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(roots);
}

enum Data {
    Owned(Vec<u8>),
    Mapped { address: *mut c_void, length: usize },
}

impl Data {
    fn load(file: &mut File, length: usize, immutable: bool) -> std::io::Result<Data> {
        if immutable && length >= MAP_THRESHOLD {
            #[cfg(unix)]
            let descriptor = file.as_raw_fd();
            #[cfg(windows)]
            let descriptor = libc::adopt(file.try_clone()?);
            let address = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    length,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    descriptor,
                    0,
                )
            };
            #[cfg(windows)]
            unsafe {
                libc::close(descriptor)
            };
            if address != libc::MAP_FAILED {
                return Ok(Data::Mapped { address, length });
            }
        }
        let mut bytes = Vec::with_capacity(length);
        file.read_to_end(&mut bytes)?;
        Ok(Data::Owned(bytes))
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Data::Owned(bytes) => bytes,
            Data::Mapped { address, length } => unsafe {
                std::slice::from_raw_parts(address.cast(), *length)
            },
        }
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        if let Data::Mapped { address, length } = *self {
            unsafe { libc::munmap(address, length) };
        }
    }
}

struct Asset {
    path: PathBuf,
    data: Data,
    offset: usize,
}

fn relative_name(name: &str) -> Option<&str> {
    let name = ["file:///android_asset/", "rbxasset://"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name);
    name.split('/')
        .all(|segment| !matches!(segment, "" | "." | ".."))
        .then_some(name)
}

fn candidates<'a>(directory: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    let stripped = ["assets/", "content/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name);
    ["", "content", "ExtraContent"]
        .into_iter()
        .flat_map(move |folder| {
            let folder = directory.join(folder);
            let requested = folder.join(name);
            let alternative = (stripped != name).then(|| folder.join(stripped));
            std::iter::once(requested).chain(alternative)
        })
}

fn open_asset(roots: &Roots, name: &str) -> Option<Asset> {
    let name = relative_name(name)?;
    let overlay = roots.overlay.as_deref().map(|path| (path, false));
    for (directory, immutable) in overlay.into_iter().chain([(roots.assets.as_path(), true)]) {
        for path in candidates(directory, name) {
            let Ok(mut file) = File::open(&path) else {
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let data = Data::load(&mut file, metadata.len() as usize, immutable).ok()?;
            return Some(Asset {
                path,
                data,
                offset: 0,
            });
        }
    }
    None
}

unsafe fn asset<'a>(asset: *mut c_void) -> Option<&'a mut Asset> {
    asset.cast::<Asset>().as_mut()
}

pub extern "sysv64" fn AAssetManager_fromJava(
    _env: *mut c_void,
    _manager: *mut c_void,
) -> *mut c_void {
    (&ASSET_MANAGER as *const u8).cast_mut().cast()
}

pub unsafe extern "sysv64" fn AAssetManager_open(
    manager: *mut c_void,
    filename: *const c_char,
    _mode: c_int,
) -> *mut c_void {
    if manager.is_null() || filename.is_null() {
        errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    let opened = CStr::from_ptr(filename).to_str().ok().and_then(|name| {
        let roots = ROOTS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        open_asset(&roots, name)
    });
    match opened {
        Some(asset) => Box::into_raw(Box::new(asset)).cast(),
        None => {
            errno::set(libc::ENOENT);
            std::ptr::null_mut()
        }
    }
}

pub unsafe extern "sysv64" fn AAsset_close(asset: *mut c_void) {
    if !asset.is_null() {
        drop(Box::from_raw(asset.cast::<Asset>()));
    }
}

pub unsafe extern "sysv64" fn AAsset_read(
    handle: *mut c_void,
    buffer: *mut c_void,
    count: usize,
) -> c_int {
    let Some(asset) = asset(handle).filter(|_| !buffer.is_null()) else {
        return -1;
    };
    let remaining = &asset.data.bytes()[asset.offset..];
    let length = remaining.len().min(count).min(c_int::MAX as usize);
    std::ptr::copy_nonoverlapping(remaining.as_ptr(), buffer.cast(), length);
    asset.offset += length;
    length as c_int
}

pub unsafe extern "sysv64" fn AAsset_seek(handle: *mut c_void, offset: i64, whence: c_int) -> i64 {
    let Some(asset) = asset(handle) else {
        return -1;
    };
    let length = asset.data.bytes().len();
    let base = match whence {
        libc::SEEK_SET => 0,
        libc::SEEK_CUR => asset.offset,
        libc::SEEK_END => length,
        _ => {
            errno::set(libc::EINVAL);
            return -1;
        }
    };
    match (base as i64).checked_add(offset) {
        Some(target) if target >= 0 => {
            asset.offset = (target as usize).min(length);
            asset.offset as i64
        }
        _ => {
            errno::set(libc::EINVAL);
            -1
        }
    }
}

pub unsafe extern "sysv64" fn AAsset_getBuffer(handle: *mut c_void) -> *const c_void {
    match asset(handle) {
        Some(asset) if asset.data.bytes().is_empty() => c"".as_ptr().cast(),
        Some(asset) => asset.data.bytes().as_ptr().cast(),
        None => std::ptr::null(),
    }
}

pub unsafe extern "sysv64" fn AAsset_getLength(handle: *mut c_void) -> i64 {
    asset(handle).map_or(0, |asset| asset.data.bytes().len() as i64)
}

pub unsafe extern "sysv64" fn AAsset_getRemainingLength(handle: *mut c_void) -> i64 {
    asset(handle).map_or(0, |asset| (asset.data.bytes().len() - asset.offset) as i64)
}

pub unsafe extern "sysv64" fn AAsset_openFileDescriptor(
    handle: *mut c_void,
    start: *mut i64,
    length: *mut i64,
) -> c_int {
    let Some(asset) = asset(handle) else {
        return -1;
    };
    let Ok(file) = File::open(&asset.path) else {
        return -1;
    };
    if !start.is_null() {
        *start = 0;
    }
    if !length.is_null() {
        *length = asset.data.bytes().len() as i64;
    }
    #[cfg(windows)]
    return libc::adopt(file);
    #[cfg(unix)]
    file.into_raw_fd()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str, files: &[(&str, &[u8])]) -> Tree {
            let root =
                std::env::temp_dir().join(format!("tophat-assets-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            for (file, data) in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, data).unwrap();
            }
            Tree(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn names_resolve_through_content_folders_and_never_escape() {
        let assets = Tree::new(
            "names",
            &[
                ("payload/content/fonts/a.ttf", b"stock"),
                ("payload/content/fonts/b.ttf", b"stock"),
                ("payload/ExtraContent/models/App.rbxm", b"rbxm"),
                ("overlay/content/fonts/a.ttf", b"custom"),
                ("secret", b"secret"),
            ],
        );
        let roots = Roots {
            assets: assets.0.join("payload"),
            overlay: Some(assets.0.join("overlay")),
        };
        let read = |name: &str| open_asset(&roots, name).map(|asset| asset.data.bytes().to_vec());
        assert_eq!(read("rbxasset://fonts/a.ttf").unwrap(), b"custom");
        assert_eq!(read("content/fonts/b.ttf").unwrap(), b"stock");
        assert_eq!(read("assets/content/fonts/b.ttf").unwrap(), b"stock");
        assert_eq!(read("models/App.rbxm").unwrap(), b"rbxm");
        assert!(read("../secret").is_none());
        assert!(read("rbxasset://fonts/../../../secret").is_none());
        assert!(read("/fonts/b.ttf").is_none());
        assert!(read("content/fonts").is_none());
        assert!(read("").is_none());
    }

    #[test]
    fn mapped_and_copied_assets_read_seek_and_reopen_alike() {
        let large: Vec<u8> = (0..MAP_THRESHOLD + 5).map(|value| value as u8).collect();
        let assets = Tree::new(
            "io",
            &[
                ("content/large", &large),
                ("content/small", b"mocktail-assets"),
                ("content/empty", b""),
            ],
        );
        configure(&assets.0.join("content"), None);
        unsafe {
            let manager = AAssetManager_fromJava(std::ptr::null_mut(), std::ptr::null_mut());
            for (name, expected) in [
                (c"large", large.as_slice()),
                (c"small", b"mocktail-assets"),
                (c"empty", b""),
            ] {
                let asset = AAssetManager_open(manager, name.as_ptr(), 0);
                assert!(!asset.is_null());
                let length = expected.len();
                assert_eq!(AAsset_getLength(asset), length as i64);
                assert!(!AAsset_getBuffer(asset).is_null());
                let mut buffer = vec![0_u8; length + 10];
                assert_eq!(
                    AAsset_read(asset, buffer.as_mut_ptr().cast(), buffer.len()),
                    length as c_int
                );
                assert_eq!(&buffer[..length], expected);
                assert_eq!(AAsset_getRemainingLength(asset), 0);
                assert_eq!(AAsset_seek(asset, 0, libc::SEEK_SET), 0);
                assert_eq!(AAsset_getRemainingLength(asset), length as i64);
                assert_eq!(AAsset_seek(asset, -1, libc::SEEK_SET), -1);
                assert_eq!(AAsset_seek(asset, i64::MAX, libc::SEEK_SET), length as i64);
                let (mut start, mut size) = (-1, -1);
                let fd = AAsset_openFileDescriptor(asset, &mut start, &mut size);
                assert!(fd >= 0);
                assert_eq!((start, size), (0, length as i64));
                libc::close(fd);
                AAsset_close(asset);
            }
            assert!(AAssetManager_open(manager, c"missing".as_ptr(), 0).is_null());
            assert_eq!(errno::last(), libc::ENOENT);
        }
    }
}
