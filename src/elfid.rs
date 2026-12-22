// SPDX-License-Identifier: Apache-2.0

//! ELF inspection without libelf.
//!
//! Pure-Rust port of the parts of Nightcap's src/compat/elf_build_id.cc and
//! src/update/apk_bundle.cc (ValidateElf) that libelf provided: GNU build-ID
//! extraction, ELF header/section inspection and dynamic symbol exports.
//! All reads are offset-based on the file, so memory use stays flat even for
//! hundred-MiB shared objects. ELF32/ELF64 and both endiannesses are parsed.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use crate::android_reloc::Relocation;

const SHT_NOTE: u32 = 7;
const SHT_DYNSYM: u32 = 11;
const NT_GNU_BUILD_ID: u64 = 3;
pub const SHN_UNDEF: u16 = 0;
pub const SHN_ABS: u16 = 0xfff1;
pub const PT_LOAD: u32 = 1;
pub const PT_GNU_EH_FRAME: u32 = 0x6474e550;
const MAX_PROGRAM_HEADERS: usize = 1024;
const MAX_PROGRAM_HEADER_SIZE: usize = 4096;
const PT_DYNAMIC: u32 = 2;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_STRSZ: u64 = 10;
const DT_SYMENT: u64 = 11;
const DT_INIT: u64 = 12;
const DT_FINI: u64 = 13;
const DT_SONAME: u64 = 14;
const DT_INIT_ARRAY: u64 = 25;
const DT_FINI_ARRAY: u64 = 26;
const DT_INIT_ARRAYSZ: u64 = 27;
const DT_FINI_ARRAYSZ: u64 = 28;
const DT_REL: u64 = 17;
const DT_RELSZ: u64 = 18;
const DT_RELENT: u64 = 19;
const DT_PLTREL: u64 = 20;
const DT_JMPREL: u64 = 23;
const DT_RELRSZ: u64 = 35;
const DT_RELR: u64 = 36;
const DT_RELRENT: u64 = 37;
const DT_ANDROID_RELA: u64 = 0x6000_0011;
const DT_ANDROID_RELASZ: u64 = 0x6000_0012;
const MAX_DYNAMIC_ENTRIES: usize = 4096;
const MAX_RELOCATION_ENTRIES: usize = 16 * 1024 * 1024;
const MAX_PACKED_RELOCATION_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DYNAMIC_STRING_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DYNAMIC_SYMBOLS: u32 = 16 * 1024 * 1024;

/// Guest CPU identifiers (Nightcap's compat::kGuestElfMachine).
#[cfg(target_arch = "aarch64")]
pub const GUEST_ELF_MACHINE: u16 = 183; // EM_AARCH64
#[cfg(target_arch = "x86_64")]
pub const GUEST_ELF_MACHINE: u16 = 62; // EM_X86_64

