// SPDX-License-Identifier: Apache-2.0

//! Sound through WASAPI, which every Windows since Vista has. Windows converts
//! the format and mixes with other programs.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::core::{GUID, HRESULT, PWSTR};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::{device_name, Direction, Format};

const ENUMERATOR_CLASS: GUID = GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const ENUMERATOR: GUID = GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
const CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const RENDER: GUID = GUID::from_u128(0xf294acfc_3146_4483_a7bf_addca7c260e2);
const CAPTURE: GUID = GUID::from_u128(0xc8adbd64_e71e_48a0_a4de_185c395cd317);

const SHARED: i32 = 0;
/// Event-driven, with Windows' own converter at good quality.
const FLAGS: u32 = 0x0004_0000 | 0x8000_0000 | 0x0800_0000;
const ACTIVE: u32 = 1;
const SILENT: u32 = 2;
/// A device that says nothing for this long is gone. Wireless microphones need
/// more than a second to start.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How often a stream looks for a change of Windows' default device.
const DEFAULT_CHECK: Duration = Duration::from_secs(2);

/// A COM object; its functions are called by their place in the table.
struct Object(*mut *const usize);

impl Object {
    /// # Safety
    /// `F` is the type of the function at `slot`.
    unsafe fn function<F: Copy>(&self, slot: usize) -> F {
        std::mem::transmute_copy(&*(*self.0).add(slot))
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        unsafe { self.function::<unsafe extern "system" fn(*mut c_void) -> u32>(2)(self.0.cast()) };
    }
}

macro_rules! call {
    ($object:expr, $slot:literal, ($($type:ty),*), $($argument:expr),*) => {
        $object.function::<unsafe extern "system" fn(*mut c_void, $($type),*) -> HRESULT>($slot)(
            $object.0.cast(), $($argument),*
        )
    };
}

fn check(what: &str, result: HRESULT) -> Result<(), String> {
    if result < 0 {
        return Err(format!("{what} failed ({result:#x})"));
    }
    Ok(())
}

unsafe fn object(
    what: &str,
    get: impl FnOnce(*mut *mut c_void) -> HRESULT,
) -> Result<Object, String> {
    let mut result = null_mut();
    check(what, get(&mut result))?;
    if result.is_null() {
        return Err(format!("{what} gave nothing"));
    }
    Ok(Object(result.cast()))
}

#[repr(C, packed)]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_per_second: u32,
    frame_size: u16,
    bits: u16,
    extra: u16,
    valid_bits: u16,
    speakers: u32,
    kind: GUID,
}

unsafe fn text(value: PWSTR) -> String {
    let length = (0..).take_while(|at| *value.add(*at) != 0).count();
    let result = String::from_utf16_lossy(std::slice::from_raw_parts(value, length));
    CoTaskMemFree(value.cast());
    result
}

#[repr(C)]
struct PropertyKey(GUID, u32);
const FRIENDLY_NAME: PropertyKey =
    PropertyKey(GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), 14);

/// The name that Windows' sound settings show.
unsafe fn friendly_name(device: &Object) -> Option<String> {
    #[repr(C)]
    struct Value {
        kind: u16,
        reserved: [u16; 3],
        text: PWSTR,
        rest: usize,
    }
    const TEXT: u16 = 31;
    let store = object("Device", |out| {
        call!(device, 4, (u32, *mut *mut c_void), 0, out)
    })
    .ok()?;
    let mut value: Value = std::mem::zeroed();
    let result = call!(
        store,
        5,
        (*const PropertyKey, *mut Value),
        &FRIENDLY_NAME,
        &mut value
    );
    (result >= 0 && value.kind == TEXT && !value.text.is_null()).then(|| text(value.text))
}

fn init_com() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    // Fails on a thread that chose the other mode, where these work as well.
    if !DONE.replace(true) {
        unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
    }
}

fn flow(direction: Direction) -> i32 {
    match direction {
        Direction::Play => 0,
        Direction::Record => 1,
    }
}

unsafe fn enumerator() -> Result<Object, String> {
    init_com();
    object("Sound", |out| {
        CoCreateInstance(&ENUMERATOR_CLASS, null_mut(), CLSCTX_ALL, &ENUMERATOR, out)
    })
}

unsafe fn default_endpoint(enumerator: &Object, direction: Direction) -> Result<Object, String> {
    object("Default device", |out| {
        call!(
            enumerator,
            4,
            (i32, i32, *mut *mut c_void),
            flow(direction),
            0,
            out
        )
    })
}

unsafe fn device_id(device: &Object) -> Option<String> {
    let mut id: PWSTR = null_mut();
    let result = call!(device, 5, (*mut PWSTR), &mut id);
    (result >= 0 && !id.is_null()).then(|| text(id))
}

/// The id of the device that Windows plays to or records from right now.
unsafe fn default_id(direction: Direction) -> Option<String> {
    let enumerator = enumerator().ok()?;
    device_id(&default_endpoint(&enumerator, direction).ok()?)
}

