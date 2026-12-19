// SPDX-License-Identifier: Apache-2.0

//! Sparse, non-executable ELF memory images and dynamic relocation.
//!
//! Nightcap's linker maps PT_LOAD segments and then applies dynamic
//! relocations. This module keeps the same address calculations without
//! exposing executable memory: segments are owned byte vectors and all
//! addresses are checked guest virtual addresses. Mapping executable memory
//! and calling an entry point is a later runtime step.

use std::collections::HashMap;

use crate::android_reloc::Relocation;
use crate::elfid::{
    DynamicSymbol, ElfFile, ProgramHeader, RelocationTableKind, PT_LOAD, SHN_ABS, SHN_UNDEF,
};

const MAX_LOAD_IMAGE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_LOGGED_WRITES: usize = 2 * 1024 * 1024;
const STB_WEAK: u8 = 2;

#[derive(Clone, Debug)]
pub struct LoadedSegment {
    pub virtual_address: u64,
    pub flags: u32,
    data: Vec<u8>,
}

impl LoadedSegment {
    pub fn memory_size(&self) -> usize {
        self.data.len()
    }

    pub fn end(&self) -> u64 {
        self.virtual_address + self.data.len() as u64
    }

    pub fn contents(&self) -> &[u8] {
        &self.data
    }
}

