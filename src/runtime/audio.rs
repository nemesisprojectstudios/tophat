// SPDX-License-Identifier: Apache-2.0

//! Plays Roblox's sound, ported from Nightcap's fmod_java_audio_runtime.cc.
//!
//! Without Android's native audio APIs, Roblox's sound engine (FMOD) falls back
//! to a Java `AudioDevice`: it opens one and writes finished blocks to it from
//! its own thread. A write blocks for as long as Android's AudioTrack would, so
//! FMOD's thread needs no queue in between.

#[cfg(unix)]
mod pulse;
#[cfg(windows)]
#[path = "windows/wasapi.rs"]
mod wasapi;
#[cfg(unix)]
use pulse::Stream;
#[cfg(windows)]
use wasapi::Stream;

use std::collections::HashMap;
use std::ffi::c_void;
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
fn device_name(direction: Direction) -> Option<&'static str> {
    static OUTPUT: OnceLock<Option<String>> = OnceLock::new();
    static INPUT: OnceLock<Option<String>> = OnceLock::new();
    let (name, path) = match direction {
        Direction::Play => (&OUTPUT, "audio.output_device"),
        Direction::Record => (&INPUT, "audio.input_device"),
    };
    name.get_or_init(|| {
        let config = crate::config::load_text();
        crate::yamlcfg::get(&config, path)
            .filter(|device| !device.is_empty() && device != "default")
    })
    .as_deref()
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
        let Some(stream) = Stream::open(&self.format, self.direction) else {
            return;
        };
        match stream {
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
        if let Some(stream) = &mut output.stream {
            let result = match self.direction {
                Direction::Play => stream.write(bytes),
                Direction::Record => stream.read(bytes),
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

unsafe extern "sysv64" fn init(_: *mut JniEnv, object: *mut c_void, args: *const JValue) -> JValue {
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

unsafe extern "sysv64" fn write(
    _: *mut JniEnv,
    object: *mut c_void,
    args: *const JValue,
) -> JValue {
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

unsafe extern "sysv64" fn close(_: *mut JniEnv, object: *mut c_void, _: *const JValue) -> JValue {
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
pub fn prepare_thread(name: &std::ffi::CStr) {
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
