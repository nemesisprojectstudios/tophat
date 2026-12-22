// SPDX-License-Identifier: Apache-2.0

//! A two-way stream to another program of the same user on Windows: a named
//! pipe, used like Unix's local sockets.

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

pub struct LocalStream {
    pipe: File,
    timeout: Duration,
}

impl LocalStream {
    /// `name` is what follows `\\.\pipe\`.
    pub fn connect(name: &str, timeout: Duration) -> std::io::Result<LocalStream> {
        // The other program must not be able to act as this user.
        let pipe = File::options()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS)
            .open(format!(r"\\.\pipe\{name}"))?;
        Ok(LocalStream { pipe, timeout })
    }

    /// Bytes that wait to be read; an error once the other side is gone.
    pub fn available(&self) -> std::io::Result<usize> {
        let mut count = 0;
        let handle = self.pipe.as_raw_handle();
        if unsafe { PeekNamedPipe(handle, null_mut(), 0, null_mut(), &mut count, null_mut()) } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(count as usize)
    }
}

impl Read for LocalStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let start = Instant::now();
        while self.available()? == 0 {
            if start.elapsed() >= self.timeout {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.pipe.read(buffer)
    }
}

impl Write for LocalStream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.pipe.write(buffer)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Waits for programs that connect to a name.
pub struct LocalListener {
    name: Vec<u16>,
    next: OwnedHandle,
    timeout: Duration,
}

impl LocalListener {
    /// Fails if another program listens there already.
    pub fn bind(name: &str, timeout: Duration) -> std::io::Result<LocalListener> {
        let name: Vec<u16> = format!(r"\\.\pipe\{name}")
            .encode_utf16()
            .chain([0])
            .collect();
        let next = create(&name, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(LocalListener {
            name,
            next,
            timeout,
        })
    }

    pub fn accept(&mut self) -> std::io::Result<LocalStream> {
        if unsafe { ConnectNamedPipe(self.next.as_raw_handle(), null_mut()) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                return Err(error);
            }
        }
        // The next one exists before this one is served, so nobody finds none.
        let pipe = std::mem::replace(&mut self.next, create(&self.name, 0)?);
        Ok(LocalStream {
            pipe: pipe.into(),
            timeout: self.timeout,
        })
    }
}

/// Windows lets only the same user, administrators and the system write to a
/// pipe made without other wishes.
fn create(name: &[u16], flags: u32) -> std::io::Result<OwnedHandle> {
    let mode = PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let flags = PIPE_ACCESS_DUPLEX | flags;
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            flags,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
