// SPDX-License-Identifier: Apache-2.0

//! The Roblox window on Wayland, X11 or Windows.
//!
//! The main thread owns it and pumps its events between Roblox's main-thread
//! messages, so nothing here may block.

#[cfg(windows)]
use std::cell::Cell;
use std::num::NonZeroU32;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd};
#[cfg(windows)]
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{
    DeviceEvent, DeviceId, Ime, KeyEvent, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key as WinitKey, KeyCode, ModifiersState, PhysicalKey};
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit::platform::scancode::PhysicalKeyExtScancode;
#[cfg(unix)]
use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowAttributesExtWayland};
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

use super::display_size::{self, DisplaySize};
use super::input::{InputEvent, Key, TouchAction};
use super::vulkan::{self, Pacing};
use super::vulkan_slow;
use crate::logger::{info, warn};

// Compositors can report tiny sizes while minimizing, and Roblox derives
// zero-sized textures from them. Nightcap keeps the last usable size too.
const MINIMUM: (u32, u32) = (160, 120);
// Wayland compositors count ten units of touchpad scrolling as one wheel notch.
const TOUCHPAD_PIXELS_PER_NOTCH: f64 = 10.0;

pub struct Options {
    pub width: u32,
    pub height: u32,
    pub high_dpi: bool,
    /// Turns the camera by what the mouse reports, whatever the display's scale.
    pub raw_mouse: bool,
    pub pacing: Pacing,
    pub opengl: bool,
}

struct Surface {
    window: Arc<Window>,
    // Gone once Roblox renders.
    painter: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    wayland: bool,
}

struct App {
    options: Options,
    surface: Option<Surface>,
    error: Option<String>,
    close_requested: bool,
    events: Vec<InputEvent>,
    modifiers: ModifiersState,
    cursor_visible: bool,
    mouse_locked: bool,
    /// Set while X11 keeps the mouse inside the window.
    twins: Option<Twins>,
    text_area: Option<[f32; 4]>,
}

/// Pixels Roblox renders. Without high DPI, Wayland scales the window's logical
/// size up; X11 has no such scaling.
fn render_size(physical: PhysicalSize<u32>, scale: f64, logical: bool) -> Option<DisplaySize> {
    let size = if logical {
        let size = physical.to_logical::<u32>(scale);
        PhysicalSize::new(size.width, size.height)
    } else {
        physical
    };
    (size.width >= MINIMUM.0 && size.height >= MINIMUM.1).then_some(DisplaySize {
        width: size.width as i32,
        height: size.height as i32,
    })
}

impl App {
    fn create(&self, event_loop: &ActiveEventLoop) -> Result<Surface, String> {
        let attributes = Window::default_attributes()
            .with_title("Roblox")
            .with_inner_size(LogicalSize::new(self.options.width, self.options.height))
            .with_min_inner_size(LogicalSize::new(MINIMUM.0, MINIMUM.1));
        #[cfg(unix)]
        let attributes = attributes.with_name("tophat", "tophat");
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot create the window: {error}"))?;
        let window = Arc::new(window);
        vulkan::attach(&window, self.options.pacing, self.options.opengl)?;
        let painter = softbuffer::Context::new(window.clone())
            .and_then(|context| softbuffer::Surface::new(&context, window.clone()))
            .map_err(|error| format!("cannot draw to the window: {error}"))?;
        Ok(Surface {
            window,
            painter: Some(painter),
            #[cfg(unix)]
            wayland: event_loop.is_wayland(),
            #[cfg(windows)]
            wayland: false,
        })
    }

    fn update_size(&self) {
        let Some(surface) = &self.surface else {
            return;
        };
        let physical = surface.window.inner_size();
        let scale = surface.window.scale_factor();
        let logical = surface.wayland && !self.options.high_dpi;
        if let Some(size) = render_size(physical, scale, logical) {
            if size != display_size::window_size() {
                info(&format!("Window size: {}x{}", size.width, size.height));
            }
            display_size::set_window_size(size);
            #[cfg(windows)]
            super::vulkan_minimized::resize(size);
        }
        surface.window.request_redraw();
    }

