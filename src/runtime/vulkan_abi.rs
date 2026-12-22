// SPDX-License-Identifier: Apache-2.0

//! Lets Roblox call Vulkan functions of Windows' convention.
//!
//! Roblox passes arguments as on Linux; the driver and Tophat's adapters expect
//! them as on Windows. Each function gets a small entry of its own that moves
//! them over. Vulkan passes only integers and pointers, except for a few
//! functions whose arguments after the first are all `float`.

use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::{Mutex, PoisonError};

use super::winlibc;

const ENTRY: usize = 32;
const BLOCK: usize = 65_536;

const FLOAT_FUNCTIONS: [&[u8]; 4] = [
    b"vkCmdSetLineWidth",
    b"vkCmdSetDepthBias",
    b"vkCmdSetDepthBounds",
    b"vkCmdSetExtraPrimitiveOverestimationSizeEXT",
];

/// `rax` holds the function. Always moves 12 arguments, the most there are;
/// reading a few that were not passed is harmless.
#[unsafe(naked)]
unsafe extern "sysv64" fn call_with_integers() {
    std::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 96",
        "mov [rsp + 32], r8",
        "mov [rsp + 40], r9",
        "mov r10, [rbp + 16]",
        "mov [rsp + 48], r10",
        "mov r10, [rbp + 24]",
        "mov [rsp + 56], r10",
        "mov r10, [rbp + 32]",
        "mov [rsp + 64], r10",
        "mov r10, [rbp + 40]",
        "mov [rsp + 72], r10",
        "mov r10, [rbp + 48]",
        "mov [rsp + 80], r10",
        "mov r10, [rbp + 56]",
        "mov [rsp + 88], r10",
        "mov r8, rdx",
        "mov r9, rcx",
        "mov rcx, rdi",
        "mov rdx, rsi",
        "call rax",
        "leave",
        "ret",
    )
}

/// The same for functions whose arguments after the first are `float`.
#[unsafe(naked)]
unsafe extern "sysv64" fn call_with_floats() {
    std::arch::naked_asm!(
        "sub rsp, 40",
        "mov rcx, rdi",
        "movaps xmm3, xmm2",
        "movaps xmm2, xmm1",
        "movaps xmm1, xmm0",
        "call rax",
        "add rsp, 40",
        "ret",
    )
}

struct Entries {
    known: HashMap<usize, usize>,
    /// Free room for new entries.
    next: usize,
    end: usize,
}

static ENTRIES: Mutex<Option<Entries>> = Mutex::new(None);

/// The address Roblox calls `function` through.
pub fn for_guest(name: &CStr, function: usize) -> usize {
    let mut entries = ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = entries.get_or_insert_with(|| Entries {
        known: HashMap::new(),
        next: 0,
        end: 0,
    });
    if let Some(entry) = entries.known.get(&function) {
        return *entry;
    }
    let takes_floats = FLOAT_FUNCTIONS.contains(&name.to_bytes());
    let bridge = if takes_floats {
        call_with_floats
    } else {
        call_with_integers
    } as *const () as usize;
    // mov rax, function; mov r10, bridge; jmp r10
    let mut code = [0xcc_u8; ENTRY];
    code[..2].copy_from_slice(&[0x48, 0xb8]);
    code[2..10].copy_from_slice(&function.to_le_bytes());
    code[10..12].copy_from_slice(&[0x49, 0xba]);
    code[12..20].copy_from_slice(&bridge.to_le_bytes());
    code[20..23].copy_from_slice(&[0x41, 0xff, 0xe2]);
    if entries.next + ENTRY > entries.end {
        entries.next = unsafe { winlibc::reserve_code(BLOCK) };
        if entries.next == 0 {
            crate::logger::error("There is no memory for Vulkan's entries");
            return 0;
        }
        entries.end = entries.next + BLOCK;
    }
    let entry = entries.next;
    unsafe { winlibc::write_code(entry, &code) };
    entries.next += ENTRY;
    entries.known.insert(function, entry);
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    unsafe extern "system" fn digits(
        a: u64,
        b: u32,
        c: u64,
        d: u32,
        e: u64,
        f: u32,
        g: u64,
        h: u32,
        i: u64,
        j: u32,
        k: u64,
        l: u32,
    ) -> u64 {
        let rest = [
            b.into(),
            c,
            d.into(),
            e,
            f.into(),
            g,
            h.into(),
            i,
            j.into(),
            k,
            l.into(),
        ];
        rest.iter().fold(a, |sum, digit: &u64| sum * 13 + digit)
    }
    unsafe extern "system" fn weigh(a: u64, b: f32, c: f32, d: f32) -> u64 {
        a + (b * 100.0 + c * 10.0 + d) as u64
    }

    #[test]
    fn arguments_arrive_in_order() {
        type Digits = unsafe extern "sysv64" fn(
            u64,
            u32,
            u64,
            u32,
            u64,
            u32,
            u64,
            u32,
            u64,
            u32,
            u64,
            u32,
        ) -> u64;
        type Weigh = unsafe extern "sysv64" fn(u64, f32, f32, f32) -> u64;
        unsafe {
            let entry = for_guest(c"vkCmdWaitEvents", digits as *const () as usize);
            assert_eq!(
                entry,
                for_guest(c"vkCmdWaitEvents", digits as *const () as usize)
            );
            let call: Digits = std::mem::transmute(entry);
            let expected = digits(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12);
            assert_eq!(call(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12), expected);
            let entry = for_guest(c"vkCmdSetDepthBias", weigh as *const () as usize);
            let call: Weigh = std::mem::transmute(entry);
            assert_eq!(call(1000, 1.0, 2.0, 3.0), 1123);
            assert_eq!(
                std::mem::transmute::<usize, Digits>(for_guest(c"x", digits as *const () as usize))(
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12
                ),
                expected
            );
        }
    }
}
