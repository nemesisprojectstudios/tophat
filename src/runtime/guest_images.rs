// SPDX-License-Identifier: Apache-2.0

//! Guest ELF images exposed through the Bionic program-header iterator.

use std::ffi::{c_char, c_void, CString};
use std::sync::{Arc, Mutex, OnceLock};

use crate::elfid::{ElfFile, PT_LOAD};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GuestPhdr {
    pub segment_type: u32,
    pub flags: u32,
    pub offset: u64,
    pub virtual_address: u64,
    pub physical_address: u64,
    pub file_size: u64,
    pub memory_size: u64,
    pub alignment: u64,
}

#[repr(C)]
pub struct DLPhdrInfo {
    pub address: u64,
    pub name: *const c_char,
    pub phdr: *const GuestPhdr,
    pub phnum: u16,
    pub adds: u64,
    pub subs: u64,
    pub tls_modid: usize,
    pub tls_data: *mut c_void,
}

type Callback = unsafe extern "sysv64" fn(*mut DLPhdrInfo, usize, *mut c_void) -> i32;

struct GuestImage {
    load_bias: u64,
    name: CString,
    phdrs: Box<[GuestPhdr]>,
}

static IMAGES: OnceLock<Mutex<Vec<Arc<GuestImage>>>> = OnceLock::new();

fn images() -> &'static Mutex<Vec<Arc<GuestImage>>> {
    IMAGES.get_or_init(|| Mutex::new(Vec::new()))
}

pub struct Registration {
    load_bias: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut images) = images().lock() {
            images.retain(|image| image.load_bias != self.load_bias);
        }
    }
}

pub fn register(elf: &ElfFile, load_bias: u64, name: &str) -> Result<Registration, String> {
    let phdrs = elf
        .program_headers()?
        .into_iter()
        .map(|header| GuestPhdr {
            segment_type: header.segment_type,
            flags: header.flags,
            offset: header.offset,
            virtual_address: header.virtual_address,
            physical_address: header.physical_address,
            file_size: header.file_size,
            memory_size: header.memory_size,
            alignment: header.alignment,
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let image = Arc::new(GuestImage {
        load_bias,
        name: CString::new(name).map_err(|_| "guest image name contains NUL".to_string())?,
        phdrs,
    });
    let mut images = images()
        .lock()
        .map_err(|_| "guest image registry lock failed")?;
    if images.iter().any(|image| image.load_bias == load_bias) {
        return Err("guest image load bias is already registered".to_string());
    }
    images.push(image);
    Ok(Registration { load_bias })
}

/// A loaded `PT_LOAD` segment in memory, with the file name and offset Android
/// would show it under. Windows commits this code anonymously, so the live
/// address space never names it; `/proc/self/maps` restores the names from here.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct MappedSegment {
    pub start: u64,
    pub end: u64,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
    pub offset: u64,
    pub name: String,
}

const SEGMENT_PAGE: u64 = 4096;

#[cfg_attr(not(windows), allow(dead_code))]
fn segments_of(load_bias: u64, name: &str, phdrs: &[GuestPhdr]) -> Vec<MappedSegment> {
    phdrs
        .iter()
        .filter(|phdr| phdr.segment_type == PT_LOAD && phdr.memory_size != 0)
        .map(|phdr| {
            let base = load_bias.wrapping_add(phdr.virtual_address);
            MappedSegment {
                start: base & !(SEGMENT_PAGE - 1),
                end: base
                    .wrapping_add(phdr.memory_size)
                    .div_ceil(SEGMENT_PAGE)
                    .wrapping_mul(SEGMENT_PAGE),
                read: phdr.flags & 4 != 0,
                write: phdr.flags & 2 != 0,
                exec: phdr.flags & 1 != 0,
                offset: phdr.offset & !(SEGMENT_PAGE - 1),
                name: name.to_string(),
            }
        })
        .collect()
}

/// Every registered guest image's loadable segments, for `/proc/self/maps`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn mapped_segments() -> Vec<MappedSegment> {
    let images = images()
        .lock()
        .map(|images| images.clone())
        .unwrap_or_default();
    images
        .iter()
        .flat_map(|image| segments_of(image.load_bias, &image.name.to_string_lossy(), &image.phdrs))
        .collect()
}

