// SPDX-License-Identifier: Apache-2.0

//! Executable ELF mapping.
//!
//! The mapper reserves a private span, computes the real load bias, records
//! relocations in a sparse image, drops that image, and maps file-backed
//! segments at the same addresses. It then applies only the recorded writes,
//! zeroes BSS and partial pages, and applies final permissions. No ELF entry
//! point is called.

use super::elf_loader::LoadedElf;
use super::elf_loader::LoggedWrite;
use super::guest_images::Registration;
#[cfg(windows)]
use super::winlibc as libc;
use crate::elfid::{DynamicArray, DynamicSymbol, ElfFile};
use crate::elfid::{ProgramHeader, PT_LOAD};

use std::ptr::NonNull;

const MAX_MAPPING_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(windows)]
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

struct Reservation {
    base: NonNull<u8>,
    span: usize,
    page_size: usize,
    min_virtual_address: u64,
    load_bias: u64,
}

impl Reservation {
    fn reserve(elf: &ElfFile) -> Result<Reservation, String> {
        let headers = elf.program_headers()?;
        let loads: Vec<ProgramHeader> = headers
            .into_iter()
            .filter(|header| header.segment_type == PT_LOAD)
            .collect();
        if loads.is_empty() {
            return Err("ELF has no PT_LOAD segments".to_string());
        }
        let min_virtual_address = loads
            .iter()
            .map(|header| header.virtual_address)
            .min()
            .ok_or_else(|| "ELF has no load address".to_string())?;
        let max_virtual_address = loads
            .iter()
            .map(|header| {
                header
                    .virtual_address
                    .checked_add(header.memory_size)
                    .ok_or_else(|| "ELF segment memory range is invalid".to_string())
            })
            .collect::<Result<Vec<u64>, String>>()?
            .into_iter()
            .max()
            .ok_or_else(|| "ELF has no load address".to_string())?;
        let span_bytes = max_virtual_address
            .checked_sub(min_virtual_address)
            .ok_or_else(|| "ELF load span is invalid".to_string())?;
        if span_bytes == 0 || span_bytes > MAX_MAPPING_BYTES {
            return Err("ELF load span exceeds the mapping limit".to_string());
        }
        let page_size = host_page_size()?;
        let span = usize::try_from(span_bytes)
            .ok()
            .and_then(|size| size.checked_add(page_size - 1))
            .map(|size| size / page_size * page_size)
            .ok_or_else(|| "ELF load span is too large for this host".to_string())?;
        if span == 0 || span as u64 > MAX_MAPPING_BYTES {
            return Err("ELF load span exceeds the mapping limit".to_string());
        }
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                span,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return Err(format!(
                "cannot reserve ELF address span: {}",
                std::io::Error::last_os_error()
            ));
        }
        let base = NonNull::new(base.cast::<u8>())
            .ok_or_else(|| "cannot reserve ELF address span".to_string())?;
        let mut reservation = Reservation {
            base,
            span,
            page_size,
            min_virtual_address,
            load_bias: 0,
        };
        reservation.load_bias = reservation.compute_load_bias()?;
        Ok(reservation)
    }

    fn compute_load_bias(&self) -> Result<u64, String> {
        let base = self.base.as_ptr() as u128;
        let bias = base
            .checked_sub(self.min_virtual_address as u128)
            .ok_or_else(|| "ELF load bias is negative for this mapping".to_string())?;
        u64::try_from(bias).map_err(|_| "ELF load bias does not fit in 64 bits".to_string())
    }

    fn base_address(&self) -> u64 {
        self.base.as_ptr() as u64
    }

    fn checked_range(&self, address: u64, length: u64) -> Result<usize, String> {
        let offset = address
            .checked_sub(self.base_address())
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "ELF address is outside the reservation".to_string())?;
        let length = usize::try_from(length)
            .map_err(|_| "ELF mapping range is too large for this host".to_string())?;
        if offset > self.span || length > self.span - offset {
            return Err("ELF mapping range exceeds the reservation".to_string());
        }
        Ok(offset)
    }

    fn map_fixed(
        &self,
        address: u64,
        length: u64,
        protection: i32,
        flags: i32,
        fd: i32,
        file_offset: u64,
    ) -> Result<(), String> {
        let offset = self.checked_range(address, length)?;
        let length_usize = usize::try_from(length)
            .map_err(|_| "ELF mapping is too large for this host".to_string())?;
        let file_offset = libc::off_t::try_from(file_offset)
            .map_err(|_| "ELF file offset is not supported on this host".to_string())?;
        let mapped = unsafe {
            libc::mmap(
                self.base.as_ptr().add(offset).cast(),
                length_usize,
                protection,
                flags,
                fd,
                file_offset,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(format!(
                "cannot map ELF segment at {address:#x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        if mapped as u64 != address {
            return Err("ELF fixed mapping returned an unexpected address".to_string());
        }
        Ok(())
    }

    fn validate_pages(&self, headers: &[ProgramHeader]) -> Result<(), String> {
        let page = self.page_size as u64;
        let loads: Vec<ProgramHeader> = headers
            .iter()
            .copied()
            .filter(|header| header.segment_type == PT_LOAD && header.memory_size != 0)
            .collect();
        for header in &loads {
            if header.flags & PF_W != 0 && header.flags & PF_X != 0 {
                return Err("ELF has a writable-executable segment".to_string());
            }
        }
        for (index, first) in loads.iter().enumerate() {
            let first_start = self.load_bias + first.virtual_address;
            let first_end = first_start + first.memory_size;
            let first_page_start = align_down(first_start, page);
            let first_page_end = align_up(first_end, page)?;
            for second in &loads[index + 1..] {
                let second_start = self.load_bias + second.virtual_address;
                let second_end = second_start + second.memory_size;
                let second_page_start = align_down(second_start, page);
                let second_page_end = align_up(second_end, page)?;
                if first_page_start < second_page_end && second_page_start < first_page_end {
                    let flags = first.flags | second.flags;
                    if flags & PF_W != 0 && flags & PF_X != 0 {
                        return Err("ELF segments require a writable-executable page".to_string());
                    }
                    return Err(
                        "ELF segments share a page; direct mapping is unsupported".to_string()
                    );
                }
            }
        }
        Ok(())
    }

    fn map_segments(&self, elf: &ElfFile) -> Result<(), String> {
        let page = self.page_size as u64;
        #[cfg(unix)]
        let fd = std::os::fd::AsRawFd::as_raw_fd(elf.file());
        #[cfg(windows)]
        let file = elf.file().try_clone().map_err(|error| error.to_string())?;
        #[cfg(windows)]
        let fd = libc::adopt(file);
        for header in elf
            .program_headers()?
            .into_iter()
            .filter(|header| header.segment_type == PT_LOAD && header.memory_size != 0)
        {
            let segment_start = self
                .load_bias
                .checked_add(header.virtual_address)
                .ok_or_else(|| "ELF segment address is invalid".to_string())?;
            let segment_end = segment_start
                .checked_add(header.memory_size)
                .ok_or_else(|| "ELF segment memory range is invalid".to_string())?;
            self.checked_range(segment_start, header.memory_size)?;
            let file_end = header
                .offset
                .checked_add(header.file_size)
                .ok_or_else(|| "ELF segment file range is invalid".to_string())?;
            if file_end > elf.file_len()? {
                return Err("ELF segment extends past end of file".to_string());
            }
            if header.file_size != 0 {
                let file_page_start = align_down(header.offset, page);
                let file_page_end = align_up(file_end, page)?;
                let delta = header.offset - file_page_start;
                let destination = segment_start
                    .checked_sub(delta)
                    .ok_or_else(|| "ELF file mapping address is invalid".to_string())?;
                self.map_fixed(
                    destination,
                    file_page_end - file_page_start,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_FIXED,
                    fd,
                    file_page_start,
                )?;
            }

            let virtual_file_end = segment_start
                .checked_add(header.file_size)
                .ok_or_else(|| "ELF segment file address is invalid".to_string())?;
            let virtual_file_page_end = align_up(virtual_file_end, page)?;
            let zero_offset =
                self.checked_range(virtual_file_end, virtual_file_page_end - virtual_file_end)?;
            unsafe {
                std::ptr::write_bytes(
                    self.base.as_ptr().add(zero_offset),
                    0,
                    (virtual_file_page_end - virtual_file_end) as usize,
                );
            }

            if header.file_size < header.memory_size {
                let anonymous_end = align_up(segment_end, page)?;
                if virtual_file_page_end < anonymous_end {
                    self.map_fixed(
                        virtual_file_page_end,
                        anonymous_end - virtual_file_page_end,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_FIXED | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    )?;
                }
            }
        }
        #[cfg(windows)]
        unsafe {
            libc::close(fd)
        };
        Ok(())
    }

    #[cfg(windows)]
    fn adapt_to_windows(&self, headers: &[ProgramHeader]) -> Result<(), String> {
        let place = |header: &ProgramHeader, size: u64| {
            let address = self.load_bias.wrapping_add(header.virtual_address);
            let pointer = unsafe { self.base.as_ptr().add(self.checked_range(address, size)?) };
            Ok::<_, String>((pointer, size as usize))
        };
        let unwind = match headers
            .iter()
            .find(|header| header.segment_type == PT_GNU_EH_FRAME)
        {
            Some(header) => {
                let (pointer, size) = place(header, header.memory_size)?;
                // A copy, as it lies in the segment that is about to change.
                let table = unsafe { std::slice::from_raw_parts(pointer, size) }.to_vec();
                (table, pointer as usize)
            }
            None => (Vec::new(), 0),
        };
        libc::install_fault_handler();
        for header in headers.iter().filter(|header| {
            header.segment_type == PT_LOAD && header.flags & PF_X != 0 && header.file_size != 0
        }) {
            let (pointer, size) = place(header, header.file_size)?;
            let code = unsafe { std::slice::from_raw_parts_mut(pointer, size) };
            let found = libc::adapt_guest_code(code, pointer as usize, (&unwind.0, unwind.1));
            crate::logger::info(&format!(
                "Adapted Android code for Windows: {} thread reads, {} system calls, {} unknown",
                found.thread_reads, found.system_calls, found.unknown
            ));
        }
        Ok(())
    }

    fn apply_writes(&self, elf: &ElfFile, writes: &[LoggedWrite]) -> Result<(), String> {
        for write in writes {
            if !matches!(write.width, 1 | 2 | 4 | 8) {
                return Err("invalid logged ELF write width".to_string());
            }
            let offset = self.checked_range(write.address, write.width as u64)?;
            let little = write.value.to_le_bytes();
            let big = write.value.to_be_bytes();
            let bytes = if elf.little_endian() {
                &little[..write.width]
            } else {
                &big[8 - write.width..]
            };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    self.base.as_ptr().add(offset),
                    write.width,
                );
            }
        }
        Ok(())
    }

    fn protect(&self, headers: &[ProgramHeader]) -> Result<(), String> {
        let page = self.page_size as u64;
        // Neighbors with the same protection change together: there are tens of
        // thousands of pages.
        let mut runs: Vec<(usize, usize, i32)> = Vec::new();
        for page_index in 0..self.span / self.page_size {
            let page_offset = page_index * self.page_size;
            let page_address = self.base_address() + page_offset as u64;
            let page_end = page_address + page;
            let mut flags = 0u32;
            for header in headers
                .iter()
                .filter(|header| header.segment_type == PT_LOAD && header.memory_size != 0)
            {
                let start = self.load_bias + header.virtual_address;
                let end = start + header.memory_size;
                if start < page_end && end > page_address {
                    flags |= header.flags;
                }
            }
            if flags & PF_W != 0 && flags & PF_X != 0 {
                return Err(format!(
                    "ELF requires a writable-executable page at {page_address:#x}"
                ));
            }
            let mut protection = 0;
            if flags & PF_R != 0 {
                protection |= libc::PROT_READ;
            }
            if flags & PF_W != 0 {
                protection |= libc::PROT_WRITE;
            }
            if flags & PF_X != 0 {
                protection |= libc::PROT_EXEC;
            }
            match runs.last_mut() {
                Some((_, size, last)) if *last == protection => *size += self.page_size,
                _ => runs.push((page_offset, self.page_size, protection)),
            }
        }
        for (offset, size, protection) in runs {
            if unsafe { libc::mprotect(self.base.as_ptr().add(offset).cast(), size, protection) }
                != 0
            {
                return Err(format!(
                    "cannot protect ELF pages at {:#x}: {}",
                    self.base_address() + offset as u64,
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }

    fn commit(
        self,
        elf: &ElfFile,
        writes: Vec<LoggedWrite>,
        segment_count: usize,
        memory_size: usize,
    ) -> Result<ExecutableElf, String> {
        let headers = elf.program_headers()?;
        self.validate_pages(&headers)?;
        self.map_segments(elf)?;
        self.apply_writes(elf, &writes)?;
        #[cfg(windows)]
        self.adapt_to_windows(&headers)?;
        self.protect(&headers)?;
        Ok(ExecutableElf {
            image_registration: None,
            reservation: self,
            metadata: RuntimeMetadata::default(),
            segment_count,
            memory_size,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.base.as_ptr().cast(), self.span);
        }
    }
}

fn host_page_size() -> Result<usize, String> {
    let value = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if value <= 0 {
        return Err("cannot determine host page size".to_string());
    }
    Ok(value as usize)
}

fn align_down(value: u64, page: u64) -> u64 {
    value / page * page
}

fn align_up(value: u64, page: u64) -> Result<u64, String> {
    value
        .checked_add(page - 1)
        .map(|value| value / page * page)
        .ok_or_else(|| "ELF page range is invalid".to_string())
}

fn runtime_metadata(
    elf: &ElfFile,
    image: &LoadedElf,
    load_bias: u64,
) -> Result<RuntimeMetadata, String> {
    let pointer_size = if elf.is_64() { 8 } else { 4 };
    let entry_point = if elf.entry_point() == 0 {
        0
    } else {
        load_bias
            .checked_add(elf.entry_point())
            .ok_or_else(|| "ELF entry point address is invalid".to_string())?
    };
    Ok(RuntimeMetadata {
        elf_type: elf.elf_type(),
        entry_point,
        initializers: read_dynamic_array(image, elf.initializer_array()?, pointer_size)?,
        finalizers: read_dynamic_array(image, elf.finalizer_array()?, pointer_size)?,
        legacy_initializer: relocated_optional(elf.legacy_initializer()?.unwrap_or(0), load_bias)?,
        legacy_finalizer: relocated_optional(elf.legacy_finalizer()?.unwrap_or(0), load_bias)?,
        needed_libraries: elf.needed_libraries()?,
        soname: elf.soname()?,
    })
}

fn read_dynamic_array(
    image: &LoadedElf,
    array: Option<DynamicArray>,
    pointer_size: u64,
) -> Result<Vec<u64>, String> {
    let Some(array) = array else {
        return Ok(Vec::new());
    };
    let mut values = Vec::with_capacity(array.count);
    for index in 0..array.count {
        let offset = (index as u64)
            .checked_mul(pointer_size)
            .ok_or_else(|| "ELF initializer array offset is invalid".to_string())?;
        let address = array
            .address
            .checked_add(offset)
            .ok_or_else(|| "ELF initializer array address is invalid".to_string())?;
        let runtime_address = image
            .load_bias()
            .checked_add(address)
            .ok_or_else(|| "ELF initializer runtime address is invalid".to_string())?;
        values.push(image.read_uint(runtime_address, pointer_size as usize)?);
    }
    Ok(values)
}

fn relocated_optional(value: u64, load_bias: u64) -> Result<Option<u64>, String> {
    if value == 0 {
        return Ok(None);
    }
    load_bias
        .checked_add(value)
        .map(Some)
        .ok_or_else(|| "ELF function address is invalid".to_string())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeMetadata {
    pub elf_type: u16,
    pub entry_point: u64,
    pub initializers: Vec<u64>,
    pub finalizers: Vec<u64>,
    pub legacy_initializer: Option<u64>,
    pub legacy_finalizer: Option<u64>,
    pub needed_libraries: Vec<String>,
    pub soname: Option<String>,
}

pub struct ExecutableElf {
    image_registration: Option<Registration>,
    reservation: Reservation,
    metadata: RuntimeMetadata,
    segment_count: usize,
    memory_size: usize,
}

impl ExecutableElf {
    pub fn map<F>(elf: &ElfFile, mut resolver: F) -> Result<ExecutableElf, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        let reservation = Reservation::reserve(elf)?;
        let mut image = LoadedElf::load(elf, reservation.load_bias)?;
        let segment_count = image.segment_count();
        let memory_size = image.memory_size();
        let writes = image.relocate_recording(elf, &mut resolver)?;
        let metadata = runtime_metadata(elf, &image, reservation.load_bias)?;
        drop(image);
        let mut executable = reservation.commit(elf, writes, segment_count, memory_size)?;
        executable.metadata = metadata;
        let name = elf.soname()?.unwrap_or_else(|| "libroblox.so".to_string());
        executable.image_registration = Some(super::guest_images::register(
            elf,
            executable.load_bias(),
            &name,
        )?);
        Ok(executable)
    }

    pub fn metadata(&self) -> Option<&RuntimeMetadata> {
        Some(&self.metadata)
    }

    pub fn base_address(&self) -> u64 {
        self.reservation.base_address()
    }

    pub fn load_bias(&self) -> u64 {
        self.reservation.load_bias
    }

    pub fn span(&self) -> usize {
        self.reservation.span
    }

    pub fn segment_count(&self) -> usize {
        self.segment_count
    }

    pub fn memory_size(&self) -> usize {
        self.memory_size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elfid::synthetic_dynamic_symbols_elf;

    #[test]
    fn maps_relocated_bytes_and_applies_segment_permissions() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
        bytes[68..72].copy_from_slice(&5u32.to_le_bytes());
        bytes[104..112].copy_from_slice(&512u64.to_le_bytes());
        let path = std::env::temp_dir().join(format!("tophat-map-{}.elf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let executable = ExecutableElf::map(&elf, |_, _| Ok(None)).unwrap();
        assert_ne!(executable.base_address(), 0);
        assert_eq!(executable.load_bias(), executable.base_address());
        assert_eq!(executable.segment_count(), 1);
        assert_eq!(executable.memory_size(), 512);
        assert!(executable.span() >= 512);
        let metadata = executable.metadata().unwrap();
        assert_eq!(metadata.elf_type, 3);
        assert_eq!(metadata.entry_point, 0);
        assert!(metadata.initializers.is_empty());
        assert!(metadata.finalizers.is_empty());
        assert!(metadata.needed_libraries.is_empty());
        assert_eq!(metadata.soname, None);
        let mapped =
            unsafe { std::slice::from_raw_parts(executable.base_address() as *const u8, 512) };
        assert_eq!(&mapped[..4], b"\x7fELF");
        assert!(mapped[400..].iter().all(|byte| *byte == 0));
        drop(executable);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_writable_executable_shared_pages() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[68..72].copy_from_slice(&5u32.to_le_bytes());
        bytes[104..112].copy_from_slice(&512u64.to_le_bytes());
        bytes[120..124].copy_from_slice(&PT_LOAD.to_le_bytes());
        bytes[124..128].copy_from_slice(&2u32.to_le_bytes());
        bytes[128..136].copy_from_slice(&0u64.to_le_bytes());
        bytes[136..144].copy_from_slice(&512u64.to_le_bytes());
        bytes[144..152].copy_from_slice(&512u64.to_le_bytes());
        bytes[152..160].copy_from_slice(&16u64.to_le_bytes());
        bytes[160..168].copy_from_slice(&16u64.to_le_bytes());
        let path = std::env::temp_dir().join(format!("tophat-map-wx-{}.elf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let reservation = Reservation::reserve(&elf).unwrap();
        let image = LoadedElf::load(&elf, reservation.load_bias).unwrap();
        let (segment_count, memory_size) = (image.segment_count(), image.memory_size());
        drop(image);
        let error = reservation
            .commit(&elf, Vec::new(), segment_count, memory_size)
            .err()
            .unwrap();
        assert!(error.contains("writable-executable"));
        let _ = std::fs::remove_file(path);
    }
}
