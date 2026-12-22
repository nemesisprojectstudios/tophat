// SPDX-License-Identifier: Apache-2.0

//! Bionic large-file offsets from Nightcap's bionic_large_file_runtime.cc.
//!
//! Android x86-64 uses signed 64-bit off64_t values. These wrappers keep that
//! width explicit and return host errors instead of exposing a -1/errno ABI.

#[cfg(windows)]
use super::winlibc as libc;
use std::ffi::c_void;
use std::io;
#[cfg(unix)]
use std::os::fd::RawFd;
#[cfg(windows)]
type RawFd = i32;

use super::errno;

pub type BionicOff64 = i64;

pub fn bionic_pread64(fd: RawFd, buffer: &mut [u8], offset: BionicOff64) -> io::Result<usize> {
    // SAFETY: the slice is valid for writes for the duration of the call.
    let result = unsafe {
        libc::pread64(
            fd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            offset as libc::off64_t,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

pub fn bionic_pwrite64(fd: RawFd, buffer: &[u8], offset: BionicOff64) -> io::Result<usize> {
    // SAFETY: the slice is valid for reads for the duration of the call.
    let result = unsafe {
        libc::pwrite64(
            fd,
            buffer.as_ptr().cast(),
            buffer.len(),
            offset as libc::off64_t,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

pub fn bionic_lseek64(fd: RawFd, offset: BionicOff64, whence: i32) -> io::Result<BionicOff64> {
    // SAFETY: lseek does not access memory; the fd is supplied by the caller.
    let result = unsafe { libc::lseek64(fd, offset as libc::off64_t, whence) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as BionicOff64)
    }
}

fn ffi_error(error: io::Error) -> isize {
    errno::set(error.raw_os_error().unwrap_or(libc::EIO));
    -1
}

fn invalid_buffer() -> isize {
    errno::set(libc::EINVAL);
    -1
}

pub extern "sysv64" fn bionic_pread64_ffi(
    fd: RawFd,
    buffer: *mut c_void,
    count: usize,
    offset: BionicOff64,
) -> isize {
    if count > isize::MAX as usize || (count != 0 && buffer.is_null()) {
        return invalid_buffer();
    }
    let buffer = if count == 0 {
        &mut []
    } else {
        unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), count) }
    };
    match bionic_pread64(fd, buffer, offset) {
        Ok(read) => read as isize,
        Err(error) => ffi_error(error),
    }
}

pub extern "sysv64" fn bionic_pwrite64_ffi(
    fd: RawFd,
    buffer: *const c_void,
    count: usize,
    offset: BionicOff64,
) -> isize {
    if count > isize::MAX as usize || (count != 0 && buffer.is_null()) {
        return invalid_buffer();
    }
    let buffer = if count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), count) }
    };
    match bionic_pwrite64(fd, buffer, offset) {
        Ok(written) => written as isize,
        Err(error) => ffi_error(error),
    }
}

pub extern "sysv64" fn bionic_lseek64_ffi(
    fd: RawFd,
    offset: BionicOff64,
    whence: i32,
) -> BionicOff64 {
    match bionic_lseek64(fd, offset, whence) {
        Ok(position) => position,
        Err(error) => {
            errno::set(error.raw_os_error().unwrap_or(libc::EIO));
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom};
    #[cfg(unix)]
    use std::os::fd::AsRawFd;

    #[test]
    fn preserves_sparse_offsets_and_file_position() {
        let path =
            std::env::temp_dir().join(format!("tophat-large-file-{}.bin", std::process::id()));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        #[cfg(unix)]
        let fd = file.as_raw_fd();
        #[cfg(windows)]
        let fd = libc::adopt(file.try_clone().unwrap());
        let sparse_offset = (5_i64 << 30) + 123;
        let payload = b"mocktai";

        file.seek(SeekFrom::Start(17)).unwrap();
        assert_eq!(
            bionic_pwrite64(fd, payload, sparse_offset).unwrap(),
            payload.len()
        );
        #[cfg(unix)]
        assert_eq!(file.stream_position().unwrap(), 17);
        assert_eq!(
            file.metadata().unwrap().len(),
            sparse_offset as u64 + payload.len() as u64
        );

        let mut readback = [0_u8; 7];
        assert_eq!(
            bionic_pread64(fd, &mut readback, sparse_offset).unwrap(),
            payload.len()
        );
        assert_eq!(&readback, payload);
        #[cfg(unix)]
        assert_eq!(file.stream_position().unwrap(), 17);

        assert_eq!(
            bionic_lseek64(fd, sparse_offset, libc::SEEK_SET).unwrap(),
            sparse_offset
        );
        #[cfg(unix)]
        assert_eq!(file.stream_position().unwrap(), sparse_offset as u64);
        assert!(bionic_pread64(fd, &mut readback, -1).is_err());

        let mut ffi_readback = [0u8; 7];
        assert_eq!(
            bionic_pread64_ffi(
                fd,
                ffi_readback.as_mut_ptr().cast(),
                ffi_readback.len(),
                sparse_offset
            ),
            7
        );
        assert_eq!(&ffi_readback, payload);
        assert_eq!(bionic_pread64_ffi(fd, std::ptr::null_mut(), 1, 0), -1);
        assert_eq!(errno::last(), libc::EINVAL);
        assert_eq!(
            bionic_lseek64_ffi(fd, sparse_offset, libc::SEEK_SET),
            sparse_offset
        );

        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}
