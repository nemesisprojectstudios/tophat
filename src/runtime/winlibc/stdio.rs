// SPDX-License-Identifier: Apache-2.0

//! Buffered files, with Android's standard streams.

use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use super::files::{close, lseek, open, read, write, O_CREAT};
use super::*;
use crate::guest_variadic;
use crate::runtime::guest_abi::VaList;

pub const EOF: c_int = -1;
const SIZE: usize = 8192;
/// Size of `FILE` in Android's headers, which programs index an array with.
const GUEST_SIZE: usize = 152;

#[derive(PartialEq)]
enum Buffering {
    Full,
    Line,
    None,
}

struct State {
    fd: c_int,
    /// Bytes read ahead; the ones from `next` on are not used yet.
    ahead: Vec<u8>,
    next: usize,
    pending: Vec<u8>,
    ended: bool,
    failed: bool,
    buffering: Buffering,
}

/// Locks can be taken again by the thread that holds them, because a callback
/// may write to the same stream.
#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
pub struct FILE {
    owner: AtomicU32,
    depth: UnsafeCell<u32>,
    lock: Mutex<()>,
    state: UnsafeCell<State>,
}
unsafe impl Sync for FILE {}

impl FILE {
    const fn new(fd: c_int, buffering: Buffering) -> FILE {
        FILE {
            owner: AtomicU32::new(0),
            depth: UnsafeCell::new(0),
            lock: Mutex::new(()),
            state: UnsafeCell::new(State {
                fd,
                ahead: Vec::new(),
                next: 0,
                pending: Vec::new(),
                ended: false,
                failed: false,
                buffering,
            }),
        }
    }

    fn with<T>(&self, run: impl FnOnce(&mut State) -> T) -> T {
        let own = unsafe { gettid() } as u32;
        let guard = (self.owner.load(Ordering::Relaxed) != own).then(|| {
            let guard = self
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.owner.store(own, Ordering::Relaxed);
            guard
        });
        unsafe { *self.depth.get() += 1 };
        let result = run(unsafe { &mut *self.state.get() });
        unsafe { *self.depth.get() -= 1 };
        if guard.is_some() {
            self.owner.store(0, Ordering::Relaxed);
        }
        result
    }
}

static STREAMS: [FILE; 3] = [
    FILE::new(0, Buffering::Full),
    FILE::new(1, Buffering::Line),
    FILE::new(2, Buffering::None),
];
/// Stands for the array that old programs find the streams in.
static GUEST_STREAMS: [[u64; GUEST_SIZE / 8]; 3] = [[0; GUEST_SIZE / 8]; 3];

pub(super) struct StreamPointers([*const FILE; 3]);
unsafe impl Sync for StreamPointers {}
static POINTERS: StreamPointers = StreamPointers([
    &raw const STREAMS[0],
    &raw const STREAMS[1],
    &raw const STREAMS[2],
]);

pub(super) fn guest_streams() -> usize {
    GUEST_STREAMS.as_ptr() as usize
}
/// Address of `stdin`, `stdout` or `stderr`.
pub(super) fn stream_variable(number: usize) -> usize {
    &raw const POINTERS.0[number] as usize
}

unsafe fn file<'a>(stream: *mut FILE) -> &'a FILE {
    let offset = (stream as usize).wrapping_sub(guest_streams());
    if offset < GUEST_SIZE * 3 {
        return &STREAMS[offset / GUEST_SIZE];
    }
    &*stream
}

impl State {
    unsafe fn flush(&mut self) -> bool {
        let mut rest = self.pending.as_slice();
        while !rest.is_empty() {
            let written = write(self.fd, rest.as_ptr().cast(), rest.len());
            if written <= 0 {
                self.failed = true;
                self.pending.clear();
                return false;
            }
            rest = &rest[written as usize..];
        }
        self.pending.clear();
        true
    }

    /// Puts the file's position where the program thinks it is.
    fn forget_ahead(&mut self) {
        let unused = self.ahead.len() - self.next;
        if unused > 0 {
            unsafe { lseek(self.fd, -(unused as i64), 1) };
        }
        self.ahead.clear();
        self.next = 0;
    }

