// SPDX-License-Identifier: Apache-2.0

//! `printf` with Android's argument layout.

use std::ffi::{c_int, c_void};

use super::*;
use crate::guest_variadic;
use crate::runtime::guest_abi::{VaList, VaListTag};

#[derive(Default)]
struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
}

impl Spec {
    /// Adds sign or prefix and fills up to the width.
    fn pad(&self, output: &mut Vec<u8>, prefix: &str, body: &[u8], may_zero: bool) {
        let missing = self.width.saturating_sub(prefix.len() + body.len());
        let zeros = self.zero && !self.left && may_zero;
        if !self.left && !zeros {
            output.extend(std::iter::repeat_n(b' ', missing));
        }
        output.extend(prefix.bytes());
        if zeros {
            output.extend(std::iter::repeat_n(b'0', missing));
        }
        output.extend(body);
        if self.left {
            output.extend(std::iter::repeat_n(b' ', missing));
        }
    }

    fn sign(&self, negative: bool) -> &'static str {
        match (negative, self.plus, self.space) {
            (true, ..) => "-",
            (_, true, _) => "+",
            (_, _, true) => " ",
            _ => "",
        }
    }

    fn integer(&self, output: &mut Vec<u8>, prefix: &str, mut digits: String) {
        if self.precision == Some(0) && digits == "0" {
            digits.clear();
        }
        let missing = self.precision.unwrap_or(1).saturating_sub(digits.len());
        digits.insert_str(0, &"0".repeat(missing));
        self.pad(output, prefix, digits.as_bytes(), self.precision.is_none());
    }

    fn exponential(value: f64, precision: usize, keeps_point: bool) -> String {
        let text = format!("{value:.precision$e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let point = if keeps_point && precision == 0 {
            "."
        } else {
            ""
        };
        let (sign, exponent) = match exponent.strip_prefix('-') {
            Some(exponent) => ('-', exponent),
            None => ('+', exponent),
        };
        format!("{mantissa}{point}e{sign}{exponent:0>2}")
    }

    fn general(&self, value: f64) -> String {
        let precision = self.precision.unwrap_or(6).max(1);
        let text = format!("{value:.*e}", precision - 1);
        let exponent: i32 = text
            .split_once('e')
            .and_then(|(_, e)| e.parse().ok())
            .unwrap_or(0);
        let short = exponent < -4 || exponent >= precision as i32;
        let mut text = if short {
            Self::exponential(value, precision - 1, self.alternate)
        } else {
            format!("{value:.*}", (precision as i32 - 1 - exponent) as usize)
        };
        if !self.alternate {
            let (mantissa, exponent) = match text.split_once('e') {
                Some((mantissa, exponent)) => (mantissa, format!("e{exponent}")),
                None => (text.as_str(), String::new()),
            };
            if mantissa.contains('.') {
                let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
                text = format!("{mantissa}{exponent}");
            }
        }
        text
    }

    fn hexadecimal(&self, value: f64) -> String {
        let bits = value.to_bits();
        let (mut mantissa, field) = (bits & ((1 << 52) - 1), (bits >> 52 & 0x7ff) as i32);
        let mut exponent = if field == 0 { -1022 } else { field - 1023 };
        if value == 0.0 {
            exponent = 0;
        }
        mantissa |= u64::from(field != 0) << 52;
        let mut digits = 13;
        if let Some(precision) = self.precision.filter(|precision| *precision < 13) {
            let cut = 4 * (13 - precision);
            let (half, rest) = (1_u64 << (cut - 1), mantissa & ((1 << cut) - 1));
            mantissa >>= cut;
            mantissa += u64::from(rest > half || (rest == half && mantissa & 1 == 1));
            digits = precision;
        }
        let whole = mantissa >> (4 * digits);
        let fraction = mantissa & ((1_u64 << (4 * digits)) - 1);
        let mut fraction = if digits == 0 {
            String::new()
        } else {
            format!("{fraction:0digits$x}")
        };
        match self.precision {
            None => fraction.truncate(fraction.trim_end_matches('0').len()),
            Some(precision) => fraction.push_str(&"0".repeat(precision.saturating_sub(13))),
        }
        let point = if fraction.is_empty() && !self.alternate {
            ""
        } else {
            "."
        };
        format!("0x{whole}{point}{fraction}p{exponent:+}")
    }

    fn float(&self, output: &mut Vec<u8>, kind: u8, value: f64) {
        let sign = self.sign(value.is_sign_negative());
        let size = value.abs();
        let precision = self.precision.unwrap_or(6);
        let mut text = if size.is_nan() {
            "nan".to_string()
        } else if size.is_infinite() {
            "inf".to_string()
        } else {
            match kind.to_ascii_lowercase() {
                b'f' if self.alternate && precision == 0 => format!("{size:.0}."),
                b'f' => format!("{size:.precision$}"),
                b'e' => Self::exponential(size, precision, self.alternate),
                b'g' => self.general(size),
                _ => self.hexadecimal(size),
            }
        };
        if kind.is_ascii_uppercase() {
            text.make_ascii_uppercase();
        }
        // The prefix comes before the zeros.
        let (prefix, body) = match text.get(..2) {
            Some(prefix @ ("0x" | "0X")) => (format!("{sign}{prefix}"), &text[2..]),
            _ => (sign.to_string(), text.as_str()),
        };
        self.pad(output, &prefix, body.as_bytes(), size.is_finite());
    }
}

