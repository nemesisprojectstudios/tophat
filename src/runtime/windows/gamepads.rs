// SPDX-License-Identifier: Apache-2.0

//! Controllers through XInput, which Windows includes. It serves Xbox
//! controllers and all that pass as one, for example through Steam.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::UI::Input::XboxController::{XINPUT_GAMEPAD, XINPUT_STATE};

use super::super::winlibc::{dlopen, dlsym, RTLD_NOW};
use super::{
    info, stick, Duration, Instant, Layout, Pad, Pads, State, BUTTONS, READ_INTERVAL,
    SEARCH_INTERVAL, TRIGGER_DEADZONE,
};

const PLACES: usize = 4;
/// In the order of [`State::buttons`]: A, B, X, Y, up, down, left, right, both
/// shoulders, both sticks, start and select.
const MASKS: [u16; BUTTONS] = [
    0x1000, 0x2000, 0x4000, 0x8000, 0x0001, 0x0002, 0x0004, 0x0008, 0x0100, 0x0200, 0x0040, 0x0080,
    0x0010, 0x0020,
];

type GetState = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;

fn get_state() -> Option<GetState> {
    static FUNCTION: OnceLock<Option<GetState>> = OnceLock::new();
    *FUNCTION.get_or_init(|| unsafe {
        [c"xinput1_4.dll", c"xinput9_1_0.dll"]
            .iter()
            .find_map(|name| {
                let library = dlopen(name.as_ptr(), RTLD_NOW);
                let function = if library.is_null() {
                    library
                } else {
                    dlsym(library, c"XInputGetState".as_ptr())
                };
                (!function.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, GetState>(function))
            })
    })
}

fn translate(pad: &XINPUT_GAMEPAD, deadzone: f32) -> State {
    let axis = |value: i16| (f32::from(value) / 32_767.0).max(-1.0);
    let left = stick(axis(pad.sThumbLX), axis(pad.sThumbLY), deadzone);
    let right = stick(axis(pad.sThumbRX), axis(pad.sThumbRY), deadzone);
    let trigger = |value: u8| {
        (f32::from(value) / 255.0 - TRIGGER_DEADZONE).max(0.0) / (1.0 - TRIGGER_DEADZONE)
    };
    State {
        buttons: MASKS.map(|mask| pad.wButtons & mask != 0),
        axes: [
            left.0,
            left.1,
            right.0,
            right.1,
            trigger(pad.bLeftTrigger),
            trigger(pad.bRightTrigger),
        ],
    }
}

pub struct Gamepads {
    deadzone: f32,
    pads: [Option<(Pad, u32)>; PLACES],
    read_at: Instant,
    searched_at: Option<Instant>,
    was_focused: bool,
}

impl Gamepads {
    pub fn new(deadzone: f32) -> Gamepads {
        Gamepads {
            deadzone,
            pads: [const { None }; PLACES],
            read_at: Instant::now(),
            searched_at: None,
            was_focused: true,
        }
    }

    /// Passes on what changed. Runs on every turn of the main loop.
    pub fn serve(&mut self, now: Instant, focused: bool, roblox: &mut dyn Pads) {
        let Some(get) = get_state() else { return };
        // Asking for a controller that is not there takes Windows a while.
        let searches = self
            .searched_at
            .is_none_or(|at| now.duration_since(at) >= SEARCH_INTERVAL * 4);
        if searches {
            self.searched_at = Some(now);
        }
        if now.duration_since(self.read_at) < READ_INTERVAL.max(Duration::from_millis(1)) {
            return;
        }
        self.read_at = now;
        let focus_changed = std::mem::replace(&mut self.was_focused, focused) != focused;
        for (place, slot) in self.pads.iter_mut().enumerate() {
            if slot.is_none() && !searches {
                continue;
            }
            let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
            if unsafe { get(place as u32, &mut state) } != 0 {
                if let Some((pad, _)) = slot.take() {
                    info("A controller was disconnected");
                    pad.remove(roblox);
                }
                continue;
            }
            let is_new = slot.is_none();
            let (pad, packet) = slot.get_or_insert_with(|| {
                info(&format!("Controller {} is connected", place + 1));
                let pad = Pad {
                    device: place as i32 + 1,
                    layout: Layout::xbox(),
                    connected: false,
                    sent: State::default(),
                };
                (pad, 0)
            });
            if is_new || focus_changed || *packet != state.dwPacketNumber {
                *packet = state.dwPacketNumber;
                // Another window has the controller now.
                let state = if focused {
                    translate(&state.Gamepad, self.deadzone)
                } else {
                    State::default()
                };
                pad.send(state, roblox);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_and_sticks_keep_their_places() {
        let mut pad: XINPUT_GAMEPAD = unsafe { std::mem::zeroed() };
        pad.wButtons = 0x1000 | 0x0002 | 0x0020;
        (pad.sThumbLY, pad.bRightTrigger) = (i16::MIN, 255);
        let state = translate(&pad, 0.05);
        let held: Vec<usize> = (0..BUTTONS).filter(|index| state.buttons[*index]).collect();
        assert_eq!(held, [0, 5, 13]);
        assert_eq!(state.axes, [0.0, -1.0, 0.0, 0.0, 0.0, 1.0]);
        // A, down and select by Android's numbers.
        assert_eq!(held.map_keys(), [96, 20, 109]);
    }

    trait Keys {
        fn map_keys(&self) -> Vec<i32>;
    }
    impl Keys for Vec<usize> {
        fn map_keys(&self) -> Vec<i32> {
            self.iter()
                .map(|index| Layout::android_button(*index))
                .collect()
        }
    }
}
