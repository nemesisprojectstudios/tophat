// SPDX-License-Identifier: Apache-2.0

//! `/proc/self/maps` on Windows, built from the live address space.
//!
//! Roblox's integrity check reads this file, finds the region its own library
//! is mapped into, and expects to see it backed by that file. Windows commits
//! guest code anonymously and names nothing, so the answer is composed here:
//! the real regions come from a direct `NtQueryVirtualMemory` system call, and
//! the loaded ELF segments from [`crate::runtime::guest_images`] put the file
//! names, offsets and permissions back where Android would show them.

use std::ffi::c_void;

use windows_sys::Win32::System::Memory::*;

/// A row of `/proc/self/maps`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mapping {
    start: u64,
    end: u64,
    read: bool,
    write: bool,
    exec: bool,
    shared: bool,
    offset: u64,
    device: (u32, u32),
    inode: u64,
    name: String,
}

fn line(mapping: &Mapping) -> String {
    let flag = |on, set| if on { set } else { '-' };
    let perms = format!(
        "{}{}{}{}",
        flag(mapping.read, 'r'),
        flag(mapping.write, 'w'),
        flag(mapping.exec, 'x'),
        if mapping.shared { 's' } else { 'p' },
    );
    let head = format!(
        "{:x}-{:x} {perms} {:08x} {:02x}:{:02x} {}",
        mapping.start,
        mapping.end,
        mapping.offset,
        mapping.device.0,
        mapping.device.1,
        mapping.inode,
    );
    if mapping.name.is_empty() {
        format!("{head}\n")
    } else {
        format!("{head:<72} {}\n", mapping.name)
    }
}

fn render(mappings: &[Mapping]) -> String {
    mappings.iter().map(line).collect()
}

/// Removes `[cut_start, cut_end)` from `[start, end)`.
fn subtract(start: u64, end: u64, cut_start: u64, cut_end: u64) -> Vec<(u64, u64)> {
    if cut_end <= start || cut_start >= end {
        return vec![(start, end)];
    }
    let mut pieces = Vec::new();
    if start < cut_start {
        pieces.push((start, cut_start));
    }
    if cut_end < end {
        pieces.push((cut_end, end));
    }
    pieces
}

/// Guest segments are authoritative: where one covers an OS region, the region
/// yields its range so the file-backed line is the only one for that address.
fn merge(os: Vec<Mapping>, guest: Vec<Mapping>) -> Vec<Mapping> {
    let mut result = Vec::new();
    for region in os {
        let mut pieces = vec![(region.start, region.end)];
        for named in &guest {
            pieces = pieces
                .into_iter()
                .flat_map(|(start, end)| subtract(start, end, named.start, named.end))
                .collect();
        }
        result.extend(pieces.into_iter().map(|(start, end)| Mapping {
            start,
            end,
            ..region.clone()
        }));
    }
    result.extend(guest);
    result.sort_by_key(|mapping| mapping.start);
    result
}

fn permissions(protect: PAGE_PROTECTION_FLAGS) -> (bool, bool, bool) {
    match protect & 0xff {
        PAGE_READONLY => (true, false, false),
        PAGE_READWRITE | PAGE_WRITECOPY => (true, true, false),
        PAGE_EXECUTE => (false, false, true),
        PAGE_EXECUTE_READ => (true, false, true),
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => (true, true, true),
        _ => (false, false, false),
    }
}

#[link(name = "ntdll")]
extern "system" {
    fn NtQueryVirtualMemory(
        process: isize,
        base_address: *const c_void,
        info_class: i32,
        buffer: *mut MEMORY_BASIC_INFORMATION,
        length: usize,
        return_length: *mut usize,
    ) -> i32;
}