    fn paint(&mut self) -> Result<(), softbuffer::SoftBufferError> {
        let Some(surface) = &mut self.surface else {
            return Ok(());
        };
        let size = surface.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        let Some(painter) = &mut surface.painter else {
            return Ok(());
        };
        let mut result = Ok(());
        let drawn = vulkan::draw_placeholder(|| {
            result = painter.resize(width, height).and_then(|()| {
                let mut buffer = painter.buffer_mut()?;
                buffer.fill(0);
                buffer.present()
            });
        });
        if !drawn {
            surface.painter = None;
        }
        result
    }
}

/// The Linux kernel's number for a key, which Android uses. Both systems took
/// the first ones from the original PC keyboard.
fn kernel_code(code: u32) -> u32 {
    if cfg!(unix) || code == 0 {
        return code;
    }
    match code {
        0x45 => 119,
        0xe045 => 69,
        0xe01c => 96,
        0xe01d => 97,
        0xe035 => 98,
        0xe037 => 99,
        0xe038 => 100,
        0xe047 => 102,
        0xe048 => 103,
        0xe049 => 104,
        0xe04b => 105,
        0xe04d => 106,
        0xe04f => 107,
        0xe050 => 108,
        0xe051 => 109,
        0xe052 => 110,
        0xe053 => 111,
        0xe05b => 125,
        0xe05c => 126,
        0xe05d => 127,
        code => code & 0x7f,
    }
}

/// Roblox's number for a mouse button.
fn button_number(button: MouseButton) -> Option<i32> {
    Some(match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 7,
        MouseButton::Forward => 15,
        MouseButton::Other(_) => return None,
    })
}

impl App {
    /// Roblox's pixels per window pixel.
    fn render_scale(&self) -> f32 {
        let width = self
            .surface
            .as_ref()
            .map_or(0, |surface| surface.window.inner_size().width);
        display_size::window_size().width as f32 / width.max(1) as f32
    }

    fn key(&self, event: &KeyEvent) -> Option<InputEvent> {
        Some(InputEvent::Key(Key {
            scan_code: kernel_code(event.physical_key.to_scancode()?),
            pressed: event.state.is_pressed(),
            repeat: event.repeat,
            control: self.modifiers.control_key(),
            shift: self.modifiers.shift_key(),
            alt: self.modifiers.alt_key(),
            letter: match &event.logical_key {
                WinitKey::Character(text) => text.chars().next().map(|c| c.to_ascii_lowercase()),
                _ => None,
            },
            text: event.text.as_ref().map(ToString::to_string),
        }))
    }

    /// Toggles it without a wanted state.
    fn set_fullscreen(&self, wanted: Option<bool>) {
        if let Some(surface) = &self.surface {
            let window = &surface.window;
            let current = window.fullscreen().is_some();
            let wanted = wanted.unwrap_or(!current);
            if wanted != current {
                window.set_fullscreen(wanted.then_some(Fullscreen::Borderless(None)));
            }
        }
    }

