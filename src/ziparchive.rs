// SPDX-License-Identifier: Apache-2.0

//! ZIP archive listing, reading and safe extraction.
//!
//! Port of Nightcap's src/update/zip_archive.cc (which used minizip). The
//! central directory is parsed directly from the file; entry data is
//! streamed through raw DEFLATE with CRC-32 verification, so memory use
//! stays flat even for hundred-MiB APK entries. Extraction refuses unsafe
//! paths, symlinks and existing destinations. ZIP64 end records and
//! encrypted entries are rejected (Roblox APKs use neither).

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
/// EOCD (22 bytes) plus the maximum ZIP comment (65535).
const MAX_TAIL_BYTES: usize = 22 + 65_535;
const DEFAULT_MAX_ENTRIES: usize = 100_000;

#[derive(Debug, Clone, PartialEq)]
pub struct ZipEntry {
    pub name: String,
    pub uncompressed_size: u64,
    pub directory: bool,
    pub symbolic_link: bool,
}

struct CentralEntry {
    name: String,
    method: u16,
    flags: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    external_attrs: u32,
    local_offset: u64,
}

impl CentralEntry {
    fn is_directory(&self) -> bool {
        self.name.ends_with('/')
    }

    fn is_symbolic_link(&self) -> bool {
        let unix_mode = (self.external_attrs >> 16) & 0xffff;
        unix_mode & 0o170000 == 0o120000
    }

    fn public(&self) -> ZipEntry {
        ZipEntry {
            name: self.name.clone(),
            uncompressed_size: self.uncompressed_size,
            directory: self.is_directory(),
            symbolic_link: self.is_symbolic_link(),
        }
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// Nightcap's IsSafeArchivePath: no absolute paths, backslashes, NULs, or
/// empty/"." /".." components (a single trailing slash is allowed).
pub fn is_safe_archive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes[0] == b'/' || path.contains('\0') || path.contains('\\') {
        return false;
    }
    let mut begin = 0;
    while begin < bytes.len() {
        let end = bytes[begin..]
            .iter()
            .position(|&b| b == b'/')
            .map(|position| begin + position)
            .unwrap_or(bytes.len());
        let component = &path[begin..end];
        if component.is_empty() || component == "." || component == ".." {
            return end == bytes.len() && component.is_empty();
        }
        begin = end + 1;
    }
    true
}

/// Finds the EOCD in a tail buffer that ends exactly at EOF.
fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    for index in (0..=bytes.len() - 22).rev() {
        if u32_at(bytes, index) == Some(EOCD_SIGNATURE) {
            let comment_length = u16_at(bytes, index + 20)? as usize;
            if index + 22 + comment_length == bytes.len() {
                return Some(index);
            }
        }
    }
    None
}

struct Archive {
    file: std::fs::File,
    entries: Vec<CentralEntry>,
}

