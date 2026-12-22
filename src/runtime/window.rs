// SPDX-License-Identifier: Apache-2.0

//! The Roblox window on Wayland or X11.
//!
//! The main thread owns it and pumps its events between Roblox's main-thread
//! messages, so nothing here may block.

use std::num::NonZeroU32;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;
use std::time::Duration;

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::pump_events::{EventLoopExtPumpEvents, PumpStatus};
use winit::platform::wayland::{ActiveEventLoopExtWayland, WindowAttributesExtWayland};
use winit::window::{Window, WindowId};

use super::display_size::{self, DisplaySize};
use super::vulkan::{self, Pacing};
use crate::logger::{info, warn};

// Compositors can report tiny sizes while minimizing, and Roblox derives
// zero-sized textures from them. Nightcap keeps the last usable size too.
const MINIMUM: (u32, u32) = (160, 120);

pub struct Options {
    pub width: u32,
    pub height: u32,
    pub high_dpi: bool,
    pub pacing: Pacing,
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
            .with_name("tophat", "tophat")
            .with_inner_size(LogicalSize::new(self.options.width, self.options.height))
            .with_min_inner_size(LogicalSize::new(MINIMUM.0, MINIMUM.1));
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot create the window: {error}"))?;
        let window = Arc::new(window);
        vulkan::attach(&window, self.options.pacing)?;
        let painter = softbuffer::Context::new(window.clone())
            .and_then(|context| softbuffer::Surface::new(&context, window.clone()))
            .map_err(|error| format!("cannot draw to the window: {error}"))?;
        Ok(Surface {
            window,
            painter: Some(painter),
            wayland: event_loop.is_wayland(),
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

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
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

pub struct GameWindow {
    event_loop: EventLoop<()>,
    app: App,
}

impl GameWindow {
    /// Opens the window and publishes its size and the display's to the guest,
    /// which reads both while it loads.
    pub fn open(options: Options) -> Result<GameWindow, String> {
        let event_loop =
            EventLoop::new().map_err(|error| format!("cannot connect to a display: {error}"))?;
        let mut window = GameWindow {
            event_loop,
            app: App {
                options,
                surface: None,
                error: None,
                close_requested: false,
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
                if surface.wayland { "Wayland" } else { "X11" }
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

    /// Rests until an event arrives or `timeout` passes. Returns whether events
    /// are waiting.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut descriptor = libc::pollfd {
            fd: self.event_loop.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as libc::c_long,
        };
        unsafe { libc::ppoll(&mut descriptor, 1, &timeout, std::ptr::null()) > 0 }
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
