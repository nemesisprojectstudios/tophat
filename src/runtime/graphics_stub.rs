// SPDX-License-Identifier: Apache-2.0

//! Fail-closed EGL/GLES and compression-trace stubs for headless inspection.

#![allow(non_snake_case)]

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::ptr;

const GL_INVALID_OPERATION: u32 = 0x0502;
const GL_FRAMEBUFFER_UNSUPPORTED: u32 = 0x8cdd;
const EGL_NOT_INITIALIZED: i32 = 0x3001;
const EGL_BAD_DISPLAY: i32 = 0x3008;

thread_local! {
    static GL_ERROR: Cell<u32> = const { Cell::new(0) };
    static EGL_ERROR: Cell<i32> = const { Cell::new(0x3000) };
}

fn gl_error() {
    GL_ERROR.with(|error| error.set(GL_INVALID_OPERATION));
}

fn egl_error(error: i32) {
    EGL_ERROR.with(|last| last.set(error));
}

macro_rules! gl_void {
    ($($name:ident),* $(,)?) => {$(
        pub extern "sysv64" fn $name() {
            gl_error();
        }
    )*};
}

macro_rules! egl_void_false {
    ($($name:ident),* $(,)?) => {$(
        pub extern "sysv64" fn $name() -> u32 {
            egl_error(EGL_BAD_DISPLAY);
            0
        }
    )*};
}

macro_rules! egl_null_handle {
    ($($name:ident),* $(,)?) => {$(
        pub extern "sysv64" fn $name() -> *mut c_void {
            egl_error(EGL_NOT_INITIALIZED);
            ptr::null_mut()
        }
    )*};
}

pub extern "sysv64" fn glGetError() -> u32 {
    GL_ERROR.with(|error| error.replace(0))
}

pub extern "sysv64" fn glGetString() -> *const u8 {
    gl_error();
    ptr::null()
}

pub extern "sysv64" fn glCreateShader() -> u32 {
    gl_error();
    0
}

pub extern "sysv64" fn glCreateProgram() -> u32 {
    gl_error();
    0
}

pub extern "sysv64" fn glCheckFramebufferStatus() -> u32 {
    gl_error();
    GL_FRAMEBUFFER_UNSUPPORTED
}

pub extern "sysv64" fn glGetUniformLocation() -> i32 {
    gl_error();
    -1
}

pub unsafe extern "sysv64" fn glGetIntegerv(_name: u32, data: *mut i32) {
    gl_error();
    if !data.is_null() {
        if _name == 0x0ba2 {
            ptr::write_bytes(data, 0, 4);
        } else {
            *data = 0;
        }
    }
}

pub unsafe extern "sysv64" fn glGetShaderiv(_shader: u32, _name: u32, parameters: *mut i32) {
    gl_error();
    if !parameters.is_null() {
        *parameters = 0;
    }
}

pub unsafe extern "sysv64" fn glGetProgramiv(_program: u32, _name: u32, parameters: *mut i32) {
    gl_error();
    if !parameters.is_null() {
        *parameters = 0;
    }
}

unsafe fn copy_log(buffer_size: i32, length: *mut i32, log: *mut c_char, message: &[u8]) {
    let source_length = message.len() as i32;
    if !length.is_null() {
        *length = source_length;
    }
    if log.is_null() || buffer_size <= 0 {
        return;
    }
    let count = (source_length as usize).min(buffer_size as usize - 1);
    ptr::copy_nonoverlapping(message.as_ptr().cast(), log, count);
    *log.add(count) = 0;
}

pub unsafe extern "sysv64" fn glGetShaderInfoLog(
    _shader: u32,
    buffer_size: i32,
    length: *mut i32,
    log: *mut c_char,
) {
    gl_error();
    copy_log(buffer_size, length, log, b"real GLES backend unavailable");
}

pub unsafe extern "sysv64" fn glGetProgramInfoLog(
    _program: u32,
    buffer_size: i32,
    length: *mut i32,
    log: *mut c_char,
) {
    gl_error();
    copy_log(buffer_size, length, log, b"real GLES backend unavailable");
}

