// SPDX-License-Identifier: Apache-2.0

//! Clocks, calendars and time zones.

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::{FILETIME, HANDLE, SYSTEMTIME};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes,
};
use windows_sys::Win32::System::Time::{
    GetTimeZoneInformation, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
    TIME_ZONE_INFORMATION,
};

use super::*;

pub const CLOCK_REALTIME: clockid_t = 0;
pub const CLOCK_MONOTONIC: clockid_t = 1;
pub const CLOCK_PROCESS_CPUTIME_ID: clockid_t = 2;
pub const CLOCK_THREAD_CPUTIME_ID: clockid_t = 3;
const CLOCK_REALTIME_COARSE: clockid_t = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct tm {
    pub tm_sec: c_int,
    pub tm_min: c_int,
    pub tm_hour: c_int,
    pub tm_mday: c_int,
    pub tm_mon: c_int,
    pub tm_year: c_int,
    pub tm_wday: c_int,
    pub tm_yday: c_int,
    pub tm_isdst: c_int,
    pub tm_gmtoff: c_long,
    pub tm_zone: *const c_char,
}

const DAY: i64 = 86_400;
/// Seconds between 1601, where Windows starts counting, and 1970.
const WINDOWS_EPOCH: i64 = 11_644_473_600;

fn ticks(time: FILETIME) -> i64 {
    (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime)
}

/// Processor time of one thread, or of all.
pub(super) fn cpu_nanos(thread: Option<HANDLE>) -> i64 {
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    unsafe {
        if let Some(thread) = thread {
            GetThreadTimes(thread, created, exited, kernel, user);
        } else {
            GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user);
        }
    }
    (ticks(times[2]) + ticks(times[3])) * 100
}

/// The clock's time in nanoseconds.
pub fn now_nanos(clock: clockid_t) -> i64 {
    match clock {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => {
            let mut time = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            unsafe { GetSystemTimePreciseAsFileTime(&mut time) };
            (ticks(time) - WINDOWS_EPOCH * 10_000_000) * 100
        }
        CLOCK_PROCESS_CPUTIME_ID => cpu_nanos(None),
        CLOCK_THREAD_CPUTIME_ID => cpu_nanos(Some(unsafe { GetCurrentThread() })),
        _ => {
            static FREQUENCY: OnceLock<i64> = OnceLock::new();
            let frequency = *FREQUENCY.get_or_init(|| {
                let mut frequency = 0;
                unsafe { QueryPerformanceFrequency(&mut frequency) };
                frequency.max(1)
            });
            let mut counter = 0;
            unsafe { QueryPerformanceCounter(&mut counter) };
            // What Windows 10 and later have. Roblox asks two million times a
            // second, and older processors divide slowly.
            if frequency == 10_000_000 {
                return counter * 100;
            }
            let (seconds, rest) = (counter / frequency, counter % frequency);
            seconds * 1_000_000_000 + rest * 1_000_000_000 / frequency
        }
    }
}

/// # Safety
/// `time` is null or writable.
pub unsafe extern "sysv64" fn clock_gettime(clock: clockid_t, time: *mut timespec) -> c_int {
    let Some(time) = time.as_mut() else {
        return fail(EFAULT);
    };
    let nanos = now_nanos(clock);
    time.tv_sec = nanos.div_euclid(1_000_000_000);
    time.tv_nsec = nanos.rem_euclid(1_000_000_000);
    0
}

pub(super) unsafe extern "sysv64" fn gettimeofday(time: *mut timeval, _zone: *mut c_void) -> c_int {
    if let Some(time) = time.as_mut() {
        let micros = now_nanos(CLOCK_REALTIME) / 1000;
        time.tv_sec = micros / 1_000_000;
        time.tv_usec = micros % 1_000_000;
    }
    0
}

pub(super) unsafe extern "sysv64" fn time(result: *mut time_t) -> time_t {
    let seconds = now_nanos(CLOCK_REALTIME) / 1_000_000_000;
    if let Some(result) = result.as_mut() {
        *result = seconds;
    }
    seconds
}

pub(super) extern "sysv64" fn clock() -> c_long {
    now_nanos(CLOCK_PROCESS_CPUTIME_ID) / 1000
}

pub(super) extern "sysv64" fn difftime(end: time_t, start: time_t) -> f64 {
    (end - start) as f64
}

