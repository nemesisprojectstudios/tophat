// SPDX-License-Identifier: Apache-2.0

//! Numbers in text, always in the C locale.

use super::*;

/// The number at the start of `text` and the bytes it takes, which are 0
/// without a number. The flag reports a value that does not fit.
pub(super) fn integer(text: &[u8], base: u32) -> (bool, u64, usize, bool) {
    let start = text.iter().take_while(|byte| is_space(**byte)).count();
    let mut at = start;
    let negative = text.get(at) == Some(&b'-');
    if matches!(text.get(at), Some(b'-' | b'+')) {
        at += 1;
    }
    let digit = |at: usize, base: u32| char::from(*text.get(at)?).to_digit(base);
    let has_prefix = text.get(at) == Some(&b'0')
        && matches!(text.get(at + 1), Some(b'x' | b'X'))
        && digit(at + 2, 16).is_some();
    let base = match base {
        0 | 16 if has_prefix => {
            at += 2;
            16
        }
        0 if text.get(at) == Some(&b'0') => 8,
        0 => 10,
        base => base,
    };
    if !(2..=36).contains(&base) {
        return (false, 0, 0, false);
    }
    let first = at;
    let (mut value, mut overflows) = (0_u64, false);
    while let Some(digit) = digit(at, base) {
        let next = value
            .checked_mul(base.into())
            .and_then(|value| value.checked_add(digit.into()));
        overflows |= next.is_none();
        value = next.unwrap_or(u64::MAX);
        at += 1;
    }
    if at == first {
        return (false, 0, 0, false);
    }
    (negative, value, at, overflows)
}

pub(super) fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

pub(super) fn signed(text: &[u8], base: u32) -> (i64, usize, bool) {
    let (negative, value, used, overflows) = integer(text, base);
    let limit = i64::MAX as u64 + u64::from(negative);
    if overflows || value > limit {
        return (if negative { i64::MIN } else { i64::MAX }, used, true);
    }
    let value = value as i64;
    (
        if negative {
            value.wrapping_neg()
        } else {
            value
        },
        used,
        false,
    )
}

pub(super) fn unsigned(text: &[u8], base: u32) -> (u64, usize, bool) {
    let (negative, value, used, overflows) = integer(text, base);
    if overflows {
        return (u64::MAX, used, true);
    }
    (
        if negative {
            value.wrapping_neg()
        } else {
            value
        },
        used,
        false,
    )
}

fn hexadecimal(text: &[u8]) -> Option<(f64, usize)> {
    let mut at = 2;
    let (mut mantissa, mut exponent, mut digits, mut fraction) = (0_u64, 0_i32, 0, false);
    loop {
        match text.get(at) {
            Some(b'.') if !fraction => fraction = true,
            Some(byte) => {
                let Some(digit) = char::from(*byte).to_digit(16) else {
                    break;
                };
                digits += 1;
                if mantissa >> 60 == 0 {
                    mantissa = mantissa << 4 | u64::from(digit);
                    exponent -= if fraction { 4 } else { 0 };
                } else {
                    // Only whether anything was cut off matters for rounding.
                    mantissa |= u64::from(digit != 0);
                    exponent += if fraction { 0 } else { 4 };
                }
            }
            None => break,
        }
        at += 1;
    }
    if digits == 0 {
        return None;
    }
    if matches!(text.get(at), Some(b'p' | b'P')) {
        let (value, used, _) = signed(&text[at + 1..], 10);
        if used > 0 && !is_space(text[at + 1]) {
            exponent = exponent.saturating_add(value.clamp(-9999, 9999) as i32);
            at += 1 + used;
        }
    }
    Some((math::scale(mantissa as f64, exponent), at))
}

