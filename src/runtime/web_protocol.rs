// SPDX-License-Identifier: Apache-2.0

//! Starts Roblox's WebViewProtocol and keeps it alive, ported from Nightcap's
//! web_view_protocol_contract.h.
//!
//! Roblox deletes the protocol, and with it whoever listens to web pages, once
//! no one holds it. The Android app holds it all the time. The function that
//! hands it out is not exported, so it is found through the exported one that
//! calls it first, and only used if its code is exactly as expected.

use std::ffi::c_void;

use super::guest::GuestLibrary;
use crate::elfid::ElfFile;
use crate::logger::info;

const CLASS: &str = "com/roblox/protocols/webview/WebViewProtocol";
const INITIALIZER: &str =
    "Java_com_roblox_protocols_webview_WebViewProtocol_initializeAndroidWebViewProtocol";
const SCANNED: usize = 128;

type Pattern = [Option<u8>];

macro_rules! pattern {
    (@ __) => { None };
    (@ $byte:literal) => { Some($byte) };
    ($($byte:tt)*) => { [$(pattern!(@ $byte)),*] };
}

const PROLOGUE: [Option<u8>; 4] = pattern!(0x55 0x48 0x89 0xe5);
// lea slot(%rbp),%rbx; mov %rbx,%rdi; call getter; mov (%rbx),%rbx; mov 0x18(%rbx),%rax
const CALL: [Option<u8>; 19] = pattern!(
    0x48 0x8d 0x5d __ 0x48 0x89 0xdf 0xe8 __ __ __ __ 0x48 0x8b 0x1b 0x48 0x8b 0x43 0x18
);
const DISPLACEMENT: usize = 8;
const GETTER: [Option<u8>; 44] = pattern!(
    0x55 0x48 0x89 0xe5 0x53 0x50 0x48 0x89 0xfb 0x8a 0x05 __ __ __ __ 0x84 0xc0
    0x74 0x19 0x48 0x8d 0x3d __ __ __ __ 0xe8 0x59 0x00 0x00 0x00 0x48 0x89 0x03
    0x48 0x89 0xd8 0x48 0x83 0xc4 0x08 0x5b 0x5d 0xc3
);

fn matches(code: &[u8], pattern: &Pattern) -> bool {
    code.len() >= pattern.len()
        && code
            .iter()
            .zip(pattern)
            .all(|(byte, expected)| expected.is_none_or(|expected| *byte == expected))
}

/// The function called from the initializer at `address`, if exactly one call
/// looks right.
fn called_getter(code: &[u8], address: u64) -> Option<u64> {
    if !matches(code, &PROLOGUE) {
        return None;
    }
    let mut calls = (0..code.len()).filter(|offset| matches(&code[*offset..], &CALL));
    let (offset, None) = (calls.next()?, calls.next()) else {
        return None;
    };
    let start = offset + DISPLACEMENT;
    let displacement = i32::from_le_bytes(code[start..start + 4].try_into().ok()?);
    (address + start as u64 + 4).checked_add_signed(displacement.into())
}

fn find_getter(guest: &GuestLibrary, elf: &ElfFile) -> Result<Option<u64>, String> {
    let Some(initializer) = guest.entry_point(elf, INITIALIZER)? else {
        return Ok(None);
    };
    let read = |address: u64, length: usize| -> Option<&[u8]> {
        guest
            .is_code(address, length)
            .then(|| unsafe { std::slice::from_raw_parts(address as *const u8, length) })
    };
    Ok(read(initializer, SCANNED)
        .and_then(|code| called_getter(code, initializer))
        .filter(|getter| read(*getter, GETTER.len()).is_some_and(|code| matches(code, &GETTER))))
}

pub fn start(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    match find_getter(guest, elf)? {
        Some(getter) => {
            // The handle is returned through a slot, which is never given back.
            let slot = Box::leak(Box::new(0usize)) as *mut usize;
            let acquire: unsafe extern "sysv64" fn(*mut usize) -> *mut usize =
                unsafe { std::mem::transmute(getter) };
            unsafe { acquire(slot) };
        }
        None => info("Roblox's web protocol looks new; answers from web pages may arrive late"),
    }
    let receiver: *mut c_void = guest.class(CLASS)?;
    guest.call_if_present(elf, INITIALIZER, receiver, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(pattern: &Pattern) -> Vec<u8> {
        pattern.iter().map(|byte| byte.unwrap_or(0)).collect()
    }

    #[test]
    fn the_getter_is_only_found_through_one_exact_call() {
        let mut code = filled(&PROLOGUE);
        code.extend([0x90; 5]);
        let call = code.len();
        code.extend(filled(&CALL));
        let end = call + DISPLACEMENT;
        code[end..end + 4].copy_from_slice(&(-0x40i32).to_le_bytes());
        let expected = 0x1000 + end as u64 + 4 - 0x40;
        assert_eq!(called_getter(&code, 0x1000), Some(expected));

        let mut twice = code.clone();
        twice.extend(filled(&CALL));
        assert_eq!(called_getter(&twice, 0x1000), None);
        code[0] = 0x90;
        assert_eq!(called_getter(&code, 0x1000), None);
        assert_eq!(called_getter(&[], 0x1000), None);
        assert!(!matches(
            &GETTER.map(|byte| byte.unwrap_or(1))[..43],
            &GETTER
        ));
    }
}
