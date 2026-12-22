// SPDX-License-Identifier: Apache-2.0

//! The performance overlay. Nightcap shows the frame rate and ping; the lows,
//! frame times, graph and resource use are Tophat's own.

#[cfg(windows)]
use super::winlibc as libc;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use super::display_size::{self, DisplaySize};
use super::text_overlay::{Rectangle, TextOverlay};
use super::{server_info, vulkan, vulkan_text};
use crate::{config, yamlcfg};

const NUMBERS_EVERY: Duration = Duration::from_millis(500);
const GRAPH_EVERY: Duration = Duration::from_millis(100);
const PLACE_NOTICE: Duration = Duration::from_secs(8);
/// Frames older than this do not count towards the average and the lows.
const HISTORY: Duration = Duration::from_secs(30);
const MARGIN: f32 = 12.0;
/// Roblox's own buttons are at the top.
const TOP_MARGIN: f32 = 68.0;
const PADDING: f32 = 10.0;
const GRAPH_BARS: usize = 120;
const TEXT: i32 = -1;
const LABEL: i32 = 0xffb4_b8bc_u32 as i32;
const PANEL: [u8; 4] = [18, 20, 23, 200];
const SMOOTH: [u8; 4] = [124, 201, 152, 255];
const SLOW: [u8; 4] = [227, 179, 90, 255];

/// Now, average, 1% low and 0.1% low.
const COLUMNS: [&str; 4] = ["now", "avg", "1%", "0.1%"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    fps: [bool; 4],
    frame_time: [bool; 4],
    ping: bool,
    place: bool,
    processor: bool,
    memory: bool,
    video_memory: bool,
    graph: bool,
    is_right: bool,
    is_top: bool,
    text_size: f32,
}

impl Options {
    fn parse(config: &str) -> Options {
        let value = |name: &str| yamlcfg::get(config, &format!("overlay.{name}"));
        let enabled = |name: &str| value(name).as_deref() == Some("true");
        let four = |name: &str| {
            ["", "_average", "_low_1", "_low_01"].map(|part| enabled(&format!("{name}{part}")))
        };
        let position = value("position").unwrap_or_default();
        Options {
            fps: four("fps"),
            frame_time: four("frame_time"),
            ping: enabled("ping"),
            place: enabled("location"),
            processor: enabled("cpu"),
            memory: enabled("ram"),
            video_memory: enabled("vram"),
            graph: enabled("graph"),
            is_right: position.ends_with("right"),
            is_top: position.starts_with("top"),
            text_size: value("text_size")
                .and_then(|size| size.parse().ok())
                .map_or(24.0, |size: f32| size.clamp(12.0, 64.0)),
        }
    }

    fn shows_table(&self) -> bool {
        *self
            != Options {
                place: self.place,
                is_right: self.is_right,
                is_top: self.is_top,
                text_size: self.text_size,
                ..Default::default()
            }
    }
}

/// Frame times in milliseconds: now, average, 1% low and 0.1% low. The lows are
/// the averages of the slowest hundredth and thousandth.
fn summarize(micros: &mut [u32], now: Duration) -> Option<[f64; 4]> {
    let mean = |part: &[u32]| {
        part.iter().map(|time| u64::from(*time)).sum::<u64>() as f64 / part.len() as f64 / 1000.0
    };
    // Newest first.
    let mut spent = Duration::ZERO;
    let recent = micros
        .iter()
        .take_while(|time| {
            let is_recent = spent < now;
            spent += Duration::from_micros(u64::from(**time));
            is_recent
        })
        .count();
    if recent == 0 {
        return None;
    }
    let current = mean(&micros[..recent]);
    let average = mean(micros);
    let mut slowest = |share: usize| {
        let count = micros.len().div_ceil(share);
        if count < micros.len() {
            micros.select_nth_unstable_by(count, |a, b| b.cmp(a));
        }
        mean(&micros[..count])
    };
    Some([current, average, slowest(100), slowest(1000)])
}

struct Usage {
    busy: Duration,
    at: Instant,
}

impl Usage {
    fn now() -> Usage {
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
        Usage {
            busy: Duration::new(time.tv_sec as u64, time.tv_nsec as u32),
            at: Instant::now(),
        }
    }

    /// The share of the whole processor used since `earlier`, in percent.
    fn since(&self, earlier: &Usage) -> f64 {
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let busy = self.busy.saturating_sub(earlier.busy).as_secs_f64();
        let time = self.at.duration_since(earlier.at).as_secs_f64();
        100.0 * busy / time.max(0.001) / threads as f64
    }
}

#[cfg(windows)]
fn resident_bytes() -> u64 {
    libc::memory_in_use().0
}

#[cfg(unix)]
fn resident_bytes() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages: u64 = statm
        .split(' ')
        .nth(1)
        .and_then(|pages| pages.parse().ok())
        .unwrap_or(0);
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64
}

fn size_text(bytes: u64) -> String {
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes < 1000.0 {
        format!("{megabytes:.0} MB")
    } else {
        format!("{:.1} GB", megabytes / 1024.0)
    }
}

