// SPDX-License-Identifier: Apache-2.0

//! Mouse, keyboard and text input for Roblox, ported from Nightcap's
//! roblox_input_router.cc and window_pointer_capture_owner.cc.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use super::display_size;
use super::gamepads::Pads;
use super::guest::GuestLibrary;
use super::jni_ffi::JniEnv;
use super::jni_runtime::JniRuntime;
use super::jni_text_box::{self, TextCommand};
use super::text_editor::{Change, Clipboard, EditKey, TextBox, TextEditor};
use crate::elfid::ElfFile;
use crate::logger::{info, warn};

const RIGHT_BUTTON: i32 = 1;
// A camera drag ends a little late, so its last movement still counts.
const DRAG_RELEASE: Duration = Duration::from_millis(50);
// Roblox only answers whether it wants the mouse locked when asked.
const LOCK_INTERVAL: Duration = Duration::from_millis(4);
// Roblox moves the box while it animates or scrolls, also without telling.
const PLACE_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    Focus(bool),
    /// A position in Roblox's pixels.
    Pointer(f32, f32),
    /// Movement of the mouse itself, which also arrives at the screen's edge.
    Motion(f32, f32),
    Button {
        button: i32,
        pressed: bool,
    },
    /// Notches, positive away from the user.
    Wheel(f32),
    Touch {
        finger: u64,
        /// In Roblox's pixels.
        position: (f32, f32),
        action: TouchAction,
    },
    Key(Key),
    /// Text from an input method.
    Text(String),
    /// An input method's preview, and the cursor in it.
    Preview(String, Option<usize>),
}

/// Numbered like Android's MotionEvent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchAction {
    Down = 0,
    Move = 1,
    Up = 2,
}

/// Android numbers fingers from zero and Roblox expects few of them.
const MAX_FINGERS: usize = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Key {
    /// Linux and Android use the same scan codes.
    pub scan_code: u32,
    pub pressed: bool,
    pub repeat: bool,
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    /// The letter on the key in the user's layout.
    pub letter: Option<char>,
    pub text: Option<String>,
}

const KEYPAD_SLASH: u32 = 98;
const SLASH: u32 = 53;

/// Scan codes with the key codes from Android's KeyEvent.
const KEY_CODES: [(u32, i32); 104] = [
    (1, 111),
    (2, 8),
    (3, 9),
    (4, 10),
    (5, 11),
    (6, 12),
    (7, 13),
    (8, 14),
    (9, 15),
    (10, 16),
    (11, 7),
    (12, 69),
    (13, 70),
    (14, 67),
    (15, 61),
    (16, 45),
    (17, 51),
    (18, 33),
    (19, 46),
    (20, 48),
    (21, 53),
    (22, 49),
    (23, 37),
    (24, 43),
    (25, 44),
    (26, 71),
    (27, 72),
    (28, 66),
    (29, 113),
    (30, 29),
    (31, 47),
    (32, 32),
    (33, 34),
    (34, 35),
    (35, 36),
    (36, 38),
    (37, 39),
    (38, 40),
    (39, 74),
    (40, 75),
    (41, 68),
    (42, 59),
    (43, 73),
    (44, 54),
    (45, 52),
    (46, 31),
    (47, 50),
    (48, 30),
    (49, 42),
    (50, 41),
    (51, 55),
    (52, 56),
    (53, 76),
    (54, 60),
    (55, 155),
    (56, 57),
    (57, 62),
    (58, 115),
    (59, 131),
    (60, 132),
    (61, 133),
    (62, 134),
    (63, 135),
    (64, 136),
    (65, 137),
    (66, 138),
    (67, 139),
    (68, 140),
    (69, 143),
    (70, 116),
    (71, 151),
    (72, 152),
    (73, 153),
    (74, 156),
    (75, 148),
    (76, 149),
    (77, 150),
    (78, 157),
    (79, 145),
    (80, 146),
    (81, 147),
    (82, 144),
    (83, 158),
    (87, 141),
    (88, 142),
    (96, 160),
    (97, 114),
    (98, 154),
    (99, 120),
    (100, 58),
    (102, 122),
    (103, 19),
    (104, 92),
    (105, 21),
    (106, 22),
    (107, 123),
    (108, 20),
    (109, 93),
    (110, 124),
    (111, 112),
    (119, 121),
    (125, 117),
    (126, 118),
    (127, 82),
];

