// SPDX-License-Identifier: Apache-2.0

//! File descriptors, files and folders.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use windows_sys::Win32::Storage::FileSystem::{
    FileAttributeTagInfo, GetDiskFreeSpaceExW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, SetFileTime, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_WRITE_ATTRIBUTES,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};

use super::net::{Epoll, Event, Timer};
use super::*;

const O_ACCMODE: c_int = 3;
const O_WRONLY: c_int = 1;
const O_RDWR: c_int = 2;
pub const O_CREAT: c_int = 0x40;
const O_EXCL: c_int = 0x80;
const O_TRUNC: c_int = 0x200;
const O_APPEND: c_int = 0x400;
pub const O_NONBLOCK: c_int = 0x800;
const O_DIRECTORY: c_int = 0x1_0000;

pub const SEEK_SET: c_int = 0;
pub const SEEK_CUR: c_int = 1;
pub const SEEK_END: c_int = 2;

const S_IFSOCK: mode_t = 0o140_000;
const S_IFLNK: mode_t = 0o120_000;
const S_IFREG: mode_t = 0o100_000;
const S_IFDIR: mode_t = 0o040_000;
const S_IFCHR: mode_t = 0o020_000;

const F_DUPFD: c_int = 0;
const F_GETFD: c_int = 1;
const F_SETFD: c_int = 2;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const F_GETLK: c_int = 5;
const F_SETLK: c_int = 6;
const F_SETLKW: c_int = 7;
const F_DUPFD_CLOEXEC: c_int = 1030;
const F_UNLCK: i16 = 2;

const LIMIT: usize = 32 * 1024;
const BLOCK: i64 = 4096;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_nlink: u64,
    pub st_mode: mode_t,
    pub st_uid: u32,
    pub st_gid: u32,
    padding: u32,
    pub st_rdev: u64,
    pub st_size: off_t,
    pub st_blksize: i64,
    pub st_blocks: i64,
    pub st_atim: timespec,
    pub st_mtim: timespec,
    pub st_ctim: timespec,
    reserved: [i64; 3],
}
const _: () = assert!(std::mem::size_of::<stat>() == 144);

#[repr(C)]
pub struct statvfs {
    f_bsize: u64,
    f_frsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_favail: u64,
    f_fsid: u64,
    f_flag: u64,
    f_namemax: u64,
    reserved: [u32; 6],
}

#[repr(C)]
pub struct statfs {
    f_type: u64,
    f_bsize: u64,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_fsid: [i32; 2],
    f_namelen: u64,
    f_frsize: u64,
    f_flags: u64,
    reserved: [u64; 4],
}

pub(super) enum Kind {
    /// `None` for a standard stream that a windowed program does not have.
    Stream(Option<ManuallyDrop<File>>),
    File(File),
    Folder(File),
    /// A file that only Linux has. Every read asks for its text again, because
    /// Roblox keeps such files open and reads them from the start each time.
    Text(fn() -> String),
    /// A Linux file whose answer is captured once when it is opened.
    Bytes(Box<[u8]>),
    Random,
    Socket(net::Socket),
    Event(Event),
    Timer(Timer),
    Epoll(Arc<Epoll>),
}

pub(super) struct Entry {
    pub kind: Kind,
    pub flags: AtomicI32,
    position: Mutex<u64>,
}

impl Entry {
    pub fn is_nonblocking(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & O_NONBLOCK != 0
    }

    /// The disk file behind this descriptor.
    pub fn file(&self) -> Option<&File> {
        match &self.kind {
            Kind::File(file) | Kind::Folder(file) => Some(file),
            _ => None,
        }
    }
}

type Table = Vec<Option<Arc<Entry>>>;

fn table() -> &'static RwLock<Table> {
    static TABLE: std::sync::OnceLock<RwLock<Table>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let streams = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        RwLock::new(
            streams
                .map(|name| {
                    let handle = unsafe { GetStdHandle(name) };
                    let is_open = !handle.is_null() && handle as isize != -1;
                    let file = is_open
                        .then(|| ManuallyDrop::new(unsafe { File::from_raw_handle(handle) }));
                    Some(Arc::new(new_entry(Kind::Stream(file), O_RDWR)))
                })
                .into(),
        )
    })
}

fn new_entry(kind: Kind, flags: c_int) -> Entry {
    Entry {
        kind,
        flags: AtomicI32::new(flags),
        position: Mutex::new(0),
    }
}

fn insert(entry: Arc<Entry>, lowest: usize) -> c_int {
    let mut table = table().write().unwrap_or_else(PoisonError::into_inner);
    while table.len() < lowest {
        table.push(None);
    }
    let free = (lowest..table.len()).find(|at| table[*at].is_none());
    let at = free.unwrap_or(table.len());
    if at >= LIMIT {
        return fail(EMFILE);
    }
    if at == table.len() {
        table.push(None);
    }
    table[at] = Some(entry);
    at as c_int
}

/// Gives it the lowest free number, as on Linux.
pub(super) fn add(kind: Kind, flags: c_int) -> c_int {
    insert(Arc::new(new_entry(kind, flags)), 0)
}

