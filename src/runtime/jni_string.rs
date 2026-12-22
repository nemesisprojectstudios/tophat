// SPDX-License-Identifier: Apache-2.0

//! JNI modified UTF-8 and UTF-16 string conversion.
//!
//! Nightcap keeps both representations for pseudo-Java strings. The decoder
//! intentionally follows its lenient behavior: malformed input becomes
//! U+FFFD, while NUL is encoded as C0 80 and surrogate code units are kept.

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JString {
    utf16: Vec<u16>,
    modified_utf8: Vec<u8>,
}

impl JString {
    pub fn from_utf16(utf16: &[u16]) -> JString {
        let mut modified_utf8 = encode_modified_utf8(utf16);
        modified_utf8.push(0);
        JString {
            utf16: utf16.to_vec(),
            modified_utf8,
        }
    }

    pub fn from_modified_utf8(input: &[u8]) -> JString {
        let end = input
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(input.len());
        JString::from_utf16(&decode_modified_utf8(&input[..end]))
    }

    pub fn utf16(&self) -> &[u16] {
        &self.utf16
    }

    pub fn modified_utf8(&self) -> &[u8] {
        let length = self.modified_utf8.len().saturating_sub(1);
        &self.modified_utf8[..length]
    }

    pub fn modified_utf8_z(&self) -> Vec<u8> {
        self.modified_utf8.clone()
    }

    pub fn utf8(&self) -> String {
        String::from_utf16_lossy(&self.utf16)
    }

    pub fn len(&self) -> usize {
        self.utf16.len()
    }

    pub fn is_empty(&self) -> bool {
        self.utf16.is_empty()
    }

    pub fn utf16_region(&self, start: usize, length: usize) -> &[u16] {
        if start >= self.utf16.len() {
            return &[];
        }
        let end = start.saturating_add(length).min(self.utf16.len());
        &self.utf16[start..end]
    }

    pub fn modified_utf8_region(&self, start: usize, length: usize) -> Vec<u8> {
        let mut output = encode_modified_utf8(self.utf16_region(start, length));
        output.push(0);
        output
    }
}

pub fn encode_modified_utf8(utf16: &[u16]) -> Vec<u8> {
    let mut output = Vec::with_capacity(utf16.len() * 3);
    for &unit in utf16 {
        match unit {
            0 => output.extend_from_slice(&[0xc0, 0x80]),
            0x01..=0x7f => output.push(unit as u8),
            0x80..=0x7ff => {
                output.push(0xc0 | (unit >> 6) as u8);
                output.push(0x80 | (unit & 0x3f) as u8);
            }
            _ => {
                output.push(0xe0 | (unit >> 12) as u8);
                output.push(0x80 | ((unit >> 6) & 0x3f) as u8);
                output.push(0x80 | (unit & 0x3f) as u8);
            }
        }
    }
    output
}

pub fn decode_modified_utf8(input: &[u8]) -> Vec<u16> {
    let mut output = Vec::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        let first = input[index];
        let mut code_point = 0xfffdu32;
        let mut consumed = 1usize;
        if first != 0 && first <= 0x7f {
            code_point = first as u32;
        } else if first & 0xe0 == 0xc0 && index + 1 < input.len() && input[index + 1] & 0xc0 == 0x80
        {
            let value = (((first & 0x1f) as u32) << 6) | (input[index + 1] & 0x3f) as u32;
            if value == 0 || value >= 0x80 {
                code_point = value;
                consumed = 2;
            }
        } else if first & 0xf0 == 0xe0
            && index + 2 < input.len()
            && input[index + 1] & 0xc0 == 0x80
            && input[index + 2] & 0xc0 == 0x80
        {
            let value = (((first & 0x0f) as u32) << 12)
                | (((input[index + 1] & 0x3f) as u32) << 6)
                | (input[index + 2] & 0x3f) as u32;
            if value >= 0x800 {
                code_point = value;
                consumed = 3;
            }
        } else if first & 0xf8 == 0xf0
            && index + 3 < input.len()
            && input[index + 1] & 0xc0 == 0x80
            && input[index + 2] & 0xc0 == 0x80
            && input[index + 3] & 0xc0 == 0x80
        {
            let value = (((first & 0x07) as u32) << 18)
                | (((input[index + 1] & 0x3f) as u32) << 12)
                | (((input[index + 2] & 0x3f) as u32) << 6)
                | (input[index + 3] & 0x3f) as u32;
            if (0x10000..=0x10ffff).contains(&value) {
                code_point = value;
                consumed = 4;
            }
        }
        if code_point <= 0xffff {
            output.push(code_point as u16);
        } else {
            let value = code_point - 0x10000;
            output.push(0xd800 + (value >> 10) as u16);
            output.push(0xdc00 + (value & 0x3ff) as u16);
        }
        index += consumed;
    }
    output
}

pub fn is_utf8_charset_name(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase();
    matches!(normalized.as_str(), "utf-8" | "utf8" | "unicode-1-1-utf-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modified_utf8_preserves_nul_and_surrogates() {
        let units = [0x0041, 0, 0x07ff, 0x0800, 0xd83d, 0xde00];
        let encoded = encode_modified_utf8(&units);
        assert_eq!(
            encoded,
            [0x41, 0xc0, 0x80, 0xdf, 0xbf, 0xe0, 0xa0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80]
        );
        assert_eq!(decode_modified_utf8(&encoded), units);
        let string = JString::from_utf16(&units);
        assert_eq!(string.len(), 6);
        assert_eq!(string.utf8(), "A\0\u{7ff}\u{800}😀");
        assert_eq!(string.modified_utf8(), encoded);
        assert_eq!(string.modified_utf8_z().last(), Some(&0));
    }

    #[test]
    fn decoder_replaces_malformed_sequences_like_nightcap() {
        assert_eq!(decode_modified_utf8(&[0xc0, 0x80]), [0]);
        assert_eq!(decode_modified_utf8(&[0xc1, 0x80]), [0xfffd, 0xfffd]);
        assert_eq!(
            decode_modified_utf8(&[0xe0, 0x80, 0x80]),
            [0xfffd, 0xfffd, 0xfffd]
        );
        assert_eq!(
            decode_modified_utf8(&[0xf0, 0x9f, 0x98, 0x80]),
            [0xd83d, 0xde00]
        );
        assert_eq!(decode_modified_utf8(&[0xff]), [0xfffd]);
        assert_eq!(JString::from_modified_utf8(b"abc\0ignored").utf8(), "abc");
    }

    #[test]
    fn regions_are_clamped_and_nul_terminated() {
        let string = JString::from_utf16(&[b'a' as u16, 0, b'b' as u16]);
        assert_eq!(string.utf16_region(1, 20), &[0, b'b' as u16]);
        assert!(string.utf16_region(3, 1).is_empty());
        assert_eq!(string.modified_utf8_region(1, 1), [0xc0, 0x80, 0]);
        assert_eq!(string.modified_utf8_region(3, 1), [0]);
        assert!(is_utf8_charset_name("UTF8"));
        assert!(is_utf8_charset_name("Unicode-1-1-UTF-8"));
        assert!(!is_utf8_charset_name("latin1"));
    }
}