fn android_key_code(scan_code: u32) -> Option<i32> {
    KEY_CODES
        .binary_search_by_key(&scan_code, |(scan_code, _)| *scan_code)
        .ok()
        .map(|index| KEY_CODES[index].1)
}

fn edit_key(key: &Key) -> Option<EditKey> {
    if key.control && !key.alt {
        match key.letter {
            Some('a') => return Some(EditKey::SelectAll),
            Some('c') => return Some(EditKey::Copy),
            Some('v') => return Some(EditKey::Paste),
            Some('x') => return Some(EditKey::Cut),
            _ => {}
        }
    }
    Some(match key.scan_code {
        1 => EditKey::Escape,
        14 => EditKey::Backspace,
        28 | 96 => EditKey::Enter,
        102 => EditKey::Home,
        105 => EditKey::Left,
        106 => EditKey::Right,
        107 => EditKey::End,
        111 => EditKey::Delete,
        _ => return None,
    })
}

/// Roblox's entry points, behind a trait so the rules can be tested.
pub trait Roblox {
    fn mouse_move(&mut self, position: (f32, f32), delta: (f32, f32));
    fn mouse_button(&mut self, position: (f32, f32), pressed: bool, button: i32);
    fn mouse_wheel(&mut self, position: (f32, f32), notches: f32);
    fn touch(&mut self, pointer: i32, position: (f32, f32), action: i32);
    fn key(&mut self, pressed: bool, scan_code: u32, key_code: i32, repeat: bool);
    fn sync_text(&mut self, text: &str, cursor: i32);
    fn pass_text(&mut self, handle: i64, text: &str, finished: bool, cursor: i32);
    fn return_pressed(&mut self, handle: i64);
    fn release_focus(&mut self, handle: i64);
    fn wants_mouse_locked(&mut self) -> bool;
    /// The place and look of the focused text box.
    fn text_box(&mut self) -> Option<TextBox>;
}

struct SystemClipboard(Option<arboard::Clipboard>);

impl SystemClipboard {
    fn open(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.0.is_none() {
            self.0 = arboard::Clipboard::new()
                .inspect_err(|error| warn(&format!("The clipboard is unavailable: {error}")))
                .ok();
        }
        self.0.as_mut()
    }
}

impl Clipboard for SystemClipboard {
    fn read(&mut self) -> Option<String> {
        self.open()?.get_text().ok()
    }