pub(super) fn find(fd: c_int) -> Option<Arc<Entry>> {
    let table = table().read().unwrap_or_else(PoisonError::into_inner);
    let entry = usize::try_from(fd)
        .ok()
        .and_then(|fd| table.get(fd)?.clone());
    if entry.is_none() {
        let _: i32 = fail(EBADF);
    }
    entry
}

/// Hands a file that Tophat opened to Roblox.
pub fn adopt(file: File) -> c_int {
    add(Kind::File(file), 0)
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn io<T: From<i8>>(error: &std::io::Error) -> T {
    fail(error_number(error))
}

/// The files of Linux itself that Roblox needs or asks for all the time.
fn linux_file(name: &[u8]) -> Option<Kind> {
    let text: fn() -> String = match name {
        b"/dev/urandom" | b"/dev/random" => return Some(Kind::Random),
        // Roblox's integrity check reads it to find and name its own code.
        b"/proc/self/maps" => return Some(Kind::Bytes(super::maps::contents())),
        // Windows has to have room for all memory that is handed out. Told so,
        // Roblox's allocator takes it bit by bit, not a gigabyte at once.
        b"/proc/sys/vm/overcommit_memory" => || "2\n".to_string(),
        b"/proc/meminfo" => process::memory_information,
        b"/proc/self/statm" => || {
            let (resident, total) = process::memory_in_use();
            let pages = |bytes: u64| bytes / memory::PAGE as u64;
            let (resident, total) = (pages(resident), pages(total.max(resident)));
            format!("{total} {resident} 0 0 0 {total} 0\n")
        },
        _ => return None,
    };
    Some(Kind::Text(text))
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn open(path: *const c_char, flags: c_int, _mode: mode_t) -> c_int {
    let name = bytes(path);
    if name.is_empty() {
        return fail(ENOENT);
    }
    if let Some(kind) = linux_file(name) {
        return add(kind, flags);
    }
    let path = host_path(name);
    let access = flags & O_ACCMODE;
    let writes = access == O_WRONLY || access == O_RDWR;
    if flags & O_DIRECTORY != 0 {
        return open_folder(&path, flags).unwrap_or_else(|| {
            let error = if path.exists() { ENOTDIR } else { ENOENT };
            fail(error)
        });
    }
    let mut options = File::options();
    options.read(access != O_WRONLY).write(writes);
    if writes && flags & O_CREAT != 0 {
        options.create(true).create_new(flags & O_EXCL != 0);
    }
    if writes && flags & O_TRUNC != 0 {
        options.truncate(true);
    }
    let mut result = options.open(&path);
    // Rust only creates files that it may write to.
    if !writes && flags & O_CREAT != 0 && result.is_err() && !path.exists() {
        let created = File::options().write(true).create_new(true).open(&path);
        result = created.and_then(|_| options.open(&path));
    }
    match result {
        Ok(file) => add(Kind::File(file), flags),
        // Windows does not open a folder this way.
        Err(error) => open_folder(&path, flags).unwrap_or_else(|| io(&error)),
    }
}

/// `None` if there is no such folder.
fn open_folder(path: &std::path::Path, flags: c_int) -> Option<c_int> {
    if !path.is_dir() {
        return None;
    }
    if flags & O_ACCMODE != 0 {
        return Some(fail(EISDIR));
    }
    let folder = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path);
    Some(folder.map_or_else(
        |error| io(&error),
        |folder| add(Kind::Folder(folder), flags),
    ))
}

pub unsafe extern "sysv64" fn close(fd: c_int) -> c_int {
    let entry = {
        let mut table = table().write().unwrap_or_else(PoisonError::into_inner);
        usize::try_from(fd)
            .ok()
            .and_then(|fd| table.get_mut(fd)?.take())
    };
    let Some(entry) = entry else {
        return fail(EBADF);
    };
    if let (Kind::Socket(socket), true) = (&entry.kind, Arc::strong_count(&entry) > 1) {
        socket.cancel();
    }
    0
}

pub(super) unsafe extern "sysv64" fn dup(fd: c_int) -> c_int {
    find(fd).map_or(-1, |entry| insert(entry, 0))
}

pub(super) unsafe extern "sysv64" fn dup2(fd: c_int, wanted: c_int) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    let Ok(at) = usize::try_from(wanted) else {
        return fail(EBADF);
    };
    if at >= LIMIT {
        return fail(EBADF);
    }
    if fd != wanted {
        let mut table = table().write().unwrap_or_else(PoisonError::into_inner);
        while table.len() <= at {
            table.push(None);
        }
        table[at] = Some(entry);
    }
    wanted
}

