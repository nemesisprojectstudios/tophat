// SPDX-License-Identifier: Apache-2.0

//! Bionic stdio ABI adapter ported from Nightcap's bionic_stdio_runtime.cc.
//!
//! Android's public LP64 FILE stride is 152 bytes. The guest sees three opaque
//! standard-stream objects; host stdio remains responsible for the actual I/O.

#![cfg(target_os = "linux")]

use super::errno;
use std::ffi::{c_char, c_int, c_void, VaList};
use std::sync::Once;
use std::sync::OnceLock;

pub const BIONIC_FILE_SIZE: usize = 152;
pub const BIONIC_STANDARD_STREAM_COUNT: usize = 3;

#[repr(align(8))]
struct BionicFile([u8; BIONIC_FILE_SIZE]);

static mut BIONIC_FILES: [BionicFile; BIONIC_STANDARD_STREAM_COUNT] = [
    BionicFile([0; BIONIC_FILE_SIZE]),
    BionicFile([0; BIONIC_FILE_SIZE]),
    BionicFile([0; BIONIC_FILE_SIZE]),
];
static mut BIONIC_STDIN: *mut libc::FILE = std::ptr::null_mut();
static mut BIONIC_STDOUT: *mut libc::FILE = std::ptr::null_mut();
static mut BIONIC_STDERR: *mut libc::FILE = std::ptr::null_mut();
static INITIALIZE: Once = Once::new();

unsafe extern "C" {
    #[link_name = "stdin"]
    static mut HOST_STDIN: *mut libc::FILE;
    #[link_name = "stdout"]
    static mut HOST_STDOUT: *mut libc::FILE;
    #[link_name = "stderr"]
    static mut HOST_STDERR: *mut libc::FILE;

    fn vfprintf(stream: *mut libc::FILE, format: *const c_char, arguments: VaList) -> c_int;
    fn vfscanf(stream: *mut libc::FILE, format: *const c_char, arguments: VaList) -> c_int;
    fn vsnprintf(
        buffer: *mut c_char,
        size: usize,
        format: *const c_char,
        arguments: VaList,
    ) -> c_int;
    fn fputwc(character: libc::wchar_t, stream: *mut libc::FILE) -> u32;
}

pub fn initialize() {
    INITIALIZE.call_once(|| unsafe {
        BIONIC_STDIN = std::ptr::addr_of_mut!(BIONIC_FILES[0].0).cast();
        BIONIC_STDOUT = std::ptr::addr_of_mut!(BIONIC_FILES[1].0).cast();
        BIONIC_STDERR = std::ptr::addr_of_mut!(BIONIC_FILES[2].0).cast();
    });
}

pub fn bionic_file_array_address() -> usize {
    initialize();
    std::ptr::addr_of_mut!(BIONIC_FILES).cast::<u8>() as usize
}

pub fn bionic_stdin_address() -> usize {
    initialize();
    std::ptr::addr_of_mut!(BIONIC_STDIN).cast::<u8>() as usize
}

pub fn bionic_stdout_address() -> usize {
    initialize();
    std::ptr::addr_of_mut!(BIONIC_STDOUT).cast::<u8>() as usize
}

pub fn bionic_stderr_address() -> usize {
    initialize();
    std::ptr::addr_of_mut!(BIONIC_STDERR).cast::<u8>() as usize
}

unsafe fn host_stream(stream: *mut libc::FILE) -> *mut libc::FILE {
    let address = std::ptr::addr_of_mut!(BIONIC_FILES).cast::<u8>() as usize;
    let stream = stream as usize;
    if stream == address {
        HOST_STDIN
    } else if stream == address + BIONIC_FILE_SIZE {
        HOST_STDOUT
    } else if stream == address + 2 * BIONIC_FILE_SIZE {
        HOST_STDERR
    } else {
        stream as *mut libc::FILE
    }
}

fn bionic_c_locale() -> libc::locale_t {
    static LOCALE: OnceLock<usize> = OnceLock::new();
    *LOCALE.get_or_init(|| unsafe {
        let utf8 = libc::newlocale(libc::LC_ALL_MASK, c"C.UTF-8".as_ptr(), std::ptr::null_mut());
        if utf8.is_null() {
            libc::newlocale(libc::LC_ALL_MASK, c"C".as_ptr(), std::ptr::null_mut()) as usize
        } else {
            utf8 as usize
        }
    }) as libc::locale_t
}

pub(crate) struct ScopedBionicCLocale {
    previous: libc::locale_t,
}

impl ScopedBionicCLocale {
    pub(crate) fn new() -> Self {
        let saved = errno::last();
        let locale = bionic_c_locale();
        let previous = if locale.is_null() {
            std::ptr::null_mut()
        } else {
            unsafe { libc::uselocale(locale) }
        };
        errno::set(saved);
        Self { previous }
    }
}

impl Drop for ScopedBionicCLocale {
    fn drop(&mut self) {
        let saved = errno::last();
        if !self.previous.is_null() {
            unsafe {
                libc::uselocale(self.previous);
            }
        }
        errno::set(saved);
    }
}