/// # Safety
/// `time` is null or readable.
pub unsafe extern "sysv64" fn nanosleep(time: *const timespec, remaining: *mut timespec) -> c_int {
    let Some(time) = time.as_ref() else {
        return fail(EFAULT);
    };
    if time.tv_sec < 0 || !(0..1_000_000_000).contains(&time.tv_nsec) {
        return fail(EINVAL);
    }
    std::thread::sleep(Duration::new(time.tv_sec as u64, time.tv_nsec as u32));
    if let Some(remaining) = remaining.as_mut() {
        *remaining = timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
    }
    0
}

/// Year, month from 1 and day of the month, by Howard Hinnant's algorithm.
fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

pub(super) fn broken_down(seconds: i64) -> tm {
    let (days, rest) = (seconds.div_euclid(DAY), seconds.rem_euclid(DAY));
    let (year, month, day) = civil(days);
    tm {
        tm_sec: (rest % 60) as c_int,
        tm_min: (rest / 60 % 60) as c_int,
        tm_hour: (rest / 3600) as c_int,
        tm_mday: day as c_int,
        tm_mon: month as c_int - 1,
        tm_year: (year - 1900) as c_int,
        tm_wday: (days + 4).rem_euclid(7) as c_int,
        tm_yday: (days - days_from_civil(year, 1, 1)) as c_int,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: c"UTC".as_ptr(),
    }
}

fn unix_seconds(time: &tm) -> i64 {
    let months = i64::from(time.tm_year) * 12 + i64::from(time.tm_mon);
    let year = 1900 + months.div_euclid(12);
    days_from_civil(year, months.rem_euclid(12) + 1, 1) * DAY
        + (i64::from(time.tm_mday) - 1) * DAY
        + i64::from(time.tm_hour) * 3600
        + i64::from(time.tm_min) * 60
        + i64::from(time.tm_sec)
}

fn system_time(seconds: i64) -> SYSTEMTIME {
    let time = broken_down(seconds);
    SYSTEMTIME {
        wYear: (time.tm_year + 1900) as u16,
        wMonth: time.tm_mon as u16 + 1,
        wDayOfWeek: time.tm_wday as u16,
        wDay: time.tm_mday as u16,
        wHour: time.tm_hour as u16,
        wMinute: time.tm_min as u16,
        wSecond: time.tm_sec as u16,
        wMilliseconds: 0,
    }
}

fn from_system_time(time: &SYSTEMTIME) -> i64 {
    days_from_civil(time.wYear.into(), time.wMonth.into(), time.wDay.into()) * DAY
        + i64::from(time.wHour) * 3600
        + i64::from(time.wMinute) * 60
        + i64::from(time.wSecond)
}

/// Standard and daylight names, and seconds west of UTC without daylight time.
struct Zone {
    names: [std::ffi::CString; 2],
    west: i64,
}

fn zone() -> &'static Zone {
    static ZONE: OnceLock<Zone> = OnceLock::new();
    ZONE.get_or_init(|| {
        let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        unsafe { GetTimeZoneInformation(&mut info) };
        // Windows has long names; an abbreviation is what C programs expect.
        let short = |name: &[u16]| {
            let name = String::from_utf16_lossy(name);
            let name = name.trim_end_matches('\0');
            let short: String = if name.contains(' ') {
                name.split_whitespace()
                    .filter_map(|word| word.chars().next())
                    .collect()
            } else {
                name.to_string()
            };
            std::ffi::CString::new(short).unwrap_or_default()
        };
        Zone {
            names: [short(&info.StandardName), short(&info.DaylightName)],
            west: i64::from(info.Bias + info.StandardBias) * 60,
        }
    })
}

pub(super) unsafe extern "sysv64" fn gmtime_r(time: *const time_t, result: *mut tm) -> *mut tm {
    *result = broken_down(*time);
    result
}

pub(super) unsafe extern "sysv64" fn localtime_r(time: *const time_t, result: *mut tm) -> *mut tm {
    let mut local: SYSTEMTIME = std::mem::zeroed();
    let utc = system_time(*time);
    if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
        return gmtime_r(time, result);
    }
    let offset = from_system_time(&local) - *time;
    let zone = zone();
    let is_daylight = offset != -zone.west;
    let mut time = broken_down(*time + offset);
    time.tm_isdst = c_int::from(is_daylight);
    time.tm_gmtoff = offset;
    time.tm_zone = zone.names[usize::from(is_daylight)].as_ptr();
    *result = time;
    result
}

