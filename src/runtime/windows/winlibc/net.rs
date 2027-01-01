// SPDX-License-Identifier: Apache-2.0

//! Sockets, and what Linux programs wait for together with them.
//!
//! Windows can only wait for many sockets at once, so events, timers and pipes
//! are loopback sockets underneath.

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::mem::{size_of, zeroed};
use std::net::UdpSocket;
use std::os::windows::io::AsRawSocket;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError, Weak};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::System::Threading::{
    CloseThreadpoolTimer, CreateThreadpoolTimer, SetThreadpoolTimer,
    WaitForThreadpoolTimerCallbacks, PTP_CALLBACK_INSTANCE, PTP_TIMER,
};
use windows_sys::Win32::System::IO::CancelIoEx;

use super::files::{add, find, Entry, Kind, O_NONBLOCK};
use super::*;

pub const AF_INET: c_int = 2;
pub(super) const AF_UNIX: c_int = 1;
pub(super) const AF_INET6: c_int = 10;
pub const SOCK_STREAM: c_int = 1;
const SOCK_DGRAM: c_int = 2;
/// What Linux gives a new socket.
static LINUX_BUFFER: i32 = 212_992;
const SOCK_FLAGS: c_int = O_NONBLOCK | 0x8_0000;
pub const POLLIN: i16 = 1;
const POLLPRI: i16 = 2;
const POLLOUT: i16 = 4;
const POLLERR: i16 = 8;
const POLLHUP: i16 = 0x10;
const POLLNVAL: i16 = 0x20;
const POLLRDNORM: i16 = 0x40;
const POLLWRNORM: i16 = 0x100;
const POLLRDHUP: i16 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const MSG_PEEK: c_int = 2;
const MSG_TRUNC: c_int = 0x20;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_WAITALL: c_int = 0x100;
const MSG_WAITFORONE: c_int = 0x1_0000;
const EFD_SEMAPHORE: c_int = 1;

pub const AI_PASSIVE: c_int = 1;
pub const AI_CANONNAME: c_int = 2;
pub const AI_NUMERICHOST: c_int = 4;
pub const AI_ADDRCONFIG: c_int = 0x20;
pub const AI_NUMERICSERV: c_int = 0x400;
pub const NI_NUMERICHOST: c_int = 1;
pub const NI_NUMERICSERV: c_int = 2;
pub const NI_NOFQDN: c_int = 4;
pub const NI_NAMEREQD: c_int = 8;
pub const NI_DGRAM: c_int = 16;
pub const EAI_BADFLAGS: c_int = -1;
pub const EAI_NONAME: c_int = -2;
pub const EAI_AGAIN: c_int = -3;
pub const EAI_FAIL: c_int = -4;
pub const EAI_NODATA: c_int = -5;
pub const EAI_FAMILY: c_int = -6;
pub const EAI_SOCKTYPE: c_int = -7;
pub const EAI_SERVICE: c_int = -8;
pub const EAI_MEMORY: c_int = -10;
pub const EAI_SYSTEM: c_int = -11;
pub const EAI_OVERFLOW: c_int = -12;

/// Addresses only differ from Windows' in the number for IPv6.
pub type sockaddr = c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pollfd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}

#[repr(C)]
pub struct addrinfo {
    pub ai_flags: c_int,
    pub ai_family: c_int,
    pub ai_socktype: c_int,
    pub ai_protocol: c_int,
    pub ai_addrlen: socklen_t,
    pub ai_addr: *mut sockaddr,
    pub ai_canonname: *mut c_char,
    pub ai_next: *mut addrinfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Message {
    name: *mut c_void,
    name_length: socklen_t,
    parts: *mut iovec,
    part_count: usize,
    control: *mut c_void,
    control_length: usize,
    flags: c_int,
}

#[repr(C)]
pub(super) struct ManyMessage {
    message: Message,
    length: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub(super) struct EpollEvent {
    events: u32,
    data: u64,
}

fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let mut data: ws::WSADATA = unsafe { zeroed() };
        unsafe { ws::WSAStartup(0x202, &mut data) };
    });
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The error of the last socket call, for Linux.
fn socket_error() -> i32 {
    error_number(&std::io::Error::from_raw_os_error(unsafe {
        ws::WSAGetLastError()
    }))
}

pub(super) struct Socket {
    handle: ws::SOCKET,
    /// Epoll instances that report a change once.
    watchers: Mutex<Vec<Weak<Epoll>>>,
    is_watched: AtomicBool,
}

impl Socket {
    fn new(handle: ws::SOCKET) -> Socket {
        // Without this, an answer that a UDP packet was not wanted breaks the
        // next receive, which Linux does not do.
        let (off, mut returned) = (0_u32, 0);
        unsafe {
            ws::WSAIoctl(
                handle,
                ws::SIO_UDP_CONNRESET,
                (&raw const off).cast(),
                4,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
                None,
            )
        };
        Socket {
            handle,
            watchers: Mutex::default(),
            is_watched: AtomicBool::new(false),
        }
    }

    pub fn set_nonblocking(&self, enabled: bool) {
        let mut value = u32::from(enabled);
        unsafe { ws::ioctlsocket(self.handle, ws::FIONBIO, &mut value) };
    }

    /// Ends calls that wait on this socket in other threads.
    pub fn cancel(&self) {
        unsafe { CancelIoEx(self.handle as _, null()) };
    }

    /// Reports readiness again after Roblox used up what was there.
    fn rearm(&self, events: i16) {
        if self.is_watched.load(Ordering::Relaxed) {
            lock(&self.watchers).retain(|watcher| {
                watcher
                    .upgrade()
                    .map(|epoll| epoll.rearm(self.handle, events))
                    .is_some()
            });
        }
    }

    fn has_receive_limit(&self) -> bool {
        let (mut millis, mut size) = (0_u32, 4);
        let value = (&raw mut millis).cast();
        unsafe {
            let name = ws::SO_RCVTIMEO;
            ws::getsockopt(self.handle, ws::SOL_SOCKET, name, value, &mut size)
        };
        millis > 0
    }

    fn is_ready(&self, events: i16) -> bool {
        let mut entry = ws::WSAPOLLFD {
            fd: self.handle,
            events,
            revents: 0,
        };
        unsafe { ws::WSAPoll(&mut entry, 1, 0) > 0 }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe { ws::closesocket(self.handle) };
    }
}

/// A socket that can be made readable.
pub(super) struct Signal(UdpSocket);

impl Signal {
    fn new() -> std::io::Result<Signal> {
        let socket = UdpSocket::bind(("127.0.0.1", 0))?;
        socket.connect(socket.local_addr()?)?;
        socket.set_nonblocking(true)?;
        Ok(Signal(socket))
    }

    fn raise(&self) {
        let _ = self.0.send(&[1]);
    }

    fn lower(&self) {
        while self.0.recv(&mut [0; 8]).is_ok() {}
    }

    fn handle(&self) -> ws::SOCKET {
        self.0.as_raw_socket() as ws::SOCKET
    }

    fn wait(&self) {
        let mut entry = ws::WSAPOLLFD {
            fd: self.handle(),
            events: ws::POLLRDNORM,
            revents: 0,
        };
        unsafe { ws::WSAPoll(&mut entry, 1, -1) };
    }
}

fn give_count(count: u64, buffer: &mut [u8]) -> isize {
    buffer[..8].copy_from_slice(&count.to_ne_bytes());
    8
}

pub(super) struct Event {
    count: Mutex<u64>,
    counts_down: bool,
    signal: Signal,
}

impl Event {
    pub fn read(&self, nonblocking: bool, buffer: &mut [u8]) -> isize {
        if buffer.len() < 8 {
            return fail(EINVAL);
        }
        loop {
            let mut count = lock(&self.count);
            if *count > 0 {
                let taken = if self.counts_down { 1 } else { *count };
                *count -= taken;
                if *count == 0 {
                    self.signal.lower();
                }
                return give_count(taken, buffer);
            }
            drop(count);
            if nonblocking {
                return fail(EAGAIN);
            }
            self.signal.wait();
        }
    }

