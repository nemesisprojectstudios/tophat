// SPDX-License-Identifier: Apache-2.0

//! `scanf` with Android's argument layout.

use std::ffi::{c_int, c_void};

use super::*;
use crate::guest_variadic;
use crate::runtime::guest_abi::{VaList, VaListTag};

/// Longest number or name that is read at once.
const LONGEST_NUMBER: usize = 512;

/// The set of `%[...]` and where the format goes on.
fn parse_set(format: &[u8], mut at: usize) -> ([bool; 256], usize) {
    let inverted = format.get(at) == Some(&b'^');
    at += usize::from(inverted);
    let mut set = [inverted; 256];
    let first = at;
    while let Some(byte) = format.get(at).copied() {
        if byte == b']' && at > first {
            break;
        }
        let end = match (format.get(at + 1), format.get(at + 2)) {
            (Some(b'-'), Some(end)) if *end != b']' => {
                at += 2;
                *end
            }
            _ => byte,
        };
        for member in byte..=end {
            set[usize::from(member)] = !inverted;
        }
        at += 1;
    }
    (set, at + 1)
}

/// Reads `input` like `sscanf`. Returns the number of values, or -1 when the
/// input ended before the first, and the bytes that were used.
///
/// # Safety
/// The arguments must be those that `format` names.
pub(super) unsafe fn scan(input: &[u8], format: &[u8], arguments: VaList) -> (c_int, usize) {
    let mut arguments: VaListTag = *arguments;
    let (mut from, mut at, mut count) = (0, 0, 0);
    let skip_space = |from: &mut usize| {
        while input
            .get(*from)
            .is_some_and(|byte| convert::is_space(*byte))
        {
            *from += 1;
        }
    };
    let ended = |count: c_int, from: usize| (if count == 0 { -1 } else { count }, from);
    while let Some(byte) = format.get(at).copied() {
        at += 1;
        if convert::is_space(byte) {
            skip_space(&mut from);
            continue;
        }
        if byte != b'%' || format.get(at) == Some(&b'%') {
            if byte == b'%' {
                at += 1;
                skip_space(&mut from);
            }
            match input.get(from) {
                None => return ended(count, from),
                Some(found) if *found == byte => from += 1,
                Some(_) => return (count, from),
            }
            continue;
        }
        let ignored = format.get(at) == Some(&b'*');
        at += usize::from(ignored);
        let mut width = 0_usize;
        while let Some(digit) = format.get(at).filter(|byte| byte.is_ascii_digit()) {
            width = width
                .saturating_mul(10)
                .saturating_add(usize::from(digit - b'0'));
            at += 1;
        }
        let mut size = 4;
        while let Some(modifier) = format.get(at) {
            size = match (modifier, size) {
                (b'h', 2) => 1,
                (b'h', _) => 2,
                (b'l' | b'j' | b'z' | b't' | b'q', _) => 8,
                (b'L', _) => 16,
                _ => break,
            };
            at += 1;
        }
        let Some(kind) = format.get(at).copied() else {
            break;
        };
        at += 1;
        if kind == b'n' {
            if !ignored {
                store(arguments.integer() as *mut c_void, size, from as u64);
            }
            continue;
        }
        if !matches!(kind, b'c' | b'[') {
            skip_space(&mut from);
        }
        if from >= input.len() {
            return ended(count, from);
        }
        let limit = |default: usize| {
            let width = if width == 0 { default } else { width };
            &input[from..input.len().min(from.saturating_add(width))]
        };
        match kind {
            b's' | b'[' | b'c' => {
                let text = match kind {
                    b'c' => {
                        let text = limit(1);
                        if text.len() < width.max(1) {
                            return ended(count, input.len());
                        }
                        text
                    }
                    b's' => {
                        let text = limit(usize::MAX);
                        let end = text.iter().position(|byte| convert::is_space(*byte));
                        &text[..end.unwrap_or(text.len())]
                    }
                    _ => {
                        let (set, next) = parse_set(format, at);
                        at = next;
                        let text = limit(usize::MAX);
                        let end = text.iter().position(|byte| !set[usize::from(*byte)]);
                        &text[..end.unwrap_or(text.len())]
                    }
                };
                if text.is_empty() {
                    return (count, from);
                }
                from += text.len();
                if !ignored {
                    let target = arguments.integer() as *mut u8;
                    std::ptr::copy_nonoverlapping(text.as_ptr(), target, text.len());
                    if kind != b'c' {
                        *target.add(text.len()) = 0;
                    }
                }
            }
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                let base = match kind {
                    b'i' => 0,
                    b'x' | b'X' | b'p' => 16,
                    b'o' => 8,
                    _ => 10,
                };
                let text = limit(LONGEST_NUMBER);
                let (value, used) = if matches!(kind, b'd' | b'i') {
                    let (value, used, _) = convert::signed(text, base);
                    (value as u64, used)
                } else {
                    let (value, used, _) = convert::unsigned(text, base);
                    (value, used)
                };
                if used == 0 {
                    return (count, from);
                }
                from += used;
                if !ignored {
                    let size = if kind == b'p' { 8 } else { size };
                    store(arguments.integer() as *mut c_void, size, value);
                }
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                let (value, used) = convert::float(limit(LONGEST_NUMBER));
                if used == 0 {
                    return (count, from);
                }
                from += used;
                if !ignored {
                    let target = arguments.integer() as *mut c_void;
                    match size {
                        8 => target.cast::<f64>().write_unaligned(value),
                        16 => target.cast::<u128>().write_unaligned(math::to_quad(value)),
                        _ => target.cast::<f32>().write_unaligned(value as f32),
                    }
                }
            }
            _ => return (count, from),
        }
        count += c_int::from(!ignored);
    }
    (count, from)
}

