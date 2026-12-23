// SPDX-License-Identifier: Apache-2.0

//! `mmap` and its relatives on Windows' address-space functions.
//!
//! Windows only releases what it reserved as a whole, so parts that are
//! unmapped lose their memory at once and their addresses with the last part.
//! Everything writable is committed at once: committing on first use would need
//! an exception, and Windows puts those on the stack below the stack pointer,
//! where Roblox's functions keep values.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::*;

use super::files::find;
use super::*;

pub const PROT_READ: c_int = 1;
pub const PROT_WRITE: c_int = 2;
pub const PROT_EXEC: c_int = 4;
const MAP_SHARED: c_int = 1;
pub const MAP_PRIVATE: c_int = 2;
pub const MAP_FIXED: c_int = 0x10;
pub const MAP_ANONYMOUS: c_int = 0x20;
pub const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;
const MADV_DONTNEED: c_int = 4;
const MREMAP_MAYMOVE: c_int = 1;

pub(super) const PAGE: usize = 4096;
/// Up to here `madvise` only empties memory instead of giving it back.
/// Roblox mostly passes 16 pages.
const SMALL: usize = 16 * PAGE;

/// Number, microseconds and longest call of each function below.
static CALLS: [[AtomicU64; 3]; 4] = [const { [const { AtomicU64::new(0) }; 3] }; 4];
const NAMES: [&str; 4] = ["mmap", "munmap", "mprotect", "madvise"];

/// Times one of the functions below until it is dropped.
struct Timed(usize, Instant);

impl Timed {
    fn start(function: usize) -> Timed {
        Timed(function, Instant::now())
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        let micros = self.1.elapsed().as_micros() as u64;
        let [calls, total, longest] = &CALLS[self.0];
        calls.fetch_add(1, Ordering::Relaxed);
        total.fetch_add(micros, Ordering::Relaxed);
        longest.fetch_max(micros, Ordering::Relaxed);
    }
}

/// How long Windows took to give, change and take back memory.
pub fn memory_calls() -> String {
    let parts = NAMES.iter().zip(&CALLS).map(|(name, counts)| {
        let [calls, total, longest] = [0, 1, 2].map(|at| counts[at].load(Ordering::Relaxed));
        format!(
            "{calls} {name} in {:.1} s, at most {:.1} ms",
            total as f64 / 1e6,
            longest as f64 / 1e3
        )
    });
    format!("Memory calls: {}", parts.collect::<Vec<_>>().join("; "))
}
const GRANULARITY: u64 = 65_536;

struct Region {
    size: usize,
    /// First and last address of the parts that were unmapped already, which
    /// neither touch nor overlap.
    holes: Vec<(usize, usize)>,
    is_view: bool,
}

impl Region {
    /// Leaves out a part. Returns whether nothing is left.
    fn unmap(&mut self, mut from: usize, mut to: usize) -> bool {
        self.holes.retain(|(start, end)| {
            let is_apart = *end < from || *start > to;
            if !is_apart {
                (from, to) = (from.min(*start), to.max(*end));
            }
            is_apart
        });
        self.holes.push((from, to));
        to - from >= self.size
    }

    /// Takes a part back into use.
    fn map(&mut self, from: usize, to: usize) {
        let holes = std::mem::take(&mut self.holes);
        let rest = holes
            .into_iter()
            .flat_map(|(start, end)| [(start, end.min(from)), (start.max(to), end)]);
        self.holes = rest.filter(|(start, end)| start < end).collect();
    }
}

fn regions() -> MutexGuard<'static, BTreeMap<usize, Region>> {
    static REGIONS: Mutex<BTreeMap<usize, Region>> = Mutex::new(BTreeMap::new());
    REGIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn protection(guest: c_int) -> PAGE_PROTECTION_FLAGS {
    match guest & 7 {
        0 => PAGE_NOACCESS,
        PROT_READ => PAGE_READONLY,
        PROT_EXEC => PAGE_EXECUTE,
        5 => PAGE_EXECUTE_READ,
        PROT_WRITE | 3 => PAGE_READWRITE,
        _ => PAGE_EXECUTE_READWRITE,
    }
}