impl Archive {
    fn open(path: &Path) -> Result<Archive, String> {
        let not_regular = || format!("ZIP archive is not a regular file: {}", path.display());
        let status = std::fs::symlink_metadata(path).map_err(|_| not_regular())?;
        if !status.is_file() {
            return Err(not_regular());
        }
        let cannot_open = || format!("cannot open ZIP archive: {}", path.display());
        let mut file = std::fs::File::open(path).map_err(|_| cannot_open())?;
        let file_length = file.metadata().map_err(|_| cannot_open())?.len();
        let tail_length = (file_length as usize).min(MAX_TAIL_BYTES);
        let mut tail = vec![0u8; tail_length];
        file.seek(SeekFrom::End(-(tail_length as i64)))
            .and_then(|_| file.read_exact(&mut tail))
            .map_err(|_| cannot_open())?;
        let eocd =
            find_eocd(&tail).ok_or_else(|| "ZIP archive has no valid end record".to_string())?;
        let entry_count = u16_at(&tail, eocd + 10).unwrap_or(0) as usize;
        let central_size = u32_at(&tail, eocd + 12).unwrap_or(0) as u64;
        let central_offset = u32_at(&tail, eocd + 16).unwrap_or(0) as u64;
        if entry_count == 0xffff || central_size == 0xffff_ffff || central_offset == 0xffff_ffff {
            return Err("ZIP64 archives are not supported".to_string());
        }
        let mut central = vec![0u8; central_size as usize];
        file.seek(SeekFrom::Start(central_offset))
            .and_then(|_| file.read_exact(&mut central))
            .map_err(|_| "cannot read ZIP central directory".to_string())?;
        let mut entries = Vec::with_capacity(entry_count);
        let mut cursor = 0usize;
        for _ in 0..entry_count {
            if cursor + 46 > central.len() || u32_at(&central, cursor) != Some(CENTRAL_SIGNATURE) {
                return Err("ZIP central directory is malformed".to_string());
            }
            let name_length = u16_at(&central, cursor + 28).unwrap_or(0) as usize;
            let extra_length = u16_at(&central, cursor + 30).unwrap_or(0) as usize;
            let comment_length = u16_at(&central, cursor + 32).unwrap_or(0) as usize;
            let compressed_size = u32_at(&central, cursor + 20).unwrap_or(0) as u64;
            let uncompressed_size = u32_at(&central, cursor + 24).unwrap_or(0) as u64;
            let local_offset = u32_at(&central, cursor + 42).unwrap_or(0) as u64;
            if compressed_size == 0xffff_ffff
                || uncompressed_size == 0xffff_ffff
                || local_offset == 0xffff_ffff
            {
                return Err("ZIP64 archives are not supported".to_string());
            }
            let name_start = cursor + 46;
            let name_end = name_start + name_length;
            if name_length == 0 || name_length > 64 * 1024 || name_end > central.len() {
                return Err("cannot read ZIP entry metadata".to_string());
            }
            let name = std::str::from_utf8(&central[name_start..name_end])
                .map_err(|_| "ZIP entry name is not valid UTF-8".to_string())?
                .to_string();
            entries.push(CentralEntry {
                name,
                method: u16_at(&central, cursor + 10).unwrap_or(0),
                flags: u16_at(&central, cursor + 8).unwrap_or(0),
                crc32: u32_at(&central, cursor + 16).unwrap_or(0),
                compressed_size,
                uncompressed_size,
                external_attrs: u32_at(&central, cursor + 38).unwrap_or(0),
                local_offset,
            });
            cursor = name_end + extra_length + comment_length;
        }
        Ok(Archive { file, entries })
    }

    /// Opens an entry's (possibly deflated) data stream. The returned reader
    /// borrows the archive, so callers copy the metadata they need first.
    fn open_entry(&mut self, index: usize) -> Result<Box<dyn Read + '_>, String> {
        let entry = &self.entries[index];
        if entry.flags & 1 != 0 {
            return Err("encrypted ZIP entries are not supported".to_string());
        }
        let mut header = [0u8; 30];
        self.file
            .seek(SeekFrom::Start(entry.local_offset))
            .and_then(|_| self.file.read_exact(&mut header))
            .map_err(|_| "cannot open compressed ZIP entry".to_string())?;
        if u32_at(&header, 0) != Some(LOCAL_SIGNATURE) {
            return Err("cannot open compressed ZIP entry".to_string());
        }
        let name_length = u16_at(&header, 26).unwrap_or(0) as u64;
        let extra_length = u16_at(&header, 28).unwrap_or(0) as u64;
        let data_start = entry.local_offset + 30 + name_length + extra_length;
        self.file
            .seek(SeekFrom::Start(data_start))
            .map_err(|_| "cannot open compressed ZIP entry".to_string())?;
        let compressed = (&self.file).take(entry.compressed_size);
        match entry.method {
            0 => Ok(Box::new(compressed)),
            8 => Ok(Box::new(flate2::read::DeflateDecoder::new(compressed))),
            _ => Err("unsupported ZIP compression method".to_string()),
        }
    }
}

fn locate(archive: &Archive, entry_name: &str) -> Result<usize, String> {
    let missing = || format!("ZIP entry is missing: {entry_name}");
    if entry_name.is_empty() || entry_name.contains('\0') {
        return Err(missing());
    }
    archive
        .entries
        .iter()
        .position(|entry| entry.name == entry_name)
        .ok_or_else(missing)
}

pub fn list_zip_entries(
    archive_path: &Path,
    maximum_entries: usize,
) -> Result<Vec<ZipEntry>, String> {
    let archive = Archive::open(archive_path)?;
    if archive.entries.len() > maximum_entries {
        return Err("ZIP archive has an invalid or excessive entry count".to_string());
    }
    let mut result = Vec::new();
    for entry in &archive.entries {
        if !is_safe_archive_path(&entry.name) || entry.is_symbolic_link() {
            return Err(format!(
                "ZIP archive contains an unsafe entry: {}",
                entry.name
            ));
        }
        result.push(entry.public());
    }
    Ok(result)
}

