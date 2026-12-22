// SPDX-License-Identifier: Apache-2.0

//! Nightcap-compatible host display and window size handoff.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplaySize {
    pub width: i32,
    pub height: i32,
}

impl Default for DisplaySize {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
        }
    }
}

pub const DISPLAY_SIZE_ENVIRONMENT: &str = "MOCKTAIL_DISPLAY_SIZE_INTERNAL";
pub const WINDOW_SIZE_ENVIRONMENT: &str = "MOCKTAIL_WINDOW_SIZE_INTERNAL";

pub fn parse(value: Option<&str>) -> DisplaySize {
    (|| {
        let value = value?;
        let bytes = value.as_bytes();
        let mut cursor = 0;
        let mut parts = [0i64; 2];
        for (index, part) in parts.iter_mut().enumerate() {
            if bytes.get(cursor).is_none_or(|byte| !byte.is_ascii_digit()) {
                return None;
            }
            let mut parsed = 0i64;
            while let Some(byte) = bytes.get(cursor).filter(|byte| byte.is_ascii_digit()) {
                parsed = parsed.checked_mul(10)?.checked_add((*byte - b'0') as i64)?;
                if parsed > i32::MAX as i64 {
                    return None;
                }
                cursor += 1;
            }
            if parsed == 0 {
                return None;
            }
            *part = parsed;
            if index == 0 {
                if bytes.get(cursor) != Some(&b'x') {
                    return None;
                }
                cursor += 1;
            }
        }
        if cursor != bytes.len() {
            return None;
        }
        Some(DisplaySize {
            width: parts[0] as i32,
            height: parts[1] as i32,
        })
    })()
    .unwrap_or_default()
}

pub fn display_size() -> DisplaySize {
    parse(std::env::var(DISPLAY_SIZE_ENVIRONMENT).ok().as_deref())
}

// The live size, packed as width << 32 | height; 0 until a window exists.
static LIVE_WINDOW: AtomicU64 = AtomicU64::new(0);

pub fn set_window_size(size: DisplaySize) {
    LIVE_WINDOW.store(
        (size.width as u64) << 32 | size.height as u64,
        Ordering::Release,
    );
}

pub fn window_size() -> DisplaySize {
    let live = LIVE_WINDOW.load(Ordering::Acquire);
    if live != 0 {
        return DisplaySize {
            width: (live >> 32) as i32,
            height: live as u32 as i32,
        };
    }
    parse(std::env::var(WINDOW_SIZE_ENVIRONMENT).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dimensions_and_rejects_malformed_values() {
        assert_eq!(
            parse(Some("3440x1440")),
            DisplaySize {
                width: 3440,
                height: 1440
            }
        );
        assert_eq!(
            parse(Some("1280x720")),
            DisplaySize {
                width: 1280,
                height: 720
            }
        );
        for value in [
            None,
            Some(""),
            Some("3440"),
            Some("3440x"),
            Some("x1440"),
            Some("3440x1440junk"),
            Some("-3440x1440"),
            Some("0x1440"),
            Some("2147483648x1440"),
        ] {
            assert_eq!(parse(value), DisplaySize::default(), "value: {value:?}");
        }
    }
}
