// SPDX-License-Identifier: Apache-2.0

//! Controllers for Roblox, ported from Nightcap's roblox_gamepad_input.cc.
//!
//! Nightcap reads them through SDL. Tophat asks the kernel, whose drivers name
//! buttons and sticks the same way for all common controllers. After each
//! change it reads the whole state and sends Roblox the differences, so
//! nothing can stay pressed by accident.

use std::ffi::{c_int, c_ulong};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::logger::{info, warn};

const DIRECTORY: &str = "/dev/input";
const READ_INTERVAL: Duration = Duration::from_millis(1);
const SEARCH_INTERVAL: Duration = Duration::from_millis(500);
const TRIGGER_DEADZONE: f32 = 0.02;
pub const DEFAULT_STICK_DEADZONE: f32 = 0.05;

const SONY: u16 = 0x054c;
const NINTENDO: u16 = 0x057e;
const DUAL_SENSE: [u16; 2] = [0x0ce6, 0x0df2];

const KEY_BYTES: usize = 96;
const BUTTON_SOUTH: usize = 0x130;
const BUTTON_EAST: usize = 0x131;
const BUTTON_NORTH: usize = 0x133;
const BUTTON_WEST: usize = 0x134;
const LEFT_TRIGGER: usize = 0x138;
const RIGHT_TRIGGER: usize = 0x139;
const HAT_X: usize = 0x10;
const HAT_Y: usize = 0x11;

const ANDROID_A: i32 = 96;
const ANDROID_B: i32 = 97;
const ANDROID_X: i32 = 99;
const ANDROID_Y: i32 = 100;
/// The buttons after A, B, X and Y, by the kernel's code and Android's.
const OTHER_BUTTONS: [(usize, i32); 10] = [
    (0x220, 19),
    (0x221, 20),
    (0x222, 21),
    (0x223, 22),
    (0x136, 102),
    (0x137, 103),
    (0x13d, 106),
    (0x13e, 107),
    (0x13b, 108),
    (0x13a, 109),
];
const BUTTONS: usize = 4 + OTHER_BUTTONS.len();
const FIRST_DIRECTION: usize = 4;
/// Both sticks' axes and both triggers, by Android's numbers.
const ANDROID_AXES: [i32; 6] = [0, 1, 11, 14, 17, 18];
/// Axes a controller may report but Tophat never sends.
const UNUSED_MOTIONS: [(i32, i32); 6] = [(22, -1), (23, -1), (15, -1), (15, 1), (16, -1), (16, 1)];