/// Reads into memory that Roblox owns.
pub(super) unsafe fn read_entry(entry: &Entry, buffer: *mut c_void, size: usize) -> isize {
    let buffer = std::slice::from_raw_parts_mut(buffer.cast::<u8>(), size.min(1 << 30));
    let result = match &entry.kind {
        Kind::Stream(None) => Ok(0),
        Kind::Stream(Some(file)) => (&**file).read(buffer),
        Kind::File(file) => {
            let mut position = lock(&entry.position);
            let result = file.seek_read(buffer, *position);
            *position += *result.as_ref().unwrap_or(&0) as u64;
            result
        }
        Kind::Text(text) => {
            let mut position = lock(&entry.position);
            let size = read_text(*text, buffer, *position);
            *position += size as u64;
            Ok(size)
        }
        Kind::Bytes(data) => {
            let mut position = lock(&entry.position);
            let size = read_bytes(data, buffer, *position);
            *position += size as u64;
            Ok(size)
        }
        Kind::Random => {
            return getrandom(buffer.as_mut_ptr().cast(), buffer.len(), 0);
        }
        Kind::Folder(_) => return fail(EISDIR),
        Kind::Epoll(_) => return fail(EINVAL),
        Kind::Socket(_) => return net::receive(entry, buffer, 0, None),
        Kind::Event(event) => return event.read(entry.is_nonblocking(), buffer),
        Kind::Timer(timer) => return timer.read(entry.is_nonblocking(), buffer),
    };
    finish_read(result)
}

fn read_text(text: fn() -> String, buffer: &mut [u8], position: u64) -> usize {
    read_bytes(text().as_bytes(), buffer, position)
}

fn read_bytes(data: &[u8], buffer: &mut [u8], position: u64) -> usize {
    let rest = data.get(position as usize..).unwrap_or_default();
    let size = rest.len().min(buffer.len());
    buffer[..size].copy_from_slice(&rest[..size]);
    size
}

fn finish_read(result: std::io::Result<usize>) -> isize {
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF};
    match result {
        Ok(size) => size as isize,
        Err(error)
            if matches!(
                error.raw_os_error().map(|code| code as u32),
                Some(ERROR_HANDLE_EOF | ERROR_BROKEN_PIPE)
            ) =>
        {
            0
        }
        Err(error) => io(&error),
    }
}

pub(super) unsafe fn write_entry(entry: &Entry, buffer: *const c_void, size: usize) -> isize {
    let buffer = std::slice::from_raw_parts(buffer.cast::<u8>(), size.min(1 << 30));
    let result = match &entry.kind {
        Kind::Stream(None) | Kind::Random => Ok(buffer.len()),
        Kind::Stream(Some(file)) => (&**file).write(buffer),
        Kind::File(file) => {
            let mut position = lock(&entry.position);
            if entry.flags.load(Ordering::Relaxed) & O_APPEND != 0 {
                *position = file.metadata().map_or(0, |metadata| metadata.len());
            }
            let result = file.seek_write(buffer, *position);
            *position += *result.as_ref().unwrap_or(&0) as u64;
            result
        }
        Kind::Folder(_) => return fail(EISDIR),
        Kind::Epoll(_) | Kind::Timer(_) | Kind::Text(_) | Kind::Bytes(_) => return fail(EINVAL),
        Kind::Socket(_) => return net::send(entry, buffer, 0, None),
        Kind::Event(event) => return event.write(buffer),
    };
    result.map_or_else(|error| io(&error), |size| size as isize)
}

pub unsafe extern "sysv64" fn read(fd: c_int, buffer: *mut c_void, size: usize) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    if size == 0 {
        return 0;
    }
    if buffer.is_null() {
        return fail(EFAULT);
    }
    read_entry(&entry, buffer, size)
}

pub unsafe extern "sysv64" fn write(fd: c_int, buffer: *const c_void, size: usize) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    if size == 0 {
        return 0;
    }
    if buffer.is_null() {
        return fail(EFAULT);
    }
    if fd == 2 {
        process::note_error(std::slice::from_raw_parts(buffer.cast(), size));
    }
    write_entry(&entry, buffer, size)
}

pub(super) unsafe extern "sysv64" fn readv(fd: c_int, parts: *const iovec, count: c_int) -> isize {
    vectored(parts, count, |part| read(fd, part.iov_base, part.iov_len))
}

pub(super) unsafe extern "sysv64" fn writev(fd: c_int, parts: *const iovec, count: c_int) -> isize {
    vectored(parts, count, |part| write(fd, part.iov_base, part.iov_len))
}

unsafe fn vectored(parts: *const iovec, count: c_int, run: impl Fn(&iovec) -> isize) -> isize {
    let mut total = 0;
    for part in std::slice::from_raw_parts(parts, count.max(0) as usize) {
        let result = run(part);
        if result < 0 {
            return if total > 0 { total } else { result };
        }
        total += result;
        if (result as usize) < part.iov_len {
            break;
        }
    }
    total
}

pub unsafe extern "sysv64" fn pread(
    fd: c_int,
    buffer: *mut c_void,
    size: usize,
    offset: off_t,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    let Ok(offset) = u64::try_from(offset) else {
        return fail(EINVAL);
    };
    let buffer = std::slice::from_raw_parts_mut(buffer.cast::<u8>(), size.min(1 << 30));
    match &entry.kind {
        Kind::File(file) => finish_read(file.seek_read(buffer, offset)),
        Kind::Text(text) => read_text(*text, buffer, offset) as isize,
        Kind::Bytes(data) => read_bytes(data, buffer, offset) as isize,
        _ => fail(ESPIPE),
    }
}