    pub fn write(&self, buffer: &[u8]) -> isize {
        let Some(added) = buffer
            .first_chunk::<8>()
            .map(|bytes| u64::from_ne_bytes(*bytes))
        else {
            return fail(EINVAL);
        };
        let mut count = lock(&self.count);
        let Some(sum) = count.checked_add(added).filter(|sum| *sum < u64::MAX) else {
            return fail(EAGAIN);
        };
        if *count == 0 && sum > 0 {
            self.signal.raise();
        }
        *count = sum;
        8
    }
}

pub(super) unsafe extern "sysv64" fn guest_eventfd(count: u32, flags: c_int) -> c_int {
    start();
    let Ok(signal) = Signal::new() else {
        return fail(EMFILE);
    };
    if count > 0 {
        signal.raise();
    }
    let event = Event {
        count: Mutex::new(count.into()),
        counts_down: flags & EFD_SEMAPHORE != 0,
        signal,
    };
    add(Kind::Event(event), flags & O_NONBLOCK)
}

struct Ticks {
    count: AtomicU32,
    signal: Signal,
}

pub(super) struct Timer {
    ticks: Box<Ticks>,
    timer: PTP_TIMER,
    clock: clockid_t,
    interval: Mutex<(i64, Option<Instant>, i64)>,
}
unsafe impl Send for Timer {}
unsafe impl Sync for Timer {}

unsafe extern "system" fn tick(_: PTP_CALLBACK_INSTANCE, context: *mut c_void, _: PTP_TIMER) {
    let ticks = &*context.cast::<Ticks>();
    if ticks.count.fetch_add(1, Ordering::SeqCst) == 0 {
        ticks.signal.raise();
    }
}

impl Timer {
    pub fn read(&self, nonblocking: bool, buffer: &mut [u8]) -> isize {
        if buffer.len() < 8 {
            return fail(EINVAL);
        }
        loop {
            let count = self.ticks.count.swap(0, Ordering::SeqCst);
            if count > 0 {
                self.ticks.signal.lower();
                // A tick in between would otherwise go unnoticed.
                if self.ticks.count.load(Ordering::SeqCst) > 0 {
                    self.ticks.signal.raise();
                }
                return give_count(count.into(), buffer);
            }
            if nonblocking {
                return fail(EAGAIN);
            }
            self.ticks.signal.wait();
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            SetThreadpoolTimer(self.timer, null(), 0, 0);
            WaitForThreadpoolTimerCallbacks(self.timer, 1);
            CloseThreadpoolTimer(self.timer);
        }
    }
}

pub(super) unsafe extern "sysv64" fn timerfd_create(clock: clockid_t, flags: c_int) -> c_int {
    start();
    let Ok(signal) = Signal::new() else {
        return fail(EMFILE);
    };
    let ticks = Box::new(Ticks {
        count: AtomicU32::new(0),
        signal,
    });
    let timer = CreateThreadpoolTimer(Some(tick), (&raw const *ticks).cast_mut().cast(), null());
    if timer == 0 as PTP_TIMER {
        return fail(ENOMEM);
    }
    let timer = Timer {
        ticks,
        timer,
        clock,
        interval: Mutex::new((0, None, 0)),
    };
    add(Kind::Timer(timer), flags & O_NONBLOCK)
}

/// `itimerspec`: the interval first, then the first expiry.
type Schedule = [timespec; 2];

pub(super) unsafe extern "sysv64" fn timerfd_settime(
    fd: c_int,
    flags: c_int,
    new: *const Schedule,
    old: *mut Schedule,
) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    let Kind::Timer(timer) = &entry.kind else {
        return fail(EINVAL);
    };
    let nanos = |time: timespec| {
        let seconds = time.tv_sec.saturating_mul(1_000_000_000);
        seconds.saturating_add(time.tv_nsec)
    };
    let time = |nanos: i64| timespec {
        tv_sec: nanos / 1_000_000_000,
        tv_nsec: nanos % 1_000_000_000,
    };
    let mut current = lock(&timer.interval);
    if let Some(old) = old.as_mut() {
        let passed = current
            .1
            .map_or(0, |since| since.elapsed().as_nanos() as i64);
        let left = (current.2 - passed).max(0);
        *old = [time(current.0), time(left)];
    }
    let [interval, first] = (*new).map(nanos);
    timer.ticks.count.store(0, Ordering::SeqCst);
    timer.ticks.signal.lower();
    if first == 0 {
        SetThreadpoolTimer(timer.timer, null(), 0, 0);
        *current = (0, None, 0);
        return 0;
    }
    let is_absolute = flags & 1 != 0;
    let delay = if is_absolute {
        first.saturating_sub(now_nanos(timer.clock))
    } else {
        first
    }
    .max(0);
    // Negative means "from now", in units of 100 nanoseconds.
    let due = -(delay.saturating_add(99) / 100).max(1);
    let due = FILETIME {
        dwLowDateTime: due as u32,
        dwHighDateTime: (due >> 32) as u32,
    };
    let period = if interval > 0 {
        (interval / 1_000_000).clamp(1, u32::MAX.into()) as u32
    } else {
        0
    };
    SetThreadpoolTimer(timer.timer, &due, period, 0);
    *current = (interval, Some(Instant::now()), delay);
    0
}

/// What to give `WSAPoll` for this descriptor.
fn waitable(entry: &Entry) -> Option<ws::SOCKET> {
    match &entry.kind {
        Kind::Socket(socket) => Some(socket.handle),
        Kind::Event(event) => Some(event.signal.handle()),
        Kind::Timer(timer) => Some(timer.ticks.signal.handle()),
        _ => None,
    }
}

fn host_events(events: i16) -> i16 {
    let reads = events & (POLLIN | POLLRDNORM | POLLRDHUP) != 0;
    let writes = events & (POLLOUT | POLLWRNORM) != 0;
    (if reads {
        ws::POLLRDNORM | ws::POLLRDBAND
    } else {
        0
    }) | (if writes { ws::POLLWRNORM } else { 0 })
}

fn guest_events(happened: i16, wanted: i16) -> i16 {
    let mut events = 0;
    if happened & (ws::POLLRDNORM | ws::POLLRDBAND) != 0 {
        events |= POLLIN | POLLRDNORM;
    }
    if happened & ws::POLLWRNORM != 0 {
        events |= POLLOUT | POLLWRNORM;
    }
    // The other side is done: on Linux a read then returns 0 bytes.
    if happened & ws::POLLHUP != 0 {
        events |= POLLIN | POLLRDNORM | POLLRDHUP;
    }
    if happened & ws::POLLERR != 0 {
        events |= POLLERR | POLLIN | POLLOUT;
    }
    if happened & ws::POLLNVAL != 0 {
        events |= POLLNVAL;
    }
    events & (wanted | POLLERR | POLLNVAL | POLLHUP)
}

