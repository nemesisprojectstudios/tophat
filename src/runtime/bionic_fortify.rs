// SPDX-License-Identifier: Apache-2.0

//! Fortified Bionic memory, string and I/O entry points.
//!
//! Nightcap clamps a proven overflow to the destination bound and sets
//! `ERANGE`; glibc's corresponding fortified functions abort instead.

#[cfg(windows)]
use super::winlibc as libc;
#[cfg(unix)]
use super::bionic_stdio::call_vsnprintf;
#[cfg(windows)]
use super::winlibc::vsnprintf as call_vsnprintf;
use super::errno;
use super::guest_abi::VaList;
use std::ffi::{c_char, c_int, c_void};

fn clamp(count: usize, bound: usize) -> usize {
    if count > bound {
        errno::set(libc::ERANGE);
        bound
    } else {
        count
    }
}

pub unsafe extern "sysv64" fn bionic_memcpy_chk_ffi(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
    destination_size: usize,
) -> *mut c_void {
    libc::memcpy(destination, source, clamp(count, destination_size))
}

pub unsafe extern "sysv64" fn bionic_memmove_chk_ffi(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
    destination_size: usize,
) -> *mut c_void {
    libc::memmove(destination, source, clamp(count, destination_size))
}

pub unsafe extern "sysv64" fn bionic_memset_chk_ffi(
    destination: *mut c_void,
    value: c_int,
    count: usize,
    destination_size: usize,
) -> *mut c_void {
    libc::memset(destination, value, clamp(count, destination_size))
}

pub unsafe extern "sysv64" fn bionic_strlen_chk_ffi(
    value: *const c_char,
    _value_size: usize,
) -> usize {
    libc::strlen(value)
}

pub unsafe extern "sysv64" fn bionic_strchr_chk_ffi(
    value: *const c_char,
    character: c_int,
    _value_size: usize,
) -> *mut c_char {
    libc::strchr(value, character)
}

pub unsafe extern "sysv64" fn bionic_strcpy_chk_ffi(
    destination: *mut c_char,
    source: *const c_char,
    destination_size: usize,
) -> *mut c_char {
    let source_size = libc::strlen(source).saturating_add(1);
    let copy_size = clamp(source_size, destination_size);
    if copy_size != 0 {
        libc::memcpy(destination.cast(), source.cast(), copy_size);
        *destination.add(copy_size - 1) = 0;
    }
    destination
}

pub unsafe extern "sysv64" fn bionic_strncpy_chk_ffi(
    destination: *mut c_char,
    source: *const c_char,
    count: usize,
    destination_size: usize,
) -> *mut c_char {
    let count = clamp(count, destination_size);
    if count != 0 {
        libc::strncpy(destination, source, count);
    }
    destination
}

pub unsafe extern "sysv64" fn bionic_strncpy_chk2_ffi(
    destination: *mut c_char,
    source: *const c_char,
    count: usize,
    destination_size: usize,
    source_size: usize,
) -> *mut c_char {
    let count = clamp(clamp(count, destination_size), source_size);
    if count != 0 {
        libc::strncpy(destination, source, count);
    }
    destination
}

pub unsafe extern "sysv64" fn bionic_strcat_chk_ffi(
    destination: *mut c_char,
    source: *const c_char,
    destination_size: usize,
) -> *mut c_char {
    let used = libc::strlen(destination);
    if used >= destination_size {
        errno::set(libc::ERANGE);
        return destination;
    }
    libc::strncat(destination, source, destination_size - used - 1);
    destination
}

pub unsafe extern "sysv64" fn bionic_read_chk_ffi(
    fd: c_int,
    buffer: *mut c_void,
    count: usize,
    buffer_size: usize,
) -> libc::ssize_t {
    libc::read(fd, buffer, clamp(count, buffer_size))
}

pub unsafe extern "sysv64" fn bionic_write_chk_ffi(
    fd: c_int,
    buffer: *const c_void,
    count: usize,
    buffer_size: usize,
) -> libc::ssize_t {
    libc::write(fd, buffer, clamp(count, buffer_size))
}

pub unsafe extern "sysv64" fn bionic_pread_chk_ffi(
    fd: c_int,
    buffer: *mut c_void,
    count: usize,
    offset: libc::off_t,
    buffer_size: usize,
) -> libc::ssize_t {
    libc::pread(fd, buffer, clamp(count, buffer_size), offset)
}

pub unsafe extern "sysv64" fn bionic_poll_chk_ffi(
    descriptors: *mut libc::pollfd,
    count: libc::nfds_t,
    timeout: c_int,
    descriptors_size: usize,
) -> c_int {
    let count = clamp(
        count as usize,
        descriptors_size / std::mem::size_of::<libc::pollfd>(),
    ) as libc::nfds_t;
    libc::poll(descriptors, count, timeout)
}

pub unsafe extern "sysv64" fn bionic_sendto_chk_ffi(
    socket: c_int,
    buffer: *const c_void,
    length: usize,
    buffer_size: usize,
    flags: c_int,
    destination: *const libc::sockaddr,
    destination_size: libc::socklen_t,
) -> libc::ssize_t {
    libc::sendto(
        socket,
        buffer,
        clamp(length, buffer_size),
        flags,
        destination,
        destination_size,
    )
}