#[derive(Clone, Copy, Default)]
struct SectionHeader {
    name_offset: u32,
    section_type: u32,
    offset: u64,
    size: u64,
    link: u32,
    entry_size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DynamicSymbol {
    pub name: String,
    pub value: u64,
    pub size: u64,
    pub info: u8,
    pub other: u8,
    pub section_index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramHeader {
    pub segment_type: u32,
    pub flags: u32,
    pub offset: u64,
    pub virtual_address: u64,
    pub physical_address: u64,
    pub file_size: u64,
    pub memory_size: u64,
    pub alignment: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicEntry {
    pub tag: u64,
    pub value: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DynamicArray {
    pub address: u64,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelocationTableKind {
    Rela,
    Rel,
    PltRela,
    PltRel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelocationTable {
    pub kind: RelocationTableKind,
    pub file_offset: u64,
    pub virtual_address: u64,
    pub entry_size: usize,
    pub count: usize,
}

pub struct ElfFile {
    file: std::fs::File,
    little_endian: bool,
    is_64: bool,
    elf_type: u16,
    entry_point: u64,
    pub machine: u16,
    program_offset: u64,
    program_entry_size: usize,
    program_count: usize,
    section_offset: u64,
    section_entry_size: usize,
    section_count: usize,
    section_names_index: usize,
    display: String,
    symbols: OnceLock<Option<SymbolTable>>,
}

/// All dynamic symbols, read at once. Walking the file for each name took
/// seconds of every launch.
struct SymbolTable {
    symbols: Vec<DynamicSymbol>,
    #[cfg_attr(not(unix), allow(dead_code))]
    by_name: HashMap<String, usize>,
}

fn dynamic_value(entries: &[DynamicEntry], tag: u64) -> Option<u64> {
    entries
        .iter()
        .find(|entry| entry.tag == tag)
        .map(|entry| entry.value)
}

fn file_offset_for_address(headers: &[ProgramHeader], address: u64) -> Option<u64> {
    headers.iter().find_map(|header| {
        if header.segment_type != PT_LOAD {
            return None;
        }
        let delta = address.checked_sub(header.virtual_address)?;
        if delta >= header.file_size {
            return None;
        }
        header.offset.checked_add(delta)
    })
}

fn relocation_entry_size(is_64: bool, kind: RelocationTableKind) -> u64 {
    match (is_64, kind) {
        (true, RelocationTableKind::Rela | RelocationTableKind::PltRela) => 24,
        (true, RelocationTableKind::Rel | RelocationTableKind::PltRel) => 16,
        (false, RelocationTableKind::Rela | RelocationTableKind::PltRela) => 12,
        (false, RelocationTableKind::Rel | RelocationTableKind::PltRel) => 8,
    }
}

fn relocation_has_addend(kind: RelocationTableKind) -> bool {
    matches!(
        kind,
        RelocationTableKind::Rela | RelocationTableKind::PltRela
    )
}

impl ElfFile {
    pub fn open(path: &Path) -> Result<ElfFile, String> {
        let display = path.display().to_string();
        let mut file = std::fs::File::open(path).map_err(|e| format!("open({display}): {e}"))?;
        let not_elf = || format!("{display} is not an ELF object");
        let malformed = || format!("{display} is not a well-formed ELF object");
        let mut ident = [0u8; 64];
        file.read_exact(&mut ident).map_err(|_| not_elf())?;
        if ident[0..4] != [0x7f, b'E', b'L', b'F'] {
            return Err(not_elf());
        }
        let is_64 = match ident[4] {
            2 => true,
            1 => false,
            _ => return Err(not_elf()),
        };
        let little_endian = match ident[5] {
            1 => true,
            2 => false,
            _ => return Err(not_elf()),
        };
        let uint = |bytes: &[u8]| -> u64 {
            let mut value = 0u64;
            if little_endian {
                for (index, &byte) in bytes.iter().enumerate() {
                    value |= (byte as u64) << (index * 8);
                }
            } else {
                for &byte in bytes {
                    value = (value << 8) | byte as u64;
                }
            }
            value
        };
        let machine = uint(&ident[18..20]) as u16;
        let elf_type = uint(&ident[16..18]) as u16;
        let entry_point = if is_64 {
            uint(&ident[0x18..0x20])
        } else {
            uint(&ident[0x18..0x1c])
        };
        let (
            program_offset,
            program_entry_size,
            program_count,
            section_offset,
            section_entry_size,
            section_count,
            section_names_index,
        ) = if is_64 {
            (
                uint(&ident[0x20..0x28]),
                uint(&ident[0x36..0x38]) as usize,
                uint(&ident[0x38..0x3a]) as usize,
                uint(&ident[0x28..0x30]),
                uint(&ident[0x3a..0x3c]) as usize,
                uint(&ident[0x3c..0x3e]) as usize,
                uint(&ident[0x3e..0x40]) as usize,
            )
        } else {
            // ELF32 header fields live in the first 52 bytes
            (
                uint(&ident[0x1c..0x20]),
                uint(&ident[0x2a..0x2c]) as usize,
                uint(&ident[0x2c..0x2e]) as usize,
                uint(&ident[0x20..0x24]),
                uint(&ident[0x2e..0x30]) as usize,
                uint(&ident[0x30..0x32]) as usize,
                uint(&ident[0x32..0x34]) as usize,
            )
        };
        let mut elf = ElfFile {
            file,
            little_endian,
            is_64,
            elf_type,
            entry_point,
            machine,
            program_offset,
            program_entry_size,
            program_count,
            section_offset,
            section_entry_size,
            section_count,
            section_names_index,
            display: display.clone(),
            symbols: OnceLock::new(),
        };
        if section_offset == 0 || section_entry_size == 0 {
            return Ok(elf);
        }
        // Extended numbering: e_shnum == 0 / e_shstrndx == SHN_XINDEX (0xffff)
        // store the real values in section header 0.
        if section_count == 0 || section_names_index == 0xffff {
            let header = elf.section_header(0).ok_or_else(malformed)?;
            if section_count == 0 {
                elf.section_count = header.size as usize;
            }
            if section_names_index == 0xffff {
                elf.section_names_index = header.link as usize;
            }
        }
        Ok(elf)
    }

    pub fn is_64(&self) -> bool {
        self.is_64
    }

    pub fn little_endian(&self) -> bool {
        self.little_endian
    }

    pub fn elf_type(&self) -> u16 {
        self.elf_type
    }

    pub fn entry_point(&self) -> u64 {
        self.entry_point
    }

    pub(crate) fn file_len(&self) -> Result<u64, String> {
        self.file
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|error| format!("{}: {error}", self.display))
    }

    #[cfg(unix)]
    pub(crate) fn as_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.file.as_raw_fd()
    }

    pub fn program_headers(&self) -> Result<Vec<ProgramHeader>, String> {
        if self.program_count == 0 {
            return Ok(Vec::new());
        }
        let expected_size = if self.is_64 { 56 } else { 32 };
        if self.program_offset == 0
            || self.program_entry_size < expected_size
            || self.program_entry_size > MAX_PROGRAM_HEADER_SIZE
            || self.program_count > MAX_PROGRAM_HEADERS
        {
            return Err(format!(
                "{} has invalid program header metadata",
                self.display
            ));
        }
        let mut headers = Vec::with_capacity(self.program_count);
        for index in 0..self.program_count {
            let offset = self
                .program_offset
                .checked_add((index * self.program_entry_size) as u64)
                .ok_or_else(|| format!("{} has invalid program headers", self.display))?;
            let mut raw = vec![0u8; self.program_entry_size];
            self.read_at(offset, &mut raw)
                .map_err(|_| format!("{} is not a well-formed ELF object", self.display))?;
            let uint = |bytes: &[u8]| self.uint(bytes);
            let header = if self.is_64 {
                ProgramHeader {
                    segment_type: uint(&raw[0..4]) as u32,
                    flags: uint(&raw[4..8]) as u32,
                    offset: uint(&raw[8..16]),
                    virtual_address: uint(&raw[16..24]),
                    physical_address: uint(&raw[24..32]),
                    file_size: uint(&raw[32..40]),
                    memory_size: uint(&raw[40..48]),
                    alignment: uint(&raw[48..56]),
                }
            } else {
                ProgramHeader {
                    segment_type: uint(&raw[0..4]) as u32,
                    flags: uint(&raw[24..28]) as u32,
                    offset: uint(&raw[4..8]) as u64,
                    virtual_address: uint(&raw[8..12]) as u64,
                    physical_address: uint(&raw[12..16]) as u64,
                    file_size: uint(&raw[16..20]) as u64,
                    memory_size: uint(&raw[20..24]) as u64,
                    alignment: uint(&raw[28..32]) as u64,
                }
            };
            headers.push(header);
        }
        Ok(headers)
    }

    pub fn validate_program_headers(&self) -> Result<(), String> {
        if self.program_offset == 0 || self.program_count == 0 {
            return Err("loaded Android ELF has invalid program headers".to_string());
        }
        let headers = self.program_headers()?;
        if !headers
            .iter()
            .any(|header| header.segment_type == PT_GNU_EH_FRAME)
        {
            return Err("loaded Android ELF has no PT_GNU_EH_FRAME".to_string());
        }
        Ok(())
    }

    pub fn dynamic_entries(&self) -> Result<Vec<DynamicEntry>, String> {
        let dynamic = self
            .program_headers()?
            .into_iter()
            .find(|header| header.segment_type == PT_DYNAMIC)
            .ok_or_else(|| format!("{} has no PT_DYNAMIC segment", self.display))?;
        let entry_size = if self.is_64 { 16 } else { 8 };
        let dynamic_end = dynamic
            .offset
            .checked_add(dynamic.file_size)
            .ok_or_else(|| format!("{} dynamic segment is invalid", self.display))?;
        if dynamic.file_size == 0 || !dynamic.file_size.is_multiple_of(entry_size as u64) {
            return Err(format!("{} dynamic segment is invalid", self.display));
        }
        let mut entries = Vec::new();
        for index in 0..MAX_DYNAMIC_ENTRIES {
            let offset = dynamic
                .offset
                .checked_add((index * entry_size) as u64)
                .ok_or_else(|| format!("{} dynamic segment is invalid", self.display))?;
            let end = offset
                .checked_add(entry_size as u64)
                .ok_or_else(|| format!("{} dynamic segment is invalid", self.display))?;
            if end > dynamic_end {
                break;
            }
            let mut raw = vec![0u8; entry_size];
            self.read_at(offset, &mut raw)?;
            let (tag, value) = if self.is_64 {
                (self.uint(&raw[0..8]), self.uint(&raw[8..16]))
            } else {
                (self.uint(&raw[0..4]), self.uint(&raw[4..8]))
            };
            entries.push(DynamicEntry { tag, value });
            if tag == DT_NULL {
                return Ok(entries);
            }
        }
        Err(format!("{} dynamic table has no DT_NULL", self.display))
    }

    pub fn needed_libraries(&self) -> Result<Vec<String>, String> {
        self.dynamic_entries()?
            .into_iter()
            .filter(|entry| entry.tag == DT_NEEDED)
            .map(|entry| self.dynamic_string(entry.value))
            .collect()
    }

    pub fn soname(&self) -> Result<Option<String>, String> {
        dynamic_value(&self.dynamic_entries()?, DT_SONAME)
            .map(|offset| self.dynamic_string(offset))
            .transpose()
    }

    pub fn initializer_array(&self) -> Result<Option<DynamicArray>, String> {
        self.dynamic_array(DT_INIT_ARRAY, DT_INIT_ARRAYSZ)
    }

    pub fn finalizer_array(&self) -> Result<Option<DynamicArray>, String> {
        self.dynamic_array(DT_FINI_ARRAY, DT_FINI_ARRAYSZ)
    }

    pub fn legacy_initializer(&self) -> Result<Option<u64>, String> {
        Ok(dynamic_value(&self.dynamic_entries()?, DT_INIT))
    }

    pub fn legacy_finalizer(&self) -> Result<Option<u64>, String> {
        Ok(dynamic_value(&self.dynamic_entries()?, DT_FINI))
    }

    fn dynamic_array(
        &self,
        address_tag: u64,
        size_tag: u64,
    ) -> Result<Option<DynamicArray>, String> {
        let entries = self.dynamic_entries()?;
        let address = dynamic_value(&entries, address_tag);
        let size = dynamic_value(&entries, size_tag);
        match (address, size) {
            (None, None) => Ok(None),
            (Some(address), Some(size)) => {
                let pointer_size = if self.is_64 { 8 } else { 4 };
                if size == 0 || !size.is_multiple_of(pointer_size) {
                    return Err("ELF dynamic array size is invalid".to_string());
                }
                let count = size / pointer_size;
                if count > MAX_DYNAMIC_ENTRIES as u64 {
                    return Err("ELF dynamic array is too large".to_string());
                }
                Ok(Some(DynamicArray {
                    address,
                    count: count as usize,
                }))
            }
            _ => Err("ELF dynamic array metadata is incomplete".to_string()),
        }
    }

    fn make_relocation_table(
        &self,
        headers: &[ProgramHeader],
        virtual_address: u64,
        size: u64,
        entry_size: u64,
        kind: RelocationTableKind,
    ) -> Result<RelocationTable, String> {
        let expected_size = relocation_entry_size(self.is_64, kind);
        if entry_size != expected_size || !size.is_multiple_of(expected_size) {
            return Err(format!("{} has an invalid relocation table", self.display));
        }
        let count = size / expected_size;
        if count > MAX_RELOCATION_ENTRIES as u64 {
            return Err(format!("{} relocation table is too large", self.display));
        }
        let file_offset = file_offset_for_address(headers, virtual_address)
            .ok_or_else(|| format!("{} relocation address is not file-backed", self.display))?;
        Ok(RelocationTable {
            kind,
            file_offset,
            virtual_address,
            entry_size: expected_size as usize,
            count: count as usize,
        })
    }

    pub fn relocation_tables(&self) -> Result<Vec<RelocationTable>, String> {
        let entries = self.dynamic_entries()?;
        if entries
            .iter()
            .any(|entry| matches!(entry.tag, DT_RELR | DT_RELRSZ | DT_RELRENT))
        {
            return Err("RELR relocations are not supported yet".to_string());
        }
        let headers = self.program_headers()?;
        let mut tables = Vec::new();
        let standard = [
            (DT_RELA, DT_RELASZ, DT_RELAENT, RelocationTableKind::Rela),
            (DT_REL, DT_RELSZ, DT_RELENT, RelocationTableKind::Rel),
        ];
        for (address_tag, size_tag, entry_tag, kind) in standard {
            let address = dynamic_value(&entries, address_tag);
            let size = dynamic_value(&entries, size_tag);
            let entry_size = dynamic_value(&entries, entry_tag);
            if address.is_none() && size.is_none() {
                continue;
            }
            let (address, size, entry_size) = match (address, size, entry_size) {
                (Some(address), Some(size), Some(entry_size)) => (address, size, entry_size),
                _ => {
                    return Err(format!(
                        "{} has an incomplete relocation table",
                        self.display
                    ))
                }
            };
            if size != 0 {
                tables.push(self.make_relocation_table(&headers, address, size, entry_size, kind)?);
            }
        }

        let plt_address = dynamic_value(&entries, DT_JMPREL);
        let plt_size = dynamic_value(&entries, DT_PLTRELSZ);
        let plt_rel = dynamic_value(&entries, DT_PLTREL);
        if plt_address.is_some() || plt_size.is_some() || plt_rel.is_some() {
            let (address, size, kind) = match (plt_address, plt_size, plt_rel) {
                (Some(address), Some(size), Some(DT_RELA)) => {
                    (address, size, RelocationTableKind::PltRela)
                }
                (Some(address), Some(size), Some(DT_REL)) => {
                    (address, size, RelocationTableKind::PltRel)
                }
                _ => {
                    return Err(format!(
                        "{} has an invalid PLT relocation table",
                        self.display
                    ))
                }
            };
            if size != 0 {
                tables.push(self.make_relocation_table(
                    &headers,
                    address,
                    size,
                    relocation_entry_size(self.is_64, kind),
                    kind,
                )?);
            }
        }
        Ok(tables)
    }

    pub fn read_relocation(
        &self,
        table: &RelocationTable,
        index: usize,
    ) -> Result<Relocation, String> {
        let expected_size = relocation_entry_size(self.is_64, table.kind) as usize;
        if table.entry_size != expected_size || index >= table.count {
            return Err("relocation index is out of bounds".to_string());
        }
        let offset = table
            .file_offset
            .checked_add((index * expected_size) as u64)
            .ok_or_else(|| "relocation offset is invalid".to_string())?;
        let mut raw = vec![0u8; expected_size];
        self.read_at(offset, &mut raw)?;
        let uint = |bytes: &[u8]| self.uint(bytes);
        let (offset, info, addend) = if self.is_64 {
            let addend = if relocation_has_addend(table.kind) {
                Some(uint(&raw[16..24]) as i64)
            } else {
                None
            };
            (uint(&raw[0..8]), uint(&raw[8..16]), addend)
        } else {
            let addend = if relocation_has_addend(table.kind) {
                Some(uint(&raw[8..12]) as u32 as i32 as i64)
            } else {
                None
            };
            (uint(&raw[0..4]) as u64, uint(&raw[4..8]) as u64, addend)
        };
        Ok(Relocation {
            offset,
            info,
            addend: addend.unwrap_or(0),
        })
    }

    pub fn android_packed_relocation_range(&self) -> Result<Option<(u64, u64)>, String> {
        let entries = self.dynamic_entries()?;
        let address = dynamic_value(&entries, DT_ANDROID_RELA);
        let size = dynamic_value(&entries, DT_ANDROID_RELASZ);
        match (address, size) {
            (None, None) => Ok(None),
            (Some(address), Some(size)) => {
                if size == 0 || size > MAX_PACKED_RELOCATION_BYTES {
                    return Err("packed Android relocation size is invalid".to_string());
                }
                let file_offset = file_offset_for_address(&self.program_headers()?, address)
                    .ok_or_else(|| {
                        "packed Android relocation address is not file-backed".to_string()
                    })?;
                Ok(Some((file_offset, size)))
            }
            _ => Err("packed Android relocation metadata is incomplete".to_string()),
        }
    }

    pub fn decode_android_relocations<F>(&self, callback: F) -> Result<(), String>
    where
        F: FnMut(Relocation) -> Result<(), String>,
    {
        let Some((offset, size)) = self.android_packed_relocation_range()? else {
            return Ok(());
        };
        let mut data = vec![0u8; size as usize];
        self.read_at(offset, &mut data)?;
        crate::android_reloc::decode_android_relocations(&data, callback)
    }

    fn uint(&self, bytes: &[u8]) -> u64 {
        let mut value = 0u64;
        if self.little_endian {
            for (index, &byte) in bytes.iter().enumerate() {
                value |= (byte as u64) << (index * 8);
            }
        } else {
            for &byte in bytes {
                value = (value << 8) | byte as u64;
            }
        }
        value
    }

    pub(crate) fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<(), String> {
        let mut file = &self.file;
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.read_exact(buffer))
            .map_err(|_| format!("{} is not a well-formed ELF object", self.display))
    }

    pub fn dynamic_symbol_count(&self) -> Result<Option<usize>, String> {
        let symbol_size = if self.is_64 { 24 } else { 16 };
        for index in 0..self.section_count {
            let Some(header) = self.section_header(index) else {
                continue;
            };
            if header.section_type != SHT_DYNSYM {
                continue;
            }
            if header.entry_size < symbol_size
                || header.entry_size == 0
                || !header.size.is_multiple_of(header.entry_size)
            {
                return Err(format!(
                    "{} has an invalid dynamic symbol table",
                    self.display
                ));
            }
            return Ok(Some((header.size / header.entry_size) as usize));
        }

        let entries = self.dynamic_entries()?;
        if let Some(address) = dynamic_value(&entries, DT_HASH) {
            let offset = file_offset_for_address(&self.program_headers()?, address)
                .ok_or_else(|| "dynamic hash address is not file-backed".to_string())?;
            let mut raw = [0u8; 8];
            self.read_at(offset, &mut raw)?;
            return Ok(Some(self.uint(&raw[4..8]) as usize));
        }
        Ok(None)
    }

    /// Read a bounded, NUL-terminated string from the dynamic string table.
    pub fn dynamic_string(&self, offset: u64) -> Result<String, String> {
        let entries = self.dynamic_entries()?;
        let address = dynamic_value(&entries, DT_STRTAB)
            .ok_or_else(|| format!("{} has no dynamic string table", self.display))?;
        let size = dynamic_value(&entries, DT_STRSZ)
            .ok_or_else(|| format!("{} has no dynamic string table size", self.display))?;
        if size > MAX_DYNAMIC_STRING_BYTES || offset >= size {
            return Err("dynamic string offset is out of bounds".to_string());
        }
        let file_offset = file_offset_for_address(&self.program_headers()?, address)
            .ok_or_else(|| "dynamic string table is not file-backed".to_string())?;
        let length = size - offset;
        let string_offset = file_offset
            .checked_add(offset)
            .ok_or_else(|| "dynamic string offset is invalid".to_string())?;
        let mut data = vec![0u8; length as usize];
        self.read_at(string_offset, &mut data)?;
        let end = data
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| "dynamic string is not NUL-terminated".to_string())?;
        String::from_utf8(data[..end].to_vec())
            .map_err(|_| "dynamic string is not valid UTF-8".to_string())
    }

    /// None if the table is unbounded or damaged; then each symbol is read on
    /// its own, which reports what is wrong with it.
    fn symbol_table(&self) -> Option<&SymbolTable> {
        self.symbols
            .get_or_init(|| self.read_symbol_table())
            .as_ref()
    }

    fn read_symbol_table(&self) -> Option<SymbolTable> {
        let count = self.dynamic_symbol_count().ok()??;
        let symbol_size = if self.is_64 { 24 } else { 16 };
        let entries = self.dynamic_entries().ok()?;
        let headers = self.program_headers().ok()?;
        let string_size = dynamic_value(&entries, DT_STRSZ)?;
        let is_usual = dynamic_value(&entries, DT_SYMENT).unwrap_or(symbol_size) == symbol_size;
        if !is_usual
            || count > MAX_DYNAMIC_SYMBOLS as usize
            || string_size > MAX_DYNAMIC_STRING_BYTES
        {
            return None;
        }
        let read = |tag: u64, size: u64| {
            let offset = file_offset_for_address(&headers, dynamic_value(&entries, tag)?)?;
            let end = self.file.metadata().ok()?.len();
            if offset.checked_add(size)? > end {
                return None;
            }
            let mut bytes = vec![0; size as usize];
            self.read_at(offset, &mut bytes).ok()?;
            Some(bytes)
        };
        let raw = read(DT_SYMTAB, count as u64 * symbol_size)?;
        let strings = read(DT_STRTAB, string_size)?;
        let mut symbols = Vec::with_capacity(count);
        let mut by_name = HashMap::with_capacity(count);
        for (index, raw) in raw.chunks_exact(symbol_size as usize).enumerate() {
            let (name_offset, mut symbol) = self.parse_symbol(raw);
            let name = strings.get(name_offset as usize..)?;
            let name = &name[..name.iter().position(|byte| *byte == 0)?];
            symbol.name = std::str::from_utf8(name).ok()?.to_string();
            by_name.entry(symbol.name.clone()).or_insert(index);
            symbols.push(symbol);
        }
        Some(SymbolTable { symbols, by_name })
    }

    fn parse_symbol(&self, raw: &[u8]) -> (u32, DynamicSymbol) {
        let (info, other, section_index, value, size) = if self.is_64 {
            (raw[4], raw[5], &raw[6..8], &raw[8..16], &raw[16..24])
        } else {
            (raw[12], raw[13], &raw[14..16], &raw[4..8], &raw[8..12])
        };
        let symbol = DynamicSymbol {
            name: String::new(),
            value: self.uint(value),
            size: self.uint(size),
            info,
            other,
            section_index: self.uint(section_index) as u16,
        };
        (self.uint(&raw[0..4]) as u32, symbol)
    }

    /// Find a dynamic symbol by name using a bounded symbol-table walk.
    #[cfg(any(unix, test))]
    pub fn dynamic_symbol_named(&self, name: &str) -> Result<Option<DynamicSymbol>, String> {
        if let Some(table) = self.symbol_table() {
            let index = table.by_name.get(name);
            return Ok(index.map(|index| table.symbols[*index].clone()));
        }
        let Some(count) = self.dynamic_symbol_count()? else {
            return Err(format!(
                "{} has no bounded dynamic symbol count",
                self.display
            ));
        };
        if count > MAX_DYNAMIC_SYMBOLS as usize {
            return Err(format!("{} has too many dynamic symbols", self.display));
        }
        for index in 0..count {
            let symbol = self.dynamic_symbol(index as u32)?;
            if symbol.name == name {
                return Ok(Some(symbol));
            }
        }
        Ok(None)
    }

    /// Read one ELF dynamic symbol and resolve its name through DT_STRTAB.
    pub fn dynamic_symbol(&self, index: u32) -> Result<DynamicSymbol, String> {
        if let Some(table) = self.symbol_table() {
            let symbol = table.symbols.get(index as usize).cloned();
            return symbol.ok_or_else(|| "dynamic symbol index is out of bounds".to_string());
        }
        let expected_size = if self.is_64 { 24 } else { 16 };
        let entries = self.dynamic_entries()?;
        let address = dynamic_value(&entries, DT_SYMTAB)
            .ok_or_else(|| format!("{} has no dynamic symbol table", self.display))?;
        let entry_size = dynamic_value(&entries, DT_SYMENT).unwrap_or(expected_size);
        if entry_size != expected_size {
            return Err(format!(
                "{} has an invalid dynamic symbol entry size",
                self.display
            ));
        }
        if let Some(count) = self.dynamic_symbol_count()? {
            if index as usize >= count {
                return Err("dynamic symbol index is out of bounds".to_string());
            }
        } else if index >= MAX_DYNAMIC_SYMBOLS {
            return Err("dynamic symbol index is too large".to_string());
        }
        let relative = (index as u64)
            .checked_mul(expected_size)
            .ok_or_else(|| "dynamic symbol offset is invalid".to_string())?;
        let virtual_address = address
            .checked_add(relative)
            .ok_or_else(|| "dynamic symbol address is invalid".to_string())?;
        let file_offset = file_offset_for_address(&self.program_headers()?, virtual_address)
            .ok_or_else(|| "dynamic symbol is not file-backed".to_string())?;
        let mut raw = vec![0u8; expected_size as usize];
        self.read_at(file_offset, &mut raw)?;
        let (name_offset, mut symbol) = self.parse_symbol(&raw);
        symbol.name = self.dynamic_string(name_offset as u64)?;
        Ok(symbol)
    }

    fn section_header(&self, index: usize) -> Option<SectionHeader> {
        let mut raw = vec![0u8; self.section_entry_size];
        self.read_at(
            self.section_offset + (index * self.section_entry_size) as u64,
            &mut raw,
        )
        .ok()?;
        let uint = |bytes: &[u8]| self.uint(bytes);
        let (offset, size, link, entry_size) = if self.is_64 {
            (
                uint(raw.get(24..32)?),
                uint(raw.get(32..40)?),
                uint(raw.get(40..44)?) as u32,
                uint(raw.get(56..64)?),
            )
        } else {
            (
                uint(raw.get(16..20)?) as u64,
                uint(raw.get(20..24)?) as u64,
                uint(raw.get(24..28)?) as u32,
                uint(raw.get(36..40)?) as u64,
            )
        };
        Some(SectionHeader {
            name_offset: uint(raw.get(0..4)?) as u32,
            section_type: uint(raw.get(4..8)?) as u32,
            offset,
            size,
            link,
            entry_size,
        })
    }

    fn read_section_data(&self, header: &SectionHeader) -> Result<Vec<u8>, String> {
        if header.size > 64 * 1024 * 1024 {
            return Err(format!("{} section is too large to inspect", self.display));
        }
        let mut data = vec![0u8; header.size as usize];
        self.read_at(header.offset, &mut data)?;
        Ok(data)
    }

    fn section_name(&self, header: &SectionHeader, names: &[u8]) -> String {
        let start = header.name_offset as usize;
        let Some(tail) = names.get(start..) else {
            return String::new();
        };
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        String::from_utf8_lossy(&tail[..end]).into_owned()
    }

    /// Names of all sections, resolved through the section-name string table.
    pub fn section_names(&self) -> Vec<String> {
        let Some(names_header) = self.section_header(self.section_names_index) else {
            return Vec::new();
        };
        let Ok(names) = self.read_section_data(&names_header) else {
            return Vec::new();
        };
        (0..self.section_count)
            .filter_map(|index| self.section_header(index))
            .map(|header| self.section_name(&header, &names))
            .collect()
    }

    pub fn has_section(&self, name: &str) -> bool {
        self.section_names()
            .iter()
            .any(|candidate| candidate == name)
    }

    /// Defined (non-undefined) dynamic symbols, as exported names.
    pub fn dynamic_exports(&self) -> Vec<String> {
        let mut exports = Vec::new();
        for index in 0..self.section_count {
            let Some(header) = self.section_header(index) else {
                continue;
            };
            let symbol_size = if self.is_64 { 24 } else { 16 };
            if header.section_type != SHT_DYNSYM || header.entry_size < symbol_size as u64 {
                continue;
            }
            let Some(strings_header) = self.section_header(header.link as usize) else {
                continue;
            };
            let Ok(strings) = self.read_section_data(&strings_header) else {
                continue;
            };
            let count = header.size / header.entry_size;
            let mut raw = vec![0u8; header.entry_size as usize];
            for symbol_index in 0..count {
                if self
                    .read_at(header.offset + symbol_index * header.entry_size, &mut raw)
                    .is_err()
                {
                    break;
                }
                let (name_offset, section_index) = if self.is_64 {
                    (self.uint(&raw[0..4]) as u32, self.uint(&raw[6..8]) as u16)
                } else {
                    (self.uint(&raw[0..4]) as u32, self.uint(&raw[14..16]) as u16)
                };
                if name_offset == 0 || section_index == SHN_UNDEF {
                    continue;
                }
                let start = name_offset as usize;
                let Some(tail) = strings.get(start..) else {
                    continue;
                };
                let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
                if end > 0 {
                    exports.push(String::from_utf8_lossy(&tail[..end]).into_owned());
                }
            }
        }
        exports
    }

    /// GNU build ID note contents as lowercase hex, if present.
    pub fn build_id(&self) -> Option<String> {
        for index in 0..self.section_count {
            let header = self.section_header(index)?;
            if header.section_type != SHT_NOTE {
                continue;
            }
            let Ok(data) = self.read_section_data(&header) else {
                continue;
            };
            if let Some(build_id) = find_build_id(&data, self.little_endian) {
                return Some(build_id);
            }
        }
        None
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Scans one note section's data for a GNU build ID (Nightcap's FindBuildId).
fn find_build_id(data: &[u8], little_endian: bool) -> Option<String> {
    let uint = |offset: usize, width: usize| -> Option<u64> {
        let end = offset.checked_add(width)?;
        let slice = data.get(offset..end)?;
        let mut value = 0u64;
        if little_endian {
            for (index, &byte) in slice.iter().enumerate() {
                value |= (byte as u64) << (index * 8);
            }
        } else {
            for &byte in slice {
                value = (value << 8) | byte as u64;
            }
        }
        Some(value)
    };
    let mut offset = 0usize;
    while offset < data.len() {
        let namesz = uint(offset, 4)? as usize;
        let descsz = uint(offset + 4, 4)? as usize;
        let note_type = uint(offset + 8, 4)?;
        let name_offset = offset + 12;
        let descriptor_offset = name_offset + namesz.next_multiple_of(4);
        let next = descriptor_offset + descsz.next_multiple_of(4);
        if next <= offset {
            break;
        }
        let name_in_bounds = name_offset <= data.len() && namesz <= data.len() - name_offset;
        let descriptor_in_bounds =
            descriptor_offset <= data.len() && descsz <= data.len() - descriptor_offset;
        if note_type == NT_GNU_BUILD_ID
            && namesz >= 3
            && descsz > 0
            && name_in_bounds
            && descriptor_in_bounds
            && &data[name_offset..name_offset + 3] == b"GNU"
        {
            return Some(bytes_to_hex(
                &data[descriptor_offset..descriptor_offset + descsz],
            ));
        }
        offset = next;
    }
    None
}

/// Reads the GNU build ID of an ELF object (Nightcap's ReadElfBuildId).
pub fn read_elf_build_id(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("ELF path is empty".to_string());
    }
    let display = path.display().to_string();
    let elf = ElfFile::open(path)?;
    elf.build_id()
        .ok_or_else(|| format!("{display} has no GNU build ID"))
}

/// Builds a minimal ELF64 LE object with one SHT_NOTE section holding a GNU
/// build ID note. Shared with the approval module's tests.
#[cfg(test)]
pub(crate) fn synthetic_elf64_for_tests(build_id: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    bytes[4] = 2; // ELFCLASS64
    bytes[5] = 1; // little endian
                  // note section data lives right after the ELF header
    let note_offset = 64usize;
    let mut note = Vec::new();
    note.extend_from_slice(&4u32.to_le_bytes()); // namesz
    note.extend_from_slice(&(build_id.len() as u32).to_le_bytes()); // descsz
    note.extend_from_slice(&3u32.to_le_bytes()); // NT_GNU_BUILD_ID
    note.extend_from_slice(b"GNU\0");
    note.extend_from_slice(build_id);
    let note_padded = note.len().next_multiple_of(4);
    note.resize(note_padded, 0);
    bytes.extend_from_slice(&note);
    // section header table after the note data
    let section_offset = bytes.len();
    bytes.resize(section_offset + 2 * 64, 0);
    // section 0: mandatory null entry (unused here)
    // section 1: SHT_NOTE
    let header = section_offset + 64;
    bytes[header + 4..header + 8].copy_from_slice(&7u32.to_le_bytes()); // SHT_NOTE
    bytes[header + 24..header + 32].copy_from_slice(&(note_offset as u64).to_le_bytes());
    bytes[header + 32..header + 40].copy_from_slice(&(note.len() as u64).to_le_bytes());
    // ELF header fields
    bytes[0x28..0x30].copy_from_slice(&(section_offset as u64).to_le_bytes());
    bytes[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    bytes[0x3c..0x3e].copy_from_slice(&2u16.to_le_bytes()); // e_shnum
    bytes[0x3e..0x40].copy_from_slice(&0u16.to_le_bytes()); // e_shstrndx
    bytes
}

#[cfg(test)]
pub(crate) use tests::synthetic_dynamic_symbols_elf;

#[cfg(test)]
mod tests {
    use super::*;

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("tophat-elfid-{name}-{}.elf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn reads_gnu_build_id() {
        let build_id = [0xabu8; 20];
        let path = write_temp("valid", &synthetic_elf64_for_tests(&build_id));
        assert_eq!(
            read_elf_build_id(&path).unwrap(),
            "abababababababababababababababababababab"
        );
        let _ = std::fs::remove_file(&path);
    }

    fn synthetic_program_elf(segment_type: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 64 + 56];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
        bytes[64..68].copy_from_slice(&segment_type.to_le_bytes());
        bytes[68..72].copy_from_slice(&4u32.to_le_bytes());
        bytes[112..120].copy_from_slice(&0x1000u64.to_le_bytes());
        bytes
    }

    fn synthetic_dynamic_elf() -> Vec<u8> {
        let mut bytes = vec![0u8; 64 + 2 * 56 + 4 * 16 + 2 * 24];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&2u16.to_le_bytes());

        let file_size = bytes.len() as u64;
        let mut program_header = |index: usize,
                                  kind: u32,
                                  flags: u32,
                                  offset: u64,
                                  virtual_address: u64,
                                  file_size: u64,
                                  memory_size: u64,
                                  alignment: u64| {
            let base = 64 + index * 56;
            bytes[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[base + 4..base + 8].copy_from_slice(&flags.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 16..base + 24].copy_from_slice(&virtual_address.to_le_bytes());
            bytes[base + 24..base + 32].copy_from_slice(&virtual_address.to_le_bytes());
            bytes[base + 32..base + 40].copy_from_slice(&file_size.to_le_bytes());
            bytes[base + 40..base + 48].copy_from_slice(&memory_size.to_le_bytes());
            bytes[base + 48..base + 56].copy_from_slice(&alignment.to_le_bytes());
        };
        program_header(0, PT_LOAD, 4, 0, 0, file_size, file_size, 0x1000);
        program_header(1, PT_DYNAMIC, 4, 176, 176, 64, 64, 8);

        let mut dynamic_entry = |index: usize, tag: u64, value: u64| {
            let base = 176 + index * 16;
            bytes[base..base + 8].copy_from_slice(&tag.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&value.to_le_bytes());
        };
        dynamic_entry(0, DT_RELA, 240);
        dynamic_entry(1, DT_RELASZ, 48);
        dynamic_entry(2, DT_RELAENT, 24);
        dynamic_entry(3, DT_NULL, 0);

        let mut relocation = |index: usize, offset: u64, info: u64, addend: i64| {
            let base = 240 + index * 24;
            bytes[base..base + 8].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&info.to_le_bytes());
            bytes[base + 16..base + 24].copy_from_slice(&addend.to_le_bytes());
        };
        relocation(0, 0x1000, (1_u64 << 32) | 7, -5);
        relocation(1, 0x2000, (2_u64 << 32) | 8, 9);
        bytes
    }

    pub(crate) fn synthetic_dynamic_symbols_elf() -> Vec<u8> {
        let mut bytes = vec![0u8; 336];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&2u16.to_le_bytes());
        bytes[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());

        let file_size = bytes.len() as u64;
        let mut program_header = |index: usize, kind: u32, offset: u64, file_size: u64| {
            let base = 64 + index * 56;
            bytes[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[base + 4..base + 8].copy_from_slice(&4u32.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 16..base + 24].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 24..base + 32].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 32..base + 40].copy_from_slice(&file_size.to_le_bytes());
            bytes[base + 40..base + 48].copy_from_slice(&file_size.to_le_bytes());
            bytes[base + 48..base + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        };
        program_header(0, PT_LOAD, 0, file_size);
        program_header(1, PT_DYNAMIC, 176, 96);

        let mut dynamic_entry = |index: usize, tag: u64, value: u64| {
            let base = 176 + index * 16;
            bytes[base..base + 8].copy_from_slice(&tag.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&value.to_le_bytes());
        };
        dynamic_entry(0, DT_STRTAB, 272);
        dynamic_entry(1, DT_STRSZ, 5);
        dynamic_entry(2, DT_SYMTAB, 288);
        dynamic_entry(3, DT_SYMENT, 24);
        dynamic_entry(4, DT_HASH, 280);
        dynamic_entry(5, DT_NULL, 0);

        bytes[272..277].copy_from_slice(b"\0foo\0");
        bytes[280..284].copy_from_slice(&1u32.to_le_bytes());
        bytes[284..288].copy_from_slice(&2u32.to_le_bytes());
        bytes[288 + 24..288 + 28].copy_from_slice(&1u32.to_le_bytes());
        bytes[288 + 24 + 4] = 0x12;
        bytes[288 + 24 + 6..288 + 24 + 8].copy_from_slice(&1u16.to_le_bytes());
        bytes[288 + 24 + 8..288 + 24 + 16].copy_from_slice(&0x5678u64.to_le_bytes());
        bytes[288 + 24 + 16..288 + 24 + 24].copy_from_slice(&32u64.to_le_bytes());
        bytes
    }