fn poll_sockets(entries: &mut [ws::WSAPOLLFD], timeout: Option<Duration>) -> i32 {
    let millis = timeout.map_or(-1, |time| {
        i32::try_from(time.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
    });
    if entries.is_empty() {
        match timeout {
            Some(timeout) => std::thread::sleep(timeout),
            None => loop {
                std::thread::park();
            },
        }
        return 0;
    }
    unsafe { ws::WSAPoll(entries.as_mut_ptr(), entries.len() as u32, millis) }
}

unsafe fn poll_for(fds: &mut [pollfd], timeout: Option<Duration>) -> c_int {
    let mut kept = Vec::with_capacity(fds.len());
    let mut sockets = Vec::with_capacity(fds.len());
    let mut ready = 0;
    for (at, fd) in fds.iter_mut().enumerate() {
        fd.revents = 0;
        if fd.fd < 0 {
            continue;
        }
        let entry = find(fd.fd);
        match entry.as_deref().map(waitable) {
            Some(Some(handle)) => {
                sockets.push(ws::WSAPOLLFD {
                    fd: handle,
                    events: host_events(fd.events),
                    revents: 0,
                });
                kept.push((at, entry));
            }
            // Files never keep anyone waiting.
            Some(None) => fd.revents = fd.events & !(POLLPRI | POLLRDHUP),
            None => fd.revents = POLLNVAL,
        }
        ready += c_int::from(fd.revents != 0);
    }
    let timeout = if ready > 0 {
        Some(Duration::ZERO)
    } else {
        timeout
    };
    if poll_sockets(&mut sockets, timeout) < 0 {
        return fail(socket_error());
    }
    for (socket, (at, _)) in sockets.iter().zip(&kept) {
        let fd = &mut fds[*at];
        fd.revents = guest_events(socket.revents, fd.events);
        ready += c_int::from(fd.revents != 0);
    }
    ready
}

fn from_millis(millis: c_int) -> Option<Duration> {
    u64::try_from(millis).ok().map(Duration::from_millis)
}

/// # Safety
/// As in C, for this and the functions below.
pub unsafe extern "sysv64" fn poll(fds: *mut pollfd, count: nfds_t, timeout: c_int) -> c_int {
    let fds = if count == 0 {
        &mut []
    } else {
        std::slice::from_raw_parts_mut(fds, count as usize)
    };
    poll_for(fds, from_millis(timeout))
}

pub const FD_SETSIZE: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct fd_set {
    bits: [u64; FD_SETSIZE / 64],
}

pub(super) unsafe extern "sysv64" fn select(
    count: c_int,
    reads: *mut fd_set,
    writes: *mut fd_set,
    errors: *mut fd_set,
    timeout: *const timeval,
) -> c_int {
    let contains = |set: *mut fd_set, fd: usize| {
        unsafe { set.as_ref() }.is_some_and(|set| set.bits[fd / 64] >> (fd % 64) & 1 == 1)
    };
    let mut fds = Vec::new();
    for fd in 0..usize::try_from(count).unwrap_or(0).min(FD_SETSIZE) {
        let events = (if contains(reads, fd) { POLLIN } else { 0 })
            | (if contains(writes, fd) { POLLOUT } else { 0 });
        if events != 0 || contains(errors, fd) {
            fds.push(pollfd {
                fd: fd as c_int,
                events,
                revents: 0,
            });
        }
    }
    let timeout = match timeout.as_ref() {
        Some(time) if time.tv_sec < 0 || time.tv_usec < 0 => return fail(EINVAL),
        Some(time) => {
            let micros = Duration::from_micros(time.tv_usec as u64);
            Some(Duration::from_secs(time.tv_sec as u64).saturating_add(micros))
        }
        None => None,
    };
    if poll_for(&mut fds, timeout) < 0 {
        return -1;
    }
    let mut ready = 0;
    for (set, events) in [(reads, POLLIN), (writes, POLLOUT), (errors, POLLERR)] {
        let Some(set) = set.as_mut() else { continue };
        set.bits = [0; FD_SETSIZE / 64];
        for fd in fds.iter().filter(|fd| fd.revents & events != 0) {
            set.bits[fd.fd as usize / 64] |= 1 << (fd.fd % 64);
            ready += 1;
        }
    }
    ready
}

struct Interest {
    entry: Weak<Entry>,
    events: u32,
    data: u64,
    /// Events that are not reported again until Roblox used the socket.
    reported: i16,
}

pub(super) struct Epoll {
    interests: Mutex<BTreeMap<c_int, Interest>>,
    /// Ends a wait whose list is out of date.
    bell: Signal,
    waiting: AtomicUsize,
}

impl Epoll {
    fn ring(&self) {
        if self.waiting.load(Ordering::SeqCst) > 0 {
            self.bell.raise();
        }
    }

    fn rearm(&self, handle: ws::SOCKET, events: i16) {
        let mut changed = false;
        for interest in lock(&self.interests).values_mut() {
            let is_same =
                interest.entry.upgrade().and_then(|entry| waitable(&entry)) == Some(handle);
            if is_same && interest.reported & events != 0 {
                interest.reported &= !events;
                changed = true;
            }
        }
        if changed {
            self.ring();
        }
    }

    fn collect(&self, sockets: &mut Vec<ws::WSAPOLLFD>, fds: &mut Vec<c_int>) {
        let mut interests = lock(&self.interests);
        // Closing a descriptor ends its watch.
        interests.retain(|_, interest| interest.entry.strong_count() > 0);
        for (fd, interest) in &*interests {
            let wanted = interest.events as i16 & !interest.reported;
            let is_muted = interest.events & EPOLLET != 0 && interest.reported & POLLIN != 0;
            if host_events(wanted) == 0 && (is_muted || interest.events as i16 == 0) {
                continue;
            }
            if let Some(handle) = interest.entry.upgrade().and_then(|entry| waitable(&entry)) {
                sockets.push(ws::WSAPOLLFD {
                    fd: handle,
                    events: host_events(wanted),
                    revents: 0,
                });
                fds.push(*fd);
            }
        }
    }

    fn report(&self, fd: c_int, happened: i16) -> Option<EpollEvent> {
        let mut interests = lock(&self.interests);
        let interest = interests.get_mut(&fd)?;
        let wanted = interest.events as i16 & !interest.reported;
        let events = guest_events(happened, wanted);
        if events == 0 {
            return None;
        }
        if interest.events & EPOLLET != 0 {
            interest.reported |= events | if events & POLLIN != 0 { POLLRDHUP } else { 0 };
        }
        if interest.events & EPOLLONESHOT != 0 {
            interest.events = 0;
        }
        Some(EpollEvent {
            events: u32::from(events as u16),
            data: interest.data,
        })
    }

    fn wait(&self, output: &mut [EpollEvent], timeout: Option<Duration>) -> c_int {
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let mut count = 0;
        loop {
            let bell = ws::WSAPOLLFD {
                fd: self.bell.handle(),
                events: ws::POLLRDNORM,
                revents: 0,
            };
            let (mut sockets, mut fds) = (vec![bell], vec![-1]);
            self.collect(&mut sockets, &mut fds);
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if poll_sockets(&mut sockets, left) < 0 {
                break;
            }
            if sockets[0].revents != 0 {
                self.bell.lower();
            }
            for (socket, fd) in sockets.iter().zip(&fds).skip(1) {
                if socket.revents != 0 && count < output.len() {
                    if let Some(event) = self.report(*fd, socket.revents) {
                        output[count] = event;
                        count += 1;
                    }
                }
            }
            let is_over = deadline.is_some_and(|deadline| Instant::now() >= deadline);
            if count > 0 || is_over {
                break;
            }
        }
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        count as c_int
    }
}

pub(super) unsafe extern "sysv64" fn epoll_create1(_flags: c_int) -> c_int {
    start();
    let Ok(bell) = Signal::new() else {
        return fail(EMFILE);
    };
    let epoll = Epoll {
        interests: Mutex::default(),
        bell,
        waiting: AtomicUsize::new(0),
    };
    add(Kind::Epoll(Arc::new(epoll)), 0)
}
pub(super) unsafe extern "sysv64" fn epoll_create(_size: c_int) -> c_int {
    epoll_create1(0)
}

pub(super) unsafe extern "sysv64" fn epoll_ctl(
    epoll: c_int,
    command: c_int,
    fd: c_int,
    event: *const EpollEvent,
) -> c_int {
    const ADD: c_int = 1;
    const DELETE: c_int = 2;
    let (Some(epoll), Some(entry)) = (find(epoll), find(fd)) else {
        return -1;
    };
    let Kind::Epoll(epoll) = &epoll.kind else {
        return fail(EINVAL);
    };
    let mut interests = lock(&epoll.interests);
    let current = interests
        .get(&fd)
        .is_some_and(|interest| interest.entry.strong_count() > 0);
    if command == DELETE {
        if interests.remove(&fd).is_none() {
            return fail(ENOENT);
        }
    } else {
        if current == (command == ADD) {
            return fail(if current { EEXIST } else { ENOENT });
        }
        if waitable(&entry).is_none() {
            return fail(EPERM);
        }
        let event = event.read_unaligned();
        let interest = Interest {
            entry: Arc::downgrade(&entry),
            events: event.events,
            data: event.data,
            reported: 0,
        };
        interests.insert(fd, interest);
        if let (Kind::Socket(socket), true) = (&entry.kind, event.events & EPOLLET != 0) {
            let mut watchers = lock(&socket.watchers);
            if !watchers
                .iter()
                .any(|watcher| std::ptr::eq(watcher.as_ptr(), Arc::as_ptr(epoll)))
            {
                watchers.push(Arc::downgrade(epoll));
            }
            socket.is_watched.store(true, Ordering::Relaxed);
        }
    }
    drop(interests);
    epoll.ring();
    0
}

pub(super) unsafe extern "sysv64" fn epoll_wait(
    epoll: c_int,
    events: *mut EpollEvent,
    count: c_int,
    timeout: c_int,
) -> c_int {
    let Some(entry) = find(epoll) else { return -1 };
    let (Kind::Epoll(epoll), true) = (&entry.kind, count > 0) else {
        return fail(EINVAL);
    };
    let epoll = epoll.clone();
    drop(entry);
    epoll.wait(
        std::slice::from_raw_parts_mut(events, count as usize),
        from_millis(timeout),
    )
}

/// A Windows copy of an address from Roblox.
pub(super) struct Address {
    storage: ws::SOCKADDR_STORAGE,
    length: i32,
}

impl Address {
    fn empty() -> Address {
        Address {
            storage: unsafe { zeroed() },
            length: size_of::<ws::SOCKADDR_STORAGE>() as i32,
        }
    }

    unsafe fn read(address: *const c_void, length: socklen_t) -> Option<Address> {
        let mut result = Address::empty();
        if address.is_null() || !(2..=result.length as u32).contains(&length) {
            return None;
        }
        std::ptr::copy_nonoverlapping(
            address.cast::<u8>(),
            (&raw mut result.storage).cast(),
            length as usize,
        );
        if c_int::from(result.storage.ss_family) == AF_INET6 {
            result.storage.ss_family = ws::AF_INET6;
        }
        result.length = length as i32;
        Some(result)
    }

    unsafe fn write(&self, address: *mut c_void, length: *mut socklen_t) {
        let Some(length) = length.as_mut() else {
            return;
        };
        let mut storage = self.storage;
        if storage.ss_family == ws::AF_INET6 {
            storage.ss_family = AF_INET6 as u16;
        }
        if !address.is_null() {
            let copied = (*length).min(self.length as u32) as usize;
            std::ptr::copy_nonoverlapping(
                (&raw const storage).cast::<u8>(),
                address.cast(),
                copied,
            );
        }
        *length = self.length as u32;
    }

    fn pointer(&self) -> *const ws::SOCKADDR {
        (&raw const self.storage).cast()
    }
}

fn host_family(family: c_int) -> c_int {
    if family == AF_INET6 {
        ws::AF_INET6.into()
    } else {
        family
    }
}

fn guest_family(family: c_int) -> c_int {
    if family == c_int::from(ws::AF_INET6) {
        AF_INET6
    } else {
        family
    }
}

fn add_socket(handle: ws::SOCKET, flags: c_int) -> c_int {
    if handle == ws::INVALID_SOCKET {
        return fail(socket_error());
    }
    let socket = Socket::new(handle);
    socket.set_nonblocking(flags & O_NONBLOCK != 0);
    add(Kind::Socket(socket), flags & O_NONBLOCK | 2)
}

pub(super) unsafe extern "sysv64" fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int {
    start();
    if family != AF_INET && family != AF_INET6 {
        return fail(EAFNOSUPPORT);
    }
    let flags = ws::WSA_FLAG_OVERLAPPED | ws::WSA_FLAG_NO_HANDLE_INHERIT;
    let handle = ws::WSASocketW(
        host_family(family),
        kind & !SOCK_FLAGS,
        protocol,
        null(),
        0,
        flags,
    );
    if kind & !SOCK_FLAGS == SOCK_DGRAM {
        // Windows drops packets above 64 KB, which a burst from a game reaches.
        for name in [ws::SO_RCVBUF, ws::SO_SNDBUF] {
            let size = (&raw const LINUX_BUFFER).cast();
            ws::setsockopt(handle, ws::SOL_SOCKET, name, size, 4);
        }
    }
    add_socket(handle, kind & SOCK_FLAGS)
}

/// Runs `$body` with the Windows handle of a socket.
macro_rules! with_socket {
    ($fd:expr, |$entry:ident, $socket:ident| $body:expr) => {{
        let Some($entry) = find($fd) else {
            return fail(EBADF);
        };
        let Kind::Socket($socket) = &$entry.kind else {
            return fail(ENOTSOCK);
        };
        $body
    }};
}

fn check(result: i32) -> c_int {
    if result == ws::SOCKET_ERROR {
        fail(socket_error())
    } else {
        0
    }
}

pub(super) unsafe extern "sysv64" fn connect(
    fd: c_int,
    address: *const c_void,
    length: socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let Some(address) = Address::read(address, length) else {
            return fail(EINVAL);
        };
        let result = ws::connect(socket.handle, address.pointer(), address.length);
        if result == ws::SOCKET_ERROR && ws::WSAGetLastError() == ws::WSAEWOULDBLOCK {
            return fail(EINPROGRESS);
        }
        check(result)
    })
}
pub(super) unsafe extern "sysv64" fn bind(
    fd: c_int,
    address: *const c_void,
    length: socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let Some(address) = Address::read(address, length) else {
            return fail(EINVAL);
        };
        check(ws::bind(socket.handle, address.pointer(), address.length))
    })
}
pub(super) unsafe extern "sysv64" fn listen(fd: c_int, backlog: c_int) -> c_int {
    with_socket!(fd, |entry, socket| check(ws::listen(
        socket.handle,
        backlog
    )))
}
pub(super) unsafe extern "sysv64" fn accept4(
    fd: c_int,
    address: *mut c_void,
    length: *mut socklen_t,
    flags: c_int,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let mut from = Address::empty();
        let handle = ws::accept(
            socket.handle,
            (&raw mut from.storage).cast(),
            &mut from.length,
        );
        socket.rearm(POLLIN);
        let result = add_socket(handle, flags);
        if result >= 0 {
            from.write(address, length);
        }
        result
    })
}
pub(super) unsafe extern "sysv64" fn accept(
    fd: c_int,
    address: *mut c_void,
    length: *mut socklen_t,
) -> c_int {
    accept4(fd, address, length, 0)
}
pub(super) unsafe extern "sysv64" fn shutdown(fd: c_int, how: c_int) -> c_int {
    with_socket!(fd, |entry, socket| check(ws::shutdown(socket.handle, how)))
}
pub(super) unsafe extern "sysv64" fn getsockname(
    fd: c_int,
    address: *mut c_void,
    length: *mut socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let mut own = Address::empty();
        if ws::getsockname(
            socket.handle,
            (&raw mut own.storage).cast(),
            &mut own.length,
        ) != 0
        {
            // Linux answers for a socket without an address; Windows does not.
            if ws::WSAGetLastError() != ws::WSAEINVAL {
                return fail(socket_error());
            }
            own.length = size_of::<ws::SOCKADDR_IN>() as i32;
            own.storage.ss_family = ws::AF_INET;
        }
        own.write(address, length);
        0
    })
}
pub(super) unsafe extern "sysv64" fn getpeername(
    fd: c_int,
    address: *mut c_void,
    length: *mut socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let mut peer = Address::empty();
        if ws::getpeername(
            socket.handle,
            (&raw mut peer.storage).cast(),
            &mut peer.length,
        ) != 0
        {
            return fail(socket_error());
        }
        peer.write(address, length);
        0
    })
}