fn valid_fd_set(fd: c_int, set: *mut libc::fd_set, set_size: usize) -> bool {
    if set.is_null() || set_size < std::mem::size_of::<libc::fd_set>() {
        errno::set(libc::ERANGE);
        return false;
    }
    if fd < 0 || fd as usize >= libc::FD_SETSIZE {
        errno::set(libc::EINVAL);
        return false;
    }
    true
}

unsafe fn fd_word(fd: c_int, set: *mut libc::fd_set) -> *mut libc::c_ulong {
    let word_size = std::mem::size_of::<libc::c_ulong>() * 8;
    (set.cast::<u8>()
        .add((fd as usize / word_size) * std::mem::size_of::<libc::c_ulong>()))
    .cast()
}

pub unsafe extern "sysv64" fn bionic_fd_set_chk_ffi(
    fd: c_int,
    set: *mut libc::fd_set,
    set_size: usize,
) {
    if !valid_fd_set(fd, set, set_size) {
        return;
    }
    let word = fd_word(fd, set);
    let bit = (1 as libc::c_ulong) << (fd as usize % (std::mem::size_of::<libc::c_ulong>() * 8));
    *word |= bit;
}

pub unsafe extern "sysv64" fn bionic_fd_clr_chk_ffi(
    fd: c_int,
    set: *mut libc::fd_set,
    set_size: usize,
) {
    if !valid_fd_set(fd, set, set_size) {
        return;
    }
    let word = fd_word(fd, set);
    let bit = (1 as libc::c_ulong) << (fd as usize % (std::mem::size_of::<libc::c_ulong>() * 8));
    *word &= !bit;
}

pub unsafe extern "sysv64" fn bionic_fd_isset_chk_ffi(
    fd: c_int,
    set: *mut libc::fd_set,
    set_size: usize,
) -> c_int {
    if !valid_fd_set(fd, set, set_size) {
        return 0;
    }
    let word = fd_word(fd, set);
    let bit = (1 as libc::c_ulong) << (fd as usize % (std::mem::size_of::<libc::c_ulong>() * 8));
    c_int::from(*word & bit != 0)
}

pub unsafe extern "sysv64" fn bionic_vsprintf_chk_ffi(
    destination: *mut c_char,
    _flags: c_int,
    destination_size: usize,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    call_vsnprintf(destination, destination_size, format, arguments)
}

pub unsafe extern "sysv64" fn bionic_vsnprintf_chk_ffi(
    destination: *mut c_char,
    count: usize,
    _flags: c_int,
    destination_size: usize,
    format: *const c_char,
    arguments: VaList,
) -> c_int {
    call_vsnprintf(destination, count.min(destination_size), format, arguments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_checks_clamp_and_set_erange() {
        unsafe {
            let mut destination = [0_u8; 4];
            let source = [1_u8, 2, 3, 4, 5];
            bionic_memcpy_chk_ffi(
                destination.as_mut_ptr().cast(),
                source.as_ptr().cast(),
                source.len(),
                destination.len(),
            );
            assert_eq!(destination, [1, 2, 3, 4]);
            assert_eq!(errno::last(), libc::ERANGE);
            bionic_memset_chk_ffi(destination.as_mut_ptr().cast(), 7, 8, 2);
            assert_eq!(destination, [7, 7, 3, 4]);
        }
    }

    #[test]
    fn string_checks_keep_destination_terminated() {
        unsafe {
            let mut destination = [b'x'; 4];
            bionic_strcpy_chk_ffi(destination.as_mut_ptr().cast(), c"abcdef".as_ptr(), 4);
            assert_eq!(&destination, b"abc\0");
            assert_eq!(errno::last(), libc::ERANGE);
            let mut joined = [0_u8; 6];
            joined[..2].copy_from_slice(b"ab");
            bionic_strcat_chk_ffi(joined.as_mut_ptr().cast(), c"cdef".as_ptr(), 6);
            assert_eq!(&joined, b"abcde\0");
        }
    }

    #[test]
    fn read_checks_clamp_to_the_supplied_buffer() {
        unsafe {
            let mut descriptors = [0_i32; 2];
            assert_eq!(libc::pipe(descriptors.as_mut_ptr()), 0);
            let input = [1_u8, 2, 3];
            assert_eq!(
                bionic_write_chk_ffi(descriptors[1], input.as_ptr().cast(), 3, 3),
                3
            );
            let mut output = [0_u8; 2];
            assert_eq!(
                bionic_read_chk_ffi(descriptors[0], output.as_mut_ptr().cast(), 3, 2),
                2
            );
            assert_eq!(output, [1, 2]);
            assert_eq!(errno::last(), libc::ERANGE);
            libc::close(descriptors[0]);
            libc::close(descriptors[1]);
        }
    }

    #[test]
    fn fd_set_checks_validate_bounds_without_host_macros() {
        unsafe {
            let mut set: libc::fd_set = std::mem::zeroed();
            let size = std::mem::size_of::<libc::fd_set>();
            bionic_fd_set_chk_ffi(3, &mut set, size);
            assert_eq!(bionic_fd_isset_chk_ffi(3, &mut set, size), 1);
            bionic_fd_clr_chk_ffi(3, &mut set, size);
            assert_eq!(bionic_fd_isset_chk_ffi(3, &mut set, size), 0);
            bionic_fd_set_chk_ffi(3, &mut set, size - 1);
            assert_eq!(errno::last(), libc::ERANGE);
            assert_eq!(bionic_fd_isset_chk_ffi(-1, &mut set, size), 0);
            assert_eq!(errno::last(), libc::EINVAL);
        }
    }
}