/// Size of an integer argument.
#[derive(Clone, Copy, PartialEq)]
enum Length {
    Char,
    Short,
    Int,
    Long,
    Quad,
}

/// Formats like `vsnprintf`, without a limit.
///
/// # Safety
/// The arguments must be those that `format` names.
pub(super) unsafe fn print(format: &[u8], arguments: VaList) -> Vec<u8> {
    let mut arguments: VaListTag = *arguments;
    let mut output = Vec::with_capacity(format.len() + 32);
    let mut at = 0;
    while let Some(byte) = format.get(at) {
        at += 1;
        if *byte != b'%' {
            output.push(*byte);
            continue;
        }
        let mut spec = Spec::default();
        while let Some(flag) = format.get(at) {
            match flag {
                b'-' => spec.left = true,
                b'+' => spec.plus = true,
                b' ' => spec.space = true,
                b'#' => spec.alternate = true,
                b'0' => spec.zero = true,
                b'\'' => {}
                _ => break,
            }
            at += 1;
        }
        let mut number = |at: &mut usize| -> i32 {
            if format.get(*at) == Some(&b'*') {
                *at += 1;
                return arguments.integer() as i32;
            }
            let mut value = 0_i32;
            while let Some(digit) = format.get(*at).filter(|byte| byte.is_ascii_digit()) {
                value = value
                    .saturating_mul(10)
                    .saturating_add(i32::from(digit - b'0'));
                *at += 1;
            }
            value
        };
        let width = number(&mut at);
        spec.left |= width < 0;
        spec.width = width.unsigned_abs() as usize;
        if format.get(at) == Some(&b'.') {
            at += 1;
            spec.precision = usize::try_from(number(&mut at)).ok();
        }
        let mut length = Length::Int;
        while let Some(modifier) = format.get(at) {
            length = match (modifier, length) {
                (b'h', Length::Short) => Length::Char,
                (b'h', _) => Length::Short,
                (b'l' | b'j' | b'z' | b't' | b'q', _) => Length::Long,
                (b'L', _) => Length::Quad,
                _ => break,
            };
            at += 1;
        }
        let Some(kind) = format.get(at).copied() else {
            break;
        };
        at += 1;
        match kind {
            b'd' | b'i' => {
                let value = arguments.integer();
                let value = match length {
                    Length::Char => i64::from(value as i8),
                    Length::Short => i64::from(value as i16),
                    Length::Int => i64::from(value as i32),
                    Length::Long | Length::Quad => value as i64,
                };
                let digits = value.unsigned_abs().to_string();
                spec.integer(&mut output, spec.sign(value < 0), digits);
            }
            b'u' | b'x' | b'X' | b'o' => {
                let value = arguments.integer();
                let value = match length {
                    Length::Char => u64::from(value as u8),
                    Length::Short => u64::from(value as u16),
                    Length::Int => u64::from(value as u32),
                    Length::Long | Length::Quad => value,
                };
                let (prefix, digits) = match kind {
                    b'x' => ("0x", format!("{value:x}")),
                    b'X' => ("0X", format!("{value:X}")),
                    b'o' if spec.alternate && value != 0 => ("", format!("0{value:o}")),
                    b'o' => ("", format!("{value:o}")),
                    _ => ("", value.to_string()),
                };
                let prefix = if spec.alternate && value != 0 {
                    prefix
                } else {
                    ""
                };
                spec.integer(&mut output, prefix, digits);
            }
            b'p' => {
                let digits = format!("{:x}", arguments.integer());
                spec.integer(&mut output, "0x", digits);
            }
            b'c' | b'C' => {
                let value = arguments.integer();
                let mut buffer = [0; 4];
                let body = match char::from_u32(value as u32) {
                    Some(wide) if length == Length::Long || kind == b'C' => {
                        wide.encode_utf8(&mut buffer).as_bytes()
                    }
                    _ => &[value as u8],
                };
                spec.pad(&mut output, "", body, false);
            }
            b's' if length == Length::Long => {
                let text = locale::wide_text(arguments.integer() as *const wchar_t);
                let limit = spec.precision.unwrap_or(usize::MAX);
                let end = text.char_indices().map(|(at, c)| at + c.len_utf8());
                let end = end.take_while(|end| *end <= limit).last().unwrap_or(0);
                spec.pad(&mut output, "", &text.as_bytes()[..end], false);
            }
            b's' => {
                let text = arguments.integer() as *const c_char;
                // Without a terminator the precision is the only limit.
                let body = match spec.precision {
                    _ if text.is_null() => b"(null)".as_slice(),
                    Some(limit) => {
                        std::slice::from_raw_parts(text.cast(), strings::strnlen(text, limit))
                    }
                    None => bytes(text),
                };
                spec.pad(&mut output, "", body, false);
            }
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' | b'a' | b'A' => {
                let value = if length == Length::Quad {
                    math::from_quad(arguments.quad())
                } else {
                    arguments.double()
                };
                // Rust's formatter panics a little above this.
                spec.precision = spec.precision.map(|precision| precision.min(60_000));
                spec.float(&mut output, kind, value);
            }
            b'n' => {
                let target = arguments.integer() as *mut c_void;
                match length {
                    Length::Char => target.cast::<i8>().write(output.len() as i8),
                    Length::Short => target.cast::<i16>().write(output.len() as i16),
                    Length::Int => target.cast::<i32>().write(output.len() as i32),
                    Length::Long | Length::Quad => target.cast::<i64>().write(output.len() as i64),
                }
            }
            b'm' => {
                let error = std::ffi::CStr::from_ptr(strerror(*__errno_location()));
                spec.pad(&mut output, "", error.to_bytes(), false);
            }
            other => output.push(other),
        }
    }
    output
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn vsnprintf(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let text = print(bytes(format), arguments);
    if size > 0 && !buffer.is_null() {
        let length = text.len().min(size - 1);
        std::ptr::copy_nonoverlapping(text.as_ptr().cast(), buffer, length);
        *buffer.add(length) = 0;
    }
    c_int::try_from(text.len()).unwrap_or_else(|_| fail(EOVERFLOW))
}

