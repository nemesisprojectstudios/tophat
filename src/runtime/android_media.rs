// SPDX-License-Identifier: Apache-2.0

//! Headless MediaNDK and image-reader compatibility stubs.

#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;

pub const AMEDIA_OK: i32 = 0;
pub const AMEDIA_ERROR_UNKNOWN: i32 = -10000;
pub const AMEDIA_ERROR_INVALID_PARAMETER: i32 = -10007;

struct MediaFormat {
    ints: HashMap<String, i32>,
    floats: HashMap<String, f32>,
    strings: HashMap<String, String>,
    buffers: HashMap<String, Vec<u8>>,
    text: CString,
}

impl MediaFormat {
    fn new() -> Self {
        Self {
            ints: HashMap::new(),
            floats: HashMap::new(),
            strings: HashMap::new(),
            buffers: HashMap::new(),
            text: CString::new("{}").unwrap(),
        }
    }
}

fn name(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub extern "sysv64" fn AMediaFormat_new() -> *mut c_void {
    Box::into_raw(Box::new(MediaFormat::new())).cast()
}

pub unsafe extern "sysv64" fn AMediaFormat_delete(format: *mut c_void) -> c_int {
    if !format.is_null() {
        drop(Box::from_raw(format.cast::<MediaFormat>()));
    }
    AMEDIA_OK
}

pub unsafe extern "sysv64" fn AMediaFormat_getInt32(
    format: *mut c_void,
    key: *const c_char,
    output: *mut i32,
) -> bool {
    let (Some(format), Some(key)) = (format.cast::<MediaFormat>().as_ref(), name(key)) else {
        return false;
    };
    let Some(value) = format.ints.get(&key) else {
        return false;
    };
    if !output.is_null() {
        *output = *value;
    }
    true
}

pub unsafe extern "sysv64" fn AMediaFormat_getBuffer(
    format: *mut c_void,
    key: *const c_char,
    data: *mut *mut c_void,
    size: *mut usize,
) -> bool {
    let (Some(format), Some(key)) = (format.cast::<MediaFormat>().as_ref(), name(key)) else {
        return false;
    };
    let Some(value) = format.buffers.get(&key) else {
        return false;
    };
    if !data.is_null() {
        *data = value.as_ptr() as *mut c_void;
    }
    if !size.is_null() {
        *size = value.len();
    }
    true
}

pub unsafe extern "sysv64" fn AMediaFormat_setInt32(
    format: *mut c_void,
    key: *const c_char,
    value: i32,
) {
    if let (Some(format), Some(key)) = (format.cast::<MediaFormat>().as_mut(), name(key)) {
        format.ints.insert(key, value);
    }
}

pub unsafe extern "sysv64" fn AMediaFormat_setFloat(
    format: *mut c_void,
    key: *const c_char,
    value: f32,
) {
    if let (Some(format), Some(key)) = (format.cast::<MediaFormat>().as_mut(), name(key)) {
        format.floats.insert(key, value);
    }
}

pub unsafe extern "sysv64" fn AMediaFormat_setString(
    format: *mut c_void,
    key: *const c_char,
    value: *const c_char,
) {
    if let (Some(format), Some(key), Some(value)) = (
        format.cast::<MediaFormat>().as_mut(),
        name(key),
        name(value),
    ) {
        format.strings.insert(key, value);
    }
}

pub unsafe extern "sysv64" fn AMediaFormat_setBuffer(
    format: *mut c_void,
    key: *const c_char,
    data: *const c_void,
    size: usize,
) {
    let (Some(format), Some(key)) = (format.cast::<MediaFormat>().as_mut(), name(key)) else {
        return;
    };
    let bytes = if data.is_null() {
        Vec::new()
    } else {
        std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec()
    };
    format.buffers.insert(key, bytes);
}

pub unsafe extern "sysv64" fn AMediaFormat_toString(format: *mut c_void) -> *const c_char {
    let Some(format) = format.cast::<MediaFormat>().as_mut() else {
        return c"{}".as_ptr();
    };
    let mut entries: Vec<String> = format
        .strings
        .iter()
        .map(|(key, value)| format!("{key}={value}, "))
        .collect();
    let mut ints: Vec<_> = format.ints.iter().collect();
    ints.sort_by(|a, b| a.0.cmp(b.0));
    entries.extend(
        ints.into_iter()
            .map(|(key, value)| format!("{key}={value}, ")),
    );
    let text = CString::new(format!("{{{}}}", entries.concat())).unwrap();
    format.text = text;
    format.text.as_ptr()
}

pub extern "sysv64" fn AMediaCodec_createDecoderByType(_mime: *const c_char) -> *mut c_void {
    ptr::null_mut()
}

pub extern "sysv64" fn AMediaCodec_createEncoderByType(_mime: *const c_char) -> *mut c_void {
    ptr::null_mut()
}

pub extern "sysv64" fn AMediaCodec_createCodecByName(_name: *const c_char) -> *mut c_void {
    ptr::null_mut()
}

pub extern "sysv64" fn AMediaCodec_configure(
    _codec: *mut c_void,
    _format: *const c_void,
    _surface: *mut c_void,
    _crypto: *mut c_void,
    _flags: u32,
) -> c_int {
    AMEDIA_ERROR_UNKNOWN
}

pub extern "sysv64" fn AMediaCodec_start(_codec: *mut c_void) -> c_int {
    AMEDIA_ERROR_UNKNOWN
}

pub extern "sysv64" fn AMediaCodec_stop(_codec: *mut c_void) -> c_int {
    AMEDIA_OK
}

pub extern "sysv64" fn AMediaCodec_flush(_codec: *mut c_void) -> c_int {
    AMEDIA_OK
}

pub extern "sysv64" fn AMediaCodec_delete(_codec: *mut c_void) -> c_int {
    AMEDIA_OK
}

pub extern "sysv64" fn AMediaCodec_getInputBuffer(
    _codec: *mut c_void,
    _index: usize,
    _size: *mut usize,
) -> *mut u8 {
    ptr::null_mut()
}

pub extern "sysv64" fn AMediaCodec_getOutputBuffer(
    _codec: *mut c_void,
    _index: usize,
    _size: *mut usize,
) -> *mut u8 {
    ptr::null_mut()
}

pub extern "sysv64" fn AMediaCodec_dequeueInputBuffer(
    _codec: *mut c_void,
    _timeout_us: i64,
) -> isize {
    -1
}

pub extern "sysv64" fn AMediaCodec_dequeueOutputBuffer(
    _codec: *mut c_void,
    _info: *mut c_void,
    _timeout_us: i64,
) -> isize {
    -1
}

pub extern "sysv64" fn AMediaCodec_queueInputBuffer(
    _codec: *mut c_void,
    _index: usize,
    _offset: i64,
    _size: usize,
    _time_us: u64,
    _flags: u32,
) -> c_int {
    AMEDIA_ERROR_UNKNOWN
}

pub extern "sysv64" fn AMediaCodec_releaseOutputBuffer(
    _codec: *mut c_void,
    _index: usize,
    _render: bool,
) -> c_int {
    AMEDIA_OK
}

pub extern "sysv64" fn AMediaCodec_getOutputFormat(_codec: *mut c_void) -> *mut c_void {
    AMediaFormat_new()
}

pub static mut AMEDIAFORMAT_KEY_MIME: *const c_char = c"mime".as_ptr();
pub static mut AMEDIAFORMAT_KEY_WIDTH: *const c_char = c"width".as_ptr();
pub static mut AMEDIAFORMAT_KEY_HEIGHT: *const c_char = c"height".as_ptr();
pub static mut AMEDIAFORMAT_KEY_BIT_RATE: *const c_char = c"bitrate".as_ptr();
pub static mut AMEDIAFORMAT_KEY_FRAME_RATE: *const c_char = c"frame-rate".as_ptr();
pub static mut AMEDIAFORMAT_KEY_COLOR_FORMAT: *const c_char = c"color-format".as_ptr();
pub static mut AMEDIAFORMAT_KEY_CHANNEL_COUNT: *const c_char = c"channel-count".as_ptr();
pub static mut AMEDIAFORMAT_KEY_SAMPLE_RATE: *const c_char = c"sample-rate".as_ptr();
pub static mut AMEDIAFORMAT_KEY_I_FRAME_INTERVAL: *const c_char = c"i-frame-interval".as_ptr();
pub static mut AMEDIAFORMAT_KEY_STRIDE: *const c_char = c"stride".as_ptr();

pub extern "sysv64" fn AImageReader_newWithUsage(
    _width: i32,
    _height: i32,
    _format: i32,
    _usage: u64,
    _reserved: i32,
    reader: *mut *mut c_void,
) -> c_int {
    if !reader.is_null() {
        unsafe { *reader = ptr::null_mut() };
    }
    AMEDIA_ERROR_UNKNOWN
}

pub extern "sysv64" fn AImageReader_delete(_reader: *mut c_void) {}

pub unsafe extern "sysv64" fn AImageReader_getWindow(
    _reader: *mut c_void,
    window: *mut *mut c_void,
) -> c_int {
    if !window.is_null() {
        *window = ptr::null_mut();
    }
    AMEDIA_ERROR_INVALID_PARAMETER
}

pub unsafe extern "sysv64" fn AImageReader_acquireNextImage(
    _reader: *mut c_void,
    image: *mut *mut c_void,
) -> c_int {
    if !image.is_null() {
        *image = ptr::null_mut();
    }
    AMEDIA_ERROR_INVALID_PARAMETER
}

pub extern "sysv64" fn AImage_delete(_image: *mut c_void) {}

pub unsafe extern "sysv64" fn AImage_getHardwareBuffer(
    _image: *const c_void,
    buffer: *mut *mut c_void,
) -> c_int {
    if !buffer.is_null() {
        *buffer = ptr::null_mut();
    }
    AMEDIA_ERROR_INVALID_PARAMETER
}

pub unsafe extern "sysv64" fn AImage_getTimestamp(
    _image: *const c_void,
    timestamp: *mut i64,
) -> c_int {
    if !timestamp.is_null() {
        *timestamp = 0;
    }
    AMEDIA_ERROR_INVALID_PARAMETER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_store_typed_values_and_buffers() {
        unsafe {
            let format = AMediaFormat_new();
            AMediaFormat_setInt32(format, c"width".as_ptr(), 1280);
            AMediaFormat_setString(format, c"mime".as_ptr(), c"video/raw".as_ptr());
            let bytes = [1_u8, 2, 3];
            AMediaFormat_setBuffer(format, c"csd-0".as_ptr(), bytes.as_ptr().cast(), 3);
            let mut width = 0;
            assert!(AMediaFormat_getInt32(format, c"width".as_ptr(), &mut width));
            assert_eq!(width, 1280);
            let mut data = ptr::null_mut();
            let mut size = 0;
            assert!(AMediaFormat_getBuffer(
                format,
                c"csd-0".as_ptr(),
                &mut data,
                &mut size
            ));
            assert_eq!(size, 3);
            assert_eq!(std::slice::from_raw_parts(data.cast::<u8>(), size), bytes);
            assert!(!AMediaFormat_toString(format).is_null());
            assert_eq!(AMediaFormat_delete(format), AMEDIA_OK);
        }
    }

    #[test]
    fn unsupported_codecs_and_images_fail_explicitly() {
        unsafe {
            assert!(AMediaCodec_createDecoderByType(c"video/avc".as_ptr()).is_null());
            assert_eq!(AMediaCodec_start(ptr::null_mut()), AMEDIA_ERROR_UNKNOWN);
            let mut reader = ptr::dangling_mut::<c_void>();
            assert_eq!(
                AImageReader_newWithUsage(1, 1, 1, 0, 0, &mut reader),
                AMEDIA_ERROR_UNKNOWN
            );
            assert!(reader.is_null());
            let mut timestamp = 1;
            assert_eq!(
                AImage_getTimestamp(ptr::null(), &mut timestamp),
                AMEDIA_ERROR_INVALID_PARAMETER
            );
            assert_eq!(timestamp, 0);
        }
    }
}