thread_local!(static RESULT: std::cell::UnsafeCell<tm> =
    std::cell::UnsafeCell::new(broken_down(0)));

pub(super) unsafe extern "sysv64" fn gmtime(time: *const time_t) -> *mut tm {
    RESULT.with(|result| gmtime_r(time, result.get()))
}

pub(super) unsafe extern "sysv64" fn localtime(time: *const time_t) -> *mut tm {
    RESULT.with(|result| localtime_r(time, result.get()))
}

pub(super) unsafe extern "sysv64" fn mktime(time: *mut tm) -> time_t {
    let local = system_time(unix_seconds(&*time));
    let mut utc: SYSTEMTIME = std::mem::zeroed();
    if TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) == 0 {
        return fail(EOVERFLOW);
    }
    let seconds = from_system_time(&utc);
    localtime_r(&seconds, time);
    seconds
}

pub(super) struct ZoneVariables {
    pub names: [*const c_char; 2],
    pub west: c_long,
    pub daylight: c_int,
}
unsafe impl Send for ZoneVariables {}
unsafe impl Sync for ZoneVariables {}

/// `tzname`, `timezone` and `daylight`.
pub(super) fn zone_variables() -> &'static ZoneVariables {
    static VARIABLES: OnceLock<ZoneVariables> = OnceLock::new();
    VARIABLES.get_or_init(|| {
        let zone = zone();
        ZoneVariables {
            names: [zone.names[0].as_ptr(), zone.names[1].as_ptr()],
            west: zone.west,
            daylight: c_int::from(zone.names[0] != zone.names[1]),
        }
    })
}

pub(super) extern "sysv64" fn tzset() {}

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Year and number of the ISO 8601 week.
fn iso_week(time: &tm) -> (i64, i64) {
    let mut year = i64::from(time.tm_year) + 1900;
    let weekday = i64::from(time.tm_wday + 6) % 7;
    let mut week = (i64::from(time.tm_yday) - weekday + 10) / 7;
    let weeks_in = |year: i64| {
        let first = (days_from_civil(year, 1, 1) + 3).rem_euclid(7);
        let is_leap = days_from_civil(year + 1, 1, 1) - days_from_civil(year, 1, 1) == 366;
        if first == 3 || (is_leap && first == 2) {
            53
        } else {
            52
        }
    };
    if week < 1 {
        year -= 1;
        week = weeks_in(year);
    } else if week > weeks_in(year) {
        year += 1;
        week = 1;
    }
    (year, week)
}