fn round_up(size: usize) -> usize {
    size.div_ceil(PAGE) * PAGE
}

fn failed(error: i32) -> *mut c_void {
    let _: i32 = fail(error);
    MAP_FAILED
}

fn add_region(base: *mut c_void, size: usize, is_view: bool) -> *mut c_void {
    regions().insert(
        base as usize,
        Region {
            size,
            holes: Vec::new(),
            is_view,
        },
    );
    base
}

/// Regions that overlap the range, the last one first.
fn touched(
    regions: &mut BTreeMap<usize, Region>,
    start: usize,
    end: usize,
) -> impl Iterator<Item = (usize, &mut Region)> {
    regions
        .range_mut(..end)
        .rev()
        .take_while(move |(base, region)| **base + region.size > start)
        .map(|(base, region)| (*base, region))
}

/// Says once why Roblox will soon stop working.
fn out_of_memory(size: usize) {
    static REPORT: std::sync::Once = std::sync::Once::new();
    REPORT.call_once(|| {
        crate::logger::error(&format!(
            "Windows has no {} MB more for Roblox. {}",
            size.div_ceil(1 << 20),
            process::memory_report()
        ));
    });
}

unsafe fn map_anonymous(size: usize, guest: c_int) -> *mut c_void {
    let kind = if guest & 7 == 0 {
        MEM_RESERVE
    } else {
        MEM_RESERVE | MEM_COMMIT
    };
    let base = VirtualAlloc(null(), size, kind, protection(guest));
    if base.is_null() {
        out_of_memory(size);
        return failed(ENOMEM);
    }
    add_region(base, size, false)
}

/// Maps the file itself; `None` where Windows cannot.
unsafe fn map_view(
    file: &std::fs::File,
    size: usize,
    guest: c_int,
    is_shared: bool,
    offset: u64,
) -> Option<*mut c_void> {
    if !offset.is_multiple_of(GRANULARITY) || guest & PROT_EXEC != 0 {
        return None;
    }
    let writes = guest & PROT_WRITE != 0;
    let (page, access) = match (writes, is_shared) {
        (true, true) => (PAGE_READWRITE, FILE_MAP_READ | FILE_MAP_WRITE),
        (true, false) => (PAGE_WRITECOPY, FILE_MAP_COPY),
        (false, _) => (PAGE_READONLY, FILE_MAP_READ),
    };
    let left = file.metadata().ok()?.len().saturating_sub(offset);
    if (left as usize) < size && !(writes && is_shared) && round_up(left as usize) < round_up(size)
    {
        return None;
    }
    let view_size = if (left as usize) < size && !(writes && is_shared) {
        left as usize
    } else {
        size
    };
    let end = offset + view_size as u64;
    let mapping = CreateFileMappingW(
        file.as_raw_handle(),
        null(),
        page,
        (end >> 32) as u32,
        end as u32,
        null(),
    );
    if mapping.is_null() {
        return None;
    }
    let view = MapViewOfFile(
        mapping,
        access,
        (offset >> 32) as u32,
        offset as u32,
        view_size,
    );
    CloseHandle(mapping);
    (!view.Value.is_null()).then(|| add_region(view.Value, round_up(size), true))
}

unsafe fn fill(
    target: *mut c_void,
    file: &std::fs::File,
    size: usize,
    mut offset: u64,
) -> std::io::Result<()> {
    let mut rest = std::slice::from_raw_parts_mut(target.cast::<u8>(), size);
    while !rest.is_empty() {
        let read = file.seek_read(rest, offset);
        let read = match read {
            Err(error) if error.raw_os_error() == Some(38) => 0,
            other => other?,
        };
        if read == 0 {
            break;
        }
        offset += read as u64;
        rest = &mut rest[read..];
    }
    Ok(())
}