pub fn read_zip_entry(
    archive_path: &Path,
    entry_name: &str,
    maximum_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut archive = Archive::open(archive_path)?;
    let index = locate(&archive, entry_name)?;
    let (crc, expected) = {
        let entry = &archive.entries[index];
        if entry.is_directory()
            || entry.is_symbolic_link()
            || entry.uncompressed_size > maximum_bytes as u64
        {
            return Err("ZIP entry is invalid or too large".to_string());
        }
        (entry.crc32, entry.uncompressed_size)
    };
    let mut reader = archive.open_entry(index)?;
    let mut output = Vec::with_capacity(expected as usize);
    let mut hasher = crc32fast::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|_| "cannot decompress ZIP entry".to_string())?;
        if read == 0 {
            break;
        }
        if read > maximum_bytes || output.len() > maximum_bytes - read {
            return Err("ZIP entry exceeds its size limit".to_string());
        }
        hasher.update(&buffer[..read]);
        output.extend_from_slice(&buffer[..read]);
    }
    if hasher.finalize() != crc {
        return Err("ZIP entry failed its CRC check".to_string());
    }
    Ok(output)
}

/// Streams one entry into a newly created file, verifying size and CRC.
fn write_entry(
    archive: &mut Archive,
    index: usize,
    destination: &Path,
    maximum: u64,
    is_synced: bool,
) -> Result<(), String> {
    let (crc, expected) = {
        let entry = &archive.entries[index];
        (entry.crc32, entry.uncompressed_size)
    };
    let mut reader = archive.open_entry(index)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600);
    }
    let mut file = options
        .open(destination)
        .map_err(|_| "cannot create extracted ZIP entry".to_string())?;
    let result = (|| -> Result<(), String> {
        let mut hasher = crc32fast::Hasher::new();
        let mut buffer = [0u8; 128 * 1024];
        let mut written = 0u64;
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|_| "cannot decompress ZIP entry".to_string())?;
            if read == 0 {
                break;
            }
            let chunk = read as u64;
            if chunk > maximum || written > maximum - chunk {
                return Err("decompressed ZIP data exceeds its size limit".to_string());
            }
            file.write_all(&buffer[..read])
                .map_err(|e| format!("cannot write decompressed ZIP entry: {e}"))?;
            hasher.update(&buffer[..read]);
            written += chunk;
        }
        if hasher.finalize() != crc {
            return Err("ZIP entry failed its CRC check".to_string());
        }
        if (is_synced && file.sync_all().is_err()) || written != expected {
            return Err("extracted ZIP entry is truncated".to_string());
        }
        Ok(())
    })();
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(destination);
    }
    result
}

pub fn extract_zip_entry(
    archive_path: &Path,
    entry_name: &str,
    destination: &Path,
    maximum_bytes: usize,
) -> Result<(), String> {
    let mut archive = Archive::open(archive_path)?;
    let index = locate(&archive, entry_name)?;
    {
        let entry = &archive.entries[index];
        if entry.is_directory()
            || entry.is_symbolic_link()
            || entry.uncompressed_size > maximum_bytes as u64
        {
            return Err("ZIP entry is invalid or too large".to_string());
        }
    }
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| "cannot create ZIP extraction directory".to_string())?;
    }
    write_entry(&mut archive, index, destination, maximum_bytes as u64, true)
}

/// Extracts every entry under `prefix`, returning the number of files
/// written. The whole archive is validated for unsafe entries first.
pub fn extract_zip_prefix(
    archive_path: &Path,
    prefix: &str,
    destination: &Path,
    maximum_total_bytes: usize,
) -> Result<usize, String> {
    let mut archive = Archive::open(archive_path)?;
    if archive.entries.len() > DEFAULT_MAX_ENTRIES {
        return Err("ZIP archive has an invalid or excessive entry count".to_string());
    }
    for entry in &archive.entries {
        if !is_safe_archive_path(&entry.name) || entry.is_symbolic_link() {
            return Err(format!(
                "ZIP archive contains an unsafe entry: {}",
                entry.name
            ));
        }
    }
    let mut total = 0u64;
    let mut files = 0usize;
    for index in 0..archive.entries.len() {
        let (name, directory, symbolic_link, size) = {
            let entry = &archive.entries[index];
            (
                entry.name.clone(),
                entry.is_directory(),
                entry.is_symbolic_link(),
                entry.uncompressed_size,
            )
        };
        if !name.starts_with(prefix) {
            continue;
        }
        let relative = &name[prefix.len()..];
        if relative.is_empty() {
            continue;
        }
        if !is_safe_archive_path(relative)
            || symbolic_link
            || size > maximum_total_bytes as u64
            || total > maximum_total_bytes as u64 - size
        {
            return Err("ZIP prefix contains an unsafe or oversized entry".to_string());
        }
        let output = destination.join(relative);
        if directory {
            std::fs::create_dir_all(&output)
                .map_err(|_| "cannot create extracted ZIP directory".to_string())?;
        } else {
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|_| "cannot create extracted ZIP directory".to_string())?;
            }
            write_entry(&mut archive, index, &output, size, true)?;
            total += size;
            files += 1;
        }
    }
    Ok(files)
}