    unsafe fn put(&mut self, data: &[u8]) -> usize {
        self.forget_ahead();
        self.pending.extend_from_slice(data);
        let is_due = match self.buffering {
            Buffering::Full => self.pending.len() >= SIZE,
            Buffering::Line => self.pending.len() >= SIZE || data.contains(&b'\n'),
            Buffering::None => true,
        };
        if is_due && !self.flush() {
            return 0;
        }
        data.len()
    }

    unsafe fn fill(&mut self) -> bool {
        self.flush();
        self.ahead.resize(SIZE, 0);
        self.next = 0;
        let count = read(self.fd, self.ahead.as_mut_ptr().cast(), SIZE);
        self.ahead.truncate(count.max(0) as usize);
        self.ended |= count == 0;
        self.failed |= count < 0;
        count > 0
    }

    unsafe fn take(&mut self) -> Option<u8> {
        if self.next >= self.ahead.len() && !self.fill() {
            return None;
        }
        self.next += 1;
        Some(self.ahead[self.next - 1])
    }

    unsafe fn get(&mut self, target: &mut [u8]) -> usize {
        let mut done = 0;
        while done < target.len() {
            if self.next < self.ahead.len() {
                let count = (self.ahead.len() - self.next).min(target.len() - done);
                target[done..done + count]
                    .copy_from_slice(&self.ahead[self.next..self.next + count]);
                self.next += count;
                done += count;
            } else if target.len() - done >= SIZE {
                self.flush();
                let rest = &mut target[done..];
                let count = read(self.fd, rest.as_mut_ptr().cast(), rest.len());
                self.ended |= count == 0;
                self.failed |= count < 0;
                if count <= 0 {
                    break;
                }
                done += count as usize;
            } else if !self.fill() {
                break;
            }
        }
        done
    }
}

