// SPDX-License-Identifier: Apache-2.0

//! Roblox's OpenGL ES renderer on the host's EGL, for computers without a
//! working Vulkan driver. The idea is Nightcap's `opengl` backend.
//!
//! With this backend Roblox finds no Vulkan and falls back to OpenGL by itself.
//! It also does so when the only Vulkan driver draws with the processor.
//! It gets the driver's own `gl` functions. Only the EGL calls that name the
//! display and the window, choose pixels for it or show a frame are wrapped.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::display_size;
use super::linker::LinkerRegistry;
use super::text_overlay::Rectangle;
use super::vulkan::{self, lock, Pacing, Window};
use super::vulkan_slow::{Work, SLOW_FRAMES};
use super::vulkan_text;
use crate::logger::{info, warn};

type Handle = *mut c_void;

const NONE: i32 = 0x3038;
const WIDTH: i32 = 0x3057;
const HEIGHT: i32 = 0x3056;
const NATIVE_VISUAL_ID: i32 = 0x302e;
const CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EXTENSIONS: i32 = 0x3055;
const PRESENT_OPAQUE: i32 = 0x31df;
const PLATFORM_X11: u32 = 0x31d5;
const PLATFORM_WAYLAND: u32 = 0x31d8;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SURFACE: Mutex<Option<Surface>> = Mutex::new(None);

/// The window's surface while Roblox has one.
struct Surface {
    display: usize,
    surface: usize,
    config: usize,
    /// Wayland's own object for the window's size.
    wayland: usize,
    size: display_size::DisplaySize,
    overlay: Option<Overlay>,
}

unsafe fn open(name: &CStr) -> Option<Handle> {
    let library = libc::dlopen(name.as_ptr(), libc::RTLD_NOW);
    (!library.is_null()).then_some(library)
}

unsafe fn symbol(library: Handle, name: &CStr) -> Option<usize> {
    let address = libc::dlsym(library, name.as_ptr());
    (!address.is_null()).then_some(address as usize)
}