unsafe fn describe(format: &[u8], time: &tm) -> Vec<u8> {
    let mut output = Vec::new();
    let mut format = format.iter().copied();
    let name =
        |names: &[&'static str], index: c_int| names.get(index as usize).map_or("?", |name| *name);
    let short = |name: &'static str| name.get(..3).unwrap_or(name).to_string();
    let year = i64::from(time.tm_year) + 1900;
    let hour = if time.tm_hour % 12 == 0 {
        12
    } else {
        time.tm_hour % 12
    };
    while let Some(byte) = format.next() {
        if byte != b'%' {
            output.push(byte);
            continue;
        }
        let mut kind = format.next();
        while let Some(b'E' | b'O' | b'-' | b'_' | b'0' | b'^' | b'#') = kind {
            kind = format.next();
        }
        let text = match kind {
            Some(b'a') => short(name(&DAYS, time.tm_wday)),
            Some(b'A') => name(&DAYS, time.tm_wday).to_string(),
            Some(b'b' | b'h') => short(name(&MONTHS, time.tm_mon)),
            Some(b'B') => name(&MONTHS, time.tm_mon).to_string(),
            Some(b'c') => {
                output.extend(describe(b"%a %b %e %H:%M:%S %Y", time));
                continue;
            }
            Some(b'C') => format!("{:02}", year / 100),
            Some(b'd') => format!("{:02}", time.tm_mday),
            Some(b'D' | b'x') => {
                format!(
                    "{:02}/{:02}/{:02}",
                    time.tm_mon + 1,
                    time.tm_mday,
                    year % 100
                )
            }
            Some(b'e') => format!("{:2}", time.tm_mday),
            Some(b'F') => format!("{year:04}-{:02}-{:02}", time.tm_mon + 1, time.tm_mday),
            Some(b'g') => format!("{:02}", iso_week(time).0 % 100),
            Some(b'G') => iso_week(time).0.to_string(),
            Some(b'H') => format!("{:02}", time.tm_hour),
            Some(b'I') => format!("{hour:02}"),
            Some(b'j') => format!("{:03}", time.tm_yday + 1),
            Some(b'k') => format!("{:2}", time.tm_hour),
            Some(b'l') => format!("{hour:2}"),
            Some(b'm') => format!("{:02}", time.tm_mon + 1),
            Some(b'M') => format!("{:02}", time.tm_min),
            Some(b'n') => "\n".to_string(),
            Some(b'p') => if time.tm_hour < 12 { "AM" } else { "PM" }.to_string(),
            Some(b'r') => {
                output.extend(describe(b"%I:%M:%S %p", time));
                continue;
            }
            Some(b'R') => format!("{:02}:{:02}", time.tm_hour, time.tm_min),
            Some(b's') => {
                let mut copy = *time;
                mktime(&mut copy).to_string()
            }
            Some(b'S') => format!("{:02}", time.tm_sec),
            Some(b't') => "\t".to_string(),
            Some(b'T' | b'X') => {
                format!("{:02}:{:02}:{:02}", time.tm_hour, time.tm_min, time.tm_sec)
            }
            Some(b'u') => (if time.tm_wday == 0 { 7 } else { time.tm_wday }).to_string(),
            Some(b'U') => format!("{:02}", (time.tm_yday + 7 - time.tm_wday) / 7),
            Some(b'V') => format!("{:02}", iso_week(time).1),
            Some(b'w') => time.tm_wday.to_string(),
            Some(b'W') => format!("{:02}", (time.tm_yday + 7 - (time.tm_wday + 6) % 7) / 7),
            Some(b'y') => format!("{:02}", year.rem_euclid(100)),
            Some(b'Y') => year.to_string(),
            Some(b'z') => {
                let minutes = time.tm_gmtoff / 60;
                let sign = if minutes < 0 { '-' } else { '+' };
                format!("{sign}{:02}{:02}", minutes.abs() / 60, minutes.abs() % 60)
            }
            Some(b'Z') => String::from_utf8_lossy(bytes(time.tm_zone)).into_owned(),
            Some(b'%') => "%".to_string(),
            Some(other) => format!("%{}", other as char),
            None => "%".to_string(),
        };
        output.extend(text.into_bytes());
    }
    output
}

/// # Safety
/// As in C.
pub unsafe extern "sysv64" fn strftime(
    buffer: *mut c_char,
    size: usize,
    format: *const c_char,
    time: *const tm,
) -> usize {
    let text = describe(bytes(format), &*time);
    if text.len() >= size {
        return 0;
    }
    std::ptr::copy_nonoverlapping(text.as_ptr().cast(), buffer, text.len());
    *buffer.add(text.len()) = 0;
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendars_match_known_dates() {
        // 29 February 2024, 12:34:56 UTC, a Thursday.
        let time = broken_down(1_709_210_096);
        let text = unsafe { describe(b"%F %T %a %j %V %y %%", &time) };
        assert_eq!(text, b"2024-02-29 12:34:56 Thu 060 09 24 %");
        assert_eq!(unix_seconds(&time), 1_709_210_096);
        let before = broken_down(-1);
        assert_eq!(
            (before.tm_year, before.tm_yday, before.tm_sec),
            (69, 364, 59)
        );
        // 1 January 2021 belongs to the last week of 2020.
        assert_eq!(iso_week(&broken_down(1_609_459_200)), (2020, 53));
        assert_eq!(iso_week(&broken_down(1_735_603_200)), (2025, 1));
    }

    #[test]
    fn local_time_survives_a_round_trip() {
        unsafe {
            let seconds = 1_720_000_000;
            let mut local = broken_down(0);
            localtime_r(&seconds, &mut local);
            assert_eq!(unix_seconds(&local) - local.tm_gmtoff, seconds);
            assert_eq!(mktime(&mut local), seconds);
        }
    }
}