    fn input_event(&self, event: &WindowEvent) -> Option<InputEvent> {
        Some(match event {
            WindowEvent::Focused(focused) => InputEvent::Focus(*focused),
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.render_scale();
                let size = display_size::window_size();
                InputEvent::Pointer(
                    (position.x as f32 * scale).clamp(0.0, (size.width - 1) as f32),
                    (position.y as f32 * scale).clamp(0.0, (size.height - 1) as f32),
                )
            }
            WindowEvent::Touch(touch) => {
                let scale = self.render_scale();
                let size = display_size::window_size();
                InputEvent::Touch {
                    finger: touch.id,
                    position: (
                        (touch.location.x as f32 * scale).clamp(0.0, (size.width - 1) as f32),
                        (touch.location.y as f32 * scale).clamp(0.0, (size.height - 1) as f32),
                    ),
                    action: match touch.phase {
                        TouchPhase::Started => TouchAction::Down,
                        TouchPhase::Moved => TouchAction::Move,
                        TouchPhase::Ended | TouchPhase::Cancelled => TouchAction::Up,
                    },
                }
            }
            WindowEvent::MouseInput { state, button, .. } => InputEvent::Button {
                button: button_number(*button)?,
                pressed: state.is_pressed(),
            },
            WindowEvent::MouseWheel { delta, .. } => InputEvent::Wheel(match delta {
                MouseScrollDelta::LineDelta(_, lines) => *lines,
                MouseScrollDelta::PixelDelta(position) => {
                    let scale = self.surface.as_ref()?.window.scale_factor();
                    (position.y / scale / TOUCHPAD_PIXELS_PER_NOTCH) as f32
                }
            }),
            // Keys that were already down when the window gained focus.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: true,
                ..
            } if event.state.is_pressed() => return None,
            WindowEvent::KeyboardInput { event, .. } => self.key(event)?,
            WindowEvent::Ime(Ime::Commit(text)) => InputEvent::Text(text.clone()),
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                InputEvent::Preview(text.clone(), cursor.map(|(start, _)| start))
            }
            _ => return None,
        })
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.surface.is_some() {
            return;
        }
        match self.create(event_loop) {
            Ok(surface) => {
                self.surface = Some(surface);
                self.update_size();
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let (true, DeviceEvent::MouseMotion { delta }) = (self.mouse_locked, event) {
            if (self.twins.as_mut()).is_some_and(|twins| twins.is_second(delta)) {
                return;
            }
            let scale = match &self.surface {
                Some(surface) if !self.options.raw_mouse => {
                    self.render_scale() * surface.window.scale_factor() as f32
                }
                _ => 1.0,
            };
            self.events.push(InputEvent::Motion(
                delta.0 as f32 * scale,
                delta.1 as f32 * scale,
            ));
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let WindowEvent::KeyboardInput { event: key, .. } = &event {
            if key.physical_key == PhysicalKey::Code(KeyCode::F11) {
                if key.state.is_pressed() && !key.repeat {
                    self.set_fullscreen(None);
                }
                return;
            }
        }
        self.events.extend(self.input_event(&event));
        match event {
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::CloseRequested | WindowEvent::Destroyed => self.close_requested = true,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.update_size(),
            WindowEvent::RedrawRequested => {
                if let Err(error) = self.paint() {
                    warn(&format!("Cannot draw to the window: {error}"));
                }
            }
            _ => {}
        }
    }
}

/// X11 reports each movement twice while a program holds the mouse: once for
/// holding it and once for listening.
#[derive(Default)]
struct Twins {
    first: Option<(f64, f64)>,
    /// Movements in a row that came alone, as on a server that does not do this.
    alone: u8,
}

impl Twins {
    fn is_second(&mut self, delta: (f64, f64)) -> bool {
        const ENOUGH: u8 = 4;
        if self.alone >= ENOUGH {
            return false;
        }
        match self.first.take() {
            Some(first) if first == delta => {
                self.alone = 0;
                true
            }
            first => {
                self.alone += u8::from(first.is_some());
                self.first = Some(delta);
                false
            }
        }
    }
}

/// What winit needs on this kind of display. It panics without.
#[cfg(unix)]
fn needed_library(is_set: impl Fn(&str) -> bool) -> Option<&'static std::ffi::CStr> {
    if is_set("WAYLAND_DISPLAY") || is_set("WAYLAND_SOCKET") {
        Some(c"libxkbcommon.so.0")
    } else {
        is_set("DISPLAY").then_some(c"libxkbcommon-x11.so.0")
    }
}

/// Call before opening any window.
#[cfg(unix)]
pub fn check_libraries() -> Result<(), String> {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    match needed_library(is_set) {
        Some(library) if unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW) }.is_null() => {
            let file = library.to_string_lossy();
            let name = file.trim_end_matches(".so.0");
            Err(format!("{name} is missing; install it and try again"))
        }
        _ => Ok(()),
    }
}