/// The device, and its id if Windows' choice gave it to us.
unsafe fn find_device(direction: Direction) -> Result<(Object, Option<String>), String> {
    let enumerator = enumerator()?;
    let flow = flow(direction);
    if let Some(wanted) = device_name(direction) {
        let list = object("Devices", |out| {
            call!(
                enumerator,
                3,
                (i32, u32, *mut *mut c_void),
                flow,
                ACTIVE,
                out
            )
        })?;
        let mut count = 0;
        call!(list, 3, (*mut u32), &mut count);
        for index in 0..count {
            let device = object("Device", |out| {
                call!(list, 4, (u32, *mut *mut c_void), index, out)
            })?;
            if friendly_name(&device).is_some_and(|name| name.eq_ignore_ascii_case(wanted)) {
                return Ok((device, None));
            }
        }
        crate::logger::warn(&format!(
            "There is no sound device \"{wanted}\"; using Windows' choice"
        ));
    }
    let device = default_endpoint(&enumerator, direction)?;
    let id = device_id(&device);
    Ok((device, id))
}

/// Windows moves no stream to another device when its user picks one, so the
/// stream watches for that itself.
struct Follow {
    direction: Direction,
    id: String,
    checked: Instant,
}

fn is_due(checked: Instant, now: Instant) -> bool {
    now.saturating_duration_since(checked) >= DEFAULT_CHECK
}

/// Whether Windows' choice is another device than the one that was opened. No
/// answer is no change: nothing better to move to.
fn has_moved(opened: &str, current: Option<&str>) -> bool {
    current.is_some_and(|current| current != opened)
}

pub struct Stream {
    // Dropped before the client it belongs to.
    service: Object,
    client: Object,
    event: HANDLE,
    frame_size: usize,
    /// Frames the device holds at most.
    capacity: u32,
    is_started: bool,
    /// Recorded bytes that nobody asked for yet.
    recorded: Vec<u8>,
    /// Set if the device is the one that Windows chose.
    follow: Option<Follow>,
}

// Free-threaded COM objects; the device's lock keeps them to one thread at once.
unsafe impl Send for Stream {}

impl Stream {
    pub fn open(format: &Format, direction: Direction) -> Option<Result<Stream, String>> {
        Some(unsafe { Stream::connect(format, direction) })
    }