/// Walks the committed address space with a direct system call. Names nothing:
/// only the guest segments below carry Android's file names.
fn os_regions() -> Vec<Mapping> {
    const CURRENT_PROCESS: isize = -1;
    const MEMORY_BASIC_INFORMATION_CLASS: i32 = 0;
    let mut regions = Vec::new();
    let mut address: usize = 0;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned = 0;
        let status = unsafe {
            NtQueryVirtualMemory(
                CURRENT_PROCESS,
                address as *const c_void,
                MEMORY_BASIC_INFORMATION_CLASS,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                &mut returned,
            )
        };
        if status < 0 || info.RegionSize == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        if info.State == MEM_COMMIT {
            let (read, write, exec) = permissions(info.Protect);
            regions.push(Mapping {
                start: base as u64,
                end: (base + info.RegionSize) as u64,
                read,
                write,
                exec,
                shared: false,
                offset: 0,
                device: (0, 0),
                inode: 0,
                name: String::new(),
            });
        }
        let next = base.saturating_add(info.RegionSize);
        if next <= address {
            break;
        }
        address = next;
    }
    regions
}

/// A stable inode for a file name, so every segment of one library shares it.
fn inode(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash & 0x00ff_ffff | 0x10_0000
}

fn guest_regions() -> Vec<Mapping> {
    crate::runtime::guest_images::mapped_segments()
        .into_iter()
        .map(|segment| Mapping {
            start: segment.start,
            end: segment.end,
            read: segment.read,
            write: segment.write,
            exec: segment.exec,
            shared: false,
            offset: segment.offset,
            device: (0xfd, 0x01),
            inode: inode(&segment.name),
            name: segment.name,
        })
        .collect()
}

/// The whole file, captured once when it is opened.
pub(super) fn contents() -> Box<[u8]> {
    render(&merge(os_regions(), guest_regions()))
        .into_bytes()
        .into_boxed_slice()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(start: u64, end: u64, name: &str) -> Mapping {
        Mapping {
            start,
            end,
            read: true,
            write: false,
            exec: true,
            shared: false,
            offset: 0,
            device: (0, 0),
            inode: 0,
            name: name.to_string(),
        }
    }

    #[test]
    fn a_named_line_carries_perms_offset_device_and_inode() {
        let drawn = line(&Mapping {
            start: 0x5000_0000,
            end: 0x5000_2000,
            read: true,
            write: false,
            exec: true,
            shared: false,
            offset: 0x1000,
            device: (0xfd, 0x01),
            inode: 42,
            name: "libroblox.so".to_string(),
        });
        assert!(drawn.starts_with("50000000-50002000 r-xp 00001000 fd:01 42"));
        assert!(drawn.trim_end().ends_with(" libroblox.so"));
        assert!(drawn.ends_with('\n'));
    }

    #[test]
    fn an_anonymous_line_has_no_trailing_name() {
        let drawn = line(&Mapping {
            name: String::new(),
            ..mapping(0x1000, 0x2000, "")
        });
        assert_eq!(drawn, "1000-2000 r-xp 00000000 00:00 0\n");
    }

    #[test]
    fn a_region_three_ways_split_by_a_named_hole() {
        assert_eq!(subtract(0, 100, 40, 60), vec![(0, 40), (60, 100)]);
        assert_eq!(subtract(0, 100, 0, 40), vec![(40, 100)]);
        assert_eq!(subtract(0, 100, 60, 100), vec![(0, 60)]);
        assert_eq!(subtract(0, 100, 100, 200), vec![(0, 100)]);
        assert_eq!(subtract(0, 100, 0, 100), Vec::<(u64, u64)>::new());
    }

    #[test]
    fn guest_segments_replace_the_anonymous_region_they_sit_in() {
        let os = vec![mapping(0x1000, 0x5000, "")];
        let guest = vec![mapping(0x2000, 0x3000, "libroblox.so")];
        let merged = merge(os, guest);
        let names: Vec<_> = merged
            .iter()
            .map(|mapping| (mapping.start, mapping.end, mapping.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                (0x1000, 0x2000, ""),
                (0x2000, 0x3000, "libroblox.so"),
                (0x3000, 0x5000, ""),
            ]
        );
    }

    #[test]
    fn one_file_keeps_one_inode() {
        assert_eq!(inode("libroblox.so"), inode("libroblox.so"));
        assert_ne!(inode("libroblox.so"), inode("libc.so"));
        assert_ne!(inode("libroblox.so"), 0);
    }
}