/// Extracts one of Roblox's Windows packages, whose paths have backslashes.
/// The files are not flushed to the disk one by one, because there are
/// thousands.
pub fn extract_windows_zip(
    archive_path: &Path,
    destination: &Path,
    maximum_total_bytes: u64,
) -> Result<(), String> {
    let mut archive = Archive::open(archive_path)?;
    let mut total = 0u64;
    for index in 0..archive.entries.len() {
        let entry = &archive.entries[index];
        let name = entry.name.replace('\\', "/");
        let name = name.trim_start_matches('/');
        if name.is_empty() || name.ends_with('/') {
            continue;
        }
        let size = entry.uncompressed_size;
        total = total.saturating_add(size);
        let is_unsafe = !is_safe_archive_path(name) || name.contains(':');
        if is_unsafe || entry.is_symbolic_link() || total > maximum_total_bytes {
            return Err(format!("unsafe or oversized file {name}"));
        }
        let output = destination.join(name);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        write_entry(&mut archive, index, &output, size, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let path =
                std::env::temp_dir().join(format!("tophat-zip-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use std::path::PathBuf;

    struct TestEntry {
        name: &'static str,
        data: &'static [u8],
        deflate: bool,
        directory: bool,
        symlink: bool,
    }

    fn entry(name: &'static str, data: &'static [u8]) -> TestEntry {
        TestEntry {
            name,
            data,
            deflate: false,
            directory: false,
            symlink: false,
        }
    }

    /// Builds a ZIP archive with stored/deflated entries and a central
    /// directory, equivalent to what minizip would read.
    fn build_zip(entries: &[TestEntry]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut central = Vec::new();
        for entry in entries {
            let offset = bytes.len() as u32;
            let (method, compressed) = if entry.deflate {
                let mut encoder =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(entry.data).unwrap();
                (8u16, encoder.finish().unwrap())
            } else {
                (0u16, entry.data.to_vec())
            };
            let crc = crc32fast::hash(entry.data);
            bytes.extend_from_slice(&LOCAL_SIGNATURE.to_le_bytes());
            bytes.extend_from_slice(&20u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&method.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&crc.to_le_bytes());
            bytes.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(entry.name.as_bytes());
            bytes.extend_from_slice(&compressed);

            central.extend_from_slice(&CENTRAL_SIGNATURE.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            central.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            let external = if entry.symlink {
                0o120777u32 << 16
            } else if entry.directory {
                (0o040755u32 << 16) | 0x10
            } else {
                0o100644u32 << 16
            };
            central.extend_from_slice(&external.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(entry.name.as_bytes());
        }
        let central_offset = bytes.len() as u32;
        let central_size = central.len() as u32;
        bytes.extend_from_slice(&central);
        bytes.extend_from_slice(&EOCD_SIGNATURE.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&central_size.to_le_bytes());
        bytes.extend_from_slice(&central_offset.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes
    }

    fn write_archive(temp: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = temp.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn safe_archive_paths() {
        for safe in ["a", "a/b", "a/b/", "lib/x.so", "a.b/c-d_e"] {
            assert!(is_safe_archive_path(safe), "{safe}");
        }
        for unsafe_path in [
            "",
            "/absolute",
            "a//b",
            "a/./b",
            "a/../b",
            "..",
            ".",
            "a/..",
            "a\\b",
            "a\0b",
        ] {
            assert!(!is_safe_archive_path(unsafe_path), "{unsafe_path}");
        }
    }

    #[test]
    fn list_and_read_roundtrip() {
        let temp = TempDir::new("roundtrip");
        let mut deflated = entry("lib/libroblox.so", b"library contents");
        deflated.deflate = true;
        let directory = TestEntry {
            name: "assets/",
            data: b"",
            deflate: false,
            directory: true,
            symlink: false,
        };
        let path = write_archive(
            &temp,
            "roundtrip.zip",
            &build_zip(&[
                deflated,
                entry("assets/content/file.txt", b"asset bytes"),
                directory,
            ]),
        );
        let listed = list_zip_entries(&path, 100).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].name, "lib/libroblox.so");
        assert!(!listed[0].directory);
        assert!(!listed[0].symbolic_link);
        assert_eq!(listed[0].uncompressed_size, 16);
        assert!(listed[2].directory);
        assert_eq!(
            read_zip_entry(&path, "lib/libroblox.so", 1024).unwrap(),
            b"library contents"
        );
        assert_eq!(
            read_zip_entry(&path, "assets/content/file.txt", 1024).unwrap(),
            b"asset bytes"
        );
    }

    #[test]
    fn unsafe_entries_are_rejected() {
        let temp = TempDir::new("unsafe");
        let path = write_archive(
            &temp,
            "traversal.zip",
            &build_zip(&[entry("../evil", b"x")]),
        );
        assert!(list_zip_entries(&path, 100)
            .unwrap_err()
            .contains("unsafe entry"));
        let symlink = TestEntry {
            name: "link",
            data: b"target",
            deflate: false,
            directory: false,
            symlink: true,
        };
        let path = write_archive(&temp, "symlink.zip", &build_zip(&[symlink]));
        assert!(list_zip_entries(&path, 100)
            .unwrap_err()
            .contains("unsafe entry"));
    }

    #[test]
    fn read_errors() {
        let temp = TempDir::new("read-errors");
        let path = write_archive(&temp, "basic.zip", &build_zip(&[entry("a.txt", b"data")]));
        assert!(read_zip_entry(&path, "missing.txt", 1024)
            .unwrap_err()
            .contains("ZIP entry is missing"));
        assert!(read_zip_entry(&path, "a.txt", 2).is_err());
        // corrupt the stored data: CRC must catch it
        let mut bytes = build_zip(&[entry("a.txt", b"data")]);
        bytes[30 + "a.txt".len()] = b'X';
        let path = write_archive(&temp, "corrupt.zip", &bytes);
        assert!(read_zip_entry(&path, "a.txt", 1024)
            .unwrap_err()
            .contains("CRC check"));
    }

    #[test]
    fn entry_count_cap() {
        let temp = TempDir::new("count-cap");
        let path = write_archive(
            &temp,
            "two.zip",
            &build_zip(&[entry("a", b"1"), entry("b", b"2")]),
        );
        assert!(list_zip_entries(&path, 1).is_err());
        assert_eq!(list_zip_entries(&path, 2).unwrap().len(), 2);
    }

    #[test]
    fn extract_entry_and_prefix() {
        let temp = TempDir::new("extract");
        let mut deflated = entry("assets/content/a.bin", b"AAAA");
        deflated.deflate = true;
        let path = write_archive(
            &temp,
            "extract.zip",
            &build_zip(&[
                deflated,
                entry("assets/content/b.bin", b"BB"),
                entry("other/c.bin", b"CC"),
            ]),
        );
        let single = temp.0.join("single/out.bin");
        extract_zip_entry(&path, "assets/content/b.bin", &single, 1024).unwrap();
        assert_eq!(std::fs::read(&single).unwrap(), b"BB");
        // O_EXCL: extracting to the same destination fails
        assert!(extract_zip_entry(&path, "assets/content/b.bin", &single, 1024).is_err());

        let prefix_dest = temp.0.join("prefix");
        let files = extract_zip_prefix(&path, "assets/", &prefix_dest, 1024).unwrap();
        assert_eq!(files, 2);
        assert_eq!(
            std::fs::read(prefix_dest.join("content/a.bin")).unwrap(),
            b"AAAA"
        );
        assert_eq!(
            std::fs::read(prefix_dest.join("content/b.bin")).unwrap(),
            b"BB"
        );
        assert!(!prefix_dest.join("other/c.bin").exists());

        let tiny = temp.0.join("tiny");
        assert!(extract_zip_prefix(&path, "assets/", &tiny, 3).is_err());
    }
}