fn parse_mode(mode: &[u8]) -> Option<c_int> {
    let updates = mode.contains(&b'+');
    let access = if updates { 2 } else { 1 };
    Some(match mode.first()? {
        b'r' => {
            if updates {
                2
            } else {
                0
            }
        }
        b'w' => access | O_CREAT | 0x200,
        b'a' => access | O_CREAT | 0x400,
        _ => return None,
    })
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE {
    let Some(flags) = parse_mode(bytes(mode)) else {
        let _: i32 = fail(EINVAL);
        return null_mut();
    };
    fdopen(open(path, flags, 0o666), mode)
}
pub(super) unsafe extern "sysv64" fn fdopen(fd: c_int, _mode: *const c_char) -> *mut FILE {
    if fd < 0 {
        return null_mut();
    }
    Box::into_raw(Box::new(FILE::new(fd, Buffering::Full)))
}
pub(super) unsafe extern "sysv64" fn fclose(stream: *mut FILE) -> c_int {
    if stream.is_null() {
        return fail(EBADF);
    }
    let file = file(stream);
    let worked = file.with(|state| {
        let worked = state.flush();
        state.forget_ahead();
        close(state.fd) == 0 && worked
    });
    if !STREAMS.iter().any(|stream| std::ptr::eq(stream, file)) {
        drop(Box::from_raw(stream));
    }
    if worked {
        0
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn fflush(stream: *mut FILE) -> c_int {
    if stream.is_null() {
        for stream in &STREAMS {
            stream.with(|state| state.flush());
        }
        return 0;
    }
    if file(stream).with(|state| state.flush()) {
        0
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn fread(
    target: *mut c_void,
    size: usize,
    count: usize,
    stream: *mut FILE,
) -> usize {
    let Some(total) = size.checked_mul(count).filter(|total| *total > 0) else {
        return 0;
    };
    let target = std::slice::from_raw_parts_mut(target.cast(), total);
    file(stream).with(|state| state.get(target)) / size
}
pub(super) unsafe extern "sysv64" fn fwrite(
    data: *const c_void,
    size: usize,
    count: usize,
    stream: *mut FILE,
) -> usize {
    let Some(total) = size.checked_mul(count).filter(|total| *total > 0) else {
        return 0;
    };
    let data = std::slice::from_raw_parts(data.cast(), total);
    file(stream).with(|state| state.put(data)) / size
}
pub(super) unsafe extern "sysv64" fn fread_chk(
    target: *mut c_void,
    size: usize,
    count: usize,
    stream: *mut FILE,
    room: usize,
) -> usize {
    fread(
        target,
        size,
        count.min(room.checked_div(size).unwrap_or(0)),
        stream,
    )
}
pub(super) unsafe extern "sysv64" fn fwrite_chk(
    data: *const c_void,
    size: usize,
    count: usize,
    stream: *mut FILE,
    room: usize,
) -> usize {
    fwrite(
        data,
        size,
        count.min(room.checked_div(size).unwrap_or(0)),
        stream,
    )
}
pub(super) unsafe extern "sysv64" fn fgetc(stream: *mut FILE) -> c_int {
    file(stream)
        .with(|state| state.take())
        .map_or(EOF, c_int::from)
}
pub(super) unsafe extern "sysv64" fn fgets(
    target: *mut c_char,
    size: c_int,
    stream: *mut FILE,
) -> *mut c_char {
    let mut length = 0;
    file(stream).with(|state| {
        while length + 1 < size as usize {
            let Some(byte) = state.take() else { break };
            *target.add(length) = byte as c_char;
            length += 1;
            if byte == b'\n' {
                break;
            }
        }
    });
    if length == 0 {
        return null_mut();
    }
    *target.add(length) = 0;
    target
}
pub(super) unsafe extern "sysv64" fn ungetc(character: c_int, stream: *mut FILE) -> c_int {
    let Ok(byte) = u8::try_from(character) else {
        return EOF;
    };
    file(stream).with(|state| {
        if state.next > 0 {
            state.next -= 1;
            state.ahead[state.next] = byte;
        } else {
            state.ahead.insert(0, byte);
        }
        state.ended = false;
    });
    character
}
pub(super) unsafe extern "sysv64" fn fputc(character: c_int, stream: *mut FILE) -> c_int {
    let byte = character as u8;
    if file(stream).with(|state| state.put(&[byte])) == 1 {
        byte.into()
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn fputs(text: *const c_char, stream: *mut FILE) -> c_int {
    let text = bytes(text);
    if file(stream).with(|state| state.put(text)) == text.len() {
        1
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn puts(text: *const c_char) -> c_int {
    let line = [bytes(text), b"\n"].concat();
    if STREAMS[1].with(|state| state.put(&line)) > 0 {
        1
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn fputwc(character: wchar_t, stream: *mut FILE) -> wchar_t {
    let mut buffer = [0; 4];
    let length = locale::wcrtomb(buffer.as_mut_ptr(), character, null_mut());
    if length > 4 {
        return EOF;
    }
    let text = std::slice::from_raw_parts(buffer.as_ptr().cast(), length);
    if file(stream).with(|state| state.put(text)) == length {
        character
    } else {
        EOF
    }
}
pub(super) unsafe extern "sysv64" fn getwc(stream: *mut FILE) -> wchar_t {
    let mut pending = locale::Pending::default();
    let mut character = 0;
    loop {
        let Some(byte) = file(stream).with(|state| state.take()) else {
            return EOF;
        };
        let byte = byte as c_char;
        match locale::mbrtowc(&mut character, &byte, 1, &mut pending) {
            usize::MAX => return EOF,
            0 | 1 => return character,
            _ => {}
        }
    }
}
pub(super) unsafe extern "sysv64" fn ungetwc(character: wchar_t, stream: *mut FILE) -> wchar_t {
    let mut buffer = [0; 4];
    let length = locale::wcrtomb(buffer.as_mut_ptr(), character, null_mut());
    if character == EOF || length > 4 {
        return EOF;
    }
    for byte in buffer[..length].iter().rev() {
        ungetc(c_int::from(*byte as u8), stream);
    }
    character
}
pub(super) unsafe extern "sysv64" fn fseek(
    stream: *mut FILE,
    offset: off_t,
    whence: c_int,
) -> c_int {
    file(stream).with(|state| {
        state.flush();
        state.forget_ahead();
        state.ended = false;
        if lseek(state.fd, offset, whence) < 0 {
            -1
        } else {
            0
        }
    })
}
pub(super) unsafe extern "sysv64" fn ftell(stream: *mut FILE) -> off_t {
    file(stream).with(|state| {
        state.flush();
        let position = lseek(state.fd, 0, 1);
        if position < 0 {
            position
        } else {
            position - (state.ahead.len() - state.next) as i64
        }
    })
}
pub(super) unsafe extern "sysv64" fn rewind(stream: *mut FILE) {
    fseek(stream, 0, 0);
    clearerr(stream);
}
pub(super) unsafe extern "sysv64" fn feof(stream: *mut FILE) -> c_int {
    file(stream)
        .with(|state| state.ended && state.next >= state.ahead.len())
        .into()
}
pub(super) unsafe extern "sysv64" fn ferror(stream: *mut FILE) -> c_int {
    file(stream).with(|state| state.failed).into()
}
pub(super) unsafe extern "sysv64" fn clearerr(stream: *mut FILE) {
    file(stream).with(|state| (state.ended, state.failed) = (false, false));
}
pub(super) unsafe extern "sysv64" fn fileno(stream: *mut FILE) -> c_int {
    file(stream).with(|state| state.fd)
}
pub(super) unsafe extern "sysv64" fn setvbuf(
    stream: *mut FILE,
    _buffer: *mut c_char,
    mode: c_int,
    _size: usize,
) -> c_int {
    let buffering = match mode {
        0 => Buffering::Full,
        1 => Buffering::Line,
        2 => Buffering::None,
        _ => return -1,
    };
    file(stream).with(|state| state.buffering = buffering);
    0
}

pub(super) unsafe extern "sysv64" fn vfprintf(
    stream: *mut FILE,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    let text = format::print(bytes(format), arguments);
    if file(stream).with(|state| state.put(&text)) == text.len() {
        text.len() as c_int
    } else {
        -1
    }
}
guest_variadic!(pub(super) fn fprintf(*mut FILE, *const c_char) -> c_int, "16", "rdx", vfprintf);

unsafe extern "sysv64" fn vprintf(format: *const c_char, arguments: VaList) -> c_int {
    vfprintf((&raw const STREAMS[1]).cast_mut(), format, arguments)
}
guest_variadic!(pub(super) fn printf(*const c_char) -> c_int, "8", "rsi", vprintf);

/// Reads the rest of the file first; what `scanf` did not use is put back.
pub(super) unsafe extern "sysv64" fn vfscanf(
    stream: *mut FILE,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    file(stream).with(|state| {
        state.flush();
        let mut text = state.ahead.split_off(state.next);
        let mut block = [0_u8; SIZE];
        loop {
            let count = read(state.fd, block.as_mut_ptr().cast(), SIZE);
            if count <= 0 {
                break;
            }
            text.extend_from_slice(&block[..count as usize]);
        }
        let (result, used) = scan::scan(&text, bytes(format), arguments);
        state.ended = used >= text.len();
        (state.ahead, state.next) = (text, used);
        result
    })
}
guest_variadic!(pub(super) fn fscanf(*mut FILE, *const c_char) -> c_int, "16", "rdx", vfscanf);

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn streams_mix_reading_seeking_and_writing() {
        let path = std::env::temp_dir().join(format!("tophat-stdio-{}", std::process::id()));
        let name = CString::new(guest_path(&path)).unwrap();
        unsafe {
            let stream = fopen(name.as_ptr(), c"w+".as_ptr());
            assert_eq!(fputs(c"12 first\nsecond\n".as_ptr(), stream), 1);
            assert_eq!((ftell(stream), fseek(stream, 0, 0)), (16, 0));
            type Scan = unsafe extern "sysv64" fn(*mut FILE, *const c_char, ...) -> c_int;
            let scan: Scan = std::mem::transmute(fscanf as *const ());
            let mut number = 0;
            assert_eq!(scan(stream, c"%d".as_ptr(), &raw mut number), 1);
            assert_eq!((number, ftell(stream)), (12, 2));
            let mut line = [0 as c_char; 32];
            fgets(line.as_mut_ptr(), 32, stream);
            assert_eq!(bytes(line.as_ptr()), b" first\n");
            assert_eq!(ungetc(83, stream), 83);
            assert_eq!(fread(line.as_mut_ptr().cast(), 1, 32, stream), 8);
            assert_eq!((feof(stream), fgetc(stream)), (1, EOF));
            assert_eq!(fseek(stream, -7, 2), 0);
            assert_eq!(fputc(83, stream), 83);
            assert_eq!(fclose(stream), 0);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"12 first\nSecond\n");
        std::fs::remove_file(path).unwrap();
    }
}