pub unsafe extern "sysv64" fn glGetActiveUniform(
    _program: u32,
    _index: u32,
    buffer_size: i32,
    length: *mut i32,
    size: *mut i32,
    kind: *mut u32,
    name: *mut c_char,
) {
    gl_error();
    if !size.is_null() {
        *size = 0;
    }
    if !kind.is_null() {
        *kind = 0;
    }
    copy_log(buffer_size, length, name, b"");
}

pub unsafe extern "sysv64" fn glGenObjects(count: i32, objects: *mut u32) {
    gl_error();
    if count > 0 && !objects.is_null() {
        ptr::write_bytes(objects, 0, count as usize);
    }
}

pub extern "sysv64" fn eglGetError() -> i32 {
    EGL_ERROR.with(|error| error.replace(0x3000))
}

pub extern "sysv64" fn eglGetProcAddress() -> *mut c_void {
    ptr::null_mut()
}

pub extern "sysv64" fn eglGetCurrentContext() -> *mut c_void {
    ptr::null_mut()
}

pub extern "sysv64" fn ZSTD_trace_compress_begin() {}
pub extern "sysv64" fn ZSTD_trace_compress_end() {}
pub extern "sysv64" fn ZSTD_trace_decompress_begin() {}
pub extern "sysv64" fn ZSTD_trace_decompress_end() {}

gl_void!(
    glActiveTexture,
    glAttachShader,
    glBindAttribLocation,
    glBindBuffer,
    glBindFramebuffer,
    glBindRenderbuffer,
    glBindTexture,
    glBlendFunc,
    glBlendFuncSeparate,
    glBufferData,
    glBufferSubData,
    glClear,
    glClearColor,
    glClearDepthf,
    glClearStencil,
    glColorMask,
    glCompileShader,
    glCompressedTexImage2D,
    glCompressedTexSubImage2D,
    glCopyTexSubImage2D,
    glCullFace,
    glDeleteBuffers,
    glDeleteFramebuffers,
    glDeleteProgram,
    glDeleteRenderbuffers,
    glDeleteShader,
    glDeleteTextures,
    glDepthFunc,
    glDepthMask,
    glDisable,
    glDisableVertexAttribArray,
    glDrawArrays,
    glDrawElements,
    glEnable,
    glEnableVertexAttribArray,
    glFramebufferRenderbuffer,
    glFramebufferTexture2D,
    glGenerateMipmap,
    glLinkProgram,
    glPixelStorei,
    glPolygonOffset,
    glReadPixels,
    glReleaseShaderCompiler,
    glRenderbufferStorage,
    glScissor,
    glShaderSource,
    glStencilFunc,
    glStencilMask,
    glStencilOp,
    glTexImage2D,
    glTexParameterf,
    glTexParameterfv,
    glTexParameteri,
    glTexSubImage2D,
    glUniform1i,
    glUseProgram,
    glVertexAttribPointer,
    glViewport,
);

// These names share the same object-generation ABI.
pub use glGenObjects as glGenBuffers;
pub use glGenObjects as glGenFramebuffers;
pub use glGenObjects as glGenRenderbuffers;
pub use glGenObjects as glGenTextures;

egl_null_handle!(
    eglCreateContext,
    eglCreatePbufferSurface,
    eglCreateWindowSurface,
    eglGetDisplay
);

egl_void_false!(
    eglChooseConfig,
    eglDestroyContext,
    eglDestroySurface,
    eglGetConfigAttrib,
    eglInitialize,
    eglMakeCurrent,
    eglQuerySurface,
    eglSwapBuffers,
    eglSwapInterval,
    eglTerminate
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_gl_calls_report_an_error() {
        glBindRenderbuffer();
        assert_eq!(glGetError(), GL_INVALID_OPERATION);
        assert_eq!(glGetError(), 0);
        assert!(glGetString().is_null());
    }

    #[test]
    fn unsupported_egl_calls_do_not_create_handles() {
        assert!(eglGetDisplay().is_null());
        assert_eq!(eglGetError(), EGL_NOT_INITIALIZED);
        assert_eq!(eglGetError(), 0x3000);
    }
}
