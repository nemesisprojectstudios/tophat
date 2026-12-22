// SPDX-License-Identifier: Apache-2.0

//! Guest ELF images exposed through the Bionic program-header iterator.

use std::ffi::{c_char, c_void, CString};
use std::sync::{Arc, Mutex, OnceLock};

use crate::elfid::ElfFile;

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