unsafe fn store(target: *mut c_void, size: usize, value: u64) {
    match size {
        1 => target.cast::<u8>().write_unaligned(value as u8),
        2 => target.cast::<u16>().write_unaligned(value as u16),
        4 => target.cast::<u32>().write_unaligned(value as u32),
        _ => target.cast::<u64>().write_unaligned(value),
    }
}

/// # Safety
/// As in C.
pub(super) unsafe extern "sysv64" fn vsscanf(
    input: *const c_char,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    scan(bytes(input), bytes(format), arguments).0
}

guest_variadic!(pub(super) fn sscanf(*const c_char, *const c_char) -> c_int, "16", "rdx", vsscanf);

#[cfg(test)]
mod tests {
    use super::*;

    type Scan = unsafe extern "sysv64" fn(*const c_char, *const c_char, ...) -> c_int;

    #[test]
    fn scanf_matches_c() {
        let scan: Scan = unsafe { std::mem::transmute(sscanf as *const ()) };
        unsafe {
            let (mut whole, mut wide, mut real, mut double) = (0_i32, 0_u64, 0_f32, 0_f64);
            let mut word = [0 as c_char; 8];
            let input = c" -12 ff:1.5 2e3 name=ab]c";
            let format = c"%d %lx:%f %lf name=%7[^]]";
            let count = scan(
                input.as_ptr(),
                format.as_ptr(),
                &raw mut whole,
                &raw mut wide,
                &raw mut real,
                &raw mut double,
                word.as_mut_ptr(),
            );
            assert_eq!(
                (count, whole, wide, real, double),
                (5, -12, 255, 1.5, 2000.0)
            );
            assert_eq!(bytes(word.as_ptr()), b"ab");
            assert_eq!(scan(c"".as_ptr(), c"%d".as_ptr(), &raw mut whole), -1);
            assert_eq!(scan(c"x".as_ptr(), c"%d".as_ptr(), &raw mut whole), 0);
            let mut used = 0_i32;
            let count = scan(
                c"123456".as_ptr(),
                c"%3d%*2d%n".as_ptr(),
                &raw mut whole,
                &raw mut used,
            );
            assert_eq!((count, whole, used), (1, 123, 5));
        }
    }
}