pub unsafe extern "sysv64" fn pwrite(
    fd: c_int,
    buffer: *const c_void,
    size: usize,
    offset: off_t,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    let Kind::File(file) = &entry.kind else {
        return fail(ESPIPE);
    };
    let Ok(offset) = u64::try_from(offset) else {
        return fail(EINVAL);
    };
    let buffer = std::slice::from_raw_parts(buffer.cast::<u8>(), size.min(1 << 30));
    file.seek_write(buffer, offset)
        .map_or_else(|error| io(&error), |size| size as isize)
}

pub use pread as pread64;
pub use pwrite as pwrite64;

pub unsafe extern "sysv64" fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t {
    let Some(entry) = find(fd) else { return -1 };
    if !matches!(entry.kind, Kind::File(_) | Kind::Text(_) | Kind::Bytes(_)) {
        return fail(ESPIPE);
    }
    let mut position = lock(&entry.position);
    let base = match (whence, &entry.kind) {
        (SEEK_SET, _) => 0,
        (SEEK_CUR, _) => *position as i64,
        (SEEK_END, Kind::File(file)) => match file.metadata() {
            Ok(metadata) => metadata.len() as i64,
            Err(error) => return io(&error),
        },
        (SEEK_END, Kind::Bytes(data)) => data.len() as i64,
        _ => return fail(EINVAL),
    };
    match base
        .checked_add(offset)
        .and_then(|target| u64::try_from(target).ok())
    {
        Some(target) => {
            *position = target;
            target as off_t
        }
        None => fail(EINVAL),
    }
}
pub use lseek as lseek64;

pub(super) unsafe extern "sysv64" fn ftruncate(fd: c_int, size: off_t) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    let (Kind::File(file), Ok(size)) = (&entry.kind, u64::try_from(size)) else {
        return fail(EINVAL);
    };
    file.set_len(size).map_or_else(|error| io(&error), |()| 0)
}

/// Returns the error instead of setting `errno`, as POSIX says.
pub(super) unsafe extern "sysv64" fn posix_fallocate(
    fd: c_int,
    offset: off_t,
    size: off_t,
) -> c_int {
    let Some(entry) = find(fd) else { return EBADF };
    let Kind::File(file) = &entry.kind else {
        return ESPIPE;
    };
    let Some(end) = offset
        .checked_add(size)
        .and_then(|end| u64::try_from(end).ok())
    else {
        return EINVAL;
    };
    let grow = || {
        if file.metadata()?.len() < end {
            file.set_len(end)
        } else {
            Ok(())
        }
    };
    grow().map_or_else(|error| error_number(&error), |()| 0)
}

pub(super) unsafe extern "sysv64" fn fsync(fd: c_int) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    match &entry.kind {
        Kind::File(file) if entry.flags.load(Ordering::Relaxed) & O_ACCMODE != 0 => {
            file.sync_all().map_or_else(|error| io(&error), |()| 0)
        }
        _ => 0,
    }
}

#[repr(C)]
struct Lock {
    kind: i16,
}

pub(super) unsafe extern "sysv64" fn fcntl(fd: c_int, command: c_int, argument: usize) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    match command {
        F_DUPFD | F_DUPFD_CLOEXEC => insert(entry, argument.min(LIMIT)),
        F_GETFD => 1,
        F_SETFD => 0,
        F_GETFL => entry.flags.load(Ordering::Relaxed),
        F_SETFL => {
            let changeable = O_NONBLOCK | O_APPEND;
            let current = entry.flags.load(Ordering::Relaxed);
            let flags = current & !changeable | argument as c_int & changeable;
            entry.flags.store(flags, Ordering::Relaxed);
            if let Kind::Socket(socket) = &entry.kind {
                socket.set_nonblocking(flags & O_NONBLOCK != 0);
            }
            0
        }
        // POSIX locks never stop the process that holds them, and there is
        // only one Roblox.
        F_GETLK => {
            (*(argument as *mut Lock)).kind = F_UNLCK;
            0
        }
        F_SETLK | F_SETLKW => 0,
        _ => fail(EINVAL),
    }
}

fn file_time(high: u32, low: u32) -> timespec {
    let ticks = (i64::from(high) << 32 | i64::from(low)) - 116_444_736_000_000_000;
    timespec {
        tv_sec: ticks.div_euclid(10_000_000),
        tv_nsec: ticks.rem_euclid(10_000_000) * 100,
    }
}

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// Whether the file that `file` opened is a link itself. Other reparse points,
/// such as OneDrive's placeholders and compressed system files, are ordinary
/// files with a flag.
fn is_link(file: &File) -> bool {
    let mut info: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    let worked = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    } != 0;
    worked
        && matches!(
            info.ReparseTag,
            IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT
        )
}