/// Roblox's entry points.
pub trait Pads {
    fn supported_key(&mut self, device: i32, key: i32, supported: bool, kind: i32);
    fn supported_motion(
        &mut self,
        device: i32,
        axis: i32,
        direction: i32,
        supported: bool,
        kind: i32,
    );
    fn connect(&mut self, device: i32, kind: i32);
    fn disconnect(&mut self, device: i32);
    fn button(&mut self, device: i32, key: i32, pressed: bool);
    fn axis(&mut self, device: i32, axis: i32, value: [f32; 3]);
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct AbsoluteInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DeviceId {
    bus: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

fn has(bits: &[u8], index: usize) -> bool {
    bits.get(index / 8)
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

/// Which kernel codes a controller uses.
#[derive(Clone, Debug, PartialEq)]
struct Layout {
    /// Roblox's name for the family, which picks the button pictures.
    kind: i32,
    buttons: [usize; BUTTONS],
    has_buttons: [bool; BUTTONS],
    /// The hat reports the directional pad.
    has_hat: bool,
    axes: [Option<usize>; 6],
    /// The triggers are plain buttons.
    has_trigger_buttons: bool,
}

impl Layout {
    fn new(vendor: u16, product: u16, keys: &[u8], axes: &[u8]) -> Option<Layout> {
        if !has(keys, BUTTON_SOUTH) || !has(axes, 0) || !has(axes, 1) {
            return None;
        }
        let kind = match vendor {
            SONY if DUAL_SENSE.contains(&product) => 2,
            SONY => 1,
            NINTENDO => 0,
            _ => 3,
        };
        // In A, B, X, Y order. Xbox drivers name X and Y after the letters,
        // which swaps them against their place. Nintendo prints A on the right.
        let face = match vendor {
            SONY => [BUTTON_SOUTH, BUTTON_EAST, BUTTON_WEST, BUTTON_NORTH],
            NINTENDO => [BUTTON_EAST, BUTTON_SOUTH, BUTTON_NORTH, BUTTON_WEST],
            _ => [BUTTON_SOUTH, BUTTON_EAST, BUTTON_NORTH, BUTTON_WEST],
        };
        let mut buttons = [0; BUTTONS];
        buttons[..4].copy_from_slice(&face);
        for (button, (code, _)) in buttons[4..].iter_mut().zip(OTHER_BUTTONS) {
            *button = code;
        }
        let has_hat = has(axes, HAT_X) && has(axes, HAT_Y);
        let mut has_buttons = buttons.map(|code| has(keys, code));
        if has_hat {
            has_buttons[FIRST_DIRECTION..FIRST_DIRECTION + 4].fill(true);
        }
        // Over Bluetooth, some drivers put the right stick on Z and RZ and the
        // triggers on the brake and gas axes.
        let codes = if has(axes, 3) || !has(axes, 5) {
            [0, 1, 3, 4, 2, 5]
        } else {
            [0, 1, 2, 5, 10, 9]
        };
        let axes = codes.map(|code| has(axes, code).then_some(code));
        let has_trigger_buttons = axes[4].is_none() && has(keys, LEFT_TRIGGER);
        Some(Layout {
            kind,
            buttons,
            has_buttons,
            has_hat,
            axes,
            has_trigger_buttons,
        })
    }

    fn android_button(index: usize) -> i32 {
        match index {
            0 => ANDROID_A,
            1 => ANDROID_B,
            2 => ANDROID_X,
            3 => ANDROID_Y,
            _ => OTHER_BUTTONS[index - 4].1,
        }
    }

    fn has_axis(&self, index: usize) -> bool {
        self.axes[index].is_some() || (index >= 4 && self.has_trigger_buttons)
    }

    fn state(&self, keys: &[u8], axis: impl Fn(usize) -> AbsoluteInfo, deadzone: f32) -> State {
        let mut buttons = self.buttons.map(|code| has(keys, code));
        if self.has_hat {
            let (x, y) = (axis(HAT_X).value, axis(HAT_Y).value);
            for (index, held) in [y < 0, y > 0, x < 0, x > 0].into_iter().enumerate() {
                buttons[FIRST_DIRECTION + index] |= held;
            }
        }
        // From 0 to 1.
        let fraction = |index: usize| {
            let info = axis(self.axes[index]?);
            let range = info.maximum as f32 - info.minimum as f32;
            (range > 0.0)
                .then(|| ((info.value as f32 - info.minimum as f32) / range).clamp(0.0, 1.0))
        };
        let centered = |index| fraction(index).map_or(0.0, |value| value * 2.0 - 1.0);
        let left = stick(centered(0), -centered(1), deadzone);
        let right = stick(centered(2), -centered(3), deadzone);
        let trigger = |index: usize, code| {
            let value = if self.has_trigger_buttons {
                f32::from(u8::from(has(keys, code)))
            } else {
                fraction(index).unwrap_or(0.0)
            };
            (value - TRIGGER_DEADZONE).max(0.0) / (1.0 - TRIGGER_DEADZONE)
        };
        State {
            buttons,
            axes: [
                left.0,
                left.1,
                right.0,
                right.1,
                trigger(4, LEFT_TRIGGER),
                trigger(5, RIGHT_TRIGGER),
            ],
        }
    }
}

/// Cuts the middle out of a stick's range without a jump at its edge.
fn stick(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let length = x.hypot(y);
    if length <= deadzone {
        return (0.0, 0.0);
    }
    let scale = (length.min(1.0) - deadzone) / ((1.0 - deadzone) * length);
    (x * scale, y * scale)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct State {
    buttons: [bool; BUTTONS],
    axes: [f32; 6],
}

/// What Roblox knows about a controller.
struct Pad {
    device: i32,
    layout: Layout,
    /// Roblox hears of a controller once it is used.
    connected: bool,
    sent: State,
}

impl Pad {
    fn describe(&self, available: bool, roblox: &mut dyn Pads) {
        let kind = if available { self.layout.kind } else { 0 };
        for (index, has_button) in self.layout.has_buttons.iter().enumerate() {
            let key = Layout::android_button(index);
            roblox.supported_key(self.device, key, available && *has_button, kind);
        }
        for (index, axis) in ANDROID_AXES.into_iter().enumerate() {
            let supported = available && self.layout.has_axis(index);
            roblox.supported_motion(self.device, axis, -1, supported, kind);
        }
        for (axis, direction) in UNUSED_MOTIONS {
            roblox.supported_motion(self.device, axis, direction, false, kind);
        }
    }

    fn send(&mut self, state: State, roblox: &mut dyn Pads) {
        if state == self.sent {
            return;
        }
        if !self.connected {
            self.connected = true;
            self.describe(true, roblox);
            roblox.connect(self.device, self.layout.kind);
        }
        for index in 0..BUTTONS {
            if state.buttons[index] != self.sent.buttons[index] {
                let key = Layout::android_button(index);
                roblox.button(self.device, key, state.buttons[index]);
            }
        }
        for first in [0, 2] {
            if state.axes[first..first + 2] != self.sent.axes[first..first + 2] {
                let value = [state.axes[first], state.axes[first + 1], 0.0];
                roblox.axis(self.device, ANDROID_AXES[first], value);
                roblox.axis(self.device, ANDROID_AXES[first + 1], value);
            }
        }
        for index in [4, 5] {
            if state.axes[index] != self.sent.axes[index] {
                let value = [0.0, 0.0, state.axes[index]];
                roblox.axis(self.device, ANDROID_AXES[index], value);
            }
        }
        self.sent = state;
    }

    fn remove(mut self, roblox: &mut dyn Pads) {
        self.send(State::default(), roblox);
        if self.connected {
            self.describe(false, roblox);
            roblox.disconnect(self.device);
        }
    }
}

const fn read_request(number: u32, size: usize) -> c_ulong {
    ((2 << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | number) as c_ulong
}

/// Fills `output` through one of the kernel's input requests.
fn ask<T>(file: &File, number: u32, output: &mut T) -> bool {
    let request = read_request(number, std::mem::size_of::<T>());
    unsafe { libc::ioctl(file.as_raw_fd(), request as _, output as *mut T) >= 0 }
}

struct Device {
    path: PathBuf,
    file: File,
    pad: Pad,
}

impl Device {
    fn open(path: PathBuf, id: i32) -> Option<Device> {
        const EVENT_KEYS: u32 = 0x20 + 1;
        const EVENT_AXES: u32 = 0x20 + 3;
        // Keyboards and mice are not readable, so they are never opened.
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)
            .ok()?;
        let (mut keys, mut axes) = ([0_u8; KEY_BYTES], [0_u8; 8]);
        let mut device = DeviceId::default();
        if !ask(&file, EVENT_KEYS, &mut keys)
            || !ask(&file, EVENT_AXES, &mut axes)
            || !ask(&file, 0x02, &mut device)
        {
            return None;
        }
        let layout = Layout::new(device.vendor, device.product, &keys, &axes)?;
        let mut name = [0_u8; 128];
        ask(&file, 0x06, &mut name);
        let end = name.iter().position(|byte| *byte == 0).unwrap_or(0);
        info(&format!(
            "Controller: {}",
            String::from_utf8_lossy(&name[..end])
        ));
        Some(Device {
            path,
            file,
            pad: Pad {
                device: id,
                layout,
                connected: false,
                sent: State::default(),
            },
        })
    }

    /// Whether anything happened since the last call; none once it is gone.
    fn changed(&mut self) -> Option<bool> {
        let mut events = [0_u8; 24 * 64];
        let mut changed = false;
        loop {
            match self.file.read(&mut events) {
                Ok(0) => return None,
                Ok(_) => changed = true,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    return Some(changed)
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    fn state(&self, deadzone: f32) -> State {
        let mut keys = [0_u8; KEY_BYTES];
        ask(&self.file, 0x18, &mut keys);
        let axis = |code: usize| {
            let mut info = AbsoluteInfo::default();
            ask(&self.file, 0x40 + code as u32, &mut info);
            info
        };
        self.pad.layout.state(&keys, axis, deadzone)
    }
}

/// Tells when files in the input directory come or change owner.
fn watch() -> Option<File> {
    let watcher: c_int = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if watcher < 0 {
        return None;
    }
    let watcher = unsafe { File::from_raw_fd(watcher) };
    let events = libc::IN_CREATE | libc::IN_ATTRIB;
    let directory = c"/dev/input";
    let watch = unsafe { libc::inotify_add_watch(watcher.as_raw_fd(), directory.as_ptr(), events) };
    (watch >= 0).then_some(watcher)
}

pub struct Gamepads {
    deadzone: f32,
    devices: Vec<Device>,
    watcher: Option<File>,
    read_at: Instant,
    searched_at: Instant,
    was_focused: bool,
}

impl Gamepads {
    pub fn new(deadzone: f32) -> Gamepads {
        let mut gamepads = Gamepads {
            deadzone,
            devices: Vec::new(),
            watcher: watch(),
            read_at: Instant::now(),
            searched_at: Instant::now(),
            was_focused: true,
        };
        if gamepads.watcher.is_none() {
            warn("Controllers plugged in later will not be found");
        }
        gamepads.search();
        gamepads
    }

    fn search(&mut self) {
        let Ok(entries) = std::fs::read_dir(DIRECTORY) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_event = entry.file_name().to_string_lossy().starts_with("event");
            if !is_event || self.devices.iter().any(|device| device.path == path) {
                continue;
            }
            let id = (1..)
                .find(|id| self.devices.iter().all(|device| device.pad.device != *id))
                .unwrap_or(1);
            self.devices.extend(Device::open(path, id));
        }
    }

    fn has_news(&mut self) -> bool {
        let mut events = [0_u8; 4096];
        self.watcher
            .as_mut()
            .is_some_and(|watcher| watcher.read(&mut events).is_ok())
    }

    /// Passes on what changed. Runs on every turn of the main loop.
    pub fn serve(&mut self, now: Instant, focused: bool, roblox: &mut dyn Pads) {
        if now.duration_since(self.searched_at) >= SEARCH_INTERVAL {
            self.searched_at = now;
            if self.has_news() {
                self.search();
            }
        }
        if self.devices.is_empty() || now.duration_since(self.read_at) < READ_INTERVAL {
            return;
        }
        self.read_at = now;
        let focus_changed = std::mem::replace(&mut self.was_focused, focused) != focused;
        let mut index = 0;
        while index < self.devices.len() {
            let Some(changed) = self.devices[index].changed() else {
                info("A controller was disconnected");
                self.devices.swap_remove(index).pad.remove(roblox);
                continue;
            };
            if changed || focus_changed {
                let device = &mut self.devices[index];
                // Another window has the controller now.
                let state = if focused {
                    device.state(self.deadzone)
                } else {
                    State::default()
                };
                device.pad.send(state, roblox);
            }
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder(Vec<String>);

    impl Pads for Recorder {
        fn supported_key(&mut self, _: i32, key: i32, supported: bool, _: i32) {
            if supported {
                self.0.push(format!("key {key}"));
            }
        }
        fn supported_motion(&mut self, _: i32, axis: i32, _: i32, supported: bool, _: i32) {
            if supported {
                self.0.push(format!("motion {axis}"));
            }
        }
        fn connect(&mut self, device: i32, kind: i32) {
            self.0.push(format!("connect {device} {kind}"));
        }
        fn disconnect(&mut self, device: i32) {
            self.0.push(format!("disconnect {device}"));
        }
        fn button(&mut self, _: i32, key: i32, pressed: bool) {
            self.0.push(format!("button {key} {pressed}"));
        }
        fn axis(&mut self, _: i32, axis: i32, value: [f32; 3]) {
            self.0.push(format!("axis {axis} {value:?}"));
        }
    }

    fn bits<const N: usize>(indexes: &[usize]) -> [u8; N] {
        let mut bits = [0; N];
        for index in indexes {
            bits[index / 8] |= 1 << (index % 8);
        }
        bits
    }

    fn xbox() -> Layout {
        let keys = bits::<KEY_BYTES>(&[0x130, 0x131, 0x133, 0x134, 0x136, 0x137]);
        let axes = bits::<8>(&[0, 1, 2, 3, 4, 5, HAT_X, HAT_Y]);
        Layout::new(0x045e, 0x028e, &keys, &axes).unwrap()
    }

    fn info(value: i32, minimum: i32, maximum: i32) -> AbsoluteInfo {
        AbsoluteInfo {
            value,
            minimum,
            maximum,
            ..Default::default()
        }
    }

    #[test]
    fn an_xbox_controller_is_read_by_its_letters_and_hat() {
        let layout = xbox();
        assert_eq!(layout.kind, 3);
        let state = layout.state(
            &bits::<KEY_BYTES>(&[0x133]),
            |code| match code {
                0 => info(32767, -32768, 32767),
                2 => info(255, 0, 255),
                HAT_Y => info(-1, -1, 1),
                HAT_X => info(0, -1, 1),
                5 => info(0, 0, 255),
                _ => info(0, -32768, 32767),
            },
            DEFAULT_STICK_DEADZONE,
        );
        let held: Vec<_> = (0..BUTTONS).filter(|index| state.buttons[*index]).collect();
        let held: Vec<_> = held.into_iter().map(Layout::android_button).collect();
        assert_eq!(held, [ANDROID_X, 19]);
        assert!((state.axes[0] - 1.0).abs() < 0.001);
        assert!(state.axes[1..4].iter().all(|value| value.abs() < 0.001));
        assert!((state.axes[4] - 1.0).abs() < 0.001 && state.axes[5] == 0.0);
    }

    #[test]
    fn other_families_and_axis_orders_are_recognised() {
        let keys = bits::<KEY_BYTES>(&[0x130, 0x131, 0x133, 0x134, LEFT_TRIGGER, RIGHT_TRIGGER]);
        let sony = Layout::new(SONY, 0x0ce6, &keys, &bits::<8>(&[0, 1, 2, 3, 4, 5])).unwrap();
        assert_eq!((sony.kind, sony.buttons[2]), (2, BUTTON_WEST));
        assert!(!sony.has_trigger_buttons);
        let nintendo = Layout::new(NINTENDO, 0x2009, &keys, &bits::<8>(&[0, 1, 3, 4])).unwrap();
        assert_eq!((nintendo.kind, nintendo.buttons[0]), (0, BUTTON_EAST));
        assert!(nintendo.has_trigger_buttons && nintendo.has_axis(5));
        let bluetooth =
            Layout::new(0x045e, 0x0b13, &keys, &bits::<8>(&[0, 1, 2, 5, 9, 10])).unwrap();
        assert_eq!(bluetooth.axes, [0, 1, 2, 5, 10, 9].map(Some));
        assert_eq!(
            Layout::new(1, 1, &bits::<KEY_BYTES>(&[30]), &bits::<8>(&[0, 1])),
            None
        );
    }

    #[test]
    fn a_stick_starts_smoothly_after_its_deadzone() {
        assert_eq!(stick(0.03, 0.03, 0.05), (0.0, 0.0));
        assert!(stick(0.051, 0.0, 0.05).0 < 0.01);
        let (x, y) = stick(1.0, 1.0, 0.05);
        assert!((x.hypot(y) - 1.0).abs() < 0.001);
    }

    #[test]
    fn a_controller_connects_when_used_and_lets_go_when_removed() {
        let mut roblox = Recorder::default();
        let mut pad = Pad {
            device: 1,
            layout: xbox(),
            connected: false,
            sent: State::default(),
        };
        pad.send(State::default(), &mut roblox);
        assert!(roblox.0.is_empty());
        let mut state = State::default();
        state.buttons[0] = true;
        state.axes[2] = 0.5;
        pad.send(state, &mut roblox);
        let connected = roblox.0.iter().position(|call| call == "connect 1 3");
        assert_eq!(
            roblox.0[connected.unwrap() + 1..],
            [
                "button 96 true",
                "axis 11 [0.5, 0.0, 0.0]",
                "axis 14 [0.5, 0.0, 0.0]"
            ]
        );
        roblox.0.clear();
        pad.remove(&mut roblox);
        assert_eq!(
            roblox.0,
            [
                "button 96 false",
                "axis 11 [0.0, 0.0, 0.0]",
                "axis 14 [0.0, 0.0, 0.0]",
                "disconnect 1"
            ]
        );
    }
}