/// A label with its values by column.
struct Row {
    label: &'static str,
    values: [Option<String>; 4],
    is_header: bool,
}

pub struct StatsOverlay {
    options: Options,
    file: PathBuf,
    changed: Option<SystemTime>,
    /// Frames before this belong to the menus or to another game.
    first_frame: u64,
    usage: Usage,
    numbers_at: Option<Instant>,
    graph_at: Option<Instant>,
    numbers: Vec<Rectangle>,
    /// Left, bottom, width and height.
    graph: Option<[f32; 4]>,
    widths: [f32; 5],
    window: DisplaySize,
}

impl StatsOverlay {
    pub fn new() -> StatsOverlay {
        StatsOverlay {
            options: Options::default(),
            file: config::config_file(),
            changed: None,
            first_frame: 0,
            usage: Usage::now(),
            numbers_at: None,
            graph_at: None,
            numbers: Vec::new(),
            graph: None,
            widths: [0.0; 5],
            window: display_size::window_size(),
        }
    }

    /// Forgets the frames of the menus or of the last game.
    pub fn restart(&mut self) {
        self.first_frame = vulkan::frames_timed();
    }

    /// Follows config.yaml while Roblox runs.
    fn reload(&mut self) {
        let changed = self.file.metadata().and_then(|data| data.modified()).ok();
        if self.changed == changed && changed.is_some() {
            return;
        }
        self.changed = changed;
        let options = Options::parse(&config::load_text());
        if options != self.options {
            server_info::watch(options.place, options.ping);
            self.widths = [0.0; 5];
            self.options = options;
        }
    }

    fn rows(&mut self) -> Vec<Row> {
        let options = &self.options;
        let mut micros = vulkan::recent_frames(self.first_frame, HISTORY);
        let times = summarize(&mut micros, NUMBERS_EVERY);
        let usage = Usage::now();
        let processor = usage.since(&self.usage);
        self.usage = usage;

        let values = |shown: &[bool; 4], text: &dyn Fn(f64) -> String| {
            let mut column = 0;
            shown.map(|is_shown| {
                let value = times.map(|times| text(times[column]));
                column += 1;
                is_shown.then(|| value.unwrap_or_else(|| "-".to_string()))
            })
        };
        let mut rows = Vec::new();
        let has_more_columns = (1..4).any(|at| options.fps[at] || options.frame_time[at]);
        if has_more_columns {
            let mut column = 0;
            rows.push(Row {
                label: "",
                values: COLUMNS.map(|name| {
                    let is_shown = options.fps[column] || options.frame_time[column];
                    column += 1;
                    is_shown.then(|| name.to_string())
                }),
                is_header: true,
            });
        }
        let fps = |time: f64| format!("{:.0}", 1000.0 / time.max(0.001));
        let frame_time = |time: f64| format!("{time:.1}");
        for (label, values) in [
            ("FPS", values(&options.fps, &fps)),
            ("Frame ms", values(&options.frame_time, &frame_time)),
        ] {
            if values.iter().any(Option::is_some) {
                rows.push(Row {
                    label,
                    values,
                    is_header: false,
                });
            }
        }
        let mut single = |is_shown: bool, label, value: &dyn Fn() -> Option<String>| {
            if is_shown {
                let value = value().unwrap_or_else(|| "-".to_string());
                rows.push(Row {
                    label,
                    values: [Some(value), None, None, None],
                    is_header: false,
                });
            }
        };
        single(options.ping, "Ping", &|| {
            Some(format!("{} ms", server_info::ping()?))
        });
        single(options.processor, "CPU", &|| {
            Some(format!("{processor:.0}%"))
        });
        single(options.memory, "RAM", &|| Some(size_text(resident_bytes())));
        single(options.video_memory, "VRAM", &|| {
            vulkan_text::video_memory().map(size_text)
        });
        rows
    }