pub(crate) unsafe fn call_vsnprintf(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let _locale = ScopedBionicCLocale::new();
    vsnprintf(buffer, size, format, arguments)
}

pub unsafe extern "C" fn bionic_fwrite_ffi(
    buffer: *const c_void,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
) -> usize {
    let stream = host_stream(stream);
    if buffer.is_null() || stream.is_null() {
        0
    } else {
        libc::fwrite(buffer, size, count, stream)
    }
}

pub unsafe extern "C" fn bionic_fread_ffi(
    buffer: *mut c_void,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
) -> usize {
    let stream = host_stream(stream);
    if buffer.is_null() || stream.is_null() {
        0
    } else {
        libc::fread(buffer, size, count, stream)
    }
}

pub unsafe extern "C" fn bionic_fflush_ffi(stream: *mut libc::FILE) -> c_int {
    if stream.is_null() {
        return 0;
    }
    let stream = host_stream(stream);
    if stream.is_null() {
        libc::EOF
    } else {
        libc::fflush(stream)
    }
}

pub unsafe extern "C" fn bionic_fclose_ffi(stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        libc::EOF
    } else {
        libc::fclose(stream)
    }
}

pub unsafe extern "C" fn bionic_feof_ffi(stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        0
    } else {
        libc::feof(stream)
    }
}

pub unsafe extern "C" fn bionic_ferror_ffi(stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        0
    } else {
        libc::ferror(stream)
    }
}

pub unsafe extern "C" fn bionic_clearerr_ffi(stream: *mut libc::FILE) {
    let stream = host_stream(stream);
    if !stream.is_null() {
        libc::clearerr(stream);
    }
}

pub unsafe extern "C" fn bionic_fileno_ffi(stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::fileno(stream)
    }
}

pub unsafe extern "C" fn bionic_fseek_ffi(
    stream: *mut libc::FILE,
    offset: libc::c_long,
    whence: c_int,
) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::fseek(stream, offset, whence)
    }
}

pub unsafe extern "C" fn bionic_ftell_ffi(stream: *mut libc::FILE) -> libc::c_long {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::ftell(stream)
    }
}

pub unsafe extern "C" fn bionic_fseeko_ffi(
    stream: *mut libc::FILE,
    offset: libc::off_t,
    whence: c_int,
) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::fseeko(stream, offset, whence)
    }
}

pub unsafe extern "C" fn bionic_ftello_ffi(stream: *mut libc::FILE) -> libc::off_t {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::ftello(stream)
    }
}

pub unsafe extern "C" fn bionic_fgets_ffi(
    string: *mut c_char,
    count: c_int,
    stream: *mut libc::FILE,
) -> *mut c_char {
    let stream = host_stream(stream);
    if string.is_null() || count <= 0 || stream.is_null() {
        std::ptr::null_mut()
    } else {
        libc::fgets(string, count, stream)
    }
}

pub unsafe extern "C" fn bionic_fputc_ffi(character: c_int, stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        libc::EOF
    } else {
        libc::fputc(character, stream)
    }
}

pub unsafe extern "C" fn bionic_fputs_ffi(string: *const c_char, stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if string.is_null() || stream.is_null() {
        libc::EOF
    } else {
        libc::fputs(string, stream)
    }
}

pub unsafe extern "C" fn bionic_getc_ffi(stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        libc::EOF
    } else {
        libc::fgetc(stream)
    }
}

pub unsafe extern "C" fn bionic_fputwc_ffi(
    character: libc::wchar_t,
    stream: *mut libc::FILE,
) -> u32 {
    let stream = host_stream(stream);
    if stream.is_null() {
        u32::MAX
    } else {
        fputwc(character, stream)
    }
}

pub unsafe extern "C" fn bionic_setvbuf_ffi(
    stream: *mut libc::FILE,
    buffer: *mut c_char,
    mode: c_int,
    size: usize,
) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        -1
    } else {
        libc::setvbuf(stream, buffer, mode, size)
    }
}

pub unsafe extern "C" fn bionic_ungetc_ffi(character: c_int, stream: *mut libc::FILE) -> c_int {
    let stream = host_stream(stream);
    if stream.is_null() {
        libc::EOF
    } else {
        libc::ungetc(character, stream)
    }
}

pub unsafe extern "C" fn bionic_vfprintf_ffi(
    stream: *mut libc::FILE,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let stream = host_stream(stream);
    if format.is_null() || stream.is_null() {
        return -1;
    }
    let _locale = ScopedBionicCLocale::new();
    vfprintf(stream, format, arguments)
}

pub unsafe extern "C" fn bionic_fprintf_ffi(
    stream: *mut libc::FILE,
    format: *const c_char,
    arguments: ...
) -> c_int {
    let stream = host_stream(stream);
    if format.is_null() || stream.is_null() {
        return -1;
    }
    let _locale = ScopedBionicCLocale::new();
    vfprintf(stream, format, arguments)
}

