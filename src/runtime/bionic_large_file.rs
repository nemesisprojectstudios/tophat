// SPDX-License-Identifier: Apache-2.0

//! Bionic large-file offsets from Nightcap's bionic_large_file_runtime.cc.
//!
//! Android x86-64 uses signed 64-bit off64_t values. These wrappers keep that
//! width explicit and return host errors instead of exposing a -1/errno ABI.

use std::io;
use std::os::fd::RawFd;

pub type BionicOff64 = i64;

pub fn bionic_pread64(
    fd: RawFd,
    buffer: &mut [u8],
    offset: BionicOff64,
) -> io::Result<usize> {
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

pub fn bionic_pwrite64(
    fd: RawFd,
    buffer: &[u8],
    offset: BionicOff64,
) -> io::Result<usize> {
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

pub fn bionic_lseek64(
    fd: RawFd,
    offset: BionicOff64,
    whence: i32,
) -> io::Result<BionicOff64> {
    // SAFETY: lseek does not access memory; the fd is supplied by the caller.
    let result = unsafe { libc::lseek64(fd, offset as libc::off64_t, whence) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as BionicOff64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom};
    use std::os::fd::AsRawFd;

    #[test]
    fn preserves_sparse_offsets_and_file_position() {
        let path = std::env::temp_dir().join(format!(
            "tophat-large-file-{}.bin",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let fd = file.as_raw_fd();
        let sparse_offset = (5_i64 << 30) + 123;
        let payload = b"mocktai";

        file.seek(SeekFrom::Start(17)).unwrap();
        assert_eq!(
            bionic_pwrite64(fd, payload, sparse_offset).unwrap(),
            payload.len()
        );
        assert_eq!(file.stream_position().unwrap(), 17);
        assert_eq!(file.metadata().unwrap().len(), sparse_offset as u64 + payload.len() as u64);

        let mut readback = [0_u8; 7];
        assert_eq!(
            bionic_pread64(fd, &mut readback, sparse_offset).unwrap(),
            payload.len()
        );
        assert_eq!(&readback, payload);
        assert_eq!(file.stream_position().unwrap(), 17);

        assert_eq!(
            bionic_lseek64(fd, sparse_offset, libc::SEEK_SET).unwrap(),
            sparse_offset
        );
        assert_eq!(file.stream_position().unwrap(), sparse_offset as u64);
        assert!(bionic_pread64(fd, &mut readback, -1).is_err());

        drop(file);
        std::fs::remove_file(path).unwrap();
    }
}
