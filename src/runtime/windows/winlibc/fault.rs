// SPDX-License-Identifier: Apache-2.0

//! The few instructions in Android code that mean something else on Windows.
//!
//! * `%fs` belongs to the program on Linux and to nobody on Windows, which
//!   clears it between time slices. Compilers read two values there: the stack
//!   protector at `%fs:0x28` and the thread's own address at `%fs:0`. Windows
//!   keeps such a block at `%gs`, with a slot for programs at `0x28` and its own
//!   address at `0x30`, so those reads are pointed there.
//! * `syscall` would reach Windows' kernel with a number of Linux's. It becomes
//!   an instruction that faults, and [`syscall`] answers. What Windows cannot
//!   do fails with `ENOSYS`; in particular there is no `/proc` to look into.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Once, PoisonError, RwLock};

use iced_x86::{Code, Decoder, DecoderOptions, Register};
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_STACK_OVERFLOW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, SetUnhandledExceptionFilter, EXCEPTION_POINTERS, EXCEPTION_RECORD,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};

use super::*;
use crate::runtime::guest_images::{self, MappedSegment};

/// Loaded guest code, by its first address: size, and where it was `syscall`.
static CODE: RwLock<BTreeMap<usize, (usize, Vec<usize>)>> = RwLock::new(BTreeMap::new());

#[derive(Debug, Default, PartialEq)]
pub struct GuestCode {
    pub thread_reads: usize,
    pub system_calls: usize,
    /// Uses of `%fs` that have no counterpart.
    pub unknown: usize,
}

/// Starts of functions from the unwind table, which is sorted.
fn function_starts(header: &[u8], address: usize) -> Vec<usize> {
    let number = |at: usize| {
        header
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(i32::from_le_bytes)
    };
    // Version 1 with a 32-bit count and offsets from the header itself.
    if header.first() != Some(&1) || header.get(2..4) != Some(&[0x03, 0x3b]) {
        return Vec::new();
    }
    let count = number(8).unwrap_or(0) as usize;
    (0..count)
        .map_while(|index| number(12 + index * 8))
        .map(|offset| address.wrapping_add_signed(offset as isize))
        .collect()
}

/// Places whose bytes look like an instruction to change. Compares 16 at a time,
/// because every start waits for this.
fn suspects(code: &[u8]) -> Vec<usize> {
    use std::arch::x86_64::*;
    let mut found = Vec::new();
    let mut at = 0;
    while at + 20 <= code.len() {
        let mut places = unsafe {
            let byte = |offset: usize, value: i8| {
                let bytes = _mm_loadu_si128(code.as_ptr().add(at + offset).cast());
                _mm_cmpeq_epi8(bytes, _mm_set1_epi8(value))
            };
            let call = _mm_and_si128(byte(0, 0x0f), byte(1, 0x05));
            let read = _mm_and_si128(byte(0, 0x64), byte(4, 0x25));
            _mm_movemask_epi8(_mm_or_si128(call, read))
        };
        while places != 0 {
            found.push(at + places.trailing_zeros() as usize);
            places &= places - 1;
        }
        at += 16;
    }
    found.extend(at..code.len());
    found
}

/// How far a function was decoded already.
#[derive(Default)]
struct Decoded {
    function: usize,
    next: usize,
}

/// Whether an instruction really starts at `at`, or its bytes only look so.
/// Places have to come in order, so that nothing is decoded twice.
fn instruction_at(
    code: &[u8],
    base: usize,
    starts: &[usize],
    decoded: &mut Decoded,
    at: usize,
) -> Option<iced_x86::Instruction> {
    let start = match starts.partition_point(|start| *start <= base + at) {
        0 if starts.is_empty() => base,
        // Constants come before the first function.
        0 => return None,
        next => starts[next - 1].max(base),
    };
    if decoded.function != start {
        *decoded = Decoded {
            function: start,
            next: start,
        };
    }
    let mut decoder = Decoder::with_ip(
        64,
        &code[decoded.next - base..],
        decoded.next as u64,
        DecoderOptions::NONE,
    );
    while decoder.ip() < (base + at) as u64 && decoder.can_decode() {
        let _ = decoder.decode();
    }
    decoded.next = decoder.ip() as usize;
    (decoded.next == base + at).then(|| decoder.decode())
}