fn file_mode(attributes: u32, is_link: bool) -> mode_t {
    if is_link {
        S_IFLNK | 0o777
    } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        S_IFDIR | 0o755
    } else if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        S_IFREG | 0o444
    } else {
        S_IFREG | 0o644
    }
}

/// `follow` says that `file` was opened through any link, as `stat` does; then
/// it is never a link itself.
fn describe(file: &File, follow: bool) -> Result<stat, i32> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(last_error());
    }
    let attributes = info.dwFileAttributes;
    let links = !follow && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_link(file);
    let kind = file_mode(attributes, links);
    let size = (u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow)) as i64;
    let mut result = blank_stat(kind);
    result.st_dev = info.dwVolumeSerialNumber.into();
    result.st_ino = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    result.st_nlink = info.nNumberOfLinks.into();
    result.st_size = size;
    result.st_blocks = (size + BLOCK - 1) / BLOCK * (BLOCK / 512);
    let time = info.ftLastWriteTime;
    result.st_mtim = file_time(time.dwHighDateTime, time.dwLowDateTime);
    result.st_ctim = result.st_mtim;
    let time = info.ftLastAccessTime;
    result.st_atim = file_time(time.dwHighDateTime, time.dwLowDateTime);
    Ok(result)
}

fn blank_stat(mode: mode_t) -> stat {
    let mut result: stat = unsafe { std::mem::zeroed() };
    (result.st_mode, result.st_nlink, result.st_blksize) = (mode, 1, BLOCK);
    (result.st_uid, result.st_gid) = unsafe { (getuid(), getuid()) };
    result
}

unsafe fn describe_path(path: *const c_char, output: *mut stat, follow: bool) -> c_int {
    let link = if follow {
        0
    } else {
        FILE_FLAG_OPEN_REPARSE_POINT
    };
    let name = bytes(path);
    if name.is_empty() {
        return fail(ENOENT);
    }
    let file = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | link)
        .open(host_path(name));
    match file
        .map_err(|error| error_number(&error))
        .and_then(|file| describe(&file, follow))
    {
        Ok(result) => {
            *output = result;
            0
        }
        Err(error) => fail(error),
    }
}

pub unsafe extern "sysv64" fn guest_stat(path: *const c_char, output: *mut stat) -> c_int {
    describe_path(path, output, true)
}
pub unsafe extern "sysv64" fn lstat(path: *const c_char, output: *mut stat) -> c_int {
    describe_path(path, output, false)
}
// C has a structure and a function of this name.
pub use guest_stat as stat;

pub(super) unsafe extern "sysv64" fn fstat(fd: c_int, output: *mut stat) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    let result = match &entry.kind {
        Kind::File(file) | Kind::Folder(file) => describe(file, true),
        Kind::Stream(_) | Kind::Random => Ok(blank_stat(S_IFCHR | 0o620)),
        Kind::Socket(_) => Ok(blank_stat(S_IFSOCK | 0o777)),
        Kind::Text(_) => Ok(blank_stat(S_IFREG | 0o444)),
        Kind::Bytes(data) => {
            let mut result = blank_stat(S_IFREG | 0o444);
            result.st_size = data.len() as off_t;
            Ok(result)
        }
        Kind::Event(_) | Kind::Timer(_) | Kind::Epoll(_) => Ok(blank_stat(0o600)),
    };
    match result {
        Ok(result) => {
            *output = result;
            0
        }
        Err(error) => fail(error),
    }
}