    unsafe fn connect(format: &Format, direction: Direction) -> Result<Stream, String> {
        let (device, default) = find_device(direction)?;
        let client = object("Audio client", |out| {
            call!(
                device,
                3,
                (*const GUID, u32, *const c_void, *mut *mut c_void),
                &CLIENT,
                CLSCTX_ALL,
                null(),
                out
            )
        })?;
        let frame_size = format.frame_size();
        let wave = WaveFormat {
            tag: 0xfffe,
            channels: format.channels.into(),
            rate: format.rate,
            bytes_per_second: format.rate * frame_size as u32,
            frame_size: frame_size as u16,
            bits: 16,
            extra: 22,
            valid_bits: 16,
            // The order of the channels is the same on Android.
            speakers: match format.channels {
                1 => 0x4,
                2 => 0x3,
                6 => 0x3f,
                _ => 0x63f,
            },
            kind: GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71),
        };
        let ticks = format.duration(format.buffer as usize).as_nanos() as i64 / 100;
        let result = call!(
            client,
            3,
            (i32, u32, i64, i64, *const WaveFormat, *const GUID),
            SHARED,
            FLAGS,
            ticks,
            0,
            &wave,
            null()
        );
        check("Opening the sound device", result)?;
        let mut capacity = 0;
        check("Sound buffer", call!(client, 4, (*mut u32), &mut capacity))?;
        let kind = match direction {
            Direction::Play => &RENDER,
            Direction::Record => &CAPTURE,
        };
        let service = object("Sound service", |out| {
            call!(client, 14, (*const GUID, *mut *mut c_void), kind, out)
        })?;
        let event = CreateEventW(null(), 0, 0, null());
        let mut stream = Stream {
            service,
            client,
            event,
            frame_size,
            capacity,
            is_started: false,
            recorded: Vec::new(),
            follow: default.map(|id| Follow {
                direction,
                id,
                checked: Instant::now(),
            }),
        };
        check("Sound event", call!(stream.client, 13, (HANDLE), event))?;
        if direction == Direction::Record {
            stream.start()?;
        }
        Ok(stream)
    }

    unsafe fn start(&mut self) -> Result<(), String> {
        if !self.is_started {
            check("Starting sound", call!(self.client, 10, (),))?;
            self.is_started = true;
        }
        Ok(())
    }

    unsafe fn wait(&self, since: Instant) -> Result<(), String> {
        if since.elapsed() > TIMEOUT {
            return Err("the device does not answer".to_string());
        }
        WaitForSingleObject(self.event, 50);
        Ok(())
    }

    /// Fails once Windows' choice of device is another one, so that the caller
    /// opens the stream again, on the new device.
    fn check_default(&mut self) -> Result<(), String> {
        let Some(follow) = &mut self.follow else {
            return Ok(());
        };
        let now = Instant::now();
        if !is_due(follow.checked, now) {
            return Ok(());
        }
        follow.checked = now;
        let current = unsafe { default_id(follow.direction) };
        if has_moved(&follow.id, current.as_deref()) {
            return Err("Windows' default sound device changed".to_string());
        }
        Ok(())
    }

    /// Returns once Windows took everything, which paces the caller.
    pub fn write(&mut self, bytes: &[i8]) -> Result<(), String> {
        self.check_default()?;
        let mut rest = bytes;
        let mut since = Instant::now();
        while rest.len() >= self.frame_size {
            unsafe {
                let mut queued = 0;
                check("Sound", call!(self.client, 6, (*mut u32), &mut queued))?;
                let frames = (rest.len() / self.frame_size).min((self.capacity - queued) as usize);
                if frames == 0 {
                    // Full, so it can start without running dry.
                    self.start()?;
                    self.wait(since)?;
                    continue;
                }
                let mut target: *mut i8 = null_mut();
                let result = call!(
                    self.service,
                    3,
                    (u32, *mut *mut i8),
                    frames as u32,
                    &mut target
                );
                check("Sound", result)?;
                let size = frames * self.frame_size;
                std::ptr::copy_nonoverlapping(rest.as_ptr(), target, size);
                check(
                    "Sound",
                    call!(self.service, 4, (u32, u32), frames as u32, 0),
                )?;
                rest = &rest[size..];
                since = Instant::now();
            }
        }
        Ok(())
    }

    /// Returns once the whole block is recorded.
    pub fn read(&mut self, bytes: &mut [i8]) -> Result<(), String> {
        self.check_default()?;
        let mut since = Instant::now();
        while self.recorded.len() < bytes.len() {
            unsafe {
                let (mut data, mut frames, mut flags) = (null_mut::<u8>(), 0, 0);
                let result = call!(
                    self.service,
                    3,
                    (*mut *mut u8, *mut u32, *mut u32, *mut u64, *mut u64),
                    &mut data,
                    &mut frames,
                    &mut flags,
                    null_mut(),
                    null_mut()
                );
                check("Microphone", result)?;
                if frames == 0 {
                    self.wait(since)?;
                    continue;
                }
                let size = frames as usize * self.frame_size;
                if flags & SILENT != 0 {
                    self.recorded.resize(self.recorded.len() + size, 0);
                } else {
                    self.recorded
                        .extend_from_slice(std::slice::from_raw_parts(data, size));
                }
                check("Microphone", call!(self.service, 4, (u32), frames))?;
                since = Instant::now();
            }
        }
        let size = bytes.len();
        for (target, byte) in bytes.iter_mut().zip(self.recorded.drain(..size)) {
            *target = byte as i8;
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            call!(self.client, 11, (),);
            CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_default_device_counts_as_a_change() {
        assert!(!has_moved("{a}", Some("{a}")));
        assert!(has_moved("{a}", Some("{b}")));
        // Windows has no device at the moment, which is not a reason to stop.
        assert!(!has_moved("{a}", None));
    }

    #[test]
    fn the_default_is_looked_at_every_two_seconds() {
        let start = Instant::now();
        assert!(!is_due(start, start));
        assert!(!is_due(
            start,
            start + DEFAULT_CHECK - Duration::from_millis(1)
        ));
        assert!(is_due(start, start + DEFAULT_CHECK));
        // A clock that went back is not due either.
        assert!(!is_due(start + DEFAULT_CHECK, start));
    }

    #[test]
    fn the_default_device_has_a_steady_id() {
        for direction in [Direction::Play, Direction::Record] {
            // Machines without sound have none, which is fine.
            let first = unsafe { default_id(direction) };
            if first.is_some() {
                assert_eq!(first, unsafe { default_id(direction) });
            }
        }
    }

    #[test]
    #[ignore = "plays a second of sound"]
    fn a_tone_plays_in_its_own_time_and_can_be_recorded() {
        crate::paths::init();
        let format = Format::new(2, 48_000, 512, 4).unwrap();
        let samples = (0..48_000).flat_map(|at| {
            let level = (at as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
            [(level * 8000.0) as i16; 2]
        });
        let tone: Vec<i8> = samples
            .flat_map(|sample| sample.to_le_bytes().map(|byte| byte as i8))
            .collect();
        let mut speaker = Stream::open(&format, Direction::Play).unwrap().unwrap();
        std::thread::scope(|scope| {
            let speaker = scope.spawn(|| {
                let start = Instant::now();
                speaker.write(&tone).unwrap();
                start.elapsed().as_secs_f32()
            });
            if let Some(Ok(mut microphone)) = Stream::open(&format, Direction::Record) {
                microphone.read(&mut vec![0; 48_000]).unwrap();
            }
            let played = speaker.join().unwrap();
            // The device takes a moment to start.
            assert!((0.9..2.0).contains(&played), "{played}");
        });
    }
}