/// Changes code that is loaded at `base` and not executable yet. `unwind` is
/// its `PT_GNU_EH_FRAME` segment and that segment's address.
pub fn adapt_guest_code(code: &mut [u8], base: usize, unwind: (&[u8], usize)) -> GuestCode {
    let starts = function_starts(unwind.0, unwind.1);
    let mut result = GuestCode::default();
    let mut calls = Vec::new();
    let mut decoded = Decoded::default();
    for at in suspects(code) {
        match code[at..] {
            [0x0f, 0x05, ..] => {
                let found = instruction_at(code, base, &starts, &mut decoded, at);
                if found.is_some_and(|found| found.code() == Code::Syscall) {
                    calls.push(at);
                }
            }
            // `%fs:` before an instruction with a fixed 32-bit address.
            [0x64, 0x48 | 0x4c, _, form, 0x25, low, 0, 0, 0, ..] if form & 0xc7 == 0x04 => {
                let found = instruction_at(code, base, &starts, &mut decoded, at);
                if found.is_none_or(|found| found.memory_segment() != Register::FS) {
                    continue;
                }
                match low {
                    0x28 => code[at] = 0x65,
                    0 => (code[at], code[at + 5]) = (0x65, 0x30),
                    _ => {
                        result.unknown += 1;
                        continue;
                    }
                }
                result.thread_reads += 1;
            }
            _ => {}
        }
    }
    for at in &calls {
        code[*at..*at + 2].copy_from_slice(&[0x0f, 0x0b]);
    }
    result.system_calls = calls.len();
    let calls = calls.into_iter().map(|at| base + at).collect();
    CODE.write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(base, (code.len(), calls));
    result
}

unsafe extern "system" fn handle(pointers: *mut EXCEPTION_POINTERS) -> i32 {
    const RESUME: i32 = -1;
    const PASS_ON: i32 = 0;
    let (record, context) = (
        &*(*pointers).ExceptionRecord,
        &mut *(*pointers).ContextRecord,
    );
    let address = context.Rip as usize;
    let place = {
        let code = CODE.read().unwrap_or_else(PoisonError::into_inner);
        code.range(..=address)
            .next_back()
            .filter(|(base, (size, _))| address - **base < *size)
            .map(|(base, (_, calls))| (address - base, calls.binary_search(&address).is_ok()))
    };
    let Some((offset, is_call)) = place else {
        if is_crash(record.ExceptionCode) {
            note_outside(record);
        }
        return PASS_ON;
    };
    if is_call && record.ExceptionCode == EXCEPTION_ILLEGAL_INSTRUCTION {
        let errno = __errno_location();
        let saved = *errno;
        let result = syscall(
            context.Rax as c_long,
            context.Rdi as usize,
            context.Rsi as usize,
            context.Rdx as usize,
            context.R10 as usize,
            context.R8 as usize,
            context.R9 as usize,
        );
        // The kernel itself returns the error instead of setting `errno`.
        context.Rax = if result == -1 {
            -i64::from(*errno)
        } else {
            result
        } as u64;
        *errno = saved;
        context.Rip += 2;
        (context.Rcx, context.R11) = (context.Rip, context.EFlags.into());
        return RESUME;
    }
    // Roblox ends itself with a breakpoint when a check of its own fails.
    if is_crash(record.ExceptionCode) || record.ExceptionCode == EXCEPTION_BREAKPOINT {
        static REPORT: Once = Once::new();
        REPORT.call_once(|| {
            let place = guest_place(address).unwrap_or_else(|| format!("guest code+{offset:#x}"));
            crate::logger::error(&format!(
                "Roblox crashed: {:#x} at {place}{}, thread {:?}",
                record.ExceptionCode,
                access(record),
                thread_name(gettid()),
            ));
            crate::logger::error(&format!("Roblox's last words: {}", process::last_words()));
            crate::logger::info(&process::memory_report());
            quit_after_crash();
        });
    }
    PASS_ON
}

/// The file and offset of code that belongs to a program or library.
unsafe fn place_in_module(address: usize) -> String {
    let mut module = std::ptr::null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if GetModuleHandleExW(flags, address as *const u16, &mut module) == 0 {
        return format!("{address:#x}");
    }
    let mut name = [0_u16; 512];
    let length = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32);
    let name = String::from_utf16_lossy(&name[..length as usize]);
    // Only the file's name: the folders may name the user.
    let file = name.rsplit('\\').next().unwrap_or_default();
    format!("{file}+{:#x}", address - module as usize)
}