pub struct GameWindow {
    event_loop: EventLoop<()>,
    app: App,
}

impl GameWindow {
    /// Opens the window and publishes its size and the display's to the guest,
    /// which reads both while it loads.
    pub fn open(options: Options) -> Result<GameWindow, String> {
        #[cfg(unix)]
        check_libraries()?;
        #[cfg(unix)]
        let event_loop =
            EventLoop::new().map_err(|error| format!("cannot connect to a display: {error}"))?;
        // Without high DPI, Windows scales the picture up, as Wayland does.
        #[cfg(windows)]
        let event_loop = {
            use winit::platform::windows::EventLoopBuilderExtWindows;
            EventLoop::builder()
                .with_dpi_aware(options.high_dpi)
                .build()
                .map_err(|error| format!("cannot open a window: {error}"))?
        };
        let mut window = GameWindow {
            event_loop,
            app: App {
                options,
                surface: None,
                error: None,
                close_requested: false,
                events: Vec::new(),
                modifiers: ModifiersState::empty(),
                mouse_locked: false,
                twins: None,
                cursor_visible: true,
                text_area: None,
            },
        };
        window.pump();
        if let Some(error) = window.app.error.take() {
            return Err(error);
        }
        let surface = window
            .app
            .surface
            .as_ref()
            .ok_or("the display did not provide a window")?;
        let monitor = surface
            .window
            .current_monitor()
            .or_else(|| surface.window.available_monitors().next());
        if let Some(monitor) = monitor {
            let size = monitor.size();
            info(&format!(
                "Display: {}x{} at {} Hz on {}",
                size.width,
                size.height,
                monitor.refresh_rate_millihertz().unwrap_or(0) as f64 / 1000.0,
                if cfg!(windows) {
                    "Windows"
                } else if surface.wayland {
                    "Wayland"
                } else {
                    "X11"
                }
            ));
            std::env::set_var(
                display_size::DISPLAY_SIZE_ENVIRONMENT,
                format!("{}x{}", size.width, size.height),
            );
        }
        Ok(window)
    }

    /// Handles pending events. Returns false once the user closed the window.
    pub fn pump(&mut self) -> bool {
        let status = self
            .event_loop
            .pump_app_events(Some(Duration::ZERO), &mut self.app);
        !self.app.close_requested && !matches!(status, PumpStatus::Exit(_))
    }