fn host_flags(flags: c_int) -> i32 {
    (if flags & MSG_PEEK != 0 {
        ws::MSG_PEEK
    } else {
        0
    }) | (if flags & MSG_WAITALL != 0 {
        ws::MSG_WAITALL
    } else {
        0
    }) | (flags & ws::MSG_OOB)
}

fn must_not_wait(entry: &Entry, flags: c_int) -> bool {
    flags & MSG_DONTWAIT != 0 && !entry.is_nonblocking()
}

pub(super) unsafe fn receive(
    entry: &Entry,
    buffer: &mut [u8],
    flags: c_int,
    from: Option<&mut Address>,
) -> isize {
    let part = iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    receive_parts(entry, &[part], flags, from).0
}

unsafe fn receive_parts(
    entry: &Entry,
    parts: &[iovec],
    flags: c_int,
    from: Option<&mut Address>,
) -> (isize, c_int) {
    let Kind::Socket(socket) = &entry.kind else {
        return (fail(ENOTSOCK), 0);
    };
    if must_not_wait(entry, flags) && !socket.is_ready(ws::POLLRDNORM) {
        socket.rearm(POLLIN | POLLRDNORM | POLLRDHUP);
        return (fail(EAGAIN), 0);
    }
    let buffers = host_parts(parts);
    let (mut received, mut host_flags) = (0, host_flags(flags) as u32);
    let (address, length) = from.map_or((null_mut(), null_mut()), |from| {
        ((&raw mut from.storage).cast(), &raw mut from.length)
    });
    let result = ws::WSARecvFrom(
        socket.handle,
        buffers.as_ptr(),
        buffers.len() as u32,
        &mut received,
        &mut host_flags,
        address,
        length,
        null_mut(),
        None,
    );
    let error = if result == ws::SOCKET_ERROR {
        ws::WSAGetLastError()
    } else {
        0
    };
    if flags & MSG_PEEK == 0 {
        socket.rearm(POLLIN | POLLRDNORM | POLLRDHUP);
    }
    match error {
        0 => (received as isize, 0),
        // The rest of a packet that did not fit is gone, as on Linux.
        ws::WSAEMSGSIZE => (
            parts.iter().map(|part| part.iov_len as isize).sum(),
            MSG_TRUNC,
        ),
        ws::WSAESHUTDOWN | ws::WSA_OPERATION_ABORTED => (0, 0),
        // The limit that the program set itself is no error of the connection.
        ws::WSAETIMEDOUT if socket.has_receive_limit() => (fail(EAGAIN), 0),
        error => (
            fail(error_number(&std::io::Error::from_raw_os_error(error))),
            0,
        ),
    }
}