    fn write(&mut self, text: &str) {
        if let Some(clipboard) = self.open() {
            let _ = clipboard.set_text(text);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Held,
    Released(Instant),
}

pub struct Input<R> {
    roblox: R,
    clipboard: Box<dyn Clipboard>,
    focused: bool,
    playing: bool,
    /// Turning the camera with the right button held.
    dragging: Option<Drag>,
    wants_lock: bool,
    locked: bool,
    lock_checked: Instant,
    position: Option<(f32, f32)>,
    buttons: Vec<i32>,
    /// Scan codes held in Roblox, as pressed and as sent.
    keys: Vec<(u32, u32)>,
    /// Held keys the editor used, whose release Roblox must not see.
    consumed: Vec<u32>,
    /// Each finger with its last position, at the number Roblox knows it by.
    fingers: [Option<(u64, (f32, f32))>; MAX_FINGERS],
    editor: Option<TextEditor>,
    editor_changed: bool,
    /// Roblox set or repeated the text of the current box.
    answered: bool,
    place_checked: Instant,
}

impl<R: Roblox> Input<R> {
    pub fn new(roblox: R, focused: bool) -> Input<R> {
        Input {
            roblox,
            clipboard: Box::new(SystemClipboard(None)),
            focused,
            playing: false,
            dragging: None,
            wants_lock: false,
            locked: false,
            lock_checked: Instant::now(),
            position: None,
            buttons: Vec::new(),
            keys: Vec::new(),
            consumed: Vec::new(),
            fingers: [None; MAX_FINGERS],
            editor: None,
            editor_changed: false,
            answered: false,
            place_checked: Instant::now(),
        }
    }

    /// Where the focused text box is, for the input method's window.
    pub fn text_area(&self) -> Option<[f32; 4]> {
        self.editor.as_ref().map(|editor| editor.text_box().area)
    }

    /// The focused text box after a change to it, or an inner none once it lost
    /// focus. Nothing if the picture is still right.
    pub fn changed_editor(&mut self, now: Instant) -> Option<Option<&TextEditor>> {
        if let Some(editor) = &mut self.editor {
            if now.duration_since(self.place_checked) >= PLACE_INTERVAL {
                self.place_checked = now;
                if let Some(place) = self.roblox.text_box() {
                    if place.area[2] > 0.0 && place.area[3] > 0.0 {
                        self.editor_changed |= editor.restyle(place.area, place.style);
                    }
                }
            }
        }
        std::mem::take(&mut self.editor_changed).then_some(self.editor.as_ref())
    }

    /// The position Roblox believes the pointer has.
    pub fn position(&self) -> Option<(f32, f32)> {
        self.position
    }

    /// Whether the mouse must be locked to the window now.
    pub fn update_lock(&mut self, now: Instant) -> bool {
        if now.duration_since(self.lock_checked) >= LOCK_INTERVAL {
            self.lock_checked = now;
            self.wants_lock = self.roblox.wants_mouse_locked();
        }
        if matches!(self.dragging, Some(Drag::Released(at)) if now.duration_since(at) >= DRAG_RELEASE)
        {
            self.dragging = None;
        }
        let drags = self.dragging.is_some() && self.playing && self.editor.is_none();
        // The menus never need it, and a lock left from a game would stop them.
        self.locked = self.focused && self.playing && (self.wants_lock || drags);
        self.locked
    }

    pub fn has_focus(&self) -> bool {
        self.focused
    }

    pub fn roblox_mut(&mut self) -> &mut R {
        &mut self.roblox
    }

    pub fn set_playing(&mut self, playing: bool) {
        if self.playing && !playing {
            self.dragging = None;
            self.editor_changed |= self.editor.take().is_some();
        }
        self.playing = playing;
    }

    pub fn apply_text_commands(&mut self) {
        for command in jni_text_box::take() {
            self.text_command(command);
        }
    }

    fn text_command(&mut self, command: TextCommand) {
        self.editor_changed = true;
        match command {
            TextCommand::Show(text_box) => {
                self.answered = false;
                self.editor = Some(TextEditor::new(text_box));
            }
            TextCommand::Hide => self.editor = None,
            TextCommand::Replace(text) => {
                if let Some(editor) = &mut self.editor {
                    editor.replace_from_roblox(text);
                    if !std::mem::replace(&mut self.answered, true) {
                        info("Roblox answered to the text box");
                    }
                }
            }
        }
    }

    pub fn handle(&mut self, event: InputEvent) {
        match event {
            InputEvent::Focus(focused) => {
                self.focused = focused;
                if !focused {
                    self.locked = false;
                    self.dragging = None;
                    self.release_held();
                }
            }
            InputEvent::Pointer(x, y) => {
                if self.locked || !self.focused {
                    return;
                }
                let previous = self.position.replace((x, y)).unwrap_or((x, y));
                self.roblox
                    .mouse_move((x, y), (x - previous.0, y - previous.1));
            }
            InputEvent::Motion(x, y) => {
                if self.locked {
                    let position = self.position.unwrap_or_default();
                    self.roblox.mouse_move(position, (x, y));
                }
            }
            InputEvent::Button { button, pressed } => {
                let held = self.buttons.iter().position(|held| *held == button);
                match (pressed, held) {
                    (true, None) => self.buttons.push(button),
                    (false, Some(index)) => {
                        self.buttons.swap_remove(index);
                    }
                    _ => return,
                }
                if button == RIGHT_BUTTON {
                    self.dragging = match (pressed, self.locked) {
                        (true, _) => Some(Drag::Held),
                        (false, true) => Some(Drag::Released(Instant::now())),
                        (false, false) => None,
                    };
                }
                let position = self.position.unwrap_or_default();
                self.roblox.mouse_button(position, pressed, button);
            }
            InputEvent::Wheel(notches) => {
                if notches != 0.0 {
                    let position = self.position.unwrap_or_default();
                    self.roblox.mouse_wheel(position, notches);
                }
            }
            InputEvent::Touch {
                finger,
                position,
                action,
            } => self.touch(finger, position, action),
            InputEvent::Key(key) => self.key(&key),
            InputEvent::Text(text) => self.insert(&text),
            InputEvent::Preview(text, cursor) => {
                if let Some(editor) = &mut self.editor {
                    let change = editor.compose(&text, cursor);
                    self.report(change);
                }
            }
        }
    }

    fn touch(&mut self, finger: u64, position: (f32, f32), action: TouchAction) {
        let held = |slot: &Option<(u64, (f32, f32))>| slot.is_some_and(|(held, _)| held == finger);
        let known = self.fingers.iter().position(held);
        let pointer = match (action, known) {
            (TouchAction::Down, None) => self.fingers.iter().position(Option::is_none),
            (TouchAction::Move | TouchAction::Up, known) => known,
            (TouchAction::Down, Some(_)) => None,
        };
        let Some(pointer) = pointer else { return };
        self.fingers[pointer] = (action != TouchAction::Up).then_some((finger, position));
        self.roblox.touch(pointer as i32, position, action as i32);
    }

    fn release_held(&mut self) {
        for (pointer, finger) in std::mem::take(&mut self.fingers).into_iter().enumerate() {
            if let Some((_, position)) = finger {
                self.roblox
                    .touch(pointer as i32, position, TouchAction::Up as i32);
            }
        }
        let position = self.position.unwrap_or_default();
        for button in std::mem::take(&mut self.buttons) {
            self.roblox.mouse_button(position, false, button);
        }
        for (_, sent) in std::mem::take(&mut self.keys) {
            if let Some(key_code) = android_key_code(sent) {
                self.roblox.key(false, sent, key_code, false);
            }
        }
        self.consumed.clear();
    }

    fn key(&mut self, key: &Key) {
        let consumed = self
            .consumed
            .iter()
            .position(|consumed| *consumed == key.scan_code);
        if let (false, Some(index)) = (key.pressed, consumed) {
            self.consumed.swap_remove(index);
            return;
        }
        if key.pressed {
            if let (Some(editor), Some(edit)) = (&mut self.editor, edit_key(key)) {
                let change = editor.key(edit, key.control, key.shift, &mut *self.clipboard);
                if consumed.is_none() {
                    self.consumed.push(key.scan_code);
                }
                return self.report(change);
            }
            // A key that closed the box is still held; its repeats are not input.
            if consumed.is_some() {
                return;
            }
        }
        self.pass_key(key);
        if let (true, false, false, Some(text)) = (key.pressed, key.control, key.alt, &key.text) {
            if !text.chars().any(char::is_control) {
                self.insert(text);
            }
        }
    }

    fn pass_key(&mut self, key: &Key) {
        let held = self
            .keys
            .iter()
            .position(|(pressed, _)| *pressed == key.scan_code);
        let sent = match held {
            Some(index) => self.keys[index].1,
            // Games open the chat with the main slash key only.
            None if key.scan_code == KEYPAD_SLASH && self.editor.is_none() => SLASH,
            None => key.scan_code,
        };
        let Some(key_code) = android_key_code(sent) else {
            return;
        };
        match (key.pressed, held) {
            (true, None) => self.keys.push((key.scan_code, sent)),
            (false, Some(index)) => {
                self.keys.swap_remove(index);
            }
            (false, None) => return,
            _ => {}
        }
        self.roblox.key(key.pressed, sent, key_code, key.repeat);
    }

    fn insert(&mut self, text: &str) {
        if let Some(editor) = &mut self.editor {
            let change = editor.insert(text);
            self.report(change);
        }
    }

    /// Tells Roblox about an edit in the order Android's text field does.
    fn report(&mut self, change: Change) {
        self.editor_changed |= change != Change::None;
        let Some(editor) = &self.editor else { return };
        let text_box = editor.text_box();
        let (handle, text) = (text_box.handle, text_box.text.as_str());
        let cursor = editor.cursor_utf16();
        match change {
            Change::None => {}
            Change::Cursor => self.roblox.sync_text(text, cursor),
            Change::Text => {
                self.roblox.sync_text(text, cursor);
                self.roblox.pass_text(handle, text, false, cursor);
            }
            Change::Finish => {
                self.roblox.sync_text(text, cursor);
                self.roblox.return_pressed(handle);
                if !text_box.manual_focus_release {
                    self.roblox.pass_text(handle, text, true, cursor);
                    self.editor = None;
                }
            }
            Change::Release => {
                self.roblox.release_focus(handle);
                self.editor = None;
            }
        }
    }
}

type Env = *mut JniEnv;
type Class = *mut c_void;

/// The real entry points. Roblox drops some between versions, so each may be
/// missing.
pub struct GuestInput {
    jni: JniRuntime,
    env: Env,
    input_class: Class,
    gl_class: Class,
    mouse_move: Option<unsafe extern "sysv64" fn(Env, Class, f32, f32, f32, f32)>,
    mouse_button: Option<unsafe extern "sysv64" fn(Env, Class, f32, f32, u8, i32)>,
    mouse_wheel: Option<unsafe extern "sysv64" fn(Env, Class, f32, f32, f32)>,
    touch: Option<unsafe extern "sysv64" fn(Env, Class, i32, f32, f32, i32, i32, i32)>,
    mouse_locked: Option<unsafe extern "sysv64" fn(Env, Class) -> u8>,
    key: Option<unsafe extern "sysv64" fn(Env, Class, u8, i32, i32, u8)>,
    sync_text: Option<unsafe extern "sysv64" fn(Env, Class, *mut c_void, i32)>,
    pass_text: Option<unsafe extern "sysv64" fn(Env, Class, i64, *mut c_void, u8, i32)>,
    return_pressed: Option<unsafe extern "sysv64" fn(Env, Class, i64)>,
    release_focus: Option<unsafe extern "sysv64" fn(Env, Class, i64)>,
    text_box: Option<unsafe extern "sysv64" fn(Env, Class) -> *mut c_void>,
    purchase_finished:
        Option<unsafe extern "sysv64" fn(Env, Class, u8, i64, *mut c_void, *mut c_void)>,
    pads: Option<PadCalls>,
}

struct PadCalls {
    supported_key: unsafe extern "sysv64" fn(Env, Class, i32, i32, u8, i32),
    supported_motion: unsafe extern "sysv64" fn(Env, Class, i32, i32, i32, u8, i32),
    connect: unsafe extern "sysv64" fn(Env, Class, i32, i32),
    disconnect: unsafe extern "sysv64" fn(Env, Class, i32),
    button: unsafe extern "sysv64" fn(Env, Class, i32, i32, i32),
    axis: unsafe extern "sysv64" fn(Env, Class, i32, i32, f32, f32, f32),
}

impl GuestInput {
    /// `env` must belong to the calling thread, which then delivers all input.
    pub fn new(guest: &GuestLibrary, elf: &ElfFile, env: Env) -> Result<GuestInput, String> {
        macro_rules! entry {
            ($class:literal, $name:literal) => {
                guest
                    .entry_point(
                        elf,
                        concat!("Java_com_roblox_engine_jni_", $class, "_", $name),
                    )?
                    .map(|address| unsafe { std::mem::transmute(address) })
            };
        }
        macro_rules! pad_calls {
            ($($field:ident: $name:literal),*) => {
                match ($(entry!("NativeInputInterface", $name)),*) {
                    ($(Some($field)),*) => Some(PadCalls { $($field),* }),
                    _ => None,
                }
            };
        }
        let pads = pad_calls!(
            supported_key: "nativeSetGamepadSupportedKeyWithGamepadType",
            supported_motion: "nativeSetGamepadSupportedMotionWithGamepadType",
            connect: "nativeGamepadConnectEventWithGamepadType",
            disconnect: "nativeGamepadDisconnectEvent",
            button: "nativeGamepadButtonEvent",
            axis: "nativeGamepadAxisEvent"
        );
        if pads.is_none() {
            warn("Roblox does not export its controller functions; controllers will not work");
        }
        Ok(GuestInput {
            jni: guest.jni().clone(),
            env,
            input_class: guest.class("com/roblox/engine/jni/NativeInputInterface")?,
            gl_class: guest.class("com/roblox/engine/jni/NativeGLInterface")?,
            mouse_move: entry!("NativeInputInterface", "nativePassMouseMove"),
            mouse_button: entry!("NativeInputInterface", "nativePassMouseButton"),
            mouse_wheel: entry!("NativeInputInterface", "nativePassMouseWheel"),
            touch: entry!("NativeInputInterface", "nativePassInput"),
            mouse_locked: entry!(
                "NativeInputInterface",
                "nativeGetMainWindowIsMouseLockedCenter"
            ),
            key: entry!("NativeGLInterface", "nativePassKeyEvent"),
            sync_text: entry!("NativeGLInterface", "syncTextboxTextAndCursorPosition2"),
            pass_text: entry!("NativeGLInterface", "nativePassText"),
            return_pressed: entry!(
                "NativeGLInterface",
                "nativeReturnPressedFromOnScreenKeyboard"
            ),
            release_focus: entry!("NativeGLInterface", "nativeReleaseFocus"),
            text_box: entry!("NativeGLInterface", "nativeGetTextBoxInfo"),
            purchase_finished: entry!("NativeGLInterface", "nativeInGamePurchaseFinishedV2"),
            pads,
        })
    }

    /// An exception left behind would break Roblox's next unrelated call.
    fn check(&self, action: &str) {
        if self.jni.take_exception() {
            warn(&format!("Roblox raised an exception during {action}"));
        }
    }

    /// Sends purchases to the browser and ends the prompts that wait for them.
    pub fn serve_purchases(&self) {
        for purchase in super::store::take() {
            let texts = (self.string(&purchase.product), self.string(""));
            if let (Some(call), (Some(product), Some(session))) = (self.purchase_finished, texts) {
                unsafe {
                    call(
                        self.env,
                        self.gl_class,
                        0,
                        purchase.player,
                        product,
                        session,
                    )
                };
                self.check("a purchase");
            }
        }
    }

    fn string(&self, text: &str) -> Option<*mut c_void> {
        self.jni.new_string(text).ok()
    }
}

impl Pads for GuestInput {
    fn supported_key(&mut self, device: i32, key: i32, supported: bool, kind: i32) {
        if let Some(pads) = &self.pads {
            let class = self.input_class;
            unsafe { (pads.supported_key)(self.env, class, device, key, supported.into(), kind) };
            self.check("controller setup");
        }
    }

    fn supported_motion(
        &mut self,
        device: i32,
        axis: i32,
        direction: i32,
        supported: bool,
        kind: i32,
    ) {
        if let Some(pads) = &self.pads {
            let class = self.input_class;
            let call = pads.supported_motion;
            unsafe {
                call(
                    self.env,
                    class,
                    device,
                    axis,
                    direction,
                    supported.into(),
                    kind,
                )
            };
            self.check("controller setup");
        }
    }

    fn connect(&mut self, device: i32, kind: i32) {
        if let Some(pads) = &self.pads {
            unsafe { (pads.connect)(self.env, self.input_class, device, kind) };
            self.check("connecting a controller");
        }
    }

    fn disconnect(&mut self, device: i32) {
        if let Some(pads) = &self.pads {
            unsafe { (pads.disconnect)(self.env, self.input_class, device) };
            self.check("disconnecting a controller");
        }
    }

    fn button(&mut self, device: i32, key: i32, pressed: bool) {
        if let Some(pads) = &self.pads {
            unsafe { (pads.button)(self.env, self.input_class, device, key, pressed.into()) };
            self.check("a controller button");
        }
    }

    fn axis(&mut self, device: i32, axis: i32, [x, y, z]: [f32; 3]) {
        if let Some(pads) = &self.pads {
            unsafe { (pads.axis)(self.env, self.input_class, device, axis, x, y, z) };
            self.check("controller movement");
        }
    }
}

impl Roblox for GuestInput {
    fn mouse_move(&mut self, position: (f32, f32), delta: (f32, f32)) {
        if let Some(call) = self.mouse_move {
            let class = self.input_class;
            unsafe { call(self.env, class, position.0, position.1, delta.0, delta.1) };
            self.check("mouse movement");
        }
    }

    fn mouse_button(&mut self, position: (f32, f32), pressed: bool, button: i32) {
        if let Some(call) = self.mouse_button {
            let class = self.input_class;
            unsafe {
                call(
                    self.env,
                    class,
                    position.0,
                    position.1,
                    pressed.into(),
                    button,
                )
            };
            self.check("a mouse click");
        }
    }

    fn mouse_wheel(&mut self, position: (f32, f32), notches: f32) {
        if let Some(call) = self.mouse_wheel {
            unsafe { call(self.env, self.input_class, position.0, position.1, notches) };
            self.check("scrolling");
        }
    }

    fn touch(&mut self, pointer: i32, position: (f32, f32), action: i32) {
        if let Some(call) = self.touch {
            let size = display_size::window_size();
            let (width, height) = (size.width, size.height);
            let class = self.input_class;
            unsafe {
                call(
                    self.env, class, pointer, position.0, position.1, action, width, height,
                )
            };
            self.check("a touch");
        }
    }

    fn key(&mut self, pressed: bool, scan_code: u32, key_code: i32, repeat: bool) {
        if let Some(call) = self.key {
            let (class, scan_code) = (self.gl_class, scan_code as i32);
            unsafe {
                call(
                    self.env,
                    class,
                    pressed.into(),
                    scan_code,
                    key_code,
                    repeat.into(),
                )
            };
            self.check("a key press");
        }
    }

    fn sync_text(&mut self, text: &str, cursor: i32) {
        if let (Some(call), Some(text)) = (self.sync_text, self.string(text)) {
            unsafe { call(self.env, self.gl_class, text, cursor) };
            self.check("text input");
        }
    }

    fn pass_text(&mut self, handle: i64, text: &str, finished: bool, cursor: i32) {
        if let (Some(call), Some(text)) = (self.pass_text, self.string(text)) {
            let class = self.gl_class;
            unsafe { call(self.env, class, handle, text, finished.into(), cursor) };
            self.check("text input");
        }
    }

    fn return_pressed(&mut self, handle: i64) {
        if let Some(call) = self.return_pressed {
            unsafe { call(self.env, self.gl_class, handle) };
            self.check("text input");
        }
    }

    fn release_focus(&mut self, handle: i64) {
        if let Some(call) = self.release_focus {
            unsafe { call(self.env, self.gl_class, handle) };
            self.check("text input");
        }
    }

    fn wants_mouse_locked(&mut self) -> bool {
        self.mouse_locked
            .is_some_and(|call| unsafe { call(self.env, self.input_class) } != 0)
    }

    fn text_box(&mut self) -> Option<TextBox> {
        let info = unsafe { self.text_box?(self.env, self.gl_class) };
        self.check("a text box query");
        self.jni.take_text_box(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        locked: bool,
    }

    impl Roblox for Recorder {
        fn mouse_move(&mut self, position: (f32, f32), delta: (f32, f32)) {
            self.calls.push(format!("move {position:?} {delta:?}"));
        }
        fn mouse_button(&mut self, position: (f32, f32), pressed: bool, button: i32) {
            self.calls
                .push(format!("button {position:?} {pressed} {button}"));
        }
        fn mouse_wheel(&mut self, _: (f32, f32), notches: f32) {
            self.calls.push(format!("wheel {notches}"));
        }
        fn touch(&mut self, pointer: i32, position: (f32, f32), action: i32) {
            self.calls
                .push(format!("touch {pointer} {position:?} {action}"));
        }
        fn key(&mut self, pressed: bool, scan_code: u32, key_code: i32, repeat: bool) {
            self.calls
                .push(format!("key {pressed} {scan_code} {key_code} {repeat}"));
        }
        fn sync_text(&mut self, text: &str, cursor: i32) {
            self.calls.push(format!("sync {text} {cursor}"));
        }
        fn pass_text(&mut self, handle: i64, text: &str, finished: bool, _: i32) {
            self.calls.push(format!("text {handle} {text} {finished}"));
        }
        fn return_pressed(&mut self, handle: i64) {
            self.calls.push(format!("return {handle}"));
        }
        fn text_box(&mut self) -> Option<TextBox> {
            None
        }
        fn release_focus(&mut self, handle: i64) {
            self.calls.push(format!("release {handle}"));
        }
        fn wants_mouse_locked(&mut self) -> bool {
            self.locked
        }
    }

    fn input() -> Input<Recorder> {
        Input::new(Recorder::default(), true)
    }

    fn take(input: &mut Input<Recorder>) -> Vec<String> {
        std::mem::take(&mut input.roblox.calls)
    }

    fn key(scan_code: u32, pressed: bool, text: Option<&str>) -> InputEvent {
        InputEvent::Key(Key {
            scan_code,
            pressed,
            text: text.map(str::to_string),
            ..Default::default()
        })
    }

    #[test]
    fn the_key_table_is_sorted_and_covers_movement_keys() {
        assert!(KEY_CODES.is_sorted_by(|a, b| a.0 < b.0));
        // W, A, S, D, space and left shift.
        let codes = [17, 30, 31, 32, 57, 42].map(|code| android_key_code(code).unwrap());
        assert_eq!(codes, [51, 29, 47, 32, 62, 59]);
        assert_eq!(android_key_code(200), None);
    }

    #[test]
    fn losing_focus_releases_everything_held() {
        let mut input = input();
        input.handle(InputEvent::Pointer(5.0, 6.0));
        input.handle(InputEvent::Button {
            button: 1,
            pressed: true,
        });
        input.handle(key(17, true, Some("w")));
        take(&mut input);
        input.handle(InputEvent::Focus(false));
        assert_eq!(
            take(&mut input),
            ["button (5.0, 6.0) false 1", "key false 17 51 false"]
        );
        input.handle(key(17, false, None));
        input.handle(InputEvent::Pointer(9.0, 9.0));
        assert_eq!(take(&mut input), [""; 0]);
    }

    #[test]
    fn fingers_keep_their_number_until_they_lift() {
        let mut input = input();
        let touch = |finger, action| InputEvent::Touch {
            finger,
            position: (1.0, 2.0),
            action,
        };
        input.handle(touch(70, TouchAction::Move));
        input.handle(touch(70, TouchAction::Down));
        input.handle(touch(80, TouchAction::Down));
        input.handle(touch(70, TouchAction::Up));
        input.handle(touch(90, TouchAction::Down));
        input.handle(touch(80, TouchAction::Move));
        let sent = ["0 (1.0, 2.0) 0", "1 (1.0, 2.0) 0", "0 (1.0, 2.0) 2"];
        let later = ["0 (1.0, 2.0) 0", "1 (1.0, 2.0) 1"];
        let expected: Vec<String> = [&sent[..], &later[..]]
            .concat()
            .iter()
            .map(|call| format!("touch {call}"))
            .collect();
        assert_eq!(take(&mut input), expected);
        input.handle(InputEvent::Focus(false));
        let lifted = ["touch 0 (1.0, 2.0) 2", "touch 1 (1.0, 2.0) 2"];
        assert_eq!(take(&mut input), lifted);
    }

    #[test]
    fn a_locked_mouse_keeps_its_position_and_sends_movement() {
        let mut input = input();
        input.handle(InputEvent::Pointer(5.0, 6.0));
        input.handle(InputEvent::Motion(1.0, 1.0));
        assert_eq!(take(&mut input), ["move (5.0, 6.0) (0.0, 0.0)"]);
        input.roblox.locked = true;
        assert!(!input.update_lock(Instant::now() + LOCK_INTERVAL));
        input.set_playing(true);
        assert!(input.update_lock(Instant::now() + LOCK_INTERVAL));
        input.handle(InputEvent::Pointer(50.0, 60.0));
        input.handle(InputEvent::Motion(-3.0, 2.0));
        assert_eq!(take(&mut input), ["move (5.0, 6.0) (-3.0, 2.0)"]);
        input.handle(InputEvent::Focus(false));
        assert!(!input.locked);
    }

    #[test]
    fn turning_the_camera_locks_the_mouse_only_in_a_game() {
        let mut input = input();
        let button = |pressed| InputEvent::Button {
            button: RIGHT_BUTTON,
            pressed,
        };
        input.handle(button(true));
        assert!(!input.update_lock(Instant::now()));
        input.set_playing(true);
        assert!(input.update_lock(Instant::now()));
        input.handle(button(false));
        assert!(input.update_lock(Instant::now()));
        assert!(!input.update_lock(Instant::now() + DRAG_RELEASE));
    }

    #[test]
    fn typing_reaches_the_box_and_editing_keys_do_not_reach_the_game() {
        let mut input = input();
        input.text_command(TextCommand::Show(TextBox {
            handle: 7,
            text: "a".to_string(),
            ..Default::default()
        }));
        input.handle(key(48, true, Some("b")));
        input.handle(key(48, false, None));
        assert_eq!(
            take(&mut input),
            [
                "key true 48 30 false",
                "sync ab 2",
                "text 7 ab false",
                "key false 48 30 false"
            ]
        );
        input.handle(key(28, true, Some("\r")));
        input.handle(key(28, true, Some("\r")));
        input.handle(key(28, false, None));
        assert_eq!(
            take(&mut input),
            ["sync ab 2", "return 7", "text 7 ab true"]
        );
        assert_eq!(input.text_area(), None);
        input.handle(key(28, true, Some("\r")));
        assert_eq!(take(&mut input), ["key true 28 66 false"]);
    }

    #[test]
    fn the_keypad_slash_opens_the_chat_but_types_normally() {
        let mut input = input();
        input.handle(key(KEYPAD_SLASH, true, Some("/")));
        input.text_command(TextCommand::Show(TextBox::default()));
        input.handle(key(KEYPAD_SLASH, false, None));
        assert_eq!(
            take(&mut input),
            ["key true 53 76 false", "key false 53 76 false"]
        );
        input.handle(key(KEYPAD_SLASH, true, None));
        assert_eq!(take(&mut input), ["key true 98 154 false"]);
    }
}