/// Replaces what is at a fixed address.
unsafe fn map_fixed(address: *mut c_void, size: usize, guest: c_int) -> bool {
    let mut at = address;
    let end = address.wrapping_byte_add(size);
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(at, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
            return false;
        }
        let part = (info.BaseAddress as usize + info.RegionSize).min(end as usize) - at as usize;
        if info.State == MEM_FREE {
            let base = VirtualAlloc(at, part, MEM_RESERVE, PAGE_NOACCESS);
            if base != at {
                if !base.is_null() {
                    VirtualFree(base, 0, MEM_RELEASE);
                }
                return false;
            }
            add_region(base, part, false);
        } else if info.State == MEM_COMMIT && VirtualFree(at, part, MEM_DECOMMIT) == 0 {
            return false;
        }
        if guest & 7 != 0 && VirtualAlloc(at, part, MEM_COMMIT, protection(guest)).is_null() {
            return false;
        }
        at = at.wrapping_byte_add(part);
    }
    let (start, end) = (address as usize, end as usize);
    for (_, region) in touched(&mut regions(), start, end) {
        region.map(start, end);
    }
    true
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn mmap(
    address: *mut c_void,
    size: usize,
    guest: c_int,
    flags: c_int,
    fd: c_int,
    offset: off_t,
) -> *mut c_void {
    let _timed = Timed::start(0);
    let is_shared = flags & 3 == MAP_SHARED;
    if size == 0 || !(offset as usize).is_multiple_of(PAGE) {
        return failed(EINVAL);
    }
    let length = round_up(size);
    let entry = if flags & MAP_ANONYMOUS == 0 {
        let Some(entry) = find(fd) else {
            return failed(EBADF);
        };
        Some(entry)
    } else {
        None
    };
    let file = match entry.as_ref().map(|entry| entry.file()) {
        Some(None) => return failed(ENODEV),
        Some(file) => file,
        None => None,
    };
    let is_fixed = flags & MAP_FIXED != 0;
    if let (Some(file), false) = (file, is_fixed) {
        if let Some(view) = map_view(file, size, guest, is_shared, offset as u64) {
            return view;
        }
        // A copy would never reach the file.
        if is_shared && guest & PROT_WRITE != 0 {
            return failed(ENODEV);
        }
    }
    let first = if file.is_some() {
        PROT_READ | PROT_WRITE
    } else {
        guest
    };
    let base = if is_fixed {
        if !(address as usize).is_multiple_of(PAGE) || !map_fixed(address, length, first) {
            return failed(ENOMEM);
        }
        address
    } else {
        map_anonymous(length, first)
    };
    if let (Some(file), false) = (file, base == MAP_FAILED) {
        if let Err(error) = fill(base, file, size, offset as u64) {
            munmap(base, length);
            return failed(error_number(&error));
        }
        mprotect(base, length, guest);
    }
    base
}
const ENODEV: i32 = 19;

pub unsafe extern "sysv64" fn munmap(address: *mut c_void, size: usize) -> c_int {
    let _timed = Timed::start(1);
    let (start, end) = (
        address as usize,
        (address as usize).saturating_add(round_up(size)),
    );
    if size == 0 || !start.is_multiple_of(PAGE) {
        return fail(EINVAL);
    }
    let mut regions = regions();
    let mut emptied = Vec::new();
    for (base, region) in touched(&mut regions, start, end) {
        let (from, to) = (start.max(base), end.min(base + region.size));
        if region.unmap(from, to) {
            emptied.push(base);
        } else if !region.is_view {
            VirtualFree(from as _, to - from, MEM_DECOMMIT);
        }
    }
    let released: Vec<_> = emptied
        .into_iter()
        .filter_map(|base| Some((base, regions.remove(&base)?.is_view)))
        .collect();
    // Releasing takes up to 90 ms, and every other thread needs the list.
    // Windows reuses the addresses only afterwards.
    drop(regions);
    for (base, is_view) in released {
        if is_view {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base as _ });
        } else {
            VirtualFree(base as _, 0, MEM_RELEASE);
        }
    }
    0
}