fn host_parts(parts: &[iovec]) -> Vec<ws::WSABUF> {
    parts
        .iter()
        .map(|part| ws::WSABUF {
            len: part.iov_len.min(1 << 30) as u32,
            buf: part.iov_base.cast(),
        })
        .collect()
}

pub(super) unsafe fn send(
    entry: &Entry,
    buffer: &[u8],
    flags: c_int,
    to: Option<&Address>,
) -> isize {
    let part = iovec {
        iov_base: buffer.as_ptr().cast_mut().cast(),
        iov_len: buffer.len(),
    };
    send_parts(entry, &[part], flags, to)
}

unsafe fn send_parts(entry: &Entry, parts: &[iovec], flags: c_int, to: Option<&Address>) -> isize {
    let Kind::Socket(socket) = &entry.kind else {
        return fail(ENOTSOCK);
    };
    if must_not_wait(entry, flags) && !socket.is_ready(ws::POLLWRNORM) {
        socket.rearm(POLLOUT | POLLWRNORM);
        return fail(EAGAIN);
    }
    let buffers = host_parts(parts);
    let mut sent = 0;
    let (address, length) = to.map_or((null(), 0), |to| (to.pointer(), to.length));
    let result = ws::WSASendTo(
        socket.handle,
        buffers.as_ptr(),
        buffers.len() as u32,
        &mut sent,
        host_flags(flags) as u32,
        address,
        length,
        null_mut(),
        None,
    );
    let error = if result == ws::SOCKET_ERROR {
        ws::WSAGetLastError()
    } else {
        0
    };
    if error == ws::WSAEWOULDBLOCK || (sent as usize) < parts.iter().map(|part| part.iov_len).sum()
    {
        socket.rearm(POLLOUT | POLLWRNORM);
    }
    if error != 0 {
        return fail(error_number(&std::io::Error::from_raw_os_error(error)));
    }
    sent as isize
}

pub(super) unsafe extern "sysv64" fn recvfrom(
    fd: c_int,
    buffer: *mut c_void,
    size: usize,
    flags: c_int,
    address: *mut c_void,
    length: *mut socklen_t,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    let mut from = Address::empty();
    let part = iovec {
        iov_base: buffer,
        iov_len: size,
    };
    let wants_address = !address.is_null() && !length.is_null();
    let (received, _) = receive_parts(&entry, &[part], flags, wants_address.then_some(&mut from));
    if received >= 0 && wants_address {
        from.write(address, length);
    }
    received
}
pub(super) unsafe extern "sysv64" fn recv(
    fd: c_int,
    buffer: *mut c_void,
    size: usize,
    flags: c_int,
) -> isize {
    recvfrom(fd, buffer, size, flags, null_mut(), null_mut())
}
pub unsafe extern "sysv64" fn sendto(
    fd: c_int,
    buffer: *const c_void,
    size: usize,
    flags: c_int,
    address: *const sockaddr,
    length: socklen_t,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    let to = Address::read(address, length);
    send(
        &entry,
        std::slice::from_raw_parts(buffer.cast(), size),
        flags,
        to.as_ref(),
    )
}
pub(super) unsafe extern "sysv64" fn guest_send(
    fd: c_int,
    buffer: *const c_void,
    size: usize,
    flags: c_int,
) -> isize {
    sendto(fd, buffer, size, flags, null(), 0)
}

unsafe fn parts_of<'a>(message: &Message) -> &'a [iovec] {
    if message.part_count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(message.parts, message.part_count)
    }
}

unsafe fn receive_message(entry: &Entry, message: &mut Message, flags: c_int) -> isize {
    let mut from = Address::empty();
    let wants_address = !message.name.is_null();
    let parts = parts_of(message);
    let (received, result) = receive_parts(entry, parts, flags, wants_address.then_some(&mut from));
    if received >= 0 {
        if wants_address {
            from.write(message.name, &raw mut message.name_length);
        }
        message.control_length = 0;
        message.flags = result;
    }
    received
}
pub(super) unsafe extern "sysv64" fn recvmsg(
    fd: c_int,
    message: *mut Message,
    flags: c_int,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    receive_message(&entry, &mut *message, flags)
}

unsafe fn send_message(entry: &Entry, message: &Message, flags: c_int) -> isize {
    let to = Address::read(message.name, message.name_length);
    send_parts(entry, parts_of(message), flags, to.as_ref())
}
pub(super) unsafe extern "sysv64" fn sendmsg(
    fd: c_int,
    message: *const Message,
    flags: c_int,
) -> isize {
    let Some(entry) = find(fd) else { return -1 };
    send_message(&entry, &*message, flags)
}

unsafe fn many(
    messages: *mut ManyMessage,
    count: u32,
    mut run: impl FnMut(&mut Message, bool) -> isize,
) -> c_int {
    let mut done = 0;
    for entry in std::slice::from_raw_parts_mut(messages, count as usize) {
        let result = run(&mut entry.message, done == 0);
        if result < 0 {
            return if done > 0 { done } else { -1 };
        }
        entry.length = result as u32;
        done += 1;
    }
    done
}
pub(super) unsafe extern "sysv64" fn recvmmsg(
    fd: c_int,
    messages: *mut ManyMessage,
    count: u32,
    flags: c_int,
    _timeout: *const timespec,
) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    many(messages, count, |message, is_first| {
        let wait = is_first || flags & MSG_WAITFORONE == 0;
        let flags = flags & !MSG_WAITFORONE | if wait { 0 } else { MSG_DONTWAIT };
        receive_message(&entry, message, flags)
    })
}
pub(super) unsafe extern "sysv64" fn sendmmsg(
    fd: c_int,
    messages: *mut ManyMessage,
    count: u32,
    flags: c_int,
) -> c_int {
    let Some(entry) = find(fd) else { return -1 };
    many(messages, count, |message, _| {
        send_message(&entry, message, flags)
    })
}

pub const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const SO_ERROR: c_int = 4;
const SO_LINGER: c_int = 13;
const SO_REUSEPORT: c_int = 15;
const SO_RCVTIMEO: c_int = 20;
const SO_SNDTIMEO: c_int = 21;