fn wide_path(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Bytes the user may still write, and all bytes, on the path's drive.
unsafe fn space(path: *const c_char) -> Result<(u64, u64), i32> {
    let path = host_path(bytes(path));
    // Windows asks for a folder.
    let folder = if path.is_dir() {
        Some(path.as_path())
    } else {
        path.parent()
    };
    let (mut usable, mut total) = (0, 0);
    let folder = wide_path(folder.unwrap_or(&path));
    if GetDiskFreeSpaceExW(
        folder.as_ptr(),
        &mut usable,
        &mut total,
        std::ptr::null_mut(),
    ) == 0
    {
        return Err(last_error());
    }
    Ok((usable, total))
}

pub unsafe extern "sysv64" fn guest_statvfs(path: *const c_char, output: *mut statvfs) -> c_int {
    let (free, total) = match space(path) {
        Ok(space) => space,
        Err(error) => return fail(error),
    };
    let block = BLOCK as u64;
    *output = std::mem::zeroed();
    let output = &mut *output;
    (output.f_bsize, output.f_frsize, output.f_namemax) = (block, block, 255);
    (output.f_blocks, output.f_bfree, output.f_bavail) =
        (total / block, free / block, free / block);
    0
}
// A zeroed f_type reads as an unknown filesystem; the integrity check wants
// procfs under /proc and the data partition's ext4 behind a real file.
const PROC_SUPER_MAGIC: u64 = 0x9fa0;
const EXT4_SUPER_MAGIC: u64 = 0xef53;

fn filesystem_magic(kind: &Kind) -> u64 {
    match kind {
        Kind::Bytes(_) | Kind::Text(_) => PROC_SUPER_MAGIC,
        _ => EXT4_SUPER_MAGIC,
    }
}

pub unsafe extern "sysv64" fn guest_statfs(path: *const c_char, output: *mut statfs) -> c_int {
    let (free, total) = match space(path) {
        Ok(space) => space,
        Err(error) => return fail(error),
    };
    let block = BLOCK as u64;
    *output = std::mem::zeroed();
    let output = &mut *output;
    output.f_type = EXT4_SUPER_MAGIC;
    (output.f_bsize, output.f_frsize, output.f_namelen) = (block, block, 255);
    (output.f_blocks, output.f_bfree, output.f_bavail) =
        (total / block, free / block, free / block);
    0
}
pub use {guest_statfs as statfs, guest_statvfs as statvfs};

/// By descriptor, for the integrity check's raw `fstatfs`. `f_type` must match
/// the descriptor's filesystem, or /proc/self/maps reads as fake and it kicks.
pub(super) unsafe extern "sysv64" fn fstatfs(fd: c_int, output: *mut statfs) -> c_int {
    let Some(entry) = find(fd) else {
        return -1;
    };
    *output = std::mem::zeroed();
    let output = &mut *output;
    output.f_type = filesystem_magic(&entry.kind);
    (output.f_bsize, output.f_frsize, output.f_namelen) = (BLOCK as u64, BLOCK as u64, 255);
    0
}

unsafe fn on_path(
    path: *const c_char,
    run: impl FnOnce(std::path::PathBuf) -> std::io::Result<()>,
) -> c_int {
    let name = bytes(path);
    if name.is_empty() {
        return fail(ENOENT);
    }
    run(host_path(name)).map_or_else(|error| io(&error), |()| 0)
}

pub unsafe extern "sysv64" fn access(path: *const c_char, mode: c_int) -> c_int {
    let mut status = blank_stat(0);
    if describe_path(path, &mut status, true) != 0 {
        return -1;
    }
    if mode & 2 != 0 && status.st_mode & 0o200 == 0 {
        return fail(EACCES);
    }
    0
}
pub unsafe extern "sysv64" fn mkdir(path: *const c_char, _mode: mode_t) -> c_int {
    on_path(path, std::fs::create_dir)
}
pub unsafe extern "sysv64" fn rmdir(path: *const c_char) -> c_int {
    on_path(path, std::fs::remove_dir)
}
pub unsafe extern "sysv64" fn unlink(path: *const c_char) -> c_int {
    on_path(path, std::fs::remove_file)
}
pub(super) unsafe extern "sysv64" fn remove(path: *const c_char) -> c_int {
    on_path(path, |path| {
        if path.is_dir() {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        }
    })
}
pub unsafe extern "sysv64" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    let to = host_path(bytes(to));
    on_path(from, |from| std::fs::rename(from, to))
}

/// Windows keeps no such rights for the owner of a file.
pub(super) unsafe extern "sysv64" fn chmod(path: *const c_char, _mode: mode_t) -> c_int {
    access(path, 0)
}
pub(super) unsafe extern "sysv64" fn fchmod(fd: c_int, _mode: mode_t) -> c_int {
    find(fd).map_or(-1, |_| 0)
}
pub(super) unsafe extern "sysv64" fn fchown(fd: c_int, _user: uid_t, _group: u32) -> c_int {
    find(fd).map_or(-1, |_| 0)
}

unsafe fn set_times(path: *const c_char, times: Option<[i64; 2]>) -> c_int {
    let times = times.unwrap_or_else(|| [now_nanos(CLOCK_REALTIME); 2]);
    on_path(path, |path| {
        let file = File::options()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let [accessed, written] = times.map(|nanos| {
            let ticks = (nanos / 100 + 116_444_736_000_000_000) as u64;
            windows_sys::Win32::Foundation::FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            }
        });
        if SetFileTime(file.as_raw_handle(), std::ptr::null(), &accessed, &written) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    })
}
pub(super) unsafe extern "sysv64" fn utime(
    path: *const c_char,
    times: *const [time_t; 2],
) -> c_int {
    set_times(
        path,
        times
            .as_ref()
            .map(|times| times.map(|seconds| seconds * 1_000_000_000)),
    )
}
pub(super) unsafe extern "sysv64" fn utimes(
    path: *const c_char,
    times: *const [timeval; 2],
) -> c_int {
    let nanos = |time: timeval| time.tv_sec * 1_000_000_000 + time.tv_usec * 1000;
    set_times(path, times.as_ref().map(|times| times.map(nanos)))
}

unsafe fn give_text(text: &str, buffer: *mut c_char, size: usize) -> *mut c_char {
    if text.len() >= size {
        let _: i32 = fail(ERANGE);
        return std::ptr::null_mut();
    }
    std::ptr::copy_nonoverlapping(text.as_ptr().cast(), buffer, text.len());
    *buffer.add(text.len()) = 0;
    buffer
}