    #[test]
    fn reads_dynamic_strings_and_symbols() {
        let path = write_temp("symbols", &synthetic_dynamic_symbols_elf());
        let elf = ElfFile::open(&path).unwrap();
        assert_eq!(elf.dynamic_string(0).unwrap(), "");
        assert_eq!(elf.dynamic_string(1).unwrap(), "foo");
        let null = elf.dynamic_symbol(0).unwrap();
        assert_eq!(null.name, "");
        assert_eq!(null.section_index, SHN_UNDEF);
        let symbol = elf.dynamic_symbol(1).unwrap();
        assert_eq!(symbol.name, "foo");
        assert_eq!(symbol.value, 0x5678);
        assert_eq!(symbol.size, 32);
        assert_eq!(symbol.info, 0x12);
        assert_eq!(symbol.section_index, 1);
        assert_eq!(
            elf.dynamic_symbol_named("foo").unwrap().unwrap().value,
            0x5678
        );
        assert!(elf.dynamic_symbol_named("missing").unwrap().is_none());
        assert!(elf.dynamic_symbol(2).is_err());
        assert!(elf.dynamic_string(5).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_header_and_dynamic_array_metadata() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes.resize(384, 0);
        bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x5555u64.to_le_bytes());
        bytes[96..104].copy_from_slice(&384u64.to_le_bytes());
        bytes[104..112].copy_from_slice(&384u64.to_le_bytes());
        bytes[208..216].copy_from_slice(&DT_INIT.to_le_bytes());
        bytes[216..224].copy_from_slice(&0x1234u64.to_le_bytes());
        bytes[224..232].copy_from_slice(&DT_INIT_ARRAYSZ.to_le_bytes());
        bytes[232..240].copy_from_slice(&16u64.to_le_bytes());
        bytes[240..248].copy_from_slice(&DT_INIT_ARRAY.to_le_bytes());
        bytes[248..256].copy_from_slice(&336u64.to_le_bytes());
        bytes[336..344].copy_from_slice(&0x1111u64.to_le_bytes());
        bytes[344..352].copy_from_slice(&0x2222u64.to_le_bytes());
        let path = write_temp("metadata", &bytes);
        let elf = ElfFile::open(&path).unwrap();
        assert_eq!(elf.elf_type(), 3);
        assert_eq!(elf.entry_point(), 0x5555);
        assert_eq!(elf.legacy_initializer().unwrap(), Some(0x1234));
        assert_eq!(elf.legacy_finalizer().unwrap(), None);
        let array = elf.initializer_array().unwrap().unwrap();
        assert_eq!(array.address, 336);
        assert_eq!(array.count, 2);
        assert!(elf.finalizer_array().unwrap().is_none());
        assert!(elf.needed_libraries().unwrap().is_empty());
        assert_eq!(elf.soname().unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_invalid_dynamic_strings() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[273] = 0xff;
        let path = write_temp("symbol-utf8", &bytes);
        let elf = ElfFile::open(&path).unwrap();
        assert!(elf.dynamic_string(1).unwrap_err().contains("UTF-8"));
        let _ = std::fs::remove_file(&path);

        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[276] = b'x';
        let path = write_temp("symbol-unterminated", &bytes);
        let elf = ElfFile::open(&path).unwrap();
        assert!(elf.dynamic_string(1).unwrap_err().contains("NUL"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_dynamic_and_plain_relocation_tables() {
        let path = write_temp("dynamic", &synthetic_dynamic_elf());
        let elf = ElfFile::open(&path).unwrap();
        assert_eq!(elf.dynamic_entries().unwrap().len(), 4);
        let tables = elf.relocation_tables().unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].kind, RelocationTableKind::Rela);
        assert_eq!(tables[0].file_offset, 240);
        assert_eq!(tables[0].count, 2);
        let first = elf.read_relocation(&tables[0], 0).unwrap();
        assert_eq!(first.offset, 0x1000);
        assert_eq!(first.symbol_index(true), 1);
        assert_eq!(first.relocation_type(true), 7);
        assert_eq!(first.addend, -5);
        assert_eq!(elf.read_relocation(&tables[0], 1).unwrap().addend, 9);
        assert!(elf.android_packed_relocation_range().unwrap().is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_and_validates_program_headers() {
        let path = write_temp("program", &synthetic_program_elf(PT_GNU_EH_FRAME));
        let elf = ElfFile::open(&path).unwrap();
        let headers = elf.program_headers().unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].segment_type, PT_GNU_EH_FRAME);
        assert_eq!(headers[0].flags, 4);
        assert_eq!(headers[0].alignment, 0x1000);
        elf.validate_program_headers().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_missing_or_invalid_program_headers() {
        let path = write_temp("no-eh-frame", &synthetic_program_elf(1));
        let elf = ElfFile::open(&path).unwrap();
        assert!(elf
            .validate_program_headers()
            .unwrap_err()
            .contains("no PT_GNU_EH_FRAME"));
        let _ = std::fs::remove_file(&path);

        let mut bytes = synthetic_program_elf(PT_GNU_EH_FRAME);
        bytes[0x38..0x3a].copy_from_slice(&0u16.to_le_bytes());
        let path = write_temp("no-program-headers", &bytes);
        let elf = ElfFile::open(&path).unwrap();
        assert!(elf
            .validate_program_headers()
            .unwrap_err()
            .contains("invalid program headers"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_non_elf_and_missing_build_id() {
        let path = write_temp("plain", b"not an elf at all");
        assert!(read_elf_build_id(&path)
            .unwrap_err()
            .contains("is not an ELF object"));
        let _ = std::fs::remove_file(&path);

        // ELF with a note section that carries a different note type
        let mut bytes = synthetic_elf64_for_tests(&[0xabu8; 20]);
        let note_type_offset = 64 + 8;
        bytes[note_type_offset..note_type_offset + 4].copy_from_slice(&1u32.to_le_bytes()); // NT_VERSION, not build ID
        let path = write_temp("wrong-type", &bytes);
        assert!(read_elf_build_id(&path)
            .unwrap_err()
            .contains("has no GNU build ID"));
        let _ = std::fs::remove_file(&path);
    }
}