/// Windows' level and name of a socket option.
fn host_option(level: c_int, name: c_int) -> Option<(i32, i32)> {
    let socket = |name| Some((ws::SOL_SOCKET, name));
    let tcp = |name| Some((ws::IPPROTO_TCP, name));
    let ip = |name| Some((ws::IPPROTO_IP, name));
    let ipv6 = |name| Some((ws::IPPROTO_IPV6, name));
    match (level, name) {
        (SOL_SOCKET, 3) => socket(ws::SO_TYPE),
        (SOL_SOCKET, SO_ERROR) => socket(ws::SO_ERROR),
        (SOL_SOCKET, 5) => socket(ws::SO_DONTROUTE),
        (SOL_SOCKET, 6) => socket(ws::SO_BROADCAST),
        (SOL_SOCKET, 7) => socket(ws::SO_SNDBUF),
        (SOL_SOCKET, 8) => socket(ws::SO_RCVBUF),
        (SOL_SOCKET, 9) => socket(ws::SO_KEEPALIVE),
        (SOL_SOCKET, 10) => socket(ws::SO_OOBINLINE),
        (SOL_SOCKET, SO_LINGER) => socket(ws::SO_LINGER),
        (SOL_SOCKET, SO_RCVTIMEO) => socket(ws::SO_RCVTIMEO),
        (SOL_SOCKET, SO_SNDTIMEO) => socket(ws::SO_SNDTIMEO),
        (SOL_SOCKET, 30) => socket(ws::SO_ACCEPTCONN),
        (6, 1) => tcp(ws::TCP_NODELAY),
        (6, 4) => tcp(ws::TCP_KEEPIDLE),
        (6, 5) => tcp(ws::TCP_KEEPINTVL),
        (6, 6) => tcp(ws::TCP_KEEPCNT),
        (0, 1) => ip(ws::IP_TOS),
        (0, 2) => ip(ws::IP_TTL),
        (0, 10) => ip(ws::IP_DONTFRAGMENT),
        (0, 32) => ip(ws::IP_MULTICAST_IF),
        (0, 33) => ip(ws::IP_MULTICAST_TTL),
        (0, 34) => ip(ws::IP_MULTICAST_LOOP),
        (0, 35) => ip(ws::IP_ADD_MEMBERSHIP),
        (0, 36) => ip(ws::IP_DROP_MEMBERSHIP),
        (41, 16) => ipv6(ws::IPV6_UNICAST_HOPS),
        (41, 17) => ipv6(ws::IPV6_MULTICAST_IF),
        (41, 18) => ipv6(ws::IPV6_MULTICAST_HOPS),
        (41, 19) => ipv6(ws::IPV6_MULTICAST_LOOP),
        (41, 20) => ipv6(ws::IPV6_ADD_MEMBERSHIP),
        (41, 21) => ipv6(ws::IPV6_DROP_MEMBERSHIP),
        (41, 23) => ipv6(ws::IPV6_DONTFRAG),
        (41, 26) => ipv6(ws::IPV6_V6ONLY),
        (41, 67) => ipv6(ws::IPV6_TCLASS),
        _ => None,
    }
}

pub(super) unsafe extern "sysv64" fn setsockopt(
    fd: c_int,
    level: c_int,
    name: c_int,
    value: *const c_void,
    length: socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        // On Windows this lets another program take the address over. What it
        // does on Linux is Windows' normal behavior.
        if level == SOL_SOCKET && matches!(name, SO_REUSEADDR | SO_REUSEPORT) {
            return 0;
        }
        let Some((host_level, host_name)) = host_option(level, name) else {
            return fail(ENOPROTOOPT);
        };
        if value.is_null() {
            return fail(EFAULT);
        }
        let set = |value: *const u8, length: usize| {
            check(ws::setsockopt(
                socket.handle,
                host_level,
                host_name,
                value,
                length as i32,
            ))
        };
        match (level, name) {
            (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => {
                let time = value.cast::<timeval>().read_unaligned();
                let millis = time.tv_sec * 1000 + (time.tv_usec + 999) / 1000;
                let millis = u32::try_from(millis).unwrap_or(u32::MAX);
                set((&raw const millis).cast(), 4)
            }
            (SOL_SOCKET, SO_LINGER) => {
                let [enabled, seconds] = value.cast::<[i32; 2]>().read_unaligned();
                let linger = ws::LINGER {
                    l_onoff: enabled as u16,
                    l_linger: seconds as u16,
                };
                set((&raw const linger).cast(), size_of::<ws::LINGER>())
            }
            // Linux has several ways to look for the path's packet size. The
            // ones above 1 never split a packet.
            (0, 10) | (41, 23) => {
                let value = u32::from(value.cast::<i32>().read_unaligned() >= 2);
                set((&raw const value).cast(), 4)
            }
            _ => set(value.cast(), length as usize),
        }
    })
}

/// # Safety
/// As in C.
pub unsafe extern "sysv64" fn getsockopt(
    fd: c_int,
    level: c_int,
    name: c_int,
    value: *mut c_void,
    length: *mut socklen_t,
) -> c_int {
    with_socket!(fd, |entry, socket| {
        let Some((host_level, host_name)) = host_option(level, name) else {
            return fail(ENOPROTOOPT);
        };
        let mut buffer = [0_u32; 32];
        let mut size = 128;
        let result = ws::getsockopt(
            socket.handle,
            host_level,
            host_name,
            buffer.as_mut_ptr().cast::<u8>(),
            &mut size,
        );
        if result != 0 {
            return fail(socket_error());
        }
        let answer = |bytes: &[u8]| {
            let copied = bytes.len().min(*length as usize);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), value.cast(), copied);
            *length = copied as socklen_t;
        };
        match (level, name) {
            (SOL_SOCKET, SO_ERROR) => {
                let error = match buffer[0] as i32 {
                    0 => 0,
                    error => error_number(&std::io::Error::from_raw_os_error(error)),
                };
                answer(&error.to_ne_bytes());
            }
            (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => {
                let millis = i64::from(buffer[0]);
                let time = timeval {
                    tv_sec: millis / 1000,
                    tv_usec: millis % 1000 * 1000,
                };
                answer(std::slice::from_raw_parts(
                    (&raw const time).cast(),
                    size_of::<timeval>(),
                ));
            }
            (SOL_SOCKET, SO_LINGER) => {
                let both = [buffer[0] & 0xffff, buffer[0] >> 16];
                answer(std::slice::from_raw_parts(both.as_ptr().cast(), 8));
            }
            _ => answer(std::slice::from_raw_parts(
                buffer.as_ptr().cast(),
                size.max(4) as usize,
            )),
        }
        0
    })
}

pub(super) unsafe extern "sysv64" fn ioctl(
    fd: c_int,
    request: c_ulong,
    argument: *mut c_int,
) -> c_int {
    const AVAILABLE: u32 = 0x541b;
    const NONBLOCKING: u32 = 0x5421;
    let Some(entry) = find(fd) else { return -1 };
    match (request as u32, &entry.kind) {
        (AVAILABLE, Kind::Socket(socket)) => {
            let mut size = 0_u32;
            let result = ws::ioctlsocket(socket.handle, ws::FIONREAD, &mut size);
            *argument = size as c_int;
            check(result)
        }
        (NONBLOCKING, _) => {
            let flags = files::fcntl(fd, 3, 0);
            let wanted = if *argument != 0 {
                flags | O_NONBLOCK
            } else {
                flags & !O_NONBLOCK
            };
            files::fcntl(fd, 4, wanted as usize)
        }
        _ => fail(ENOTTY),
    }
}

/// Two connected loopback sockets.
unsafe fn connected_pair() -> std::io::Result<[ws::SOCKET; 2]> {
    use std::net::{TcpListener, TcpStream};
    use std::os::windows::io::IntoRawSocket;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let first = TcpStream::connect(listener.local_addr()?)?;
    let second = loop {
        // Another program could connect in between.
        let (stream, address) = listener.accept()?;
        if address == first.local_addr()? {
            break stream;
        }
    };
    first.set_nodelay(true)?;
    second.set_nodelay(true)?;
    Ok([
        first.into_raw_socket() as ws::SOCKET,
        second.into_raw_socket() as ws::SOCKET,
    ])
}