pub unsafe extern "sysv64" fn mprotect(address: *mut c_void, size: usize, guest: c_int) -> c_int {
    let _timed = Timed::start(2);
    let end = (address as usize).saturating_add(round_up(size));
    let mut at = address as usize;
    if !at.is_multiple_of(PAGE) {
        return fail(EINVAL);
    }
    // Nearly always one of these does it. `VirtualQuery` walks through all
    // equal pages around, which takes up to a millisecond in a large area.
    let mut old = 0;
    if VirtualProtect(address, end - at, protection(guest), &mut old) != 0
        || guest & 7 != 0
            && !VirtualAlloc(address, end - at, MEM_COMMIT, protection(guest)).is_null()
    {
        return 0;
    }
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(at as _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 {
            return fail(ENOMEM);
        }
        let part = (info.BaseAddress as usize + info.RegionSize).min(end) - at;
        let mut old = 0;
        let worked = match info.State {
            MEM_FREE => return fail(ENOMEM),
            MEM_RESERVE if guest & 7 == 0 => true,
            MEM_RESERVE => {
                let base = VirtualAlloc(at as _, part, MEM_COMMIT, protection(guest));
                if base.is_null() {
                    out_of_memory(part);
                }
                !base.is_null()
            }
            _ => {
                let mut wanted = protection(guest);
                if info.Type == MEM_MAPPED
                    && info.AllocationProtect == PAGE_WRITECOPY
                    && wanted == PAGE_READWRITE
                {
                    wanted = PAGE_WRITECOPY;
                }
                VirtualProtect(at as _, part, wanted, &mut old) != 0
            }
        };
        if !worked {
            return fail(last_error());
        }
        at += part;
    }
    0
}

pub(super) unsafe extern "sysv64" fn madvise(
    address: *mut c_void,
    size: usize,
    advice: c_int,
) -> c_int {
    let _timed = Timed::start(3);
    // Everything but this is only a hint. This promises zeros afterwards.
    if advice != MADV_DONTNEED {
        return 0;
    }
    let end = (address as usize).saturating_add(round_up(size));
    let mut at = address as usize;
    if !at.is_multiple_of(PAGE) {
        return fail(EINVAL);
    }
    // Tells the protection without the walk that `VirtualQuery` does (see
    // `mprotect`). Roblox's allocator comes here all the time.
    let mut old = 0;
    if VirtualProtect(address, end - at, PAGE_READWRITE, &mut old) != 0 {
        let is_view = touched(&mut regions(), at, end).any(|(_, region)| region.is_view);
        if is_view || end - at <= SMALL {
            // A file: its pages keep what they have. Emptying a small part is
            // quicker than giving it back and faulting it in again.
            if !is_view {
                std::ptr::write_bytes(address.cast::<u8>(), 0, end - at);
            }
            if old != PAGE_READWRITE {
                VirtualProtect(address, end - at, old, &mut old);
            }
        } else if VirtualFree(address, end - at, MEM_DECOMMIT) == 0 {
            return fail(last_error());
        } else if VirtualAlloc(address, end - at, MEM_COMMIT, old).is_null() {
            out_of_memory(end - at);
            return fail(ENOMEM);
        }
        return 0;
    }
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(at as _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) == 0
            || info.State == MEM_FREE
        {
            return fail(ENOMEM);
        }
        let part = (info.BaseAddress as usize + info.RegionSize).min(end) - at;
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            VirtualFree(at as _, part, MEM_DECOMMIT);
            if VirtualAlloc(at as _, part, MEM_COMMIT, info.Protect).is_null() {
                return fail(ENOMEM);
            }
        }
        at += part;
    }
    0
}

