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
use std::sync::{Once, PoisonError, RwLock};

use iced_x86::{Code, Decoder, DecoderOptions, Register};
use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_STACK_OVERFLOW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS,
};

use super::*;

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

/// Whether an instruction really starts at `at`, or its bytes only look so.
fn instruction_at(
    code: &[u8],
    base: usize,
    starts: &[usize],
    at: usize,
) -> Option<iced_x86::Instruction> {
    let start = match starts.partition_point(|start| *start <= base + at) {
        0 if starts.is_empty() => base,
        // Constants come before the first function.
        0 => return None,
        next => starts[next - 1].max(base),
    };
    let mut decoder = Decoder::with_ip(
        64,
        &code[start - base..],
        start as u64,
        DecoderOptions::NONE,
    );
    while decoder.ip() < (base + at) as u64 && decoder.can_decode() {
        let _ = decoder.decode();
    }
    (decoder.ip() == (base + at) as u64).then(|| decoder.decode())
}

/// Changes code that is loaded at `base` and not executable yet. `unwind` is
/// its `PT_GNU_EH_FRAME` segment and that segment's address.
pub fn adapt_guest_code(code: &mut [u8], base: usize, unwind: (&[u8], usize)) -> GuestCode {
    let starts = function_starts(unwind.0, unwind.1);
    let mut result = GuestCode::default();
    let mut calls = Vec::new();
    for at in 0..code.len().saturating_sub(1) {
        match code[at..] {
            [0x0f, 0x05, ..] => {
                let found = instruction_at(code, base, &starts, at);
                if found.is_some_and(|found| found.code() == Code::Syscall) {
                    calls.push(at);
                }
            }
            // `%fs:` before an instruction with a fixed 32-bit address.
            [0x64, 0x48 | 0x4c, _, form, 0x25, low, 0, 0, 0, ..] if form & 0xc7 == 0x04 => {
                let found = instruction_at(code, base, &starts, at);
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
    if matches!(
        record.ExceptionCode,
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_STACK_OVERFLOW
    ) {
        static REPORT: Once = Once::new();
        REPORT.call_once(|| {
            crate::logger::error(&format!(
                "Roblox crashed: {:#x} at {offset:#x}, address {:#x}, thread {:?}",
                record.ExceptionCode,
                record.ExceptionInformation[1],
                thread_name(gettid()),
            ));
            quit_after_crash();
        });
    }
    PASS_ON
}

fn quit_after_crash() {
    process::quit(139);
}

pub fn install_fault_handler() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(handle));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