unsafe fn give_pair(output: *mut [c_int; 2], flags: c_int) -> c_int {
    start();
    match connected_pair() {
        Ok(pair) => {
            *output = pair.map(|handle| add_socket(handle, flags));
            0
        }
        Err(error) => fail(error_number(&error)),
    }
}
/// Datagram pairs keep no packet borders; Roblox only uses streams.
pub(super) unsafe extern "sysv64" fn socketpair(
    family: c_int,
    kind: c_int,
    _protocol: c_int,
    output: *mut [c_int; 2],
) -> c_int {
    if family != AF_UNIX {
        return fail(EOPNOTSUPP);
    }
    if kind & !SOCK_FLAGS != SOCK_STREAM {
        return fail(EPROTONOSUPPORT);
    }
    give_pair(output, kind)
}
pub unsafe extern "sysv64" fn pipe(output: *mut c_int) -> c_int {
    give_pair(output.cast(), 0)
}
pub(super) unsafe extern "sysv64" fn pipe2(output: *mut c_int, flags: c_int) -> c_int {
    give_pair(output.cast(), flags)
}

fn lookup_error(error: i32) -> c_int {
    match error {
        0 => 0,
        ws::WSATRY_AGAIN => EAI_AGAIN,
        ws::WSAEINVAL => EAI_BADFLAGS,
        ws::WSANO_RECOVERY => EAI_FAIL,
        ws::WSAEAFNOSUPPORT => EAI_FAMILY,
        ws::WSA_NOT_ENOUGH_MEMORY => EAI_MEMORY,
        ws::WSANO_DATA => EAI_NODATA,
        ws::WSAHOST_NOT_FOUND => EAI_NONAME,
        ws::WSATYPE_NOT_FOUND => EAI_SERVICE,
        ws::WSAESOCKTNOSUPPORT => EAI_SOCKTYPE,
        _ => EAI_FAIL,
    }
}

const LOOKUP_FLAGS: [(c_int, u32); 5] = [
    (AI_PASSIVE, ws::AI_PASSIVE),
    (AI_CANONNAME, ws::AI_CANONNAME),
    (AI_NUMERICHOST, ws::AI_NUMERICHOST),
    (AI_NUMERICSERV, ws::AI_NUMERICSERV),
    (AI_ADDRCONFIG, ws::AI_ADDRCONFIG),
];

pub unsafe fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const addrinfo,
    result: *mut *mut addrinfo,
) -> c_int {
    start();
    let mut host_hints: ws::ADDRINFOA = zeroed();
    if let Some(hints) = hints.as_ref() {
        for (flag, host) in LOOKUP_FLAGS {
            host_hints.ai_flags |= if hints.ai_flags & flag != 0 {
                host as i32
            } else {
                0
            };
        }
        host_hints.ai_family = host_family(hints.ai_family);
        host_hints.ai_socktype = hints.ai_socktype;
        host_hints.ai_protocol = hints.ai_protocol;
    }
    let mut found = null_mut();
    let error = ws::getaddrinfo(node.cast(), service.cast(), &host_hints, &mut found);
    if error != 0 {
        return lookup_error(error);
    }
    let mut list: *mut addrinfo = null_mut();
    let mut end: *mut *mut addrinfo = &mut list;
    let mut entry = found;
    while let Some(host) = entry.as_ref() {
        let mut storage = Box::new([0_u64; 16]);
        let length = host.ai_addrlen.min(128);
        std::ptr::copy_nonoverlapping(
            host.ai_addr.cast::<u8>(),
            storage.as_mut_ptr().cast(),
            length,
        );
        *storage.as_mut_ptr().cast::<u16>() = guest_family(host.ai_family) as u16;
        let name = host.ai_canonname;
        let name = if name.is_null() {
            null_mut()
        } else {
            std::ffi::CStr::from_ptr(name.cast()).to_owned().into_raw()
        };
        *end = Box::into_raw(Box::new(addrinfo {
            ai_flags: 0,
            ai_family: guest_family(host.ai_family),
            ai_socktype: host.ai_socktype,
            ai_protocol: host.ai_protocol,
            ai_addrlen: length as socklen_t,
            ai_addr: Box::into_raw(storage).cast(),
            ai_canonname: name,
            ai_next: null_mut(),
        }));
        end = &mut (**end).ai_next;
        entry = host.ai_next;
    }
    ws::freeaddrinfo(found);
    *result = list;
    0
}

pub unsafe fn freeaddrinfo(mut list: *mut addrinfo) {
    while !list.is_null() {
        let entry = Box::from_raw(list);
        drop(Box::from_raw(entry.ai_addr.cast::<[u64; 16]>()));
        if !entry.ai_canonname.is_null() {
            drop(std::ffi::CString::from_raw(entry.ai_canonname));
        }
        list = entry.ai_next;
    }
}

pub unsafe fn getnameinfo(
    address: *const sockaddr,
    length: socklen_t,
    host: *mut c_char,
    host_length: socklen_t,
    service: *mut c_char,
    service_length: socklen_t,
    flags: c_int,
) -> c_int {
    start();
    let Some(address) = Address::read(address, length) else {
        return EAI_FAMILY;
    };
    let mut host_flags = 0;
    for (flag, value) in [
        (NI_NUMERICHOST, ws::NI_NUMERICHOST),
        (NI_NUMERICSERV, ws::NI_NUMERICSERV),
        (NI_NOFQDN, ws::NI_NOFQDN),
        (NI_NAMEREQD, ws::NI_NAMEREQD),
        (NI_DGRAM, ws::NI_DGRAM),
    ] {
        host_flags |= if flags & flag != 0 { value as i32 } else { 0 };
    }
    lookup_error(ws::getnameinfo(
        address.pointer(),
        address.length,
        host.cast(),
        host_length,
        service.cast(),
        service_length,
        host_flags,
    ))
}

/// `struct hostent`, with room for what it points to.
#[repr(C)]
struct HostEntry {
    name: *const c_char,
    aliases: *const *const c_char,
    family: c_int,
    length: c_int,
    addresses: *const *const u8,
    lists: [*const u8; 3],
    text: std::ffi::CString,
    address: [u8; 4],
}

pub(super) unsafe extern "sysv64" fn gethostbyname(name: *const c_char) -> *const c_void {
    thread_local!(static LAST: std::cell::RefCell<Option<Box<HostEntry>>> = const {
        std::cell::RefCell::new(None)
    });
    let mut hints: addrinfo = zeroed();
    (hints.ai_family, hints.ai_socktype) = (AF_INET, SOCK_STREAM);
    let mut found = null_mut();
    if getaddrinfo(name, null(), &hints, &mut found) != 0 || found.is_null() {
        return null();
    }
    let address = (*found)
        .ai_addr
        .byte_add(4)
        .cast::<[u8; 4]>()
        .read_unaligned();
    freeaddrinfo(found);
    let text = std::ffi::CStr::from_ptr(name.cast()).to_owned();
    let mut entry = Box::new(HostEntry {
        name: null(),
        aliases: null(),
        family: AF_INET,
        length: 4,
        addresses: null(),
        lists: [null(); 3],
        text,
        address,
    });
    entry.name = entry.text.as_ptr().cast();
    entry.lists[1] = entry.address.as_ptr();
    entry.aliases = entry.lists.as_ptr().cast();
    entry.addresses = entry.lists.as_ptr().add(1);
    let raw = Box::into_raw(entry);
    // During thread teardown the thread-local is already gone; leak the entry to
    // keep the returned pointer valid instead of panicking across the C ABI.
    let _ = LAST.try_with(|last| *last.borrow_mut() = Some(Box::from_raw(raw)));
    raw as *const c_void
}

