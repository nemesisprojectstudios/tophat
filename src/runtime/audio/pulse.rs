// SPDX-License-Identifier: Apache-2.0

//! Sound through PulseAudio's simple client, which PipeWire also serves. It
//! blocks a write for as long as Android's AudioTrack would.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

use super::{device_name, Direction, Format};
use crate::logger::warn;

#[repr(C)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct ChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
struct BufferAttributes {
    maximum: u32,
    target: u32,
    before_start: u32,
    minimum_request: u32,
    fragment: u32,
}

const SIGNED_16_LITTLE_ENDIAN: c_int = 3;
/// Android's channel order.
const WAVE_ORDER: c_int = 3;
const SERVER_DEFAULT: u32 = u32::MAX;

type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const ChannelMap,
    *const BufferAttributes,
    *mut c_int,
) -> *mut c_void;

struct Pulse {
    new: New,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int,
    read: unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
    map: unsafe extern "C" fn(*mut ChannelMap, u32, c_int) -> *mut ChannelMap,
    error: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl Pulse {
    fn get() -> Option<&'static Pulse> {
        static PULSE: OnceLock<Option<Pulse>> = OnceLock::new();
        PULSE
            .get_or_init(|| {
                let pulse = Pulse::open();
                if pulse.is_none() {
                    warn("There is no sound: libpulse-simple.so.0 is missing (Arch: libpulse)");
                }
                pulse
            })
            .as_ref()
    }

    fn open() -> Option<Pulse> {
        let library = unsafe { libc::dlopen(c"libpulse-simple.so.0".as_ptr(), libc::RTLD_NOW) };
        if library.is_null() {
            return None;
        }
        // Also finds libpulse's functions, which the library depends on.
        let find = |name: &CStr| {
            let address = unsafe { libc::dlsym(library, name.as_ptr()) };
            (!address.is_null()).then_some(address)
        };
        unsafe {
            Some(Pulse {
                new: std::mem::transmute::<*mut c_void, New>(find(c"pa_simple_new")?),
                write: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(
                        *mut c_void,
                        *const c_void,
                        usize,
                        *mut c_int,
                    ) -> c_int,
                >(find(c"pa_simple_write")?),
                read: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int,
                >(find(c"pa_simple_read")?),
                free: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(
                    find(c"pa_simple_free")?,
                ),
                map: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut ChannelMap, u32, c_int) -> *mut ChannelMap,
                >(find(c"pa_channel_map_init_auto")?),
                error: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(c_int) -> *const c_char,
                >(find(c"pa_strerror")?),
            })
        }
    }

    fn describe(&self, error: c_int) -> String {
        let text = unsafe { (self.error)(error) };
        if text.is_null() {
            return format!("error {error}");
        }
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }
}

pub struct Stream(*mut c_void);

// The simple client may move between threads, but not be shared; the device's
// lock sees to that.
unsafe impl Send for Stream {}

impl Stream {
    /// `None` when the client library is missing, which is reported once.
    pub fn open(format: &Format, direction: Direction) -> Option<Result<Stream, String>> {
        Some(Stream::connect(Pulse::get()?, format, direction))
    }

    fn connect(pulse: &Pulse, format: &Format, direction: Direction) -> Result<Stream, String> {
        let spec = SampleSpec {
            format: SIGNED_16_LITTLE_ENDIAN,
            rate: format.rate,
            channels: format.channels,
        };
        let mut map = ChannelMap {
            channels: 0,
            map: [0; 32],
        };
        let map = unsafe { (pulse.map)(&mut map, u32::from(format.channels), WAVE_ORDER) };
        let buffer = BufferAttributes {
            maximum: SERVER_DEFAULT,
            target: format.buffer,
            before_start: SERVER_DEFAULT,
            minimum_request: SERVER_DEFAULT,
            // How much a microphone collects before handing it over.
            fragment: format.buffer / 4,
        };
        let mut error = 0;
        let device = device_name(direction).and_then(|name| CString::new(name).ok());
        let stream = unsafe {
            (pulse.new)(
                std::ptr::null(),
                c"Tophat".as_ptr(),
                direction as c_int,
                device.as_ref().map_or(std::ptr::null(), |device| device.as_ptr()),
                c"Roblox".as_ptr(),
                &spec,
                map,
                &buffer,
                &mut error,
            )
        };
        if stream.is_null() {
            return Err(pulse.describe(error));
        }
        Ok(Stream(stream))
    }

    pub fn write(&mut self, bytes: &[i8]) -> Result<(), String> {
        let Some(pulse) = Pulse::get() else { return Ok(()) };
        let mut error = 0;
        let result =
            unsafe { (pulse.write)(self.0, bytes.as_ptr().cast(), bytes.len(), &mut error) };
        if result < 0 {
            return Err(pulse.describe(error));
        }
        Ok(())
    }

    pub fn read(&mut self, bytes: &mut [i8]) -> Result<(), String> {
        let Some(pulse) = Pulse::get() else { return Ok(()) };
        let mut error = 0;
        let result =
            unsafe { (pulse.read)(self.0, bytes.as_mut_ptr().cast(), bytes.len(), &mut error) };
        if result < 0 {
            return Err(pulse.describe(error));
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(pulse) = Pulse::get() {
            unsafe { (pulse.free)(self.0) };
        }
    }
}
