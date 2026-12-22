// SPDX-License-Identifier: Apache-2.0

//! Memory and string functions.

use std::cmp::Ordering;
use std::ffi::{c_int, c_void};

use super::*;

// The compiler's own copies of these use the processor's vector instructions.
extern "C" {
    #[link_name = "memcpy"]
    fn host_memcpy(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void;
    #[link_name = "memmove"]
    fn host_memmove(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void;
    #[link_name = "memset"]
    fn host_memset(to: *mut c_void, value: c_int, size: usize) -> *mut c_void;
    #[link_name = "memcmp"]
    fn host_memcmp(a: *const c_void, b: *const c_void, size: usize) -> c_int;
    #[link_name = "memchr"]
    fn host_memchr(text: *const c_void, value: c_int, size: usize) -> *mut c_void;
    #[link_name = "strlen"]
    fn host_strlen(text: *const c_char) -> usize;
    #[link_name = "strcmp"]
    fn host_strcmp(a: *const c_char, b: *const c_char) -> c_int;
    #[link_name = "strncmp"]
    fn host_strncmp(a: *const c_char, b: *const c_char, size: usize) -> c_int;
    #[link_name = "strchr"]
    fn host_strchr(text: *const c_char, value: c_int) -> *mut c_char;
    #[link_name = "strrchr"]
    fn host_strrchr(text: *const c_char, value: c_int) -> *mut c_char;
    #[link_name = "strstr"]
    fn host_strstr(text: *const c_char, part: *const c_char) -> *mut c_char;
}

/// # Safety
/// As in C.
pub unsafe fn memmem(
    text: *const c_void,
    size: usize,
    part: *const c_void,
    length: usize,
) -> *mut c_void {
    let end = (text as usize + size).saturating_sub(length.max(1) - 1);
    let mut at = text;
    while (at as usize) < end {
        at = host_memchr(at, c_int::from(*part.cast::<u8>()), end - at as usize);
        if at.is_null() || host_memcmp(at, part, length) == 0 {
            return at.cast_mut();
        }
        at = at.byte_add(1);
    }
    std::ptr::null_mut()
}

/// # Safety
/// As in C, for all functions here.
pub unsafe extern "sysv64" fn memcpy(
    to: *mut c_void,
    from: *const c_void,
    size: usize,
) -> *mut c_void {
    host_memcpy(to, from, size)
}
pub unsafe extern "sysv64" fn memmove(
    to: *mut c_void,
    from: *const c_void,
    size: usize,
) -> *mut c_void {
    host_memmove(to, from, size)
}
pub unsafe extern "sysv64" fn memset(to: *mut c_void, value: c_int, size: usize) -> *mut c_void {
    host_memset(to, value, size)
}
pub(super) unsafe extern "sysv64" fn memcmp(
    a: *const c_void,
    b: *const c_void,
    size: usize,
) -> c_int {
    host_memcmp(a, b, size)
}
pub(super) unsafe extern "sysv64" fn memchr(
    text: *const c_void,
    value: c_int,
    size: usize,
) -> *mut c_void {
    host_memchr(text, value, size)
}
pub(super) unsafe extern "sysv64" fn memrchr(
    text: *const c_void,
    value: c_int,
    size: usize,
) -> *mut c_void {
    let text = text.cast::<u8>();
    (0..size)
        .rev()
        .map(|at| text.add(at))
        .find(|at| **at == value as u8)
        .map_or(std::ptr::null_mut(), |at| at.cast_mut().cast())
}
pub unsafe extern "sysv64" fn strlen(text: *const c_char) -> usize {
    host_strlen(text)
}
pub unsafe extern "sysv64" fn strnlen(text: *const c_char, limit: usize) -> usize {
    (0..limit).find(|at| *text.add(*at) == 0).unwrap_or(limit)
}
pub(super) unsafe extern "sysv64" fn strcmp(a: *const c_char, b: *const c_char) -> c_int {
    host_strcmp(a, b)
}
pub(super) unsafe extern "sysv64" fn strncmp(
    a: *const c_char,
    b: *const c_char,
    size: usize,
) -> c_int {
    host_strncmp(a, b, size)
}
pub unsafe extern "sysv64" fn strchr(text: *const c_char, value: c_int) -> *mut c_char {
    host_strchr(text, value)
}
pub(super) unsafe extern "sysv64" fn strrchr(text: *const c_char, value: c_int) -> *mut c_char {
    host_strrchr(text, value)
}
pub(super) unsafe extern "sysv64" fn strstr(
    text: *const c_char,
    part: *const c_char,
) -> *mut c_char {
    host_strstr(text, part)
}

pub(super) unsafe extern "sysv64" fn strcpy(to: *mut c_char, from: *const c_char) -> *mut c_char {
    std::ptr::copy_nonoverlapping(from, to, host_strlen(from) + 1);
    to
}
pub(super) unsafe extern "sysv64" fn strcat(to: *mut c_char, from: *const c_char) -> *mut c_char {
    strcpy(to.add(host_strlen(to)), from);
    to
}
pub unsafe extern "sysv64" fn strncpy(
    to: *mut c_char,
    from: *const c_char,
    size: usize,
) -> *mut c_char {
    let length = strnlen(from, size);
    std::ptr::copy_nonoverlapping(from, to, length);
    std::ptr::write_bytes(to.add(length), 0, size - length);
    to
}
pub unsafe extern "sysv64" fn strncat(
    to: *mut c_char,
    from: *const c_char,
    size: usize,
) -> *mut c_char {
    let (end, length) = (to.add(host_strlen(to)), strnlen(from, size));
    std::ptr::copy_nonoverlapping(from, end, length);
    *end.add(length) = 0;
    to
}

unsafe fn compare_ignoring_case(a: *const c_char, b: *const c_char, size: usize) -> c_int {
    for at in 0..size {
        let (a, b) = (*a.add(at) as u8, *b.add(at) as u8);
        let difference = c_int::from(a.to_ascii_lowercase()) - c_int::from(b.to_ascii_lowercase());
        if difference != 0 || a == 0 {
            return difference;
        }
    }
    0
}
pub(super) unsafe extern "sysv64" fn strcasecmp(a: *const c_char, b: *const c_char) -> c_int {
    compare_ignoring_case(a, b, usize::MAX)
}
pub(super) unsafe extern "sysv64" fn strncasecmp(
    a: *const c_char,
    b: *const c_char,
    size: usize,
) -> c_int {
    compare_ignoring_case(a, b, size)
}

unsafe fn span(text: *const c_char, set: *const c_char, wanted: bool) -> usize {
    let mut members = [false; 256];
    for byte in bytes(set) {
        members[usize::from(*byte)] = true;
    }
    let text = bytes(text);
    text.iter()
        .position(|byte| members[usize::from(*byte)] != wanted)
        .unwrap_or(text.len())
}
pub(super) unsafe extern "sysv64" fn strspn(text: *const c_char, set: *const c_char) -> usize {
    span(text, set, true)
}
pub(super) unsafe extern "sysv64" fn strcspn(text: *const c_char, set: *const c_char) -> usize {
    span(text, set, false)
}
pub(super) unsafe extern "sysv64" fn strpbrk(
    text: *const c_char,
    set: *const c_char,
) -> *mut c_char {
    let found = text.add(span(text, set, false));
    if *found == 0 {
        std::ptr::null_mut()
    } else {
        found.cast_mut()
    }
}

type Compare = unsafe extern "sysv64" fn(*const c_void, *const c_void) -> c_int;

pub(super) unsafe extern "sysv64" fn bsearch(
    key: *const c_void,
    base: *const c_void,
    count: usize,
    size: usize,
    compare: Compare,
) -> *mut c_void {
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = low + (high - low) / 2;
        let entry = base.byte_add(middle * size);
        match compare(key, entry).cmp(&0) {
            Ordering::Equal => return entry.cast_mut(),
            Ordering::Less => high = middle,
            Ordering::Greater => low = middle + 1,
        }
    }
    std::ptr::null_mut()
}

pub(super) unsafe extern "sysv64" fn qsort(
    base: *mut c_void,
    count: usize,
    size: usize,
    compare: Compare,
) {
    if count < 2 || size == 0 {
        return;
    }
    let data = std::slice::from_raw_parts_mut(base.cast::<u8>(), count * size);
    let copy = data.to_vec();
    let mut entries: Vec<&[u8]> = copy.chunks_exact(size).collect();
    merge_sort(&mut entries, &|a, b| {
        compare(a.as_ptr().cast(), b.as_ptr().cast()) > 0
    });
    for (target, entry) in data.chunks_exact_mut(size).zip(entries) {
        target.copy_from_slice(entry);
    }
}

/// Rust's own sort panics if a program's order contradicts itself.
fn merge_sort<'a>(entries: &mut [&'a [u8]], is_after: &dyn Fn(&[u8], &[u8]) -> bool) {
    if entries.len() < 2 {
        return;
    }
    let middle = entries.len() / 2;
    merge_sort(&mut entries[..middle], is_after);
    merge_sort(&mut entries[middle..], is_after);
    let mut merged: Vec<&'a [u8]> = Vec::with_capacity(entries.len());
    let (mut left, mut right) = (0, middle);
    while left < middle && right < entries.len() {
        if is_after(entries[left], entries[right]) {
            merged.push(entries[right]);
            right += 1;
        } else {
            merged.push(entries[left]);
            left += 1;
        }
    }
    merged.extend_from_slice(&entries[left..middle]);
    merged.extend_from_slice(&entries[right..]);
    entries.copy_from_slice(&merged);
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "sysv64" fn by_value(a: *const c_void, b: *const c_void) -> c_int {
        (*a.cast::<i32>()).cmp(&*b.cast::<i32>()) as c_int
    }

    #[test]
    fn sorting_searching_and_spans_follow_c() {
        unsafe {
            let mut values = [5, 1, 4, 1, 3];
            qsort(values.as_mut_ptr().cast(), 5, 4, by_value);
            assert_eq!(values, [1, 1, 3, 4, 5]);
            let found = bsearch(
                (&raw const values[3]).cast(),
                values.as_ptr().cast(),
                5,
                4,
                by_value,
            );
            assert_eq!(found.cast_const().cast(), &raw const values[3]);
            assert_eq!(strspn(c"aab,c".as_ptr(), c"ab".as_ptr()), 3);
            assert_eq!(strcspn(c"aab,c".as_ptr(), c",".as_ptr()), 3);
            assert!(strpbrk(c"abc".as_ptr(), c"xyz".as_ptr()).is_null());
            assert_eq!(strcasecmp(c"HeLLo".as_ptr(), c"hello".as_ptr()), 0);
            assert!(strncasecmp(c"ab".as_ptr(), c"AC".as_ptr(), 2) < 0);
        }
    }
}