macro_rules! host_functions {
    ($($field:ident: $name:literal fn($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Host {
            egl: usize,
            gles: usize,
            $($field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl Host {
            unsafe fn load() -> Result<Host, String> {
                let egl = open(c"libEGL.so.1").ok_or("libEGL.so.1 is missing")?;
                let gles = open(c"libGLESv2.so.2").ok_or("libGLESv2.so.2 is missing")?;
                Ok(Host {
                    egl: egl as usize,
                    gles: gles as usize,
                    $($field: {
                        let address = symbol(egl, $name)
                            .ok_or_else(|| format!("libEGL.so.1 has no {:?}", $name))?;
                        std::mem::transmute::<
                            usize,
                            unsafe extern "C" fn($($argument),*) $(-> $result)?,
                        >(address)
                    },)*
                })
            }
        }
    };
}

host_functions! {
    get_platform_display: c"eglGetPlatformDisplay" fn(u32, Handle, *const isize) -> Handle;
    query_string: c"eglQueryString" fn(Handle, i32) -> *const c_char;
    choose_config: c"eglChooseConfig" fn(Handle, *const i32, *mut Handle, i32, *mut i32) -> u32;
    get_config_attribute: c"eglGetConfigAttrib" fn(Handle, Handle, i32, *mut i32) -> u32;
    create_window_surface: c"eglCreateWindowSurface" fn(Handle, Handle, Handle, *const i32) -> Handle;
    destroy_surface: c"eglDestroySurface" fn(Handle, Handle) -> u32;
    query_surface: c"eglQuerySurface" fn(Handle, Handle, i32, *mut i32) -> u32;
    swap_buffers: c"eglSwapBuffers" fn(Handle, Handle) -> u32;
    swap_interval: c"eglSwapInterval" fn(Handle, i32) -> u32;
    create_context: c"eglCreateContext" fn(Handle, Handle, Handle, *const i32) -> Handle;
    destroy_context: c"eglDestroyContext" fn(Handle, Handle) -> u32;
    get_current_context: c"eglGetCurrentContext" fn() -> Handle;
    make_current: c"eglMakeCurrent" fn(Handle, Handle, Handle, Handle) -> u32;
    get_proc_address: c"eglGetProcAddress" fn(*const c_char) -> *mut c_void;
}

fn host() -> Result<&'static Host, &'static str> {
    static HOST: OnceLock<Result<Host, String>> = OnceLock::new();
    HOST.get_or_init(|| unsafe { Host::load() })
        .as_ref()
        .map_err(String::as_str)
}

/// Hides Vulkan, so Roblox draws with OpenGL. Has to come before its library is loaded.
pub fn activate() -> Result<(), String> {
    host().map_err(|error| format!("{error}; install your graphics driver's OpenGL part"))?;
    ACTIVE.store(true, Ordering::Release);
    Ok(())
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn wrapped(name: &str) -> Option<usize> {
    let function = match name {
        "eglGetDisplay" => get_display as *const (),
        "eglChooseConfig" => choose_config as *const (),
        "eglCreateWindowSurface" => create_window_surface as *const (),
        "eglDestroySurface" => destroy_surface as *const (),
        "eglSwapBuffers" => swap_buffers as *const (),
        "eglSwapInterval" => swap_interval as *const (),
        "eglGetProcAddress" => get_proc_address as *const (),
        _ => return None,
    };
    Some(function as usize)
}

/// The function Roblox gets for a name of EGL or OpenGL ES.
fn function(name: &CStr) -> Option<usize> {
    let host = host().ok()?;
    let text = name.to_str().ok()?;
    if let Some(function) = wrapped(text) {
        return Some(function);
    }
    let library = if text.starts_with("egl") {
        host.egl
    } else {
        host.gles
    };
    unsafe {
        symbol(library as Handle, name).or_else(|| {
            let address = (host.get_proc_address)(name.as_ptr());
            (!address.is_null()).then_some(address as usize)
        })
    }
}

/// Puts the driver's functions in place of the ones that refuse everything. This
/// only opens small libraries; the driver itself loads with the first display.
pub fn register(registry: &mut LinkerRegistry) {
    if host().is_err() {
        return;
    }
    for library in ["libEGL.so", "libGLESv2.so"] {
        for name in registry.synthetic_symbols(library).into_keys() {
            let address = std::ffi::CString::new(name.as_str())
                .ok()
                .and_then(|name| function(&name));
            match address {
                Some(address) => registry.register_synthetic_symbol(library, &name, address),
                None if is_active() => warn(&format!("Your OpenGL driver has no {name}")),
                None => {}
            }
        }
    }
}

/// EGL's lists end with NONE and hold a value after each name.
unsafe fn attributes(list: *const i32) -> Vec<i32> {
    let mut copy = Vec::new();
    if !list.is_null() {
        let mut next = list;
        while *next != NONE {
            copy.extend([*next, *next.add(1)]);
            next = next.add(2);
        }
    }
    copy
}

unsafe extern "C" fn get_display(_native: Handle) -> Handle {
    let (Ok(host), Some((window, _))) = (host(), vulkan::target()) else {
        return std::ptr::null_mut();
    };
    let (platform, display) = match window {
        Window::Wayland { display, .. } => (PLATFORM_WAYLAND, display),
        Window::Xlib { display, .. } => (PLATFORM_X11, display),
    };
    info("Drawing with OpenGL");
    (host.get_platform_display)(platform, display as Handle, std::ptr::null())
}

unsafe extern "C" fn choose_config(
    display: Handle,
    wanted: *const i32,
    output: *mut Handle,
    room: i32,
    count: *mut i32,
) -> u32 {
    let Ok(host) = host() else { return 0 };
    let visual = match vulkan::target() {
        Some((Window::Xlib { visual, .. }, _)) if visual != 0 => visual as i32,
        _ => return (host.choose_config)(display, wanted, output, room, count),
    };
    let mut total = 0;
    if (host.choose_config)(display, wanted, std::ptr::null_mut(), 0, &mut total) == 0 {
        return 0;
    }
    let mut configs = vec![std::ptr::null_mut(); total.max(0) as usize];
    if (host.choose_config)(display, wanted, configs.as_mut_ptr(), total, &mut total) == 0 {
        return 0;
    }
    configs.truncate(total.max(0) as usize);
    // X11 refuses a surface whose pixels differ from the window's.
    let fits = |config: &Handle| {
        let mut value = 0;
        (host.get_config_attribute)(display, *config, NATIVE_VISUAL_ID, &mut value) != 0
            && value == visual
    };
    let fitting: Vec<_> = configs.iter().copied().filter(|one| fits(one)).collect();
    let chosen = if fitting.is_empty() { configs } else { fitting };
    let copied = if output.is_null() {
        chosen.len()
    } else {
        let copied = chosen.len().min(room.max(0) as usize);
        std::ptr::copy_nonoverlapping(chosen.as_ptr(), output, copied);
        copied
    };
    if !count.is_null() {
        *count = copied as i32;
    }
    1
}

struct WaylandWindow {
    create: unsafe extern "C" fn(Handle, c_int, c_int) -> Handle,
    destroy: unsafe extern "C" fn(Handle),
    resize: unsafe extern "C" fn(Handle, c_int, c_int, c_int, c_int),
}

fn wayland_window() -> Option<&'static WaylandWindow> {
    static FUNCTIONS: OnceLock<Option<WaylandWindow>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| unsafe {
            let library = open(c"libwayland-egl.so.1")?;
            Some(WaylandWindow {
                create: std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(Handle, c_int, c_int) -> Handle,
                >(symbol(library, c"wl_egl_window_create")?),
                destroy: std::mem::transmute::<usize, unsafe extern "C" fn(Handle)>(symbol(
                    library,
                    c"wl_egl_window_destroy",
                )?),
                resize: std::mem::transmute::<
                    usize,
                    unsafe extern "C" fn(Handle, c_int, c_int, c_int, c_int),
                >(symbol(library, c"wl_egl_window_resize")?),
            })
        })
        .as_ref()
}

unsafe extern "C" fn create_window_surface(
    display: Handle,
    config: Handle,
    _window: Handle,
    wanted: *const i32,
) -> Handle {
    let failed = std::ptr::null_mut();
    let (Ok(host), Some((window, _))) = (host(), vulkan::target()) else {
        return failed;
    };
    let size = display_size::window_size();
    let mut wayland = failed;
    let native = match window {
        Window::Wayland { surface, .. } => {
            let Some(functions) = wayland_window() else {
                warn("OpenGL needs libwayland-egl.so.1, which comes with Wayland");
                return failed;
            };
            wayland = (functions.create)(surface as Handle, size.width, size.height);
            wayland
        }
        Window::Xlib { window, .. } => window as Handle,
    };
    let mut attributes = attributes(wanted);
    let extensions = (host.query_string)(display, EXTENSIONS);
    let has_opaque = !extensions.is_null()
        && CStr::from_ptr(extensions)
            .to_string_lossy()
            .split(' ')
            .any(|name| name == "EGL_EXT_present_opaque");
    if has_opaque {
        // The desktop would show through wherever a game leaves alpha below one.
        attributes.extend([PRESENT_OPAQUE, 1]);
    }
    attributes.push(NONE);
    vulkan::own_surface();
    let surface = (host.create_window_surface)(display, config, native, attributes.as_ptr());
    info(&format!(
        "OpenGL surface: {}x{}, {}",
        size.width,
        size.height,
        if surface.is_null() { "failed" } else { "ready" }
    ));
    if surface.is_null() {
        destroy_wayland(wayland as usize);
        return failed;
    }
    *lock(&SURFACE) = Some(Surface {
        display: display as usize,
        surface: surface as usize,
        config: config as usize,
        wayland: wayland as usize,
        size,
        overlay: None,
    });
    surface
}

unsafe fn destroy_wayland(window: usize) {
    if let Some(functions) = wayland_window().filter(|_| window != 0) {
        (functions.destroy)(window as Handle);
    }
}

unsafe extern "C" fn destroy_surface(display: Handle, surface: Handle) -> u32 {
    let Ok(host) = host() else { return 0 };
    let mut current = lock(&SURFACE);
    let is_window = |known: &mut Surface| known.surface == surface as usize;
    let known = current.take_if(is_window);
    if let Some(overlay) = known.as_ref().and_then(|known| known.overlay.as_ref()) {
        (host.destroy_context)(display, overlay.context as Handle);
    }
    let result = (host.destroy_surface)(display, surface);
    if let Some(known) = known {
        destroy_wayland(known.wayland);
    }
    result
}

/// Wayland never tears, and waiting for it there would stop Roblox while its
/// window is hidden.
fn interval(window: Window, pacing: Pacing) -> i32 {
    match (window, pacing) {
        (Window::Xlib { .. }, Pacing::Vsync) => 1,
        _ => 0,
    }
}

/// The player's setting decides, not Roblox.
unsafe extern "C" fn swap_interval(display: Handle, _wanted: i32) -> u32 {
    let (Ok(host), Some((window, pacing))) = (host(), vulkan::target()) else {
        return 0;
    };
    (host.swap_interval)(display, interval(window, pacing))
}

unsafe extern "C" fn swap_buffers(display: Handle, surface: Handle) -> u32 {
    let Ok(host) = host() else { return 0 };
    let mut current = lock(&SURFACE);
    let Some(known) = current
        .as_mut()
        .filter(|known| known.surface == surface as usize)
    else {
        return (host.swap_buffers)(display, surface);
    };
    if vulkan::frame_count() == 0 {
        // Roblox may never ask, and the driver's default is to wait.
        swap_interval(display, 0);
    }
    if let Some(picture) = vulkan_text::picture() {
        SLOW_FRAMES.time(Work::Overlay, || known.draw(host, &picture));
    }
    let result = SLOW_FRAMES.time(Work::Showing, || (host.swap_buffers)(display, surface));
    let size = display_size::window_size();
    if size != known.size {
        known.size = size;
        if let Some(functions) = wayland_window().filter(|_| known.wayland != 0) {
            let window = known.wayland as Handle;
            (functions.resize)(window, size.width, size.height, 0, 0);
        }
    }
    vulkan::note_frame(result != 0);
    result
}

unsafe extern "C" fn get_proc_address(name: *const c_char) -> *mut c_void {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    function(CStr::from_ptr(name)).map_or(std::ptr::null_mut(), |address| address as Handle)
}

const VERTEX_SHADER: &CStr = c"#version 300 es
layout(location = 0) in highp ivec2 position;
layout(location = 1) in highp uvec2 size;
layout(location = 2) in lowp vec4 color;
uniform highp vec2 pixel;
out lowp vec4 shade;
void main() {
  vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  vec2 place = (vec2(position) + corner * vec2(size)) * pixel - 1.0;
  gl_Position = vec4(place.x, -place.y, 0.0, 1.0);
  shade = color;
}
";
const FRAGMENT_SHADER: &CStr = c"#version 300 es
in lowp vec4 shade;
out lowp vec4 color;
void main() { color = shade; }
";

macro_rules! gl_functions {
    ($($field:ident: $name:literal fn($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Gl { $($field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)* }

        impl Gl {
            fn load() -> Option<Gl> {
                Some(Gl { $($field: unsafe {
                    std::mem::transmute::<
                        usize,
                        unsafe extern "C" fn($($argument),*) $(-> $result)?,
                    >(function($name)?)
                },)* })
            }
        }
    };
}

gl_functions! {
    create_shader: c"glCreateShader" fn(u32) -> u32;
    shader_source: c"glShaderSource" fn(u32, i32, *const *const c_char, *const i32);
    compile_shader: c"glCompileShader" fn(u32);
    create_program: c"glCreateProgram" fn() -> u32;
    attach_shader: c"glAttachShader" fn(u32, u32);
    link_program: c"glLinkProgram" fn(u32);
    get_program: c"glGetProgramiv" fn(u32, u32, *mut i32);
    use_program: c"glUseProgram" fn(u32);
    get_uniform_location: c"glGetUniformLocation" fn(u32, *const c_char) -> i32;
    uniform2: c"glUniform2f" fn(i32, f32, f32);
    gen_buffers: c"glGenBuffers" fn(i32, *mut u32);
    bind_buffer: c"glBindBuffer" fn(u32, u32);
    buffer_data: c"glBufferData" fn(u32, isize, *const c_void, u32);
    enable_attribute: c"glEnableVertexAttribArray" fn(u32);
    integer_attribute: c"glVertexAttribIPointer" fn(u32, i32, u32, i32, *const c_void);
    attribute: c"glVertexAttribPointer" fn(u32, i32, u32, u8, i32, *const c_void);
    divisor: c"glVertexAttribDivisor" fn(u32, u32);
    enable: c"glEnable" fn(u32);
    blend: c"glBlendFuncSeparate" fn(u32, u32, u32, u32);
    viewport: c"glViewport" fn(i32, i32, i32, i32);
    draw: c"glDrawArraysInstanced" fn(u32, i32, i32, i32);
}

/// Draws Tophat's text and numbers from a context of its own, so nothing of
/// Roblox's state has to be saved and put back.
struct Overlay {
    context: usize,
    gl: Gl,
    pixel: i32,
    /// The picture in the vertex buffer.
    drawn: Option<Arc<Vec<Rectangle>>>,
}

impl Surface {
    unsafe fn draw(&mut self, host: &Host, picture: &Arc<Vec<Rectangle>>) {
        let (display, surface) = (self.display as Handle, self.surface as Handle);
        let roblox = (host.get_current_context)();
        let is_new = self.overlay.is_none();
        if is_new {
            let version = [CONTEXT_CLIENT_VERSION, 3, NONE];
            let context = (host.create_context)(
                display,
                self.config as Handle,
                std::ptr::null_mut(),
                version.as_ptr(),
            );
            let Some(gl) = Gl::load().filter(|_| !context.is_null()) else {
                warn("The overlay and typed text cannot be shown with this OpenGL driver");
                return vulkan_text::show(None);
            };
            self.overlay = Some(Overlay {
                context: context as usize,
                gl,
                pixel: 0,
                drawn: None,
            });
        }
        let Some(overlay) = &mut self.overlay else {
            return;
        };
        if (host.make_current)(display, surface, surface, overlay.context as Handle) != 0 {
            if is_new && !overlay.prepare() {
                warn("The overlay's OpenGL shader does not work");
            }
            let (mut width, mut height) = (0, 0);
            (host.query_surface)(display, surface, WIDTH, &mut width);
            (host.query_surface)(display, surface, HEIGHT, &mut height);
            overlay.draw(picture, width, height);
        }
        (host.make_current)(display, surface, surface, roblox);
    }
}

impl Overlay {
    unsafe fn prepare(&mut self) -> bool {
        const LINK_STATUS: u32 = 0x8b82;
        const ARRAY_BUFFER: u32 = 0x8892;
        const BLEND: u32 = 0x0be2;
        const SHORT: u32 = 0x1402;
        const UNSIGNED_SHORT: u32 = 0x1403;
        const UNSIGNED_BYTE: u32 = 0x1401;
        let gl = &self.gl;
        let program = (gl.create_program)();
        for (kind, source) in [(0x8b31, VERTEX_SHADER), (0x8b30, FRAGMENT_SHADER)] {
            let shader = (gl.create_shader)(kind);
            (gl.shader_source)(shader, 1, &source.as_ptr(), std::ptr::null());
            (gl.compile_shader)(shader);
            (gl.attach_shader)(program, shader);
        }
        (gl.link_program)(program);
        let mut is_linked = 0;
        (gl.get_program)(program, LINK_STATUS, &mut is_linked);
        (gl.use_program)(program);
        self.pixel = (gl.get_uniform_location)(program, c"pixel".as_ptr());
        let mut buffer = 0;
        (gl.gen_buffers)(1, &mut buffer);
        (gl.bind_buffer)(ARRAY_BUFFER, buffer);
        let stride = std::mem::size_of::<Rectangle>() as i32;
        let at = |offset: usize| offset as *const c_void;
        (gl.integer_attribute)(0, 2, SHORT, stride, at(0));
        (gl.integer_attribute)(1, 2, UNSIGNED_SHORT, stride, at(4));
        (gl.attribute)(2, 4, UNSIGNED_BYTE, 1, stride, at(8));
        for index in 0..3 {
            (gl.enable_attribute)(index);
            (gl.divisor)(index, 1);
        }
        (gl.enable)(BLEND);
        // The same as for Vulkan: color over color, and alpha adds up.
        (gl.blend)(0x0302, 0x0303, 1, 0x0303);
        is_linked != 0
    }

    unsafe fn draw(&mut self, picture: &Arc<Vec<Rectangle>>, width: i32, height: i32) {
        const ARRAY_BUFFER: u32 = 0x8892;
        const DYNAMIC_DRAW: u32 = 0x88e8;
        const TRIANGLE_STRIP: u32 = 5;
        let gl = &self.gl;
        let is_same = |drawn: &Arc<_>| Arc::ptr_eq(drawn, picture);
        if !self.drawn.as_ref().is_some_and(is_same) {
            let size = std::mem::size_of_val(picture.as_slice()) as isize;
            (gl.buffer_data)(ARRAY_BUFFER, size, picture.as_ptr().cast(), DYNAMIC_DRAW);
            self.drawn = Some(picture.clone());
        }
        (gl.viewport)(0, 0, width, height);
        (gl.uniform2)(
            self.pixel,
            2.0 / width.max(1) as f32,
            2.0 / height.max(1) as f32,
        );
        (gl.draw)(TRIANGLE_STRIP, 0, 4, picture.len() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_x11_waits_for_the_display() {
        let wayland = Window::Wayland {
            display: 0,
            surface: 0,
        };
        let x11 = Window::Xlib {
            display: 0,
            window: 0,
            visual: 0,
        };
        assert_eq!(interval(wayland, Pacing::Vsync), 0);
        assert_eq!(interval(x11, Pacing::Vsync), 1);
        assert_eq!(interval(x11, Pacing::Unthrottled), 0);
    }

    #[test]
    fn attribute_lists_are_copied_without_their_end() {
        let list = [1, 2, 3, 4, NONE, 9];
        assert_eq!(unsafe { attributes(list.as_ptr()) }, [1, 2, 3, 4]);
        assert!(unsafe { attributes(std::ptr::null()) }.is_empty());
    }
}
