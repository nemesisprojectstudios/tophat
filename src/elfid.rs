// SPDX-License-Identifier: Apache-2.0

//! GNU build-ID extraction from ELF objects.
//!
//! Pure-Rust port of the ReadElfBuildId part of Nightcap's
//! src/compat/elf_build_id.cc (which used libelf): walks the section header
//! table, scans SHT_NOTE sections for an NT_GNU_BUILD_ID note named "GNU".

struct Reader<'a> {
    bytes: &'a [u8],
    little_endian: bool,
}

impl Reader<'_> {
    fn uint(&self, offset: usize, width: usize) -> Option<u64> {
        let end = offset.checked_add(width)?;
        let slice = self.bytes.get(offset..end)?;
        let mut value = 0u64;
        if self.little_endian {
            for (index, &byte) in slice.iter().enumerate() {
                value |= (byte as u64) << (index * 8);
            }
        } else {
            for &byte in slice {
                value = (value << 8) | byte as u64;
            }
        }
        Some(value)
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
    let reader = Reader {
        bytes: data,
        little_endian,
    };
    let mut offset = 0usize;
    while offset < data.len() {
        let namesz = reader.uint(offset, 4)? as usize;
        let descsz = reader.uint(offset + 4, 4)? as usize;
        let note_type = reader.uint(offset + 8, 4)?;
        let name_offset = offset + 12;
        let descriptor_offset = name_offset + namesz.next_multiple_of(4);
        let next = descriptor_offset + descsz.next_multiple_of(4);
        if next <= offset {
            break;
        }
        let name_in_bounds = name_offset <= data.len() && namesz <= data.len() - name_offset;
        let descriptor_in_bounds =
            descriptor_offset <= data.len() && descsz <= data.len() - descriptor_offset;
        if note_type == 3 // NT_GNU_BUILD_ID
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

/// Reads the GNU build ID of an ELF32/ELF64 object, little- or big-endian.
pub fn read_elf_build_id(path: &std::path::Path) -> Result<String, String> {
    let display = path.display().to_string();
    if display.is_empty() {
        return Err("ELF path is empty".to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("open({display}): {e}"))?;
    if bytes.len() < 16 || bytes[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(format!("{display} is not an ELF object"));
    }
    let class = bytes[4];
    let little_endian = match bytes[5] {
        1 => true,
        2 => false,
        _ => return Err(format!("{display} is not an ELF object")),
    };
    let reader = Reader {
        bytes: &bytes,
        little_endian,
    };
    let (section_offset, entry_size, section_count) = match class {
        2 => {
            let offset = reader.uint(0x28, 8).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            let entry_size = reader.uint(0x3a, 2).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            let count = reader.uint(0x3c, 2).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            (offset, entry_size, count)
        }
        1 => {
            let offset = reader.uint(0x20, 4).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            let entry_size = reader.uint(0x2e, 2).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            let count = reader.uint(0x30, 2).ok_or_else(|| {
                format!("{display} is not a well-formed ELF object")
            })? as usize;
            (offset, entry_size, count)
        }
        _ => return Err(format!("{display} is not an ELF object")),
    };
    if section_offset == 0 || entry_size == 0 {
        return Err(format!("{display} has no GNU build ID"));
    }
    // Extended section numbering: e_shnum == 0 stores the count in the
    // sh_size field of section header 0.
    let section_count = if section_count == 0 {
        let width = if class == 2 { 8 } else { 4 };
        let size_offset = section_offset + if class == 2 { 32 } else { 20 };
        reader.uint(size_offset, width).ok_or_else(|| {
            format!("{display} is not a well-formed ELF object")
        })? as usize
    } else {
        section_count
    };
    for index in 0..section_count {
        let header = section_offset + index * entry_size;
        let section_type = reader.uint(header + 4, 4).ok_or_else(|| {
            format!("{display} is not a well-formed ELF object")
        })?;
        if section_type != 7 {
            // SHT_NOTE
            continue;
        }
        let (data_offset, data_size) = if class == 2 {
            (
                reader.uint(header + 24, 8),
                reader.uint(header + 32, 8),
            )
        } else {
            (
                reader.uint(header + 16, 4),
                reader.uint(header + 20, 4),
            )
        };
        let (data_offset, data_size) = match (data_offset, data_size) {
            (Some(offset), Some(size)) => (offset as usize, size as usize),
            _ => return Err(format!("{display} is not a well-formed ELF object")),
        };
        let Some(data) = bytes.get(data_offset..data_offset.saturating_add(data_size)) else {
            return Err(format!("{display} is not a well-formed ELF object"));
        };
        if let Some(build_id) = find_build_id(data, little_endian) {
            return Ok(build_id);
        }
    }
    Err(format!("{display} has no GNU build ID"))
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
        bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "tophat-elfid-{name}-{}.elf",
            std::process::id()
        ));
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
        bytes[note_type_offset..note_type_offset + 4]
            .copy_from_slice(&1u32.to_le_bytes()); // NT_VERSION, not build ID
        let path = write_temp("wrong-type", &bytes);
        assert!(read_elf_build_id(&path)
            .unwrap_err()
            .contains("has no GNU build ID"));
        let _ = std::fs::remove_file(&path);
    }
}