pub unsafe extern "C" fn bionic_vfscanf_ffi(
    stream: *mut libc::FILE,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let stream = host_stream(stream);
    if format.is_null() || stream.is_null() {
        return libc::EOF;
    }
    let _locale = ScopedBionicCLocale::new();
    vfscanf(stream, format, arguments)
}

pub unsafe extern "C" fn bionic_fscanf_ffi(
    stream: *mut libc::FILE,
    format: *const c_char,
    arguments: ...
) -> c_int {
    let stream = host_stream(stream);
    if format.is_null() || stream.is_null() {
        return libc::EOF;
    }
    let _locale = ScopedBionicCLocale::new();
    vfscanf(stream, format, arguments)
}

unsafe fn checked_count(buffer_size: usize, size: usize, count: usize) -> usize {
    if size != 0 && count > buffer_size / size {
        errno::set(libc::ERANGE);
        buffer_size / size
    } else {
        count
    }
}

pub unsafe extern "C" fn bionic_fread_chk_ffi(
    buffer: *mut c_void,
    buffer_size: usize,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
) -> usize {
    if buffer.is_null() {
        return 0;
    }
    let count = checked_count(buffer_size, size, count);
    bionic_fread_ffi(buffer, size, count, stream)
}

pub unsafe extern "C" fn bionic_fwrite_chk_ffi(
    buffer: *const c_void,
    buffer_size: usize,
    size: usize,
    count: usize,
    stream: *mut libc::FILE,
) -> usize {
    if buffer.is_null() {
        return 0;
    }
    let count = checked_count(buffer_size, size, count);
    bionic_fwrite_ffi(buffer, size, count, stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn temporary_stream() -> *mut libc::FILE {
        let stream = libc::tmpfile();
        assert!(!stream.is_null());
        stream
    }

    #[test]
    fn standard_stream_symbols_have_bionic_layout() {
        initialize();
        unsafe {
            let base = bionic_file_array_address();
            assert_eq!(base % std::mem::align_of::<usize>(), 0);
            assert_eq!(
                *(bionic_stdin_address() as *const *mut libc::FILE),
                base as *mut libc::FILE
            );
            assert_eq!(
                *(bionic_stdout_address() as *const *mut libc::FILE),
                (base + BIONIC_FILE_SIZE) as *mut libc::FILE
            );
            assert_eq!(
                *(bionic_stderr_address() as *const *mut libc::FILE),
                (base + 2 * BIONIC_FILE_SIZE) as *mut libc::FILE
            );
            assert_eq!(
                host_stream(base as *mut libc::FILE),
                std::ptr::addr_of!(HOST_STDIN).read()
            );
            assert_eq!(
                host_stream((base + BIONIC_FILE_SIZE) as *mut libc::FILE),
                std::ptr::addr_of!(HOST_STDOUT).read()
            );
            assert_eq!(
                host_stream((base + 2 * BIONIC_FILE_SIZE) as *mut libc::FILE),
                std::ptr::addr_of!(HOST_STDERR).read()
            );
        }
    }

    #[test]
    fn checked_io_clamps_to_the_buffer() {
        unsafe {
            let stream = temporary_stream();
            let input = [1_u8, 2, 3, 4];
            let mut output = [0_u8; 4];
            assert_eq!(
                bionic_fwrite_chk_ffi(input.as_ptr().cast(), 4, 1, 8, stream),
                4
            );
            assert_eq!(errno::last(), libc::ERANGE);
            assert_eq!(bionic_fseek_ffi(stream, 0, libc::SEEK_SET), 0);
            assert_eq!(
                bionic_fread_chk_ffi(output.as_mut_ptr().cast(), 4, 1, 8, stream),
                4
            );
            assert_eq!(output, input);
            assert_eq!(bionic_fclose_ffi(stream), 0);
        }
    }

    #[test]
    fn variadic_formatting_uses_the_host_stream() {
        unsafe {
            let stream = temporary_stream();
            let written = bionic_fprintf_ffi(stream, c"value=%d".as_ptr(), 42);
            assert_eq!(written, 8);
            assert_eq!(bionic_fseek_ffi(stream, 0, libc::SEEK_SET), 0);
            let mut buffer = [0_u8; 16];
            let count = bionic_fread_ffi(buffer.as_mut_ptr().cast(), 1, buffer.len(), stream);
            assert_eq!(&buffer[..count], b"value=42");
            assert_eq!(bionic_fclose_ffi(stream), 0);
        }
    }

    #[test]
    fn null_flush_and_invalid_streams_are_bounded() {
        unsafe {
            assert_eq!(bionic_fflush_ffi(std::ptr::null_mut()), 0);
            assert_eq!(bionic_fclose_ffi(std::ptr::null_mut()), libc::EOF);
            assert_eq!(bionic_feof_ffi(std::ptr::null_mut()), 0);
            assert_eq!(
                bionic_fread_ffi(std::ptr::null_mut(), 1, 1, std::ptr::null_mut()),
                0
            );
        }
    }
}