fn is_crash(code: i32) -> bool {
    matches!(
        code,
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_STACK_OVERFLOW
    )
}

unsafe fn describe(record: &EXCEPTION_RECORD) -> String {
    format!(
        "{:#x} at {}{}, thread {:?}",
        record.ExceptionCode,
        place_in_module(record.ExceptionAddress as usize),
        access(record),
        thread_name(gettid()),
    )
}

/// What an access violation was doing, and where. Other faults have no address.
fn access(record: &EXCEPTION_RECORD) -> String {
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION {
        return String::new();
    }
    let action = match record.ExceptionInformation[0] {
        0 => "reading",
        1 => "writing",
        8 => "executing",
        _ => "touching",
    };
    format!(", {action} address {:#x}", record.ExceptionInformation[1])
}

/// Where `address` lies in a loaded guest library: its name and the distance
/// from the library's first byte, which is what `addr2line` takes.
fn place_in_images(segments: &[MappedSegment], address: u64) -> Option<String> {
    let hit = segments
        .iter()
        .find(|segment| (segment.start..segment.end).contains(&address))?;
    let start = segments
        .iter()
        .filter(|segment| segment.name == hit.name)
        .map(|segment| segment.start)
        .min()?;
    let file = hit.name.rsplit(['/', '\\']).next().unwrap_or(&hit.name);
    Some(format!("{file}+{:#x}", address - start))
}

fn guest_place(address: usize) -> Option<String> {
    place_in_images(&guest_images::mapped_segments(), address as u64)
}

/// Drivers handle some faults of their own, so this may be harmless. Windows
/// cannot look through Roblox's functions for a handler, so if it is not, it may
/// end the process without calling `report_crash`.
unsafe fn note_outside(record: &EXCEPTION_RECORD) {
    static NOTED: AtomicU32 = AtomicU32::new(0);
    const ENOUGH: u32 = 4;
    if NOTED.fetch_add(1, Ordering::Relaxed) < ENOUGH {
        crate::logger::info(&format!(
            "A fault outside of Roblox, harmless unless the log ends here: {}",
            describe(record)
        ));
    }
}

/// Runs when nothing handled an exception outside of Roblox's code, such as in
/// the graphics driver, which would otherwise end Tophat without a word.
unsafe extern "system" fn report_crash(pointers: *const EXCEPTION_POINTERS) -> i32 {
    static REPORT: Once = Once::new();
    REPORT.call_once(|| {
        let record = &*(*pointers).ExceptionRecord;
        crate::logger::error(&format!("Crashed outside of Roblox: {}", describe(record)));
        crate::logger::info(&process::memory_report());
        quit_after_crash();
    });
    0
}

fn quit_after_crash() {
    process::quit(139);
}

