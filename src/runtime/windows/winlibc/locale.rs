// SPDX-License-Identifier: Apache-2.0

//! The C locale with UTF-8 text, which is the only one Android has.

use std::ffi::{c_int, c_void};

use super::*;

pub type locale_t = *mut c_void;

#[repr(C)]
pub struct lconv {
    /// `decimal_point`, `thousands_sep` and the seven texts about money.
    texts: [*const c_char; 10],
    numbers: [c_char; 14],
}
unsafe impl Sync for lconv {}

static CONVENTIONS: lconv = lconv {
    texts: {
        let mut texts = [c"".as_ptr(); 10];
        texts[0] = c".".as_ptr();
        texts
    },
    numbers: [c_char::MAX; 14],
};

/// The only locale there is.
fn only_locale() -> locale_t {
    (&raw const CONVENTIONS).cast_mut().cast()
}

pub(super) extern "sysv64" fn localeconv() -> *mut lconv {
    (&raw const CONVENTIONS).cast_mut()
}

pub(super) unsafe extern "sysv64" fn newlocale(
    _mask: c_int,
    name: *const c_char,
    _base: locale_t,
) -> locale_t {
    match bytes(name) {
        b"" | b"C" | b"POSIX" | b"C.UTF-8" | b"en_US.UTF-8" => only_locale(),
        _ => {
            let _: i32 = fail(ENOENT);
            std::ptr::null_mut()
        }
    }
}
pub(super) extern "sysv64" fn uselocale(_locale: locale_t) -> locale_t {
    only_locale()
}
pub(super) extern "sysv64" fn freelocale(_locale: locale_t) {}
pub(super) extern "sysv64" fn setlocale(_category: c_int, _name: *const c_char) -> *const c_char {
    c"C.UTF-8".as_ptr()
}
pub(super) extern "sysv64" fn mb_cur_max() -> usize {
    4
}

fn wide(character: wchar_t) -> Option<char> {
    char::from_u32(character as u32)
}

pub(super) unsafe fn wide_text(text: *const wchar_t) -> String {
    if text.is_null() {
        return "(null)".to_string();
    }
    let characters = std::slice::from_raw_parts(text, wcslen(text));
    characters
        .iter()
        .map(|c| wide(*c).unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

macro_rules! classes {
    ($($name:ident $ascii:ident $test:expr;)*) => { $(
        #[allow(dead_code)]
        pub(super) extern "sysv64" fn $name(character: wchar_t, _locale: locale_t) -> c_int {
            let test: fn(char) -> bool = $test;
            wide(character).is_some_and(test).into()
        }
        #[allow(dead_code)]
        pub(super) extern "sysv64" fn $ascii(character: c_int) -> c_int {
            let test: fn(char) -> bool = $test;
            (0..128).contains(&character).then(|| test(character as u8 as char)).unwrap_or(false).into()
        }
    )* };
}
classes! {
    iswalpha_l isalpha |c| c.is_alphabetic();
    iswblank_l isblank |c| matches!(c, ' ' | '\t' | '\u{3000}');
    iswcntrl_l iscntrl |c| c.is_control();
    iswdigit_l isdigit |c| c.is_ascii_digit();
    iswlower_l islower |c| c.is_lowercase();
    iswprint_l isprint |c| !c.is_control();
    iswpunct_l ispunct |c| c.is_ascii_punctuation()
        || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control());
    iswspace_l isspace |c| c.is_whitespace() || c == '\u{b}';
    iswupper_l isupper |c| c.is_uppercase();
    iswxdigit_l isxdigit |c| c.is_ascii_hexdigit();
    iswalnum_l isalnum |c| c.is_alphanumeric();
    iswgraph_l isgraph |c| !c.is_control() && !c.is_whitespace();
}

pub(super) extern "sysv64" fn towlower(character: wchar_t, _locale: locale_t) -> wchar_t {
    let mut lower = wide(character).map(char::to_lowercase);
    lower
        .as_mut()
        .filter(|c| c.len() == 1)
        .and_then(Iterator::next)
        .map_or(character, |c| c as i32)
}
pub(super) extern "sysv64" fn towupper(character: wchar_t, _locale: locale_t) -> wchar_t {
    let mut upper = wide(character).map(char::to_uppercase);
    upper
        .as_mut()
        .filter(|c| c.len() == 1)
        .and_then(Iterator::next)
        .map_or(character, |c| c as i32)
}
pub(super) extern "sysv64" fn tolower(character: c_int) -> c_int {
    u8::try_from(character).map_or(character, |c| c.to_ascii_lowercase().into())
}
pub(super) extern "sysv64" fn toupper(character: c_int) -> c_int {
    u8::try_from(character).map_or(character, |c| c.to_ascii_uppercase().into())
}

pub(super) unsafe extern "sysv64" fn wcslen(text: *const wchar_t) -> usize {
    (0..).find(|at| *text.add(*at) == 0).unwrap_or(0)
}
pub(super) unsafe extern "sysv64" fn wmemchr(
    text: *const wchar_t,
    value: wchar_t,
    size: usize,
) -> *mut wchar_t {
    (0..size)
        .map(|at| text.add(at))
        .find(|at| **at == value)
        .map_or(std::ptr::null_mut(), <*const _>::cast_mut)
}
pub(super) unsafe extern "sysv64" fn wmemcmp(
    a: *const wchar_t,
    b: *const wchar_t,
    size: usize,
) -> c_int {
    (0..size)
        .map(|at| (*a.add(at)).cmp(&*b.add(at)))
        .find(|order| order.is_ne())
        .map_or(0, |order| order as c_int)
}
pub(super) unsafe extern "sysv64" fn wcscoll_l(
    a: *const wchar_t,
    b: *const wchar_t,
    _locale: locale_t,
) -> c_int {
    let shorter = wcslen(a).min(wcslen(b));
    wmemcmp(a, b, shorter + 1)
}
pub(super) unsafe extern "sysv64" fn wcsxfrm_l(
    to: *mut wchar_t,
    from: *const wchar_t,
    size: usize,
    _locale: locale_t,
) -> usize {
    let length = wcslen(from);
    if length < size {
        std::ptr::copy_nonoverlapping(from, to, length + 1);
    }
    length
}
pub(super) unsafe extern "sysv64" fn strcoll_l(
    a: *const c_char,
    b: *const c_char,
    _locale: locale_t,
) -> c_int {
    strings::strcmp(a, b)
}
pub(super) unsafe extern "sysv64" fn strxfrm_l(
    to: *mut c_char,
    from: *const c_char,
    size: usize,
    _locale: locale_t,
) -> usize {
    let length = strlen(from);
    if length < size {
        std::ptr::copy_nonoverlapping(from, to, length + 1);
    }
    length
}

/// Bytes of a character that has only partly arrived.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Pending {
    bytes: [u8; 4],
}