pub(super) unsafe extern "sysv64" fn mremap(
    address: *mut c_void,
    old: usize,
    new: usize,
    flags: c_int,
) -> *mut c_void {
    let (old, new) = (round_up(old), round_up(new));
    if new <= old {
        if new < old {
            munmap(address.byte_add(new), old - new);
        }
        return address;
    }
    if flags & MREMAP_MAYMOVE == 0 {
        return failed(ENOMEM);
    }
    let moved = map_anonymous(new, PROT_READ | PROT_WRITE);
    if moved != MAP_FAILED {
        std::ptr::copy_nonoverlapping(address.cast::<u8>(), moved.cast::<u8>(), old);
        munmap(address, old);
    }
    moved
}

pub(super) unsafe extern "sysv64" fn msync(
    address: *mut c_void,
    size: usize,
    _flags: c_int,
) -> c_int {
    let is_view = regions()
        .range(..=address as usize)
        .next_back()
        .is_some_and(|(_, region)| region.is_view);
    if is_view && FlushViewOfFile(address, size) == 0 {
        return fail(last_error());
    }
    0
}
/// Windows allows very little of this, and it only guards speed.
pub(super) extern "sysv64" fn mlock(_address: *const c_void, _size: usize) -> c_int {
    fail(ENOMEM)
}

/// Room for code that Tophat writes itself, or 0.
///
/// # Safety
/// Only [`write_code`] may write there.
pub unsafe fn reserve_code(size: usize) -> usize {
    VirtualAlloc(null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READ) as usize
}