pub fn install_fault_handler() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(handle));
        SetUnhandledExceptionFilter(Some(report_crash));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start: u64, end: u64, name: &str) -> MappedSegment {
        MappedSegment {
            start,
            end,
            read: true,
            write: false,
            exec: true,
            offset: 0,
            name: name.to_string(),
        }
    }

    #[test]
    fn a_crash_is_named_by_library_and_distance_from_its_start() {
        let segments = [
            segment(0x7000_2000, 0x7000_5000, "libroblox.so"),
            segment(0x7000_0000, 0x7000_2000, "libroblox.so"),
            segment(0x6000_0000, 0x6000_1000, "libc++_shared.so"),
        ];
        let place = |address| place_in_images(&segments, address);
        assert_eq!(place(0x7000_2010).as_deref(), Some("libroblox.so+0x2010"));
        assert_eq!(place(0x7000_0000).as_deref(), Some("libroblox.so+0x0"));
        assert_eq!(
            place(0x6000_0fff).as_deref(),
            Some("libc++_shared.so+0xfff")
        );
        // The end is outside, and so is a gap between libraries.
        assert_eq!(place(0x7000_5000), None);
        assert_eq!(place(0x6800_0000), None);
        let path = [segment(0x1000, 0x2000, r"C:\Users\someone\libroblox.so")];
        assert_eq!(
            place_in_images(&path, 0x1004).as_deref(),
            Some("libroblox.so+0x4")
        );
    }

    #[test]
    fn only_an_access_violation_has_an_address() {
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
        record.ExceptionInformation[1] = 0x10;
        assert_eq!(access(&record), ", reading address 0x10");
        record.ExceptionInformation[0] = 1;
        assert_eq!(access(&record), ", writing address 0x10");
        record.ExceptionInformation[0] = 8;
        assert_eq!(access(&record), ", executing address 0x10");
        record.ExceptionCode = EXCEPTION_BREAKPOINT;
        assert_eq!(access(&record), "");
    }

    #[test]
    fn every_suspect_is_found_wherever_it_lies() {
        let mut code = [0x90_u8; 53];
        for at in 0..52 {
            code[at..at + 2].copy_from_slice(&[0x0f, 0x05]);
            assert!(suspects(&code).contains(&at), "a call at {at}");
            code[at..at + 2].fill(0x90);
        }
        for at in 0..44 {
            (code[at], code[at + 4]) = (0x64, 0x25);
            assert!(suspects(&code).contains(&at), "a read at {at}");
            (code[at], code[at + 4]) = (0x90, 0x90);
        }
        assert!(suspects(&code).len() < 20 && suspects(&[]).is_empty());
    }

    #[test]
    fn a_place_inside_an_instruction_is_none_and_later_ones_still_count() {
        // mov eax, 0x50f; syscall; mov eax, 0x50f; syscall
        let code = [
            0xb8, 0x0f, 0x05, 0, 0, 0x0f, 0x05, 0xb8, 0x0f, 0x05, 0, 0, 0x0f, 0x05,
        ];
        for starts in [vec![], vec![0x1000], vec![0x1000, 0x1007]] {
            let mut decoded = Decoded::default();
            let found = [1, 5, 8, 12].map(|at| {
                let found = instruction_at(&code, 0x1000, &starts, &mut decoded, at);
                found.is_some_and(|found| found.code() == Code::Syscall)
            });
            assert_eq!(found, [false, true, false, true], "{starts:x?}");
        }
    }

    #[test]
    fn thread_reads_and_system_calls_work_on_windows() {
        #[rustfmt::skip]
        let bytes = [
            0x64, 0x48, 0x8b, 0x04, 0x25, 0x28, 0, 0, 0,    // mov rax, fs:[0x28]
            0x64, 0x48, 0x33, 0x04, 0x25, 0x28, 0, 0, 0,    // xor rax, fs:[0x28]
            0x64, 0x4c, 0x8b, 0x04, 0x25, 0, 0, 0, 0,       // mov r8, fs:[0]
            0x64, 0x48, 0x3b, 0x04, 0x25, 0x10, 0, 0, 0,    // cmp rax, fs:[0x10]
            0xb8, 0x0f, 0x05, 0, 0,                         // mov eax, 0x50f: no call
            0xb8, 0x27, 0, 0, 0,                            // mov eax, 39
            0x0f, 0x05,                                     // syscall
            0xc3,
        ];
        unsafe {
            let rw = PROT_READ | PROT_WRITE;
            let base = mmap(
                std::ptr::null_mut(),
                4096,
                rw,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            );
            let code = std::slice::from_raw_parts_mut(base.cast::<u8>(), bytes.len());
            code.copy_from_slice(&bytes);
            let result = adapt_guest_code(code, base as usize, (&[], 0));
            assert_eq!(
                result,
                GuestCode {
                    thread_reads: 3,
                    system_calls: 1,
                    unknown: 1
                }
            );
            assert_eq!(
                (code[0], code[5], code[18], code[23]),
                (0x65, 0x28, 0x65, 0x30)
            );
            install_fault_handler();
            let place = place_in_module(install_fault_handler as *const () as usize);
            assert!(place.contains(".exe+0x"), "{place}");
            // Leave out the read that has no counterpart.
            code[27..36].fill(0x90);
            mprotect(base, 4096, PROT_READ | PROT_EXEC);
            let run: unsafe extern "sysv64" fn() -> i64 = std::mem::transmute(base);
            assert_eq!(run(), i64::from(getpid()));
            CODE.write().unwrap().remove(&(base as usize));
            munmap(base, 4096);
        }
    }
}