impl Pending {
    fn len(self) -> usize {
        self.bytes.iter().take_while(|byte| **byte != 0).count()
    }
}

const INVALID: usize = usize::MAX;
const INCOMPLETE: usize = usize::MAX - 1;

/// The next character and the bytes it takes from `text`.
fn decode(text: &[u8], pending: &mut Pending) -> Result<(char, usize), usize> {
    let held = pending.len();
    let mut buffer = [0; 4];
    buffer[..held].copy_from_slice(&pending.bytes[..held]);
    for (at, byte) in text.iter().enumerate().take(4 - held) {
        buffer[held + at] = *byte;
        let length = held + at + 1;
        match std::str::from_utf8(&buffer[..length]) {
            Ok(text) => {
                *pending = Pending::default();
                return Ok((text.chars().next().unwrap_or('\0'), at + 1));
            }
            Err(error) if error.error_len().is_some() => {
                *pending = Pending::default();
                return Err(INVALID);
            }
            Err(_) => {}
        }
    }
    pending.bytes = buffer;
    Err(INCOMPLETE)
}

thread_local!(static SHARED: std::cell::UnsafeCell<Pending> = const {
    std::cell::UnsafeCell::new(Pending { bytes: [0; 4] })
});

unsafe fn state<'a>(state: *mut Pending) -> &'a mut Pending {
    if state.is_null() {
        return &mut *SHARED.with(std::cell::UnsafeCell::get);
    }
    &mut *state
}

pub(super) unsafe extern "sysv64" fn mbrtowc(
    to: *mut wchar_t,
    from: *const c_char,
    size: usize,
    pending: *mut Pending,
) -> usize {
    let pending = state(pending);
    if from.is_null() {
        *pending = Pending::default();
        return 0;
    }
    match decode(std::slice::from_raw_parts(from.cast(), size), pending) {
        Ok((character, used)) => {
            if let Some(to) = to.as_mut() {
                *to = character as wchar_t;
            }
            if character == '\0' {
                0
            } else {
                used
            }
        }
        Err(error) => {
            if error == INVALID {
                let _: i32 = fail(EILSEQ);
            }
            error
        }
    }
}
pub(super) unsafe extern "sysv64" fn mbrlen(
    from: *const c_char,
    size: usize,
    pending: *mut Pending,
) -> usize {
    mbrtowc(std::ptr::null_mut(), from, size, pending)
}
pub(super) unsafe extern "sysv64" fn mbtowc(
    to: *mut wchar_t,
    from: *const c_char,
    size: usize,
) -> c_int {
    let mut pending = Pending::default();
    match mbrtowc(to, from, size, &mut pending) {
        INVALID | INCOMPLETE => fail(EILSEQ),
        used => used as c_int,
    }
}
pub(super) unsafe extern "sysv64" fn wcrtomb(
    to: *mut c_char,
    character: wchar_t,
    _pending: *mut Pending,
) -> usize {
    if to.is_null() {
        return 1;
    }
    let Some(character) = wide(character) else {
        let _: i32 = fail(EILSEQ);
        return INVALID;
    };
    let mut buffer = [0; 4];
    let text = character.encode_utf8(&mut buffer);
    std::ptr::copy_nonoverlapping(text.as_ptr().cast(), to, text.len());
    text.len()
}