#[derive(Default, Debug, Eq, PartialEq)]
pub struct RelocationStats {
    pub applied: usize,
    pub relative: usize,
    pub symbols: usize,
    pub none: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoggedWrite {
    pub address: u64,
    pub value: u64,
    pub width: usize,
}

pub struct LoadedElf {
    load_bias: u64,
    little_endian: bool,
    is_64: bool,
    segments: Vec<LoadedSegment>,
    write_log: Vec<LoggedWrite>,
    record_writes: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RelocationKind {
    None,
    Absolute { width: usize },
    Relative { width: usize },
    Symbol { width: usize, addend: bool },
    PcRelative { width: usize },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResolvedSymbol {
    address: u64,
    undefined_weak: bool,
}

impl LoadedElf {
    pub fn load(elf: &ElfFile, load_bias: u64) -> Result<LoadedElf, String> {
        let headers = elf.program_headers()?;
        let loads: Vec<ProgramHeader> = headers
            .into_iter()
            .filter(|header| header.segment_type == PT_LOAD)
            .collect();
        if loads.is_empty() {
            return Err("ELF has no PT_LOAD segments".to_string());
        }
        let file_len = elf.file_len()?;
        let mut total_size = 0u64;
        for header in &loads {
            if header.file_size > header.memory_size {
                return Err("ELF PT_LOAD file size exceeds memory size".to_string());
            }
            if header.file_size != 0 {
                let file_end = header
                    .offset
                    .checked_add(header.file_size)
                    .ok_or_else(|| "ELF segment file range is invalid".to_string())?;
                if file_end > file_len {
                    return Err("ELF segment extends past end of file".to_string());
                }
            }
            header
                .virtual_address
                .checked_add(header.memory_size)
                .ok_or_else(|| "ELF segment memory range is invalid".to_string())?;
            header
                .virtual_address
                .checked_add(load_bias)
                .and_then(|address| address.checked_add(header.memory_size))
                .ok_or_else(|| "ELF load address is invalid".to_string())?;
            total_size = total_size
                .checked_add(header.memory_size)
                .ok_or_else(|| "ELF load image is too large".to_string())?;
            if total_size > MAX_LOAD_IMAGE_BYTES {
                return Err("ELF load image exceeds the memory limit".to_string());
            }
        }

        let mut segments = Vec::with_capacity(loads.len());
        for header in loads {
            if header.memory_size == 0 {
                continue;
            }
            let memory_size = usize::try_from(header.memory_size)
                .map_err(|_| "ELF segment is too large for this host".to_string())?;
            let mut data = Vec::new();
            data.try_reserve_exact(memory_size)
                .map_err(|_| "cannot allocate ELF segment".to_string())?;
            data.resize(memory_size, 0);
            if header.file_size != 0 {
                let file_size = usize::try_from(header.file_size)
                    .map_err(|_| "ELF segment is too large for this host".to_string())?;
                elf.read_at(header.offset, &mut data[..file_size])?;
            }
            let virtual_address = header
                .virtual_address
                .checked_add(load_bias)
                .ok_or_else(|| "ELF load address is invalid".to_string())?;
            segments.push(LoadedSegment {
                virtual_address,
                flags: header.flags,
                data,
            });
        }
        segments.sort_by_key(|segment| segment.virtual_address);
        for pair in segments.windows(2) {
            if pair[0].end() > pair[1].virtual_address {
                return Err("ELF PT_LOAD segments overlap".to_string());
            }
        }
        if segments.is_empty() {
            return Err("ELF has no non-empty PT_LOAD segments".to_string());
        }
        Ok(LoadedElf {
            load_bias,
            little_endian: elf.little_endian(),
            is_64: elf.is_64(),
            segments,
            write_log: Vec::new(),
            record_writes: false,
        })
    }

    pub fn load_bias(&self) -> u64 {
        self.load_bias
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn memory_size(&self) -> usize {
        self.segments.iter().map(|segment| segment.data.len()).sum()
    }

    pub fn segments(&self) -> &[LoadedSegment] {
        &self.segments
    }

    pub fn read(&self, address: u64, output: &mut [u8]) -> Result<(), String> {
        let mut written = 0usize;
        while written < output.len() {
            let current = address
                .checked_add(written as u64)
                .ok_or_else(|| "ELF memory address is invalid".to_string())?;
            let index = self
                .segments
                .iter()
                .position(|segment| current >= segment.virtual_address && current < segment.end())
                .ok_or_else(|| format!("ELF memory address {current:#x} is unmapped"))?;
            let segment = &self.segments[index];
            let offset = (current - segment.virtual_address) as usize;
            let count = (segment.data.len() - offset).min(output.len() - written);
            output[written..written + count].copy_from_slice(&segment.data[offset..offset + count]);
            written += count;
        }
        Ok(())
    }

    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), String> {
        let mut written = 0usize;
        while written < input.len() {
            let current = address
                .checked_add(written as u64)
                .ok_or_else(|| "ELF memory address is invalid".to_string())?;
            let index = self
                .segments
                .iter()
                .position(|segment| current >= segment.virtual_address && current < segment.end())
                .ok_or_else(|| format!("ELF memory address {current:#x} is unmapped"))?;
            let segment = &mut self.segments[index];
            let offset = (current - segment.virtual_address) as usize;
            let count = (segment.data.len() - offset).min(input.len() - written);
            segment.data[offset..offset + count].copy_from_slice(&input[written..written + count]);
            written += count;
        }
        Ok(())
    }

    pub(crate) fn read_uint(&self, address: u64, width: usize) -> Result<u64, String> {
        if !matches!(width, 1 | 2 | 4 | 8) {
            return Err("invalid ELF integer width".to_string());
        }
        let mut raw = [0u8; 8];
        self.read(address, &mut raw[..width])?;
        let mut value = 0u64;
        if self.little_endian {
            for (index, byte) in raw[..width].iter().enumerate() {
                value |= (*byte as u64) << (index * 8);
            }
        } else {
            for byte in &raw[..width] {
                value = (value << 8) | *byte as u64;
            }
        }
        Ok(value)
    }

    fn write_uint(&mut self, address: u64, value: u64, width: usize) -> Result<(), String> {
        let raw: [u8; 8] = match (width, self.little_endian) {
            (1, _) => [value as u8, 0, 0, 0, 0, 0, 0, 0],
            (2, true) => {
                let bytes = (value as u16).to_le_bytes();
                [bytes[0], bytes[1], 0, 0, 0, 0, 0, 0]
            }
            (2, false) => {
                let bytes = (value as u16).to_be_bytes();
                [bytes[0], bytes[1], 0, 0, 0, 0, 0, 0]
            }
            (4, true) => {
                let bytes = (value as u32).to_le_bytes();
                [bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0]
            }
            (4, false) => {
                let bytes = (value as u32).to_be_bytes();
                [bytes[0], bytes[1], bytes[2], bytes[3], 0, 0, 0, 0]
            }
            (8, true) => value.to_le_bytes(),
            (8, false) => value.to_be_bytes(),
            _ => return Err("invalid ELF integer width".to_string()),
        };
        self.write(address, &raw[..width])?;
        if self.record_writes {
            if self.write_log.len() >= MAX_LOGGED_WRITES {
                return Err("too many relocations to record".to_string());
            }
            self.write_log.push(LoggedWrite {
                address,
                value,
                width,
            });
        }
        Ok(())
    }

    fn implicit_addend(&self, target: u64) -> Result<i64, String> {
        if self.is_64 {
            Ok(self.read_uint(target, 8)? as i64)
        } else {
            Ok(self.read_uint(target, 4)? as u32 as i32 as i64)
        }
    }

    fn resolve_symbol<F>(
        &self,
        elf: &ElfFile,
        index: u32,
        cache: &mut HashMap<u32, ResolvedSymbol>,
        resolver: &mut F,
    ) -> Result<ResolvedSymbol, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        if index == 0 {
            return Ok(ResolvedSymbol {
                address: 0,
                undefined_weak: false,
            });
        }
        if let Some(resolved) = cache.get(&index) {
            return Ok(*resolved);
        }
        let symbol = elf.dynamic_symbol(index)?;
        let resolved = if symbol.section_index == SHN_ABS {
            ResolvedSymbol {
                address: symbol.value,
                undefined_weak: false,
            }
        } else if symbol.section_index != SHN_UNDEF {
            ResolvedSymbol {
                address: self
                    .load_bias
                    .checked_add(symbol.value)
                    .ok_or_else(|| "ELF symbol address is invalid".to_string())?,
                undefined_weak: false,
            }
        } else {
            match resolver(&symbol.name, &symbol)? {
                Some(address) => ResolvedSymbol {
                    address,
                    undefined_weak: false,
                },
                None if symbol.info >> 4 == STB_WEAK => ResolvedSymbol {
                    address: 0,
                    undefined_weak: true,
                },
                None => {
                    return Err(format!("cannot locate symbol `{}`", symbol.name));
                }
            }
        };
        cache.insert(index, resolved);
        Ok(resolved)
    }

    fn apply_relocation<F>(
        &mut self,
        elf: &ElfFile,
        relocation: &Relocation,
        explicit_addend: bool,
        cache: &mut HashMap<u32, ResolvedSymbol>,
        resolver: &mut F,
        stats: &mut RelocationStats,
    ) -> Result<(), String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        let relocation_type = relocation.relocation_type(self.is_64);
        let kind = classify_relocation(elf.machine, relocation_type, self.is_64)?;
        if kind == RelocationKind::None {
            stats.none += 1;
            return Ok(());
        }
        let target = self
            .load_bias
            .checked_add(relocation.offset)
            .ok_or_else(|| "ELF relocation target is invalid".to_string())?;
        let addend = match kind {
            RelocationKind::Absolute { .. }
            | RelocationKind::Relative { .. }
            | RelocationKind::PcRelative { .. } => {
                if explicit_addend {
                    relocation.addend
                } else {
                    self.implicit_addend(target)?
                }
            }
            RelocationKind::Symbol { addend: true, .. } if explicit_addend => relocation.addend,
            RelocationKind::Symbol { .. } => 0,
            RelocationKind::None => unreachable!(),
        };
        let requires_symbol = !matches!(kind, RelocationKind::Relative { .. });
        let resolved = if requires_symbol {
            Some(self.resolve_symbol(elf, relocation.symbol_index(self.is_64), cache, resolver)?)
        } else {
            None
        };
        if requires_symbol {
            stats.symbols += 1;
        }
        let symbol_address = match (resolved, kind) {
            (Some(resolved), RelocationKind::PcRelative { .. }) if resolved.undefined_weak => {
                target
            }
            (Some(resolved), _) => resolved.address,
            _ => 0,
        };
        let value = match kind {
            RelocationKind::None => unreachable!(),
            RelocationKind::Relative { .. } => self.load_bias as i128 + addend as i128,
            RelocationKind::Absolute { .. } => symbol_address as i128 + addend as i128,
            RelocationKind::Symbol { .. } => symbol_address as i128 + addend as i128,
            RelocationKind::PcRelative { .. } => {
                symbol_address as i128 + addend as i128 - target as i128
            }
        };
        let width = match kind {
            RelocationKind::Absolute { width }
            | RelocationKind::Relative { width }
            | RelocationKind::Symbol { width, .. }
            | RelocationKind::PcRelative { width } => width,
            RelocationKind::None => unreachable!(),
        };
        if !matches!(kind, RelocationKind::PcRelative { .. })
            && (value < 0 || value > u64::MAX as i128)
        {
            return Err("ELF relocation value is out of range".to_string());
        }
        self.write_uint(target, value as u64, width)?;
        stats.applied += 1;
        if matches!(
            kind,
            RelocationKind::Relative { .. } | RelocationKind::PcRelative { .. }
        ) {
            stats.relative += 1;
        }
        Ok(())
    }

