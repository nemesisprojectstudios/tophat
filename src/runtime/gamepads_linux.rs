// SPDX-License-Identifier: Apache-2.0

//! Controllers from the kernel's input devices.

use std::ffi::{c_int, c_ulong};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use super::*;

const DIRECTORY: &str = "/dev/input";

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DeviceId {
    bus: u16,
    vendor: u16,
    product: u16,
    version: u16,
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