pub(super) unsafe extern "sysv64" fn mbsnrtowcs(
    to: *mut wchar_t,
    from: *mut *const c_char,
    bytes: usize,
    size: usize,
    pending: *mut Pending,
) -> usize {
    let pending = state(pending);
    let (mut at, mut count) = (0, 0);
    while (to.is_null() || count < size) && at < bytes {
        let source = (*from).add(at);
        // Never past the terminator: the caller may pass "no limit".
        let left = strnlen(source, (bytes - at).min(4)) + 1;
        let left = left.min(bytes - at).min(4);
        match decode(std::slice::from_raw_parts(source.cast(), left), pending) {
            Ok((character, used)) => {
                if !to.is_null() {
                    *to.add(count) = character as wchar_t;
                }
                at += used;
                if character == '\0' {
                    if !to.is_null() {
                        *from = std::ptr::null();
                    }
                    return count;
                }
                count += 1;
            }
            Err(INCOMPLETE) => {
                at = bytes;
            }
            Err(error) => {
                let _: i32 = fail(EILSEQ);
                if !to.is_null() {
                    *from = source;
                }
                return error;
            }
        }
    }
    if !to.is_null() {
        *from = (*from).add(at);
    }
    count
}
pub(super) unsafe extern "sysv64" fn mbsrtowcs(
    to: *mut wchar_t,
    from: *mut *const c_char,
    size: usize,
    pending: *mut Pending,
) -> usize {
    mbsnrtowcs(to, from, usize::MAX >> 1, size, pending)
}
pub(super) unsafe extern "sysv64" fn wcsnrtombs(
    to: *mut c_char,
    from: *mut *const wchar_t,
    characters: usize,
    size: usize,
    _pending: *mut Pending,
) -> usize {
    let mut length = 0;
    for at in 0..characters {
        let source = (*from).add(at);
        let mut buffer = [0 as c_char; 4];
        let used = wcrtomb(buffer.as_mut_ptr(), *source, std::ptr::null_mut());
        if used == INVALID {
            return INVALID;
        }
        if !to.is_null() {
            if length + used > size {
                *from = source;
                return length;
            }
            std::ptr::copy_nonoverlapping(buffer.as_ptr(), to.add(length), used);
        }
        if *source == 0 {
            if !to.is_null() {
                *from = std::ptr::null();
            }
            return length;
        }
        length += used;
    }
    if !to.is_null() {
        *from = (*from).add(characters);
    }
    length
}

pub(super) extern "sysv64" fn btowc(character: c_int) -> wchar_t {
    if (0..128).contains(&character) {
        character
    } else {
        -1
    }
}
pub(super) extern "sysv64" fn wctob(character: wchar_t) -> c_int {
    if (0..128).contains(&character) {
        character
    } else {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_converts_in_pieces_and_back() {
        unsafe {
            let mut pending = Pending::default();
            let mut character = 0;
            let euro = c"\u{20ac}".as_ptr();
            assert_eq!(mbrtowc(&mut character, euro, 2, &mut pending), INCOMPLETE);
            assert_eq!(mbrtowc(&mut character, euro.add(2), 1, &mut pending), 1);
            assert_eq!(character, 0x20ac);
            assert_eq!(
                mbrtowc(&mut character, c"\xff".as_ptr(), 1, &mut pending),
                INVALID
            );

            let mut source = c"a\u{e9}\u{1f600}".as_ptr();
            let mut wide = [1; 8];
            assert_eq!(
                mbsrtowcs(wide.as_mut_ptr(), &mut source, 8, std::ptr::null_mut()),
                3
            );
            assert_eq!(wide[..4], [0x61, 0xe9, 0x1f600, 0]);
            assert!(source.is_null());
            let mut source = wide.as_ptr();
            let mut narrow = [1 as c_char; 16];
            let length = wcsnrtombs(
                narrow.as_mut_ptr(),
                &mut source,
                8,
                16,
                std::ptr::null_mut(),
            );
            assert_eq!(
                (length, bytes(narrow.as_ptr())),
                (7, "a\u{e9}\u{1f600}".as_bytes())
            );
        }
    }
}