    /// Like `pump`. While somebody moves or resizes the window, Windows stays
    /// inside this call until the mouse button is up. `serve` then keeps
    /// Roblox's main-thread work going, which the picture waits for.
    #[cfg(windows)]
    pub fn pump_and(&mut self, serve: &mut dyn FnMut()) -> bool {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetGUIThreadInfo, SetTimer, GUITHREADINFO, GUI_INMENUMODE, GUI_INMOVESIZE,
            GUI_SYSTEMMENUMODE,
        };
        const EVERY_MILLIS: u32 = 10;
        thread_local! {
            static SERVE: Cell<Option<*mut (dyn FnMut() + 'static)>> = const { Cell::new(None) };
            static TIMER: usize = unsafe { SetTimer(null_mut(), 0, EVERY_MILLIS, Some(on_timer)) };
        }
        unsafe extern "system" fn on_timer(_: HWND, _: u32, _: usize, _: u32) {
            let mut state: GUITHREADINFO = std::mem::zeroed();
            state.cbSize = size_of::<GUITHREADINFO>() as u32;
            // Otherwise the pump would never end when a turn takes longer than
            // the timer.
            let is_held = GetGUIThreadInfo(GetCurrentThreadId(), &mut state) != 0
                && state.flags & (GUI_INMOVESIZE | GUI_INMENUMODE | GUI_SYSTEMMENUMODE) != 0;
            // Taken out, so it never runs inside itself.
            if let (true, Some(serve)) = (is_held, SERVE.get()) {
                SERVE.set(None);
                (*serve)();
                SERVE.set(Some(serve));
            }
        }
        TIMER.with(|_| {});
        let serve: *mut (dyn FnMut() + '_) = serve;
        // SAFETY: only the lifetime changes, and it is taken back below.
        SERVE.set(Some(unsafe {
            std::mem::transmute::<*mut (dyn FnMut() + '_), *mut (dyn FnMut() + 'static)>(serve)
        }));
        let is_open = self.pump();
        SERVE.set(None);
        is_open
    }

    #[cfg(unix)]
    pub fn pump_and(&mut self, _serve: &mut dyn FnMut()) -> bool {
        self.pump()
    }

    /// Rests until an event arrives, `timeout` passes or, `for_drawing`, the
    /// drawing thread waits. Returns whether events are waiting.
    #[cfg(windows)]
    pub fn wait(&self, timeout: Duration, for_drawing: bool) -> bool {
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT,
        };
        // Other waits end only at whole milliseconds.
        thread_local!(static TIMER: HANDLE = unsafe {
            let flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
            CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), flags, TIMER_ALL_ACCESS)
        });
        let mut has_events = false;
        let mut run = |doorbell: Option<vulkan_slow::Bell>| {
            let timer = TIMER.with(|timer| *timer);
            let due = -((timeout.as_nanos() / 100).max(1) as i64);
            let mut watched = Vec::with_capacity(2);
            watched.extend(doorbell.map(|doorbell| doorbell as HANDLE));
            // Windows before version 1803 has no such timer.
            watched.extend((!timer.is_null()).then_some(timer));
            let count = watched.len() as u32;
            let limit = if timer.is_null() { 1 } else { 100 };
            let ended = unsafe {
                if !timer.is_null() {
                    SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0);
                }
                let flags = MWMO_INPUTAVAILABLE;
                MsgWaitForMultipleObjectsEx(count, watched.as_ptr(), limit, QS_ALLINPUT, flags)
            };
            has_events = ended == WAIT_OBJECT_0 + count;
            doorbell.is_some() && ended == WAIT_OBJECT_0
        };
        if for_drawing {
            vulkan_slow::rest(|doorbell| run(Some(doorbell)));
        } else {
            run(None);
        }
        has_events
    }

    /// Rests until an event arrives, `timeout` passes or, `for_drawing`, the
    /// drawing thread waits. Returns whether events are waiting.
    #[cfg(unix)]
    pub fn wait(&self, timeout: Duration, for_drawing: bool) -> bool {
        let watch = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as libc::c_long,
        };
        let mut has_events = false;
        if !for_drawing {
            let mut watched = watch(self.event_loop.as_fd().as_raw_fd());
            unsafe { libc::ppoll(&mut watched, 1, &timeout, std::ptr::null()) };
            return watched.revents != 0;
        }
        vulkan_slow::rest(|doorbell| {
            let mut watched = [watch(self.event_loop.as_fd().as_raw_fd()), watch(doorbell)];
            let count = watched.len() as libc::nfds_t;
            unsafe { libc::ppoll(watched.as_mut_ptr(), count, &timeout, std::ptr::null()) };
            has_events = watched[0].revents != 0;
            watched[1].revents != 0
        });
        has_events
    }

    /// Input since the last call.
    pub fn take_events(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.app.events)
    }

    pub fn has_focus(&self) -> bool {
        self.app
            .surface
            .as_ref()
            .is_some_and(|surface| surface.window.has_focus())
    }

    /// Locks the mouse for camera control. Once unlocked, the pointer returns
    /// to `position`, where Roblox still believes it is.
    pub fn set_mouse_locked(&mut self, locked: bool, position: Option<(f32, f32)>) {
        if locked == self.app.mouse_locked {
            return;
        }
        let scale = self.app.render_scale();
        let Some(surface) = &self.app.surface else {
            return;
        };
        let window = &surface.window;
        if locked {
            // X11 and Windows cannot hold the pointer still, only keep it inside.
            let mut grabbed = window.set_cursor_grab(CursorGrabMode::Locked);
            self.app.twins = None;
            if grabbed.is_err() {
                grabbed = window.set_cursor_grab(CursorGrabMode::Confined);
                self.app.twins = cfg!(unix).then(Twins::default);
            }
            if let Err(error) = grabbed {
                warn(&format!("Cannot lock the mouse: {error}"));
            }
        } else {
            if let Some((x, y)) = position {
                let _ = window.set_cursor_position(PhysicalPosition::new(x / scale, y / scale));
            }
            let _ = window.set_cursor_grab(CursorGrabMode::None);
        }
        self.app.mouse_locked = locked;
    }

    pub fn set_fullscreen(&self, wanted: Option<bool>) {
        self.app.set_fullscreen(wanted);
    }

    /// Hides the desktop's cursor, once Roblox draws its own.
    pub fn set_cursor_visible(&mut self, visible: bool) {
        if visible != std::mem::replace(&mut self.app.cursor_visible, visible) {
            if let Some(surface) = &self.app.surface {
                surface.window.set_cursor_visible(visible);
            }
        }
    }

    /// Turns the input method on while a text box has focus.
    pub fn set_text_area(&mut self, area: Option<[f32; 4]>) {
        if area == self.app.text_area {
            return;
        }
        self.app.text_area = area;
        let scale = self.app.render_scale();
        let Some(surface) = &self.app.surface else {
            return;
        };
        surface.window.set_ime_allowed(area.is_some());
        if let Some(area) = area {
            let [x, y, width, height] = area.map(|value| value / scale);
            surface.window.set_ime_cursor_area(
                PhysicalPosition::new(x, y),
                PhysicalSize::new(width, height),
            );
        }
    }

    pub fn refresh_rate(&self) -> Option<f32> {
        let window = &self.app.surface.as_ref()?.window;
        let monitor = window
            .current_monitor()
            .or_else(|| window.available_monitors().next())?;
        Some(monitor.refresh_rate_millihertz()? as f32 / 1000.0)
    }

    pub fn hide(&self) {
        if let Some(surface) = &self.app.surface {
            surface.window.set_visible(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_needed_library_follows_the_display() {
        let needed = |set: &[&str]| needed_library(|name| set.contains(&name));
        let (wayland, x11) = (Some(c"libxkbcommon.so.0"), Some(c"libxkbcommon-x11.so.0"));
        assert_eq!(needed(&["WAYLAND_DISPLAY", "DISPLAY"]), wayland);
        assert_eq!(needed(&["WAYLAND_SOCKET"]), wayland);
        assert_eq!(needed(&["DISPLAY"]), x11);
        // winit itself says that there is no display.
        assert_eq!(needed(&[]), None);
    }

    #[test]
    fn a_movement_reported_twice_counts_once() {
        let kept = |deltas: &[i32]| {
            let mut twins = Twins::default();
            let is_kept = |delta: &&i32| !twins.is_second((f64::from(**delta), 0.0));
            deltas.iter().filter(is_kept).copied().collect::<Vec<_>>()
        };
        assert_eq!(kept(&[9, 1, 1, 1, 1, 2, 2]), [9, 1, 1, 2]);
        assert_eq!(kept(&[1, 2, 3, 4, 5, 5, 5]), [1, 2, 3, 4, 5, 5, 5]);
    }

    #[test]
    fn render_size_follows_dpi_mode_and_ignores_unusable_sizes() {
        let physical = PhysicalSize::new(1920, 1080);
        let size = |width, height| Some(DisplaySize { width, height });
        assert_eq!(render_size(physical, 1.5, true), size(1280, 720));
        assert_eq!(render_size(physical, 1.5, false), size(1920, 1080));
        assert_eq!(render_size(PhysicalSize::new(1920, 1), 1.0, false), None);
        assert_eq!(render_size(PhysicalSize::new(300, 200), 2.0, true), None);
    }
}