/// Writes to unused room without making it unexecutable, because other threads
/// may run what is next to it.
///
/// # Safety
/// The room comes from [`reserve_code`], and nothing runs it yet.
pub unsafe fn write_code(address: usize, code: &[u8]) {
    use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let process = GetCurrentProcess();
    WriteProcessMemory(
        process,
        address as _,
        code.as_ptr().cast(),
        code.len(),
        null_mut(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_can_be_cut_reset_moved_and_replaced() {
        unsafe {
            let rw = PROT_READ | PROT_WRITE;
            let private = MAP_PRIVATE | MAP_ANONYMOUS;
            let base = mmap(null_mut(), 8 * PAGE, rw, private, -1, 0);
            assert_ne!(base, MAP_FAILED);
            let byte = |page: usize| base.cast::<u8>().add(page * PAGE);
            for page in 0..8 {
                *byte(page) = 7;
            }
            // Aligned allocators cut both ends off.
            assert_eq!(munmap(base, PAGE), 0);
            assert_eq!(munmap(byte(7).cast(), PAGE), 0);
            assert_eq!(*byte(3), 7);
            assert_eq!(madvise(byte(3).cast(), PAGE, MADV_DONTNEED), 0);
            assert_eq!((*byte(3), *byte(4)), (0, 7));
            assert_eq!(
                mmap(byte(4).cast(), PAGE, rw, private | MAP_FIXED, -1, 0),
                byte(4).cast()
            );
            assert_eq!(*byte(4), 0);
            *byte(1) = 9;
            let moved = mremap(byte(1).cast(), 6 * PAGE, 12 * PAGE, MREMAP_MAYMOVE);
            assert_eq!(*moved.cast::<u8>(), 9);
            assert!(!regions().contains_key(&(base as usize)));
            assert_eq!(munmap(moved, 12 * PAGE), 0);

            let reserved = mmap(null_mut(), 4 * PAGE, 0, private, -1, 0);
            assert_eq!(mprotect(reserved.byte_add(PAGE), PAGE, rw), 0);
            *reserved.byte_add(PAGE).cast::<u8>() = 1;
            assert_eq!(munmap(reserved, 4 * PAGE), 0);
        }
    }

    #[test]
    fn unmapping_a_part_twice_keeps_the_rest() {
        unsafe {
            let rw = PROT_READ | PROT_WRITE;
            let private = MAP_PRIVATE | MAP_ANONYMOUS;
            let base = mmap(null_mut(), 4 * PAGE, rw, private, -1, 0);
            let half = base.byte_add(2 * PAGE);
            *base.cast::<u8>() = 7;
            for _ in 0..3 {
                assert_eq!(munmap(half, 2 * PAGE), 0);
                assert_eq!(*base.cast::<u8>(), 7);
            }
            assert_eq!(mmap(half, PAGE, rw, private | MAP_FIXED, -1, 0), half);
            *half.cast::<u8>() = 8;
            assert_eq!(munmap(base, 2 * PAGE), 0);
            assert_eq!(*half.cast::<u8>(), 8);
            assert_eq!(munmap(half, PAGE), 0);
            assert!(!regions().contains_key(&(base as usize)));

            let large = mmap(null_mut(), 64 * PAGE, rw, private, -1, 0);
            for size in [PAGE, 32 * PAGE] {
                std::ptr::write_bytes(large.cast::<u8>(), 5, 64 * PAGE);
                assert_eq!(madvise(large, size, MADV_DONTNEED), 0);
                let bytes = std::slice::from_raw_parts(large.cast::<u8>(), 64 * PAGE);
                assert!(bytes[..size].iter().all(|byte| *byte == 0) && bytes[size] == 5);
            }
            // A part that may only be read is emptied as well.
            std::ptr::write_bytes(large.cast::<u8>(), 5, PAGE);
            assert_eq!(mprotect(large, PAGE, PROT_READ), 0);
            assert_eq!(madvise(large, PAGE, MADV_DONTNEED), 0);
            assert_eq!(*large.cast::<u8>(), 0);
            munmap(large, 64 * PAGE);
        }
    }

    /// What Roblox's allocator does all the time: give back 16 pages, use them.
    #[test]
    #[ignore = "a benchmark"]
    fn bench_emptying_memory() {
        unsafe {
            let private = MAP_PRIVATE | MAP_ANONYMOUS;
            let base = mmap(null_mut(), 4096 * PAGE, 0, private, -1, 0);
            assert_eq!(mprotect(base, 4096 * PAGE, PROT_READ | PROT_WRITE), 0);
            for pages in [16, 64] {
                const ROUNDS: usize = 5000;
                let start = Instant::now();
                for round in 0..ROUNDS {
                    let part = base.byte_add(round * pages % 4096 * PAGE);
                    madvise(part, pages * PAGE, MADV_DONTNEED);
                    for page in 0..pages {
                        part.byte_add(page * PAGE).cast::<u8>().write_volatile(1);
                    }
                }
                let micros = start.elapsed().as_secs_f64() * 1e6 / ROUNDS as f64;
                println!("{pages} pages: {micros:.1} us");
            }
            munmap(base, 4096 * PAGE);
        }
    }

    #[test]
    fn files_map_shared_and_private() {
        let path = std::env::temp_dir().join(format!("tophat-map-{}", std::process::id()));
        std::fs::write(&path, vec![5_u8; 3 * PAGE + 10]).unwrap();
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        unsafe {
            let fd = files::adopt(file);
            let rw = PROT_READ | PROT_WRITE;
            let shared = mmap(null_mut(), 3 * PAGE + 10, rw, MAP_SHARED, fd, 0).cast::<u8>();
            let private = mmap(null_mut(), 3 * PAGE + 10, rw, MAP_PRIVATE, fd, 0).cast::<u8>();
            let tail =
                mmap(null_mut(), 10, PROT_READ, MAP_PRIVATE, fd, 3 * PAGE as i64).cast::<u8>();
            assert_eq!((*tail, *tail.add(9), *tail.add(10)), (5, 5, 0));
            *private = 1;
            assert_eq!(*shared, 5);
            *shared = 2;
            assert_eq!(msync(shared.cast(), PAGE, 4), 0);
            let mut byte = 0_u8;
            assert_eq!(files::pread(fd, (&raw mut byte).cast(), 1, 0), 1);
            assert_eq!((byte, *private), (2, 1));
            munmap(shared.cast(), 3 * PAGE + 10);
            munmap(private.cast(), 3 * PAGE + 10);
            munmap(tail.cast(), 10);
            files::close(fd);
        }
        std::fs::remove_file(path).unwrap();
    }
}
