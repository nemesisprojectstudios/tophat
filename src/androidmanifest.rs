// SPDX-License-Identifier: Apache-2.0

//! Binary AndroidManifest.xml (AXML) identity parsing.
//!
//! Port of Nightcap's src/update/android_manifest.cc: walks the chunks of a
//! compiled manifest, decodes the string pool (UTF-8 and UTF-16) and reads
//! package, versionName, split and versionCode off the <manifest> element.

#[derive(Default, Debug, Clone, PartialEq)]
pub struct AndroidManifestIdentity {
    pub package_name: String,
    pub version_name: String,
    pub split_name: String,
    pub version_code: u64,
    pub error: String,
}

impl AndroidManifestIdentity {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

const STRING_POOL_CHUNK: u16 = 0x0001;
const XML_CHUNK: u16 = 0x0003;
const START_ELEMENT_CHUNK: u16 = 0x0102;
const UTF8_FLAG: u32 = 0x0000_0100;
const NO_INDEX: u32 = 0xffff_ffff;
const TYPE_STRING: u8 = 0x03;

#[derive(Clone, Copy)]
struct Chunk {
    chunk_type: u16,
    header_size: usize,
    size: usize,
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_chunk(bytes: &[u8], offset: usize) -> Option<Chunk> {
    let chunk = Chunk {
        chunk_type: u16_at(bytes, offset)?,
        header_size: u16_at(bytes, offset + 2)? as usize,
        size: u32_at(bytes, offset + 4)? as usize,
    };
    if chunk.header_size >= 8
        && chunk.size >= chunk.header_size
        && offset <= bytes.len()
        && chunk.size <= bytes.len() - offset
    {
        Some(chunk)
    } else {
        None
    }
}

fn read_utf8_length(bytes: &[u8], cursor: &mut usize) -> Option<usize> {
    let first = *bytes.get(*cursor)?;
    *cursor += 1;
    if first & 0x80 == 0 {
        return Some(first as usize);
    }
    let second = *bytes.get(*cursor)?;
    *cursor += 1;
    Some(((first & 0x7f) as usize) << 8 | second as usize)
}

fn read_utf16_length(bytes: &[u8], cursor: &mut usize) -> Option<usize> {
    let first = u16_at(bytes, *cursor)?;
    *cursor += 2;
    if first & 0x8000 == 0 {
        return Some(first as usize);
    }
    let second = u16_at(bytes, *cursor)?;
    *cursor += 2;
    Some((((first & 0x7fff) as usize) << 16) | second as usize)
}

fn parse_string_pool(
    bytes: &[u8],
    chunk_offset: usize,
    chunk: &Chunk,
) -> Result<Vec<String>, String> {
    let invalid_header = || "Android string pool header is invalid".to_string();
    if chunk.header_size < 28 {
        return Err(invalid_header());
    }
    let count = u32_at(bytes, chunk_offset + 8).ok_or_else(invalid_header)?;
    let flags = u32_at(bytes, chunk_offset + 16).ok_or_else(invalid_header)?;
    let strings_start = u32_at(bytes, chunk_offset + 20).ok_or_else(invalid_header)? as usize;
    if count > 1_000_000
        || strings_start >= chunk.size
        || (count as u64) * 4 > (chunk.size - chunk.header_size) as u64
    {
        return Err(invalid_header());
    }
    let utf8 = flags & UTF8_FLAG != 0;
    let mut strings = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let relative = u32_at(bytes, chunk_offset + chunk.header_size + index * 4)
            .ok_or_else(|| "Android string pool offset is invalid".to_string())?
            as usize;
        if relative >= chunk.size - strings_start {
            return Err("Android string pool offset is invalid".to_string());
        }
        let start = chunk_offset + strings_start + relative;
        let storage = bytes
            .get(start..chunk_offset + chunk.size)
            .ok_or_else(|| "Android string pool offset is invalid".to_string())?;
        let mut cursor = 0usize;
        let value = if utf8 {
            let _character_length = read_utf8_length(storage, &mut cursor)
                .ok_or_else(|| "Android UTF-8 string is malformed".to_string())?;
            let byte_length = read_utf8_length(storage, &mut cursor)
                .ok_or_else(|| "Android UTF-8 string is malformed".to_string())?;
            if cursor > storage.len()
                || byte_length >= storage.len() - cursor
                || storage[cursor + byte_length] != 0
            {
                return Err("Android UTF-8 string is malformed".to_string());
            }
            std::str::from_utf8(&storage[cursor..cursor + byte_length])
                .map_err(|_| "Android UTF-8 string is malformed".to_string())?
                .to_string()
        } else {
            let character_length = read_utf16_length(storage, &mut cursor)
                .ok_or_else(|| "Android UTF-16 string is malformed".to_string())?;
            if character_length > (storage.len() - cursor) / 2 {
                return Err("Android UTF-16 string is malformed".to_string());
            }
            let mut value = String::new();
            for character in 0..character_length {
                let position = cursor + character * 2;
                let point = u16_at(storage, position)
                    .ok_or_else(|| "Android UTF-16 string is malformed".to_string())?;
                if (0xd800..=0xdfff).contains(&point) {
                    return Err(
                        "Android manifest contains unsupported UTF-16 surrogate".to_string()
                    );
                }
                value.push(char::from_u32(point as u32).unwrap_or('\u{fffd}'));
            }
            value
        };
        strings.push(value);
    }
    Ok(strings)
}

fn pool_string(pool: &[String], index: u32) -> Option<&str> {
    if index == NO_INDEX {
        return None;
    }
    pool.get(index as usize).map(String::as_str)
}

pub fn parse_android_manifest(binary_xml: &[u8]) -> AndroidManifestIdentity {
    let mut result = AndroidManifestIdentity::default();
    let xml = match read_chunk(binary_xml, 0) {
        Some(chunk) if chunk.chunk_type == XML_CHUNK && chunk.size == binary_xml.len() => chunk,
        _ => {
            result.error = "AndroidManifest.xml is not valid binary XML".to_string();
            return result;
        }
    };
    let mut pool: Vec<String> = Vec::new();
    let mut has_pool = false;
    let mut offset = xml.header_size;
    while offset < xml.size {
        let Some(chunk) = read_chunk(binary_xml, offset) else {
            result.error = "AndroidManifest.xml contains an invalid chunk".to_string();
            return result;
        };
        if chunk.chunk_type == STRING_POOL_CHUNK {
            if has_pool {
                result.error = "duplicate Android string pool".to_string();
                return result;
            }
            match parse_string_pool(binary_xml, offset, &chunk) {
                Ok(strings) => pool = strings,
                Err(error) => {
                    result.error = error;
                    return result;
                }
            }
            has_pool = true;
        } else if chunk.chunk_type == START_ELEMENT_CHUNK && has_pool {
            let malformed = || "Android XML start element is malformed".to_string();
            if chunk.header_size != 16 || chunk.size < 36 {
                result.error = malformed();
                return result;
            }
            let (
                Some(tag_index),
                Some(attribute_start),
                Some(attribute_size),
                Some(attribute_count),
            ) = (
                u32_at(binary_xml, offset + 20),
                u16_at(binary_xml, offset + 24),
                u16_at(binary_xml, offset + 26),
                u16_at(binary_xml, offset + 28),
            )
            else {
                result.error = malformed();
                return result;
            };
            if attribute_size < 20 {
                result.error = malformed();
                return result;
            }
            let tag = pool_string(&pool, tag_index);
            if tag != Some("manifest") {
                offset += chunk.size;
                continue;
            }
            let attributes = offset + 16 + attribute_start as usize;
            if attributes > offset + chunk.size
                || attribute_count as usize * attribute_size as usize
                    > offset + chunk.size - attributes
            {
                result.error = "Android manifest attributes exceed their chunk".to_string();
                return result;
            }
            for index in 0..attribute_count as usize {
                let attribute = attributes + index * attribute_size as usize;
                let (Some(name_index), Some(raw_index), Some(typed_data)) = (
                    u32_at(binary_xml, attribute + 4),
                    u32_at(binary_xml, attribute + 8),
                    u32_at(binary_xml, attribute + 16),
                ) else {
                    result.error = "Android manifest attribute is truncated".to_string();
                    return result;
                };
                let Some(name) = pool_string(&pool, name_index) else {
                    continue;
                };
                let data_type = binary_xml[attribute + 15];
                let mut value = pool_string(&pool, raw_index);
                if value.is_none() && data_type == TYPE_STRING {
                    value = pool_string(&pool, typed_data);
                }
                match (name, value) {
                    ("package", Some(value)) => result.package_name = value.to_string(),
                    ("versionName", Some(value)) => result.version_name = value.to_string(),
                    ("split", Some(value)) => result.split_name = value.to_string(),
                    ("versionCode", _) if (0x10..=0x1f).contains(&data_type) => {
                        result.version_code = typed_data as u64
                    }
                    _ => {}
                }
            }
            if result.package_name.is_empty() || result.version_code == 0 {
                result.error = "Android manifest has no package or versionCode".to_string();
            }
            return result;
        }
        offset += chunk.size;
    }
    result.error = "Android manifest element is missing".to_string();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestAttribute {
        name: u32,
        raw: u32,
        data_type: u8,
        data: u32,
    }

    /// Builds a binary AXML document with one string pool and one <manifest>
    /// start element. `utf8` selects the string pool encoding.
    fn build_manifest(utf8: bool, attributes: &[TestAttribute]) -> Vec<u8> {
        let strings = [
            "manifest",
            "package",
            "com.roblox.client",
            "versionName",
            "2.749.0",
            "versionCode",
            "split",
            "config.arm64_v8a",
        ];
        // string pool
        let header_size = 28usize;
        let strings_start = header_size + strings.len() * 4;
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        for string in strings {
            offsets.push(data.len() as u32);
            if utf8 {
                data.push(string.len() as u8); // character length
                data.push(string.len() as u8); // byte length
                data.extend_from_slice(string.as_bytes());
                data.push(0);
            } else {
                data.extend_from_slice(&(string.len() as u16).to_le_bytes());
                for unit in string.encode_utf16() {
                    data.extend_from_slice(&unit.to_le_bytes());
                }
                data.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        let pool_size = strings_start + data.len();
        let mut pool = Vec::new();
        pool.extend_from_slice(&STRING_POOL_CHUNK.to_le_bytes());
        pool.extend_from_slice(&(header_size as u16).to_le_bytes());
        pool.extend_from_slice(&(pool_size as u32).to_le_bytes());
        pool.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // style count
        pool.extend_from_slice(&(if utf8 { UTF8_FLAG } else { 0 }).to_le_bytes());
        pool.extend_from_slice(&(strings_start as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // styles start
        for offset in offsets {
            pool.extend_from_slice(&offset.to_le_bytes());
        }
        pool.extend_from_slice(&data);

        // start element for <manifest>
        let attribute_start = 20u16;
        let attribute_size = 20u16;
        let element_size = 36 + attributes.len() * attribute_size as usize;
        let mut element = Vec::new();
        element.extend_from_slice(&START_ELEMENT_CHUNK.to_le_bytes());
        element.extend_from_slice(&16u16.to_le_bytes());
        element.extend_from_slice(&(element_size as u32).to_le_bytes());
        element.extend_from_slice(&0u32.to_le_bytes()); // line number
        element.extend_from_slice(&NO_INDEX.to_le_bytes()); // comment
        element.extend_from_slice(&NO_INDEX.to_le_bytes()); // namespace
        element.extend_from_slice(&0u32.to_le_bytes()); // tag name = "manifest"
        element.extend_from_slice(&attribute_start.to_le_bytes());
        element.extend_from_slice(&attribute_size.to_le_bytes());
        element.extend_from_slice(&(attributes.len() as u16).to_le_bytes());
        element.extend_from_slice(&0u16.to_le_bytes()); // id index
        element.extend_from_slice(&0u16.to_le_bytes()); // class index
        element.extend_from_slice(&0u16.to_le_bytes()); // style index
        for attribute in attributes {
            element.extend_from_slice(&NO_INDEX.to_le_bytes()); // namespace
            element.extend_from_slice(&attribute.name.to_le_bytes());
            element.extend_from_slice(&attribute.raw.to_le_bytes());
            element.extend_from_slice(&8u16.to_le_bytes()); // typed value size
            element.push(0); // res0
            element.push(attribute.data_type);
            element.extend_from_slice(&attribute.data.to_le_bytes());
        }

        let total = 8 + pool.len() + element.len();
        let mut document = Vec::new();
        document.extend_from_slice(&XML_CHUNK.to_le_bytes());
        document.extend_from_slice(&8u16.to_le_bytes());
        document.extend_from_slice(&(total as u32).to_le_bytes());
        document.extend_from_slice(&pool);
        document.extend_from_slice(&element);
        document
    }

    #[test]
    fn parses_utf8_manifest_identity() {
        let document = build_manifest(
            true,
            &[
                TestAttribute {
                    name: 1,
                    raw: 2,
                    data_type: TYPE_STRING,
                    data: 2,
                },
                TestAttribute {
                    name: 3,
                    raw: 4,
                    data_type: TYPE_STRING,
                    data: 4,
                },
                TestAttribute {
                    name: 5,
                    raw: NO_INDEX,
                    data_type: 0x10,
                    data: 24086,
                },
                TestAttribute {
                    name: 6,
                    raw: 7,
                    data_type: TYPE_STRING,
                    data: 7,
                },
            ],
        );
        let identity = parse_android_manifest(&document);
        assert!(identity.is_ok(), "{}", identity.error);
        assert_eq!(identity.package_name, "com.roblox.client");
        assert_eq!(identity.version_name, "2.749.0");
        assert_eq!(identity.version_code, 24086);
        assert_eq!(identity.split_name, "config.arm64_v8a");
    }

    #[test]
    fn parses_utf16_manifest_identity() {
        let document = build_manifest(
            false,
            &[
                TestAttribute {
                    name: 1,
                    raw: 2,
                    data_type: TYPE_STRING,
                    data: 2,
                },
                TestAttribute {
                    name: 5,
                    raw: NO_INDEX,
                    data_type: 0x11,
                    data: 749,
                },
            ],
        );
        let identity = parse_android_manifest(&document);
        assert!(identity.is_ok(), "{}", identity.error);
        assert_eq!(identity.package_name, "com.roblox.client");
        assert_eq!(identity.version_code, 749);
        assert!(identity.version_name.is_empty());
    }

    #[test]
    fn rejects_invalid_documents() {
        assert_eq!(
            parse_android_manifest(b"not xml").error,
            "AndroidManifest.xml is not valid binary XML"
        );
        // manifest element without attributes
        let document = build_manifest(true, &[]);
        let identity = parse_android_manifest(&document);
        assert_eq!(
            identity.error,
            "Android manifest has no package or versionCode"
        );
        // truncated document
        let document = build_manifest(true, &[]);
        assert!(!parse_android_manifest(&document[..10]).is_ok());
    }

    #[test]
    fn missing_version_code_is_an_error() {
        let document = build_manifest(
            true,
            &[TestAttribute {
                name: 1,
                raw: 2,
                data_type: TYPE_STRING,
                data: 2,
            }],
        );
        assert_eq!(
            parse_android_manifest(&document).error,
            "Android manifest has no package or versionCode"
        );
    }
}