/// The result comes from Tophat's allocator. Roblox's own `free` recognizes
/// that and leaves it alone, so these rare texts are never freed.
pub(super) unsafe extern "sysv64" fn vasprintf(
    result: *mut *mut c_char,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let mut text = print(bytes(format), arguments);
    let length = text.len();
    text.push(0);
    *result = Box::leak(text.into_boxed_slice()).as_mut_ptr().cast();
    c_int::try_from(length).unwrap_or_else(|_| fail(EOVERFLOW))
}

guest_variadic!(pub(super) fn snprintf(*mut c_char, usize, *const c_char) -> c_int, "24", "rcx", vsnprintf);

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! check {
        ($expected:literal, $format:literal $(, $argument:expr)*) => {{
            let mut buffer = [0 as c_char; 256];
            type Print = unsafe extern "sysv64" fn(*mut c_char, usize, *const c_char, ...) -> c_int;
            let print: Print = unsafe { std::mem::transmute(snprintf as *const ()) };
            let length = unsafe { print(buffer.as_mut_ptr(), 256, $format.as_ptr() $(, $argument)*) };
            let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) };
            assert_eq!(text.to_str().unwrap(), $expected);
            assert_eq!(length as usize, $expected.len());
        }};
    }

    #[test]
    fn printf_matches_c() {
        check!(
            "[   42|42   |00042|+42]",
            c"[%5d|%-5d|%05d|%+d]",
            42,
            42,
            42,
            42
        );
        check!(
            "ff FF 0xff 0377 -1 255",
            c"%x %X %#x %#o %hhd %hhu",
            255,
            255,
            255,
            255,
            255,
            255
        );
        check!("-9223372036854775808", c"%lld", i64::MIN);
        check!("18446744073709551615 7", c"%zu %.0d%d", u64::MAX, 0, 7);
        check!(
            "1.500000 2 1.50e+00 1e-05",
            c"%f %.0f %.2e %g",
            1.5,
            2.5,
            1.5,
            0.00001
        );
        check!(
            "100000 1e+06 0.0001 1.5",
            c"%g %g %g %g",
            1e5,
            1e6,
            1e-4,
            1.5
        );
        check!(
            "  -1.5|-01.5|inf|-nan",
            c"%6.1f|%05.1f|%f|%f",
            -1.5,
            -1.5,
            f64::INFINITY,
            -f64::NAN
        );
        check!("0x1.8p+1 0x1p+0 0x1.00p+0", c"%a %a %.2a", 3.0, 1.0, 1.0);
        check!(
            "abc|  ab|(null)|x%",
            c"%s|%4.2s|%s|%c%%",
            c"abc".as_ptr(),
            c"abc".as_ptr(),
            std::ptr::null::<c_char>(),
            120
        );
        check!(
            "0x10 a b c d",
            c"%p %c %c %c %c",
            16_usize as *const u8,
            97,
            98,
            99,
            100
        );
        check!("   7 007", c"%*d %.*d", 4, 7, 3, 7);
    }

    #[test]
    fn output_is_cut_but_its_length_is_reported() {
        let mut buffer = [1 as c_char; 4];
        type Print = unsafe extern "sysv64" fn(*mut c_char, usize, *const c_char, ...) -> c_int;
        let print: Print = unsafe { std::mem::transmute(snprintf as *const ()) };
        assert_eq!(
            unsafe { print(buffer.as_mut_ptr(), 4, c"%d".as_ptr(), 123_456) },
            6
        );
        assert_eq!(buffer, [49, 50, 51, 0]);
    }
}
