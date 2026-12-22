// SPDX-License-Identifier: Apache-2.0

//! Plays Roblox's sound, ported from Nightcap's fmod_java_audio_runtime.cc.
//!
//! Without Android's native audio APIs, Roblox's sound engine (FMOD) falls back
//! to a Java `AudioDevice`: it opens one and writes finished blocks to it from
//! its own thread. PulseAudio's simple client blocks a write for as long as
//! Android's AudioTrack would, so FMOD's thread needs no queue in between.
//! PipeWire serves the same client.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::jni_ffi::{JValue, JniEnv};
use super::jni_runtime::JniRuntime;
use crate::logger::{info, warn};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Direction {
    Play = 1,
    Record = 2,
}

const DEVICE_CLASS: &str = "org/fmod/AudioDevice";
const MAXIMUM_BUFFER: usize = 4 * 1024 * 1024;
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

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
                    unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int,
                >(find(c"pa_simple_write")?),
                read: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int,
                >(find(c"pa_simple_read")?),
                free: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(find(
                    c"pa_simple_free",
                )?),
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    channels: u8,
    rate: u32,
    /// Bytes FMOD wants queued.
    buffer: u32,
}

impl Format {
    /// Accepts what Android's AudioTrack does.
    pub fn new(channels: i32, rate: i32, block_frames: i32, blocks: i32) -> Option<Format> {
        let is_valid = matches!(channels, 1 | 2 | 6 | 8)
            && (4_000..=192_000).contains(&rate)
            && block_frames > 0
            && blocks > 0;
        let buffer = (channels as usize * 2)
            .checked_mul(block_frames.max(0) as usize)?
            .checked_mul(blocks.max(0) as usize)?;
        (is_valid && buffer <= MAXIMUM_BUFFER).then_some(Format {
            channels: channels as u8,
            rate: rate as u32,
            buffer: buffer as u32,
        })
    }

    pub fn frame_size(&self) -> usize {
        usize::from(self.channels) * 2
    }

    fn duration(&self, bytes: usize) -> Duration {
        let frames = (bytes / self.frame_size()) as u64;
        Duration::from_nanos(frames * 1_000_000_000 / u64::from(self.rate))
    }
}

/// The device config.yaml names, or none for the system's default.
fn device_name(direction: Direction) -> Option<&'static CStr> {
    static OUTPUT: OnceLock<Option<CString>> = OnceLock::new();
    static INPUT: OnceLock<Option<CString>> = OnceLock::new();
    let (name, path) = match direction {
        Direction::Play => (&OUTPUT, "audio.output_device"),
        Direction::Record => (&INPUT, "audio.input_device"),
    };
    name.get_or_init(|| {
        let config = crate::config::load_text();
        crate::yamlcfg::get(&config, path)
            .filter(|device| !device.is_empty() && device != "default")
            .and_then(|device| CString::new(device).ok())
    })
    .as_deref()
}

struct Stream(*mut c_void);

// The simple client may move between threads, but not be shared; the device's
// lock sees to that.
unsafe impl Send for Stream {}