/// Without a buffer the result is never freed; see `vasprintf`.
pub unsafe extern "sysv64" fn realpath(path: *const c_char, buffer: *mut c_char) -> *mut c_char {
    const PATH_MAX: usize = 4096;
    if path.is_null() {
        let _: i32 = fail(EINVAL);
        return std::ptr::null_mut();
    }
    match std::fs::canonicalize(host_path(bytes(path))) {
        Ok(path) if buffer.is_null() => {
            let text = [guest_path(&path).as_bytes(), &[0]].concat();
            Box::leak(text.into_boxed_slice()).as_mut_ptr().cast()
        }
        Ok(path) => give_text(&guest_path(&path), buffer, PATH_MAX),
        Err(error) => {
            let _: i32 = io(&error);
            std::ptr::null_mut()
        }
    }
}

pub(super) unsafe extern "sysv64" fn getcwd(buffer: *mut c_char, size: usize) -> *mut c_char {
    let folder = std::env::current_dir().unwrap_or_default();
    if buffer.is_null() {
        let _: i32 = fail(EINVAL);
        return std::ptr::null_mut();
    }
    give_text(&guest_path(&folder), buffer, size)
}

pub unsafe extern "sysv64" fn readlink(
    path: *const c_char,
    buffer: *mut c_char,
    size: usize,
) -> isize {
    let name = bytes(path);
    let target = if name == b"/proc/self/exe" {
        std::env::current_exe()
    } else {
        std::fs::read_link(host_path(name))
    };
    match target {
        Ok(target) => {
            let text = guest_path(&target);
            let length = text.len().min(size);
            std::ptr::copy_nonoverlapping(text.as_ptr().cast(), buffer, length);
            length as isize
        }
        // What Linux says about a file that is no link.
        Err(_) if host_path(name).exists() => fail(EINVAL),
        Err(error) => io(&error),
    }
}

#[repr(C)]
pub(super) struct Dirent {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    d_name: [u8; 256],
}

#[allow(clippy::upper_case_acronyms)]
pub struct DIR {
    names: std::vec::IntoIter<(String, bool)>,
    entry: Dirent,
}

pub unsafe extern "sysv64" fn opendir(path: *const c_char) -> *mut DIR {
    let entries = match std::fs::read_dir(host_path(bytes(path))) {
        Ok(entries) => entries,
        Err(error) => {
            let _: i32 = io(&error);
            return std::ptr::null_mut();
        }
    };
    let mut names = vec![(".".to_string(), true), ("..".to_string(), true)];
    names.extend(entries.flatten().map(|entry| {
        let is_folder = entry
            .metadata()
            .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0);
        (entry.file_name().to_string_lossy().into_owned(), is_folder)
    }));
    Box::into_raw(Box::new(DIR {
        names: names.into_iter(),
        entry: std::mem::zeroed(),
    }))
}

pub(super) unsafe extern "sysv64" fn readdir(folder: *mut DIR) -> *mut Dirent {
    let folder = &mut *folder;
    let Some((name, is_folder)) = folder.names.next() else {
        return std::ptr::null_mut();
    };
    let entry = &mut folder.entry;
    entry.d_off += 1;
    // Any number but 0, which means a deleted entry.
    entry.d_ino = entry.d_off as u64;
    entry.d_reclen = std::mem::size_of::<Dirent>() as u16;
    entry.d_type = if is_folder { 4 } else { 8 };
    entry.d_name = [0; 256];
    let length = name.len().min(255);
    entry.d_name[..length].copy_from_slice(&name.as_bytes()[..length]);
    entry
}