pub(super) unsafe extern "sysv64" fn gethostname(buffer: *mut c_char, size: usize) -> c_int {
    start();
    check(ws::gethostname(buffer.cast(), size as i32))
}
pub(super) unsafe extern "sysv64" fn inet_pton(
    family: c_int,
    text: *const c_char,
    output: *mut u8,
) -> c_int {
    let text = std::str::from_utf8(bytes(text)).unwrap_or("");
    let octets = match family {
        AF_INET => text
            .parse::<std::net::Ipv4Addr>()
            .map(|address| address.octets().to_vec()),
        AF_INET6 => text
            .parse::<std::net::Ipv6Addr>()
            .map(|address| address.octets().to_vec()),
        _ => return fail(EAFNOSUPPORT),
    };
    let Ok(octets) = octets else { return 0 };
    std::ptr::copy_nonoverlapping(octets.as_ptr(), output, octets.len());
    1
}
pub(super) unsafe extern "sysv64" fn inet_ntop(
    family: c_int,
    address: *const u8,
    output: *mut c_char,
    size: socklen_t,
) -> *const c_char {
    let text = match family {
        AF_INET => std::net::Ipv4Addr::from(address.cast::<[u8; 4]>().read_unaligned()).to_string(),
        AF_INET6 => {
            std::net::Ipv6Addr::from(address.cast::<[u8; 16]>().read_unaligned()).to_string()
        }
        _ => {
            let _: i32 = fail(EAFNOSUPPORT);
            return null();
        }
    };
    if text.len() >= size as usize {
        let _: i32 = fail(ENOSPC);
        return null();
    }
    std::ptr::copy_nonoverlapping(text.as_ptr().cast(), output, text.len());
    *output.add(text.len()) = 0;
    output
}
/// Windows numbers its networks without names that a Linux program knows.
pub(super) unsafe extern "sysv64" fn if_nametoindex(name: *const c_char) -> u32 {
    std::str::from_utf8(bytes(name))
        .ok()
        .and_then(|name| name.strip_prefix("if")?.parse().ok())
        .unwrap_or(0)
}
pub(super) unsafe extern "sysv64" fn if_indextoname(index: u32, name: *mut c_char) -> *mut c_char {
    let text = format!("if{index}\0");
    std::ptr::copy_nonoverlapping(text.as_ptr().cast(), name, text.len());
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::winlibc::files::{close, read, write};

    unsafe fn wait_for(epoll: c_int, timeout: c_int) -> Vec<(u32, u64)> {
        let mut events = [EpollEvent { events: 0, data: 0 }; 4];
        let count = epoll_wait(epoll, events.as_mut_ptr(), 4, timeout);
        events[..count as usize]
            .iter()
            .map(|event| (event.events, event.data))
            .collect()
    }

    #[test]
    fn epoll_reports_events_timers_and_edges() {
        unsafe {
            let epoll = epoll_create1(0);
            let watch = |fd, events: i16, extra: u32, data| {
                let event = EpollEvent {
                    events: events as u32 | extra,
                    data,
                };
                assert_eq!(epoll_ctl(epoll, 1, fd, &event), 0);
            };
            let event = guest_eventfd(0, O_NONBLOCK);
            watch(event, POLLIN, 0, 7);
            assert!(wait_for(epoll, 0).is_empty());
            let one = 1_u64;
            write(event, (&raw const one).cast(), 8);
            write(event, (&raw const one).cast(), 8);
            assert_eq!(wait_for(epoll, 1000), [(1, 7)]);
            let mut count = 0_u64;
            assert_eq!(read(event, (&raw mut count).cast(), 8), 8);
            assert_eq!(count, 2);
            assert_eq!(read(event, (&raw mut count).cast(), 8), -1);
            assert!(wait_for(epoll, 0).is_empty());

            let timer = timerfd_create(CLOCK_MONOTONIC, O_NONBLOCK);
            watch(timer, POLLIN, 0, 8);
            let soon = timespec {
                tv_sec: 0,
                tv_nsec: 5_000_000,
            };
            let never = timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            assert_eq!(timerfd_settime(timer, 0, &[never, soon], null_mut()), 0);
            assert_eq!(wait_for(epoll, 2000), [(1, 8)]);
            assert_eq!(read(timer, (&raw mut count).cast(), 8), 8);

            let mut pair = [0; 2];
            assert_eq!(
                socketpair(AF_UNIX, SOCK_STREAM | O_NONBLOCK, 0, &mut pair),
                0
            );
            watch(pair[0], POLLIN, EPOLLET, 9);
            write(pair[1], b"ab".as_ptr().cast(), 2);
            assert_eq!(wait_for(epoll, 1000), [(1, 9)]);
            assert!(wait_for(epoll, 0).is_empty());
            let mut byte = [0_u8; 8];
            assert_eq!(read(pair[0], byte.as_mut_ptr().cast(), 8), 2);
            assert_eq!(read(pair[0], byte.as_mut_ptr().cast(), 8), -1);
            assert_eq!(*__errno_location(), EAGAIN);
            // The next data wakes a wait that began without it.
            std::thread::scope(|scope| {
                let waiter = scope.spawn(|| wait_for(epoll, 5000));
                std::thread::sleep(Duration::from_millis(20));
                write(pair[1], b"c".as_ptr().cast(), 1);
                assert_eq!(waiter.join().unwrap(), [(1, 9)]);
            });
            for fd in [event, timer, pair[0], pair[1], epoll] {
                assert_eq!(close(fd), 0);
            }
        }
    }

    /// The way curl opens a connection.
    #[test]
    fn a_connection_can_be_awaited() {
        unsafe {
            let listener = socket(AF_INET, SOCK_STREAM, 0);
            let mut address = [0_u8; 16];
            address[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
            address[4..8].copy_from_slice(&[127, 0, 0, 1]);
            assert_eq!(bind(listener, address.as_ptr().cast(), 16), 0);
            let mut length = 16;
            getsockname(listener, address.as_mut_ptr().cast(), &mut length);
            for is_listening in [false, true] {
                if is_listening {
                    assert_eq!(listen(listener, 5), 0);
                }
                let client = socket(AF_INET, SOCK_STREAM | O_NONBLOCK, 6);
                assert_eq!(connect(client, address.as_ptr().cast(), 16), -1);
                assert_eq!(*__errno_location(), EINPROGRESS);
                let mut fd = pollfd {
                    fd: client,
                    events: POLLOUT,
                    revents: 0,
                };
                assert_eq!(poll(&mut fd, 1, 5000), 1);
                assert_eq!(fd.revents & (POLLOUT | POLLERR) == POLLOUT, is_listening);
                let (mut error, mut size) = (0_i32, 4);
                let pointer = (&raw mut error).cast();
                assert_eq!(
                    getsockopt(client, SOL_SOCKET, SO_ERROR, pointer, &mut size),
                    0
                );
                assert_eq!(error, if is_listening { 0 } else { ECONNREFUSED });
                let mut peer = [0_u8; 16];
                assert_eq!(
                    getpeername(client, peer.as_mut_ptr().cast(), &mut length),
                    if is_listening { 0 } else { -1 }
                );
                close(client);
            }
            close(listener);
        }
    }

    #[test]
    fn packets_carry_addresses_and_cut_like_linux() {
        unsafe {
            let mut address = [0_u8; 28];
            address[..2].copy_from_slice(&(AF_INET6 as u16).to_ne_bytes());
            address[23] = 1;
            let probe = socket(AF_INET6, 2, 0);
            if bind(probe, address.as_ptr().cast(), 28) != 0 {
                // This computer has no IPv6.
                address = [0; 28];
                address[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
                address[4..8].copy_from_slice(&[127, 0, 0, 1]);
            }
            close(probe);
            let family = address[0];
            let (a, b) = (socket(family.into(), 2, 0), socket(family.into(), 2, 0));
            assert_eq!(bind(a, address.as_ptr().cast(), 28), 0);
            assert_eq!(bind(b, address.as_ptr().cast(), 28), 0);
            let mut length = 28;
            assert_eq!(getsockname(a, address.as_mut_ptr().cast(), &mut length), 0);
            assert_eq!(address[0], family);
            assert_eq!(
                sendto(
                    b,
                    b"packet".as_ptr().cast(),
                    6,
                    0,
                    address.as_ptr().cast(),
                    28
                ),
                6
            );
            let mut buffer = [0_u8; 4];
            let mut from = [0_u8; 28];
            let mut part = iovec {
                iov_base: buffer.as_mut_ptr().cast(),
                iov_len: 4,
            };
            let mut message = Message {
                name: from.as_mut_ptr().cast(),
                name_length: 28,
                parts: &mut part,
                part_count: 1,
                control: null_mut(),
                control_length: 0,
                flags: 0,
            };
            assert_eq!(recvmsg(a, &mut message, 0), 4);
            assert_eq!(
                (message.flags, &from[..2], &from[4..24]),
                (MSG_TRUNC, &address[..2], &address[4..24])
            );
            assert_eq!(recv(a, buffer.as_mut_ptr().cast(), 4, MSG_DONTWAIT), -1);
            assert_eq!(*__errno_location(), EAGAIN);
            close(a);
            close(b);
        }
    }
}