    pub fn relocate<F>(&mut self, elf: &ElfFile, mut resolver: F) -> Result<RelocationStats, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        let mut stats = RelocationStats::default();
        let mut cache = HashMap::new();
        for table in elf.relocation_tables()? {
            let explicit_addend = matches!(
                table.kind,
                RelocationTableKind::Rela | RelocationTableKind::PltRela
            );
            for index in 0..table.count {
                let relocation = elf.read_relocation(&table, index)?;
                self.apply_relocation(
                    elf,
                    &relocation,
                    explicit_addend,
                    &mut cache,
                    &mut resolver,
                    &mut stats,
                )?;
            }
        }
        elf.decode_android_relocations(|relocation| {
            self.apply_relocation(
                elf,
                &relocation,
                true,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
        })?;
        Ok(stats)
    }

    /// Relocate and return writes in application order for another memory backend.
    pub fn relocate_recording<F>(
        &mut self,
        elf: &ElfFile,
        resolver: F,
    ) -> Result<Vec<LoggedWrite>, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        self.record_writes = true;
        let result = self.relocate(elf, resolver);
        self.record_writes = false;
        result?;
        Ok(std::mem::take(&mut self.write_log))
    }
}

fn classify_relocation(
    machine: u16,
    relocation: u32,
    is_64: bool,
) -> Result<RelocationKind, String> {
    let word = if is_64 { 8 } else { 4 };
    let kind = match (machine, relocation) {
        (_, 0) => RelocationKind::None,
        (62, 1) => RelocationKind::Absolute { width: 8 },
        (62, 2) => RelocationKind::PcRelative { width: 4 },
        (62, 6) => RelocationKind::Symbol {
            width: 8,
            addend: false,
        },
        (62, 7) => RelocationKind::Symbol {
            width: 8,
            addend: true,
        },
        (62, 8) => RelocationKind::Relative { width: 8 },
        (62, 10) | (62, 11) => RelocationKind::Absolute { width: 4 },
        (62, 24) => RelocationKind::PcRelative { width: 8 },
        (3, 1) => RelocationKind::Absolute { width: 4 },
        (3, 2) => RelocationKind::PcRelative { width: 4 },
        (3, 6) => RelocationKind::Symbol {
            width: 4,
            addend: false,
        },
        (3, 7) => RelocationKind::Symbol {
            width: 4,
            addend: true,
        },
        (3, 8) => RelocationKind::Relative { width: 4 },
        (183, 257) => RelocationKind::Absolute { width: 8 },
        (183, 258) => RelocationKind::Absolute { width: 4 },
        (183, 259) => RelocationKind::Absolute { width: 2 },
        (183, 260) => RelocationKind::PcRelative { width: 8 },
        (183, 261) => RelocationKind::PcRelative { width: 4 },
        (183, 262) => RelocationKind::PcRelative { width: 2 },
        (183, 1024) => RelocationKind::Symbol {
            width: word,
            addend: false,
        },
        (183, 1025) => RelocationKind::Symbol {
            width: word,
            addend: true,
        },
        (183, 1026) => RelocationKind::Relative { width: word },
        _ => {
            return Err(format!(
                "unsupported ELF relocation type {relocation} for machine {machine}"
            ))
        }
    };
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elfid::synthetic_dynamic_symbols_elf;

    fn open_fixture(name: &str, bytes: &[u8]) -> (std::path::PathBuf, ElfFile) {
        let path =
            std::env::temp_dir().join(format!("tophat-loader-{name}-{}.elf", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        (path, elf)
    }

    fn no_external_symbols(_: &str, _: &DynamicSymbol) -> Result<Option<u64>, String> {
        Ok(None)
    }

    #[test]
    fn loads_sparse_segments_and_zero_fills_bss() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[104..112].copy_from_slice(&512u64.to_le_bytes());
        let (path, elf) = open_fixture("bss", &bytes);
        let image = LoadedElf::load(&elf, 0x1000).unwrap();
        assert_eq!(image.segment_count(), 1);
        assert_eq!(image.memory_size(), 512);
        let mut string = [0u8; 5];
        image.read(0x1000 + 272, &mut string).unwrap();
        assert_eq!(&string, b"\0foo\0");
        let mut bss = [0xffu8; 16];
        image.read(0x1000 + 400, &mut bss).unwrap();
        assert_eq!(bss, [0; 16]);
        assert!(image.read(0x1000 + 512, &mut [0u8; 1]).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn applies_relative_and_local_symbol_relocations() {
        let (path, elf) = open_fixture("relative", &synthetic_dynamic_symbols_elf());
        let mut image = LoadedElf::load(&elf, 0x1000).unwrap();
        image.record_writes = true;
        let mut cache = HashMap::new();
        let mut stats = RelocationStats::default();
        let mut resolver = no_external_symbols;
        image
            .apply_relocation(
                &elf,
                &Relocation {
                    offset: 300,
                    info: 8,
                    addend: 0x20,
                },
                true,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
            .unwrap();
        assert_eq!(image.read_uint(0x1000 + 300, 8).unwrap(), 0x1020);
        image
            .apply_relocation(
                &elf,
                &Relocation {
                    offset: 280,
                    info: (1_u64 << 32) | 1,
                    addend: 5,
                },
                true,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
            .unwrap();
        assert_eq!(
            image.read_uint(0x1000 + 280, 8).unwrap(),
            0x1000 + 0x5678 + 5
        );
        assert_eq!(stats.applied, 2);
        assert_eq!(stats.relative, 1);
        assert_eq!(stats.symbols, 1);
        assert_eq!(image.write_log.len(), 2);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reads_implicit_addends_and_resolves_external_symbols() {
        let mut bytes = synthetic_dynamic_symbols_elf();
        bytes[318..320].copy_from_slice(&SHN_UNDEF.to_le_bytes());
        let (path, elf) = open_fixture("external", &bytes);
        let mut image = LoadedElf::load(&elf, 0x1000).unwrap();
        image.write_uint(0x1000 + 280, 7, 8).unwrap();
        let mut cache = HashMap::new();
        let mut stats = RelocationStats::default();
        let mut resolver = |name: &str, _: &DynamicSymbol| {
            assert_eq!(name, "foo");
            Ok(Some(0x4444))
        };
        image
            .apply_relocation(
                &elf,
                &Relocation {
                    offset: 280,
                    info: (1_u64 << 32) | 8,
                    addend: 0,
                },
                false,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
            .unwrap();
        assert_eq!(image.read_uint(0x1000 + 280, 8).unwrap(), 0x1007);
        image
            .apply_relocation(
                &elf,
                &Relocation {
                    offset: 280,
                    info: (1_u64 << 32) | 7,
                    addend: 3,
                },
                true,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
            .unwrap();
        assert_eq!(image.read_uint(0x1000 + 280, 8).unwrap(), 0x4447);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_unsupported_relocations_and_unmapped_writes() {
        let (path, elf) = open_fixture("unsupported", &synthetic_dynamic_symbols_elf());
        let mut image = LoadedElf::load(&elf, 0x1000).unwrap();
        let mut cache = HashMap::new();
        let mut stats = RelocationStats::default();
        let mut resolver = no_external_symbols;
        let error = image
            .apply_relocation(
                &elf,
                &Relocation {
                    offset: 280,
                    info: 37,
                    addend: 0,
                },
                true,
                &mut cache,
                &mut resolver,
                &mut stats,
            )
            .unwrap_err();
        assert!(error.contains("unsupported ELF relocation type 37"));
        assert!(image.write(0x1000 + 512, &[1]).is_err());
        let _ = std::fs::remove_file(path);
    }
}