impl Stream {
    fn open(pulse: &Pulse, format: &Format, direction: Direction) -> Result<Stream, String> {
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
        let device = device_name(direction);
        let stream = unsafe {
            (pulse.new)(
                std::ptr::null(),
                c"Tophat".as_ptr(),
                direction as c_int,
                device.map_or(std::ptr::null(), |device| device.as_ptr()),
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

    fn write(&self, pulse: &Pulse, bytes: &[i8]) -> Result<(), String> {
        let mut error = 0;
        let result =
            unsafe { (pulse.write)(self.0, bytes.as_ptr().cast(), bytes.len(), &mut error) };
        if result < 0 {
            return Err(pulse.describe(error));
        }
        Ok(())
    }

    fn read(&self, pulse: &Pulse, bytes: &mut [i8]) -> Result<(), String> {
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

struct Output {
    stream: Option<Stream>,
    retry_at: Option<Instant>,
}

pub struct Device {
    format: Format,
    direction: Direction,
    closed: AtomicBool,
    output: Mutex<Output>,
}

pub fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Device {
    pub fn new(format: Format, direction: Direction) -> Device {
        let device = Device {
            format,
            direction,
            closed: AtomicBool::new(false),
            output: Mutex::new(Output {
                stream: None,
                retry_at: None,
            }),
        };
        device.connect(&mut lock(&device.output));
        device
    }

    fn name(&self) -> &'static str {
        match self.direction {
            Direction::Play => "Sound",
            Direction::Record => "Microphone",
        }
    }

    fn connect(&self, output: &mut Output) {
        let Some(pulse) = Pulse::get() else { return };
        match Stream::open(pulse, &self.format, self.direction) {
            Ok(stream) => {
                let Format { channels, rate, .. } = self.format;
                let delay = self.format.duration(self.format.buffer as usize);
                info(&format!(
                    "{}: {channels} channel(s) at {rate} Hz with {} ms of buffer",
                    self.name(),
                    delay.as_millis()
                ));
                output.stream = Some(stream);
                output.retry_at = None;
            }
            Err(error) => {
                if output.retry_at.is_none() {
                    warn(&format!("{} does not work: {error}", self.name()));
                }
                output.retry_at = Some(Instant::now() + RETRY_INTERVAL);
            }
        }
    }

    /// Returns once the sound server took or filled the block. Roblox's clocks
    /// run on these calls, so without a server they take as long as the block
    /// lasts, and a microphone gives silence.
    pub fn transfer(&self, bytes: &mut [i8]) {
        let mut output = lock(&self.output);
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if output.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.connect(&mut output);
        }
        if let (Some(pulse), Some(stream)) = (Pulse::get(), &output.stream) {
            let result = match self.direction {
                Direction::Play => stream.write(pulse, bytes),
                Direction::Record => stream.read(pulse, bytes),
            };
            match result {
                Ok(()) => return,
                Err(error) => {
                    warn(&format!("{} stopped: {error}", self.name()));
                    output.stream = None;
                    output.retry_at = Some(Instant::now());
                }
            }
        }
        drop(output);
        if self.direction == Direction::Record {
            bytes.fill(0);
        }
        std::thread::sleep(self.format.duration(bytes.len()));
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        lock(&self.output).stream = None;
    }
}

static JNI: OnceLock<JniRuntime> = OnceLock::new();
/// Open devices by their Java object.
static DEVICES: Mutex<Option<HashMap<usize, Arc<Device>>>> = Mutex::new(None);

fn replace(object: *mut c_void, device: Option<Arc<Device>>) {
    let previous = {
        let mut devices = lock(&DEVICES);
        let devices = devices.get_or_insert_default();
        match device {
            Some(device) => devices.insert(object as usize, device),
            None => devices.remove(&(object as usize)),
        }
    };
    if let Some(previous) = previous {
        previous.close();
    }
}

unsafe extern "C" fn init(_: *mut JniEnv, object: *mut c_void, args: *const JValue) -> JValue {
    let refused = JValue { z: 0 };
    if args.is_null() {
        return refused;
    }
    let argument = |index| (*args.add(index)).i;
    let Some(format) = Format::new(argument(0), argument(1), argument(2), argument(3)) else {
        warn("Roblox asked for a sound format Tophat cannot play");
        return refused;
    };
    replace(object, Some(Arc::new(Device::new(format, Direction::Play))));
    JValue { z: 1 }
}

unsafe extern "C" fn write(_: *mut JniEnv, object: *mut c_void, args: *const JValue) -> JValue {
    thread_local! {
        static BLOCK: std::cell::RefCell<Vec<i8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let device = lock(&DEVICES)
        .as_ref()
        .and_then(|devices| devices.get(&(object as usize)).cloned());
    if let (Some(device), Some(jni), false) = (device, JNI.get(), args.is_null()) {
        let size = (*args.add(1)).i.max(0) as usize;
        BLOCK.with_borrow_mut(|block| {
            // Other Java calls must not wait for the sound.
            if jni.copy_bytes((*args).l, size, block) {
                device.transfer(block);
            }
        });
    }
    JValue::zero()
}

unsafe extern "C" fn close(_: *mut JniEnv, object: *mut c_void, _: *const JValue) -> JValue {
    replace(object, None);
    JValue::zero()
}

/// Must run before Roblox starts its sound engine.
pub fn install(jni: &JniRuntime) -> Result<(), String> {
    let _ = JNI.set(jni.clone());
    jni.register_method_handler(DEVICE_CLASS, "init", "(IIII)Z", false, init)?;
    jni.register_method_handler(DEVICE_CLASS, "write", "([BI)V", false, write)?;
    jni.register_method_handler(DEVICE_CLASS, "close", "()V", false, close)
}

/// Lets the processor treat vanishingly small numbers as zero on FMOD's
/// threads. Fading voice effects produce them, and each one costs the processor
/// a slow detour that can fill a core.
#[cfg(target_arch = "x86_64")]
pub fn prepare_thread(name: &CStr) {
    const FLUSH_AND_TREAT_AS_ZERO: u32 = 1 << 15 | 1 << 6;
    let is_mixing = matches!(
        name.to_bytes(),
        b"FMOD mixer thread"
            | b"FMOD feeder thread"
            | b"FMOD Convolution thread"
            | b"FMOD Worker Thread"
    );
    if is_mixing {
        let mut control = 0_u32;
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &mut control, options(nostack));
            control |= FLUSH_AND_TREAT_AS_ZERO;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &control, options(nostack));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_formats_android_accepts_are_played() {
        let format = Format::new(2, 48_000, 512, 4).unwrap();
        assert_eq!(format.buffer, 8192);
        assert_eq!(format.duration(1920), Duration::from_millis(10));
        for bad in [
            (3, 48_000, 512, 4),
            (2, 0, 512, 4),
            (2, 48_000, 0, 4),
            (2, 48_000, 512, -1),
            (8, 48_000, i32::MAX, i32::MAX),
        ] {
            assert_eq!(Format::new(bad.0, bad.1, bad.2, bad.3), None, "{bad:?}");
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn mixing_threads_flush_tiny_numbers() {
        let halves = || std::hint::black_box(f32::MIN_POSITIVE) * std::hint::black_box(0.5);
        std::thread::spawn(move || {
            prepare_thread(c"Other");
            assert!(halves() > 0.0);
            prepare_thread(c"FMOD mixer thread");
            assert_eq!(halves(), 0.0);
        })
        .join()
        .unwrap();
    }
}