pub(super) unsafe extern "sysv64" fn closedir(folder: *mut DIR) -> c_int {
    drop(Box::from_raw(folder));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn the_integrity_check_sees_procfs_for_proc_and_a_disk_magic_otherwise() {
        assert_eq!(
            filesystem_magic(&Kind::Bytes(Vec::new().into_boxed_slice())),
            PROC_SUPER_MAGIC
        );
        assert_eq!(filesystem_magic(&Kind::Text(String::new)), PROC_SUPER_MAGIC);
        assert_eq!(filesystem_magic(&Kind::Random), EXT4_SUPER_MAGIC);
    }

    #[test]
    fn a_reparse_point_is_no_link_unless_it_is_one() {
        let flagged = FILE_ATTRIBUTE_REPARSE_POINT;
        assert_eq!(file_mode(flagged, false), S_IFREG | 0o644);
        assert_eq!(
            file_mode(flagged | FILE_ATTRIBUTE_DIRECTORY, false),
            S_IFDIR | 0o755
        );
        assert_eq!(file_mode(flagged, true), S_IFLNK | 0o777);
        assert_eq!(file_mode(FILE_ATTRIBUTE_READONLY, false), S_IFREG | 0o444);
    }

    #[test]
    fn stat_follows_a_link_and_lstat_does_not() {
        let folder = std::env::temp_dir().join(format!("tophat-links-{}", std::process::id()));
        let (target, link) = (folder.join("target"), folder.join("link"));
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("file"), b"x").unwrap();
        let name = |path: &std::path::Path| CString::new(guest_path(path)).unwrap();
        let kind = |status: &stat| status.st_mode & 0o170_000;
        unsafe {
            let mut status = blank_stat(0);
            let file = name(&target.join("file"));
            for describe in [lstat, guest_stat] {
                assert_eq!(describe(file.as_ptr(), &mut status), 0);
                assert_eq!(kind(&status), S_IFREG);
            }
            // A junction needs no special rights. Where it cannot be made, only
            // the part above is checked; Wine's `mklink` fails with status 0.
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .output()
                .is_ok_and(|output| output.status.success())
                && link.symlink_metadata().is_ok();
            if made {
                assert_eq!(lstat(name(&link).as_ptr(), &mut status), 0);
                assert_eq!(kind(&status), S_IFLNK);
                assert_eq!(guest_stat(name(&link).as_ptr(), &mut status), 0);
                assert_eq!(kind(&status), S_IFDIR);
                let opened = open(name(&link).as_ptr(), O_DIRECTORY, 0);
                assert!(opened > 2);
                assert_eq!(fstat(opened, &mut status), 0);
                assert_eq!(kind(&status), S_IFDIR);
                close(opened);
                std::fs::remove_dir(&link).unwrap();
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn files_and_folders_follow_posix() {
        let folder = std::env::temp_dir().join(format!("tophat-files-{}", std::process::id()));
        let name = |name: &str| CString::new(guest_path(&folder.join(name))).unwrap();
        unsafe {
            assert_eq!(mkdir(name("").as_ptr(), 0o755), 0);
            assert_eq!(mkdir(name("").as_ptr(), 0o755), -1);
            assert_eq!(*__errno_location(), EEXIST);
            let fd = open(name("a").as_ptr(), O_RDWR | O_CREAT | O_EXCL, 0o600);
            assert!(fd > 2);
            assert_eq!(write(fd, c"hello".as_ptr().cast(), 5), 5);
            assert_eq!(pwrite(fd, c"J".as_ptr().cast(), 1, 0), 1);
            assert_eq!(lseek(fd, 0, SEEK_CUR), 5);
            assert_eq!(lseek(fd, -3, SEEK_END), 2);
            let mut text = [0_u8; 8];
            assert_eq!(read(fd, text.as_mut_ptr().cast(), 8), 3);
            assert_eq!(pread(fd, text.as_mut_ptr().cast(), 8, 0), 5);
            let (random, mut noise) = (open(c"/dev/urandom".as_ptr(), 0, 0), [0_u8; 32]);
            assert_eq!(read(random, noise.as_mut_ptr().cast(), 32), 32);
            assert_ne!(noise, [0; 32]);
            close(random);
            let (memory, mut start) = (open(c"/proc/meminfo".as_ptr(), 0, 0), [0_u8; 9]);
            assert_eq!(read(memory, start.as_mut_ptr().cast(), 9), 9);
            assert_eq!(&start, b"MemTotal:");
            for again in 0..2 {
                start.fill(0);
                let count = if again == 0 {
                    pread(memory, start.as_mut_ptr().cast(), 9, 0)
                } else {
                    assert_eq!(lseek(memory, 0, SEEK_SET), 0);
                    read(memory, start.as_mut_ptr().cast(), 9)
                };
                assert_eq!((count, &start), (9, b"MemTotal:"));
            }
            assert_eq!(pread(memory, start.as_mut_ptr().cast(), 9, 1 << 20), 0);
            close(memory);
            assert_eq!(&text[..5], b"Jello");
            let mut status = blank_stat(0);
            assert_eq!(fstat(fd, &mut status), 0);
            assert_eq!((status.st_size, status.st_mode & 0o170_000), (5, S_IFREG));
            // Linux programs delete and replace files that are still open.
            assert_eq!(rename(name("a").as_ptr(), name("b").as_ptr()), 0);
            assert_eq!(unlink(name("b").as_ptr()), 0);
            assert_eq!(close(fd), 0);
            assert_eq!(close(fd), -1);
            assert_eq!(guest_stat(name("b").as_ptr(), &mut status), -1);
            assert_eq!(*__errno_location(), ENOENT);
            let listing = opendir(name("").as_ptr());
            let mut count = 0;
            while !readdir(listing).is_null() {
                count += 1;
            }
            assert_eq!((count, closedir(listing)), (2, 0));
            let mut real = [0 as c_char; 4096];
            assert!(!realpath(name("").as_ptr(), real.as_mut_ptr()).is_null());
            assert_eq!(bytes(real.as_ptr())[0], b'/');
            let made = open(name("lock").as_ptr(), O_CREAT, 0o600);
            assert!(made > 2 && close(made) == 0 && unlink(name("lock").as_ptr()) == 0);
            let opened = open(name("").as_ptr(), 0, 0);
            assert!(opened > 2 && close(opened) == 0);
            assert_eq!(open(name("").as_ptr(), O_RDWR, 0), -1);
            assert_eq!(*__errno_location(), EISDIR);
            assert_eq!(open(name("none").as_ptr(), O_DIRECTORY, 0), -1);
            assert_eq!(*__errno_location(), ENOENT);
            assert_eq!(rmdir(name("").as_ptr()), 0);
        }
    }
}