/// The number at the start of `text` and the bytes it takes.
pub(super) fn float(text: &[u8]) -> (f64, usize) {
    let start = text.iter().take_while(|byte| is_space(**byte)).count();
    let rest = &text[start..];
    let sign = usize::from(matches!(rest.first(), Some(b'-' | b'+')));
    let number = &rest[sign..];
    let starts = |word: &str| {
        number
            .get(..word.len())
            .is_some_and(|text| text.eq_ignore_ascii_case(word.as_bytes()))
    };
    let (value, used) = if starts("infinity") {
        (f64::INFINITY, 8)
    } else if starts("inf") {
        (f64::INFINITY, 3)
    } else if starts("nan") {
        (f64::NAN, 3)
    } else if let Some(result) = starts("0x").then(|| hexadecimal(number)).flatten() {
        result
    } else {
        let digits = |from: usize| {
            number[from..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
        };
        let whole = digits(0);
        let mut used = whole;
        let mut decimals = 0;
        if number.get(whole) == Some(&b'.') {
            decimals = digits(whole + 1);
            used += 1 + decimals;
        }
        if whole + decimals == 0 {
            return (0.0, 0);
        }
        if matches!(number.get(used), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(number.get(used + 1), Some(b'-' | b'+')));
            let count = number
                .get(used + 1 + sign..)
                .map_or(0, |_| digits(used + 1 + sign));
            if count > 0 {
                used += 1 + sign + count;
            }
        }
        let text = std::str::from_utf8(&number[..used]).unwrap_or("0");
        (text.parse().unwrap_or(0.0), used)
    };
    let value = if rest.first() == Some(&b'-') {
        -value
    } else {
        value
    };
    (value, start + sign + used)
}

unsafe fn finish(text: *const c_char, end: *mut *mut c_char, used: usize) {
    if let Some(end) = end.as_mut() {
        *end = text.add(used).cast_mut();
    }
}

fn report_range(overflows: bool) {
    if overflows {
        let _: i32 = fail(ERANGE);
    }
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn strtoll(
    text: *const c_char,
    end: *mut *mut c_char,
    base: i32,
) -> i64 {
    let (value, used, overflows) = signed(bytes(text), base as u32);
    finish(text, end, used);
    report_range(overflows);
    value
}

pub unsafe extern "sysv64" fn strtoull(
    text: *const c_char,
    end: *mut *mut c_char,
    base: i32,
) -> u64 {
    let (value, used, overflows) = unsigned(bytes(text), base as u32);
    finish(text, end, used);
    report_range(overflows);
    value
}

pub unsafe extern "sysv64" fn atoll(text: *const c_char) -> i64 {
    signed(bytes(text), 10).0
}

pub unsafe extern "sysv64" fn atoi(text: *const c_char) -> i32 {
    signed(bytes(text), 10).0 as i32
}

pub unsafe extern "sysv64" fn atof(text: *const c_char) -> f64 {
    float(bytes(text)).0
}

pub unsafe extern "sysv64" fn strtod(text: *const c_char, end: *mut *mut c_char) -> f64 {
    let (value, used) = float(bytes(text));
    finish(text, end, used);
    report_range(value.is_infinite() && !is_named(text, used));
    value
}

pub unsafe extern "sysv64" fn strtof(text: *const c_char, end: *mut *mut c_char) -> f32 {
    let source = bytes(text);
    let (value, used) = float(source);
    finish(text, end, used);
    // Straight from the text, because rounding twice can be off by one.
    let direct = std::str::from_utf8(&source[..used])
        .ok()
        .and_then(|text| text.trim().parse().ok());
    let value = direct.unwrap_or(value as f32);
    report_range(value.is_infinite() && !is_named(text, used));
    value
}

/// Whether the text says "inf" instead of being too large.
unsafe fn is_named(text: *const c_char, used: usize) -> bool {
    bytes(text)[..used]
        .iter()
        .any(|byte| matches!(byte, b'n' | b'N'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_follow_c() {
        assert_eq!(signed(b"  -42x", 10), (-42, 5, false));
        assert_eq!(signed(b"0x1Fg", 0), (31, 4, false));
        assert_eq!(signed(b"0xg", 0), (0, 1, false));
        assert_eq!(signed(b"017", 0), (15, 3, false));
        assert_eq!(signed(b"-9223372036854775808", 10), (i64::MIN, 20, false));
        assert_eq!(signed(b"9223372036854775808", 10), (i64::MAX, 19, true));
        assert_eq!(unsigned(b"-1", 10), (u64::MAX, 2, false));
        assert_eq!(signed(b"none", 10).1, 0);
    }

    #[test]
    fn floats_follow_c() {
        assert_eq!(float(b" 1.5e3z"), (1500.0, 6));
        assert_eq!(float(b"1e+"), (1.0, 1));
        assert_eq!(float(b".5"), (0.5, 2));
        assert_eq!(float(b"."), (0.0, 0));
        assert_eq!(float(b"-0x1.8p1"), (-3.0, 8));
        assert_eq!(float(b"-inf"), (f64::NEG_INFINITY, 4));
        assert_eq!(float(b"1e999").0, f64::INFINITY);
    }
}