    fn draw_numbers(&mut self, drawing: &mut TextOverlay) {
        let rows = self.rows();
        self.numbers.clear();
        self.graph = None;
        let size = self.options.text_size;
        let window = self.window;
        if self.options.shows_table() {
            let line = (size * 1.05).round();
            let gap = (size * 0.6).round();
            // Columns only grow, so that they do not wobble with their numbers.
            for row in &rows {
                let label = drawing.width(row.label, size);
                self.widths[0] = self.widths[0].max(label);
                for (width, value) in self.widths[1..].iter_mut().zip(&row.values) {
                    let value = value.as_deref().unwrap_or_default();
                    *width = width.max(drawing.width(value, size));
                }
            }
            let used = self.widths.iter().filter(|width| **width > 0.0);
            let mut width = used.clone().sum::<f32>() + gap * (used.count() as f32 - 1.0).max(0.0);
            let mut height = line * rows.len() as f32;
            let graph_height = (size * 2.0).round();
            if self.options.graph {
                width = width.max(GRAPH_BARS as f32 * 2.0);
                height += graph_height + if rows.is_empty() { 0.0 } else { 6.0 };
            }
            let left = if self.options.is_right {
                window.width as f32 - MARGIN - PADDING - width
            } else {
                MARGIN + PADDING
            };
            let top = if self.options.is_top {
                TOP_MARGIN + PADDING
            } else {
                window.height as f32 - MARGIN - PADDING - height
            };
            self.numbers.push(Rectangle {
                position: [(left - PADDING) as i16, (top - PADDING) as i16],
                size: [
                    (width + PADDING * 2.0) as u16,
                    (height + PADDING * 2.0) as u16,
                ],
                color: PANEL,
            });
            for (index, row) in rows.iter().enumerate() {
                let y = top + index as f32 * line;
                let mut x = left;
                let area = |x, width| [x, y, width, line];
                let label = drawing.draw_line(row.label, area(x, self.widths[0]), size, LABEL, 0);
                self.numbers.extend(label);
                x += self.widths[0] + gap;
                let color = if row.is_header { LABEL } else { TEXT };
                for (width, value) in self.widths[1..].iter().zip(&row.values) {
                    if *width == 0.0 {
                        continue;
                    }
                    if let Some(value) = value {
                        let value = drawing.draw_line(value, area(x, *width), size, color, 1);
                        self.numbers.extend(value);
                    }
                    x += width + gap;
                }
            }
            if self.options.graph {
                self.graph = Some([left, top + height, width, graph_height]);
            }
        }
        if let Some(place) = server_info::new_place(PLACE_NOTICE).filter(|_| self.options.place) {
            let notice = drawing.draw_notice(format!("Server: {place}"), window);
            self.numbers.extend(notice);
        }
    }

    /// One bar per frame, as high as twice the average at most.
    fn draw_graph(&self) -> Vec<Rectangle> {
        let Some([left, bottom, width, height]) = self.graph else {
            return Vec::new();
        };
        let mut frames = vulkan::recent_frames(self.first_frame, HISTORY);
        frames.truncate(GRAPH_BARS);
        let total: u64 = frames.iter().map(|time| u64::from(*time)).sum();
        let average = total as f32 / frames.len().max(1) as f32;
        let right = left + width;
        frames
            .iter()
            .enumerate()
            .map(|(index, time)| {
                let share = (*time as f32 / average / 2.0).min(1.0);
                let bar = (share * height).max(1.0) as u16;
                Rectangle {
                    position: [
                        (right - (index as f32 + 1.0) * 2.0) as i16,
                        bottom as i16 - bar as i16,
                    ],
                    size: [2, bar],
                    color: if share > 0.75 { SLOW } else { SMOOTH },
                }
            })
            .collect()
    }

    /// The new picture, if it changed.
    pub fn update(&mut self, now: Instant, drawing: &mut TextOverlay) -> Option<Vec<Rectangle>> {
        let is_due = |last: Option<Instant>, every| {
            last.is_none_or(|last| now.duration_since(last) >= every)
        };
        let numbers_due = is_due(self.numbers_at, NUMBERS_EVERY);
        if numbers_due {
            self.numbers_at = Some(now);
            self.reload();
            let had_any = !self.numbers.is_empty();
            if !had_any && !self.options.shows_table() && !self.options.place {
                return None;
            }
            self.window = display_size::window_size();
            self.draw_numbers(drawing);
        }
        let graph_due = self.graph.is_some() && is_due(self.graph_at, GRAPH_EVERY);
        if !numbers_due && !graph_due {
            return None;
        }
        self.graph_at = Some(now);
        Some([self.numbers.as_slice(), &self.draw_graph()].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lows_average_the_slowest_frames() {
        // 1,980 fast frames, 18 slow ones and two very slow ones.
        let mut frames = vec![4_000; 1980];
        frames.extend([20_000; 18]);
        frames.extend([100_000; 2]);
        let [now, average, low, lowest] =
            summarize(&mut frames, Duration::from_millis(500)).unwrap();
        assert_eq!(now, 4.0);
        assert!((average - 4.24).abs() < 0.001, "{average}");
        assert_eq!(low, 28.0);
        assert_eq!(lowest, 100.0);
        assert_eq!(summarize(&mut [], Duration::from_secs(1)), None);
        assert_eq!(
            summarize(&mut [5_000], Duration::from_secs(1)),
            Some([5.0; 4])
        );
    }

    #[test]
    fn every_number_has_its_own_switch() {
        let options = Options::parse(
            "overlay:\n  fps: true\n  fps_low_01: true\n  frame_time_average: true\n  position: top-right\n  text_size: 18\n",
        );
        assert_eq!(options.fps, [true, false, false, true]);
        assert_eq!(options.frame_time, [false, true, false, false]);
        assert!(options.is_top && options.is_right && options.shows_table());
        assert_eq!(options.text_size, 18.0);
        let nothing = Options::parse("overlay:\n  fps: false\n  location: true\n");
        assert!(!nothing.shows_table() && nothing.place);
    }
}
