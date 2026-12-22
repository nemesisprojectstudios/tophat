// SPDX-License-Identifier: MIT
// Derived from mcpelauncher-linker's packed relocation decoder; see docs/credits.md.

//! Android APS2 packed relocation decoding.
//!
//! The decoder emits one relocation at a time through a callback. It does not
//! allocate a vector proportional to the number of relocations.

const MAX_PACKED_RELOCATIONS: u64 = 16 * 1024 * 1024;
const GROUPED_BY_INFO: u64 = 1;
const GROUPED_BY_OFFSET_DELTA: u64 = 2;
const GROUPED_BY_ADDEND: u64 = 4;
const HAS_ADDEND: u64 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relocation {
    pub offset: u64,
    pub info: u64,
    pub addend: i64,
}

impl Relocation {
    pub fn symbol_index(&self, is_64: bool) -> u32 {
        if is_64 {
            (self.info >> 32) as u32
        } else {
            (self.info >> 8) as u32
        }
    }

    pub fn relocation_type(&self, is_64: bool) -> u32 {
        if is_64 {
            (self.info & 0xffff_ffff) as u32
        } else {
            (self.info & 0xff) as u32
        }
    }
}

struct SleB128Decoder<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> SleB128Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn next_byte(&mut self) -> Result<u8, String> {
        let byte = self
            .data
            .get(self.position)
            .copied()
            .ok_or_else(|| "packed relocation varint is truncated".to_string())?;
        self.position += 1;
        Ok(byte)
    }

    fn pop_front(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.next_byte()?;
            let payload = (byte & 0x7f) as u64;
            if shift > 63 {
                return Err("packed relocation varint exceeds 64 bits".to_string());
            }
            if shift == 63 {
                if byte & 0x80 != 0 || (payload > 1 && byte & 0x40 == 0) {
                    return Err("packed relocation varint exceeds 64 bits".to_string());
                }
                value |= (payload & 1) << shift;
            } else {
                value |= payload << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                if shift < 64 && byte & 0x40 != 0 {
                    value |= u64::MAX << shift;
                }
                return Ok(value);
            }
        }
    }
}

pub fn decode_android_relocations<F>(data: &[u8], mut callback: F) -> Result<(), String>
where
    F: FnMut(Relocation) -> Result<(), String>,
{
    if data.len() < 4 || &data[..4] != b"APS2" {
        return Err("bad Android relocation header".to_string());
    }
    let mut decoder = SleB128Decoder::new(&data[4..]);
    let relocation_count = decoder.pop_front()?;
    if relocation_count > MAX_PACKED_RELOCATIONS {
        return Err("packed relocation count is too large".to_string());
    }
    let mut offset = decoder.pop_front()?;
    let mut info = 0u64;
    let mut addend = 0u64;
    let mut index = 0u64;
    while index < relocation_count {
        let group_size = decoder.pop_front()?;
        if group_size == 0 || group_size > relocation_count - index {
            return Err("packed relocation group size is invalid".to_string());
        }
        let group_flags = decoder.pop_front()?;
        let offset_delta = if group_flags & GROUPED_BY_OFFSET_DELTA != 0 {
            decoder.pop_front()?
        } else {
            0
        };
        if group_flags & GROUPED_BY_INFO != 0 {
            info = decoder.pop_front()?;
        }
        let addend_mode = group_flags & (GROUPED_BY_ADDEND | HAS_ADDEND);
        if addend_mode == (GROUPED_BY_ADDEND | HAS_ADDEND) {
            addend = addend.wrapping_add(decoder.pop_front()?);
        } else if addend_mode == 0 {
            addend = 0;
        }
        for _ in 0..group_size {
            if group_flags & GROUPED_BY_OFFSET_DELTA != 0 {
                offset = offset.wrapping_add(offset_delta);
            } else {
                offset = offset.wrapping_add(decoder.pop_front()?);
            }
            if group_flags & GROUPED_BY_INFO == 0 {
                info = decoder.pop_front()?;
            }
            if addend_mode == HAS_ADDEND {
                addend = addend.wrapping_add(decoder.pop_front()?);
            }
            callback(Relocation {
                offset,
                info,
                addend: addend as i64,
            })?;
            index += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_sleb(mut value: i64) -> Vec<u8> {
        let mut encoded = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
            if done {
                encoded.push(byte);
                return encoded;
            }
            encoded.push(byte | 0x80);
        }
    }

    fn collect(data: &[u8]) -> Result<Vec<Relocation>, String> {
        let mut result = Vec::new();
        decode_android_relocations(data, |relocation| {
            result.push(relocation);
            Ok(())
        })?;
        Ok(result)
    }

    #[test]
    fn sleb128_matches_reference_values() {
        let encoding = [
            0xe5, 0x8e, 0x26, 0x00, 0x01, 0x3f, 0xc0, 0x00, 0x7f, 0x9b, 0xf1, 0x59, 0xff, 0xff,
            0xff, 0xff, 0x07, 0x80, 0x80, 0x80, 0x80, 0x78, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0x00, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x7f,
        ];
        let mut decoder = SleB128Decoder::new(&encoding);
        let expected = [
            624485,
            0,
            1,
            63,
            64,
            u64::MAX,
            (-624485_i64) as u64,
            2_147_483_647,
            (-2_147_483_648_i64) as u64,
            i64::MAX as u64,
            i64::MIN as u64,
        ];
        for expected in expected {
            assert_eq!(decoder.pop_front().unwrap(), expected);
        }
    }

    #[test]
    fn decodes_grouped_and_individual_relocations() {
        let info = 0x0000_0001_0000_0007_u64;
        let mut data = b"APS2".to_vec();
        data.extend(encode_sleb(2));
        data.extend(encode_sleb(0x1000));
        data.extend(encode_sleb(1));
        data.extend(encode_sleb(
            (GROUPED_BY_INFO | GROUPED_BY_OFFSET_DELTA | HAS_ADDEND) as i64,
        ));
        data.extend(encode_sleb(8));
        data.extend(encode_sleb(info as i64));
        data.extend(encode_sleb(5));
        data.extend(encode_sleb(1));
        data.extend(encode_sleb(0));
        data.extend(encode_sleb(4));
        data.extend(encode_sleb(7));

        let relocations = collect(&data).unwrap();
        assert_eq!(relocations.len(), 2);
        assert_eq!(relocations[0].offset, 0x1008);
        assert_eq!(relocations[0].info, info);
        assert_eq!(relocations[0].addend, 5);
        assert_eq!(relocations[0].symbol_index(true), 1);
        assert_eq!(relocations[0].relocation_type(true), 7);
        assert_eq!(relocations[1].offset, 0x100c);
        assert_eq!(relocations[1].info, 7);
        assert_eq!(relocations[1].addend, 0);
    }

    #[test]
    fn rejects_malformed_packed_data() {
        assert!(collect(b"NOPE").is_err());
        assert!(collect(b"APS2\x80").is_err());
        assert!(collect(b"APS2\x01\x00\x00").is_err());
        assert!(collect(b"APS2\x01\x00\x02\x00").is_err());
        let mut excessive = b"APS2".to_vec();
        excessive.extend([0x80; 10]);
        assert!(collect(&excessive).is_err());
    }
}