pub unsafe extern "sysv64" fn dl_iterate_phdr_ffi(
    callback: Option<Callback>,
    data: *mut c_void,
) -> i32 {
    let Some(callback) = callback else {
        return -1;
    };
    let images = images()
        .lock()
        .map(|images| images.clone())
        .unwrap_or_default();
    for image in images {
        let mut info = DLPhdrInfo {
            address: image.load_bias,
            name: image.name.as_ptr(),
            phdr: image.phdrs.as_ptr(),
            phnum: image.phdrs.len() as u16,
            adds: 0,
            subs: 0,
            tls_modid: 0,
            tls_data: std::ptr::null_mut(),
        };
        let result = callback(&mut info, std::mem::size_of::<DLPhdrInfo>(), data);
        if result != 0 {
            return result;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elfid::synthetic_dynamic_symbols_elf;

    #[derive(Default)]
    struct Capture {
        calls: usize,
        address: u64,
        phnum: u16,
        size: usize,
        name_null: bool,
        phdr_null: bool,
    }

    unsafe extern "sysv64" fn count_image(
        info: *mut DLPhdrInfo,
        size: usize,
        data: *mut c_void,
    ) -> i32 {
        if (*info).address != 0x12345000 {
            return 0;
        }
        let capture = &mut *data.cast::<Capture>();
        capture.calls += 1;
        capture.address = (*info).address;
        capture.phnum = (*info).phnum;
        capture.size = size;
        capture.name_null = (*info).name.is_null();
        capture.phdr_null = (*info).phdr.is_null();
        1
    }

    fn phdr(
        segment_type: u32,
        flags: u32,
        offset: u64,
        virtual_address: u64,
        memory_size: u64,
    ) -> GuestPhdr {
        GuestPhdr {
            segment_type,
            flags,
            offset,
            virtual_address,
            physical_address: 0,
            file_size: memory_size,
            memory_size,
            alignment: 0x1000,
        }
    }

    #[test]
    fn load_segments_become_page_aligned_named_ranges() {
        let phdrs = [
            phdr(PT_LOAD, 5, 0, 0, 0x1234),       // r-x, spans two pages
            phdr(PT_LOAD, 6, 0x2000, 0x2000, 16), // rw-, one page
            phdr(2, 7, 0, 0x4000, 0x1000),        // PT_DYNAMIC: ignored
            phdr(PT_LOAD, 4, 0, 0x8000, 0),       // empty: ignored
        ];
        let segments = segments_of(0x5000_0000, "libroblox.so", &phdrs);
        assert_eq!(
            segments,
            vec![
                MappedSegment {
                    start: 0x5000_0000,
                    end: 0x5000_2000,
                    read: true,
                    write: false,
                    exec: true,
                    offset: 0,
                    name: "libroblox.so".to_string(),
                },
                MappedSegment {
                    start: 0x5000_2000,
                    end: 0x5000_3000,
                    read: true,
                    write: true,
                    exec: false,
                    offset: 0x2000,
                    name: "libroblox.so".to_string(),
                },
            ]
        );
    }

    #[test]
    fn iterates_registered_guest_headers_and_unregisters() {
        let path = std::env::temp_dir().join(format!("tophat-images-{}.elf", std::process::id()));
        std::fs::write(&path, synthetic_dynamic_symbols_elf()).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let registration = register(&elf, 0x12345000, "libguest.so").unwrap();
        let mut capture = Capture::default();
        let result = unsafe {
            dl_iterate_phdr_ffi(Some(count_image), (&mut capture as *mut Capture).cast())
        };
        assert_eq!(result, 1);
        assert_eq!(capture.calls, 1);
        assert_eq!(capture.address, 0x12345000);
        assert!(capture.phnum > 0);
        assert_eq!(capture.size, std::mem::size_of::<DLPhdrInfo>());
        assert!(!capture.name_null);
        assert!(!capture.phdr_null);
        drop(registration);
        let result = unsafe {
            dl_iterate_phdr_ffi(Some(count_image), (&mut capture as *mut Capture).cast())
        };
        assert_eq!(result, 0);
        let _ = std::fs::remove_file(path);
    }
}
