// SPDX-License-Identifier: Apache-2.0

//! The picture of a text box while it is edited. Android's own text field covers
//! the box then, so Roblox draws neither its text nor a cursor. The layout rules
//! are ported from Nightcap's roblox_text_surface_overlay.cc and
//! roblox_text_font_resolver.cc.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::text::{CCursor, FontData, FontDefinitions, LayoutJob};
use eframe::egui::{Align, Color32, FontFamily, FontId};
use eframe::epaint::text::{Fonts, TextOptions};
use serde_json::Value;

use super::display_size::DisplaySize;
use super::text_editor::{TextBox, TextEditor, TextStyle};

const DEFAULT_COLOR: [u8; 4] = [212, 216, 225, 255];
const SELECTION_COLOR: [u8; 4] = [65, 132, 228, 112];
const PANEL_COLOR: [u8; 4] = [18, 20, 23, 200];
const DEFAULT_SCALE: f32 = 0.795;
/// Emoji, then the signs only Roblox has, like the one for Robux.
const EMOJI_FONTS: [&str; 2] = ["TwemojiMozilla.ttf", "RobloxEmoji.ttf"];
// Laying out a whole pasted book for every key press would stall the game.
const MAXIMUM_CHARACTERS: usize = 16 * 1024;
const MAXIMUM_RECTANGLES: usize = 256 * 1024;

/// A rectangle of one color, laid out as the vertex shader reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rectangle {
    pub position: [i16; 2],
    pub size: [u16; 2],
    pub color: [u8; 4],
}

#[derive(Clone, Copy)]
struct Clip {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Clip {
    fn of(text_box: &TextBox) -> Clip {
        let [x, y, width, height] = text_box.area;
        let [left, top, right, bottom] = text_box.style.padding;
        let (left, top) = ((x + left).floor(), (y + top).floor());
        Clip {
            left,
            top,
            right: (x + width - right).ceil().max(left + 1.0),
            bottom: (y + height - bottom).ceil().max(top + 1.0),
        }
    }

    fn push(&self, output: &mut Vec<Rectangle>, area: [f32; 4], color: [u8; 4]) {
        let left = area[0].max(self.left).round();
        let top = area[1].max(self.top).round();
        let right = area[2].min(self.right).round();
        let bottom = area[3].min(self.bottom).round();
        if right > left && bottom > top && color[3] != 0 && output.len() < MAXIMUM_RECTANGLES {
            output.push(Rectangle {
                position: [left as i16, top as i16],
                size: [(right - left) as u16, (bottom - top) as u16],
                color,
            });
        }
    }
}

pub struct TextOverlay {
    content: PathBuf,
    /// Font files and size ratios by Roblox's font numbers.
    mappings: Option<HashMap<i32, (String, f32)>>,
    fonts: HashMap<i32, (Fonts, f32)>,
    /// The system's fonts for characters the others lack.
    fallbacks: Vec<Arc<FontData>>,
    /// Characters looked for in vain or found already.
    searched: HashSet<char>,
}

/// The first of Windows' own fonts that has a character.
#[cfg(windows)]
fn system_font(character: char) -> Option<FontData> {
    const FONTS: [&str; 5] = [
        "segoeui.ttf",
        "seguisym.ttf",
        "LeelawUI.ttf",
        "Nirmala.ttf",
        "Nirmala.ttc",
    ];
    // Large, so only looked into for these scripts.
    const EAST_ASIAN: [&str; 4] = ["msyh.ttc", "malgun.ttf", "YuGothM.ttc", "msgothic.ttc"];
    let is_east_asian = matches!(u32::from(character),
        0x1100..=0x11ff | 0x2e80..=0xd7ff | 0xf900..=0xfaff | 0xff00..=0xffef | 0x2_0000..=0x3_ffff);
    let names = if is_east_asian {
        &EAST_ASIAN[..]
    } else {
        &FONTS
    };
    let folder = PathBuf::from(std::env::var_os("SystemRoot")?).join("Fonts");
    names
        .iter()
        .filter_map(|name| std::fs::read(folder.join(name)).ok())
        .map(FontData::from_owned)
        .find(|font| has_character(font, character))
}

#[cfg(windows)]
fn has_character(font: &FontData, character: char) -> bool {
    let mut definitions = FontDefinitions::empty();
    let data = Arc::new(font.clone());
    definitions.font_data.insert("one".to_string(), data);
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        definitions.families.insert(family, vec!["one".to_string()]);
    }
    Fonts::new(TextOptions::default(), definitions)
        .has_glyph(&FontId::proportional(16.0), character)
}

/// The font the system would use for a character.
#[cfg(unix)]
fn system_font(character: char) -> Option<FontData> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{index}\n%{file}\n%{charset}"])
        .arg(format!(":charset={:x}", character as u32))
        .output()
        .ok()?;
    let output = String::from_utf8(output.stdout).ok()?;
    let mut lines = output.lines();
    let index = lines.next()?.parse().ok()?;
    let file = lines.next()?;
    // The best match may still lack the character.
    is_in_charset(lines.next()?, character as u32).then_some(())?;
    let mut font = FontData::from_owned(std::fs::read(file).ok()?);
    font.index = index;
    Some(font)
}

/// Whether fontconfig's list of hexadecimal ranges has a character.
#[cfg(unix)]
fn is_in_charset(charset: &str, character: u32) -> bool {
    charset.split_whitespace().any(|range| {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let parse = |text| u32::from_str_radix(text, 16);
        matches!((parse(first), parse(last)), (Ok(first), Ok(last))
            if (first..=last).contains(&character))
    })
}

fn load_mappings(content: &Path) -> HashMap<i32, (String, f32)> {
    let file = content.with_file_name("android/fonts/font-mappings.json");
    let Some(Value::Array(entries)) = std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    else {
        return HashMap::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let number = i32::try_from(entry.get("enum")?.as_i64()?).ok()?;
            let font = entry.get("font")?.as_str()?;
            let ratio = entry.get("fromRbxFontRatio")?.as_f64()? as f32;
            let is_name = Path::new(font).file_name() == Some(font.as_ref());
            (is_name && ratio > 0.0 && ratio <= 4.0).then(|| (number, (font.to_string(), ratio)))
        })
        .collect()
}

impl TextOverlay {
    /// `content` is the payload's `assets/content` folder.
    pub fn new(content: &Path) -> TextOverlay {
        TextOverlay {
            content: content.to_path_buf(),
            mappings: None,
            fonts: HashMap::new(),
            fallbacks: Vec::new(),
            searched: HashSet::new(),
        }
    }

    fn load_font(&mut self, number: i32) -> (Fonts, f32) {
        let content = &self.content;
        let mappings = self.mappings.get_or_insert_with(|| load_mappings(content));
        let folder = content.join("fonts");
        let mapped = mappings.get(&number).and_then(|(name, ratio)| {
            let bytes = std::fs::read(folder.join(name)).ok()?;
            Some((bytes, *ratio))
        });
        let (font, scale) = match mapped {
            Some((bytes, ratio)) => (Some(bytes), ratio),
            None => {
                let name = match number {
                    4 => "SourceSansPro-Bold.ttf",
                    5 => "SourceSansPro-Light.ttf",
                    _ => "SourceSansPro-Regular.ttf",
                };
                let legacy = content.with_file_name("fonts").join(name);
                (std::fs::read(legacy).ok(), DEFAULT_SCALE)
            }
        };
        let [emoji, signs] = EMOJI_FONTS.map(|name| std::fs::read(folder.join(name)).ok());
        // egui's own fonts stay behind Roblox's for characters those lack.
        let mut definitions = FontDefinitions::default();
        for (name, bytes) in [("signs", signs), ("emoji", emoji), ("roblox", font)] {
            if let Some(bytes) = bytes {
                let data = Arc::new(FontData::from_owned(bytes));
                definitions.font_data.insert(name.to_string(), data);
                let family = definitions.families.entry(FontFamily::Proportional);
                family.or_default().insert(0, name.to_string());
            }
        }
        for (index, data) in self.fallbacks.iter().enumerate() {
            let name = format!("system {index}");
            definitions.font_data.insert(name.clone(), data.clone());
            let family = definitions.families.entry(FontFamily::Proportional);
            family.or_default().push(name);
        }
        (Fonts::new(TextOptions::default(), definitions), scale)
    }

    /// How wide a line of `draw_line` gets.
    pub fn width(&mut self, text: &str, size: f32) -> f32 {
        let drawn = self.draw_line(text, [0.0, 0.0, 4096.0, size * 2.0], size, -1, 0);
        let right = drawn
            .iter()
            .map(|part| part.position[0] + part.size[0] as i16)
            .max();
        // The space around the letters is part of the layout but not drawn.
        right.map_or(0.0, |right| (f32::from(right) + size * 0.25).ceil())
    }

    /// Bold text without a box, at the left (0), right (1) or center (2).
    pub fn draw_line(
        &mut self,
        text: &str,
        area: [f32; 4],
        size: f32,
        color: i32,
        alignment: i32,
    ) -> Vec<Rectangle> {
        let text_box = TextBox {
            text: text.to_string(),
            area,
            style: TextStyle {
                font_size: size,
                font: 4,
                color,
                x_alignment: alignment,
                y_alignment: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        self.draw_text(&TextEditor::new(text_box), false)
    }

    /// A line on a dark panel at the top, below Roblox's own buttons.
    pub fn draw_notice(&mut self, text: String, window: DisplaySize) -> Vec<Rectangle> {
        let area = [20.0, 72.0, window.width as f32 - 40.0, 28.0];
        let width = self.width(&text, 24.0) as i16;
        let panel = Rectangle {
            position: [(window.width as i16 - width) / 2 - 12, area[1] as i16 - 4],
            size: [width as u16 + 24, area[3] as u16 + 8],
            color: PANEL_COLOR,
        };
        [&[panel][..], &self.draw_line(&text, area, 24.0, -1, 2)].concat()
    }

    /// The text, selection and cursor of a focused box, in window pixels.
    pub fn draw(&mut self, editor: &TextEditor) -> Vec<Rectangle> {
        self.draw_text(editor, true)
    }

    /// Loads a font and, if it lacks a character of the text, the system's font
    /// for it.
    fn prepare_font(&mut self, number: i32, text: &str) {
        if !self.fonts.contains_key(&number) {
            let font = self.load_font(number);
            self.fonts.insert(number, font);
        }
        for character in text.chars().filter(|character| !character.is_ascii()) {
            if self.searched.contains(&character) {
                continue;
            }
            let (fonts, _) = self.fonts.get_mut(&number).expect("just inserted");
            if fonts.has_glyph(&FontId::proportional(16.0), character) {
                continue;
            }
            self.searched.insert(character);
            let Some(font) = system_font(character) else {
                continue;
            };
            self.fallbacks.push(Arc::new(font));
            self.fonts.clear();
            let font = self.load_font(number);
            self.fonts.insert(number, font);
        }
    }

    fn draw_text(&mut self, editor: &TextEditor, has_cursor: bool) -> Vec<Rectangle> {
        let text_box = editor.text_box();
        let style = &text_box.style;
        let visible = if text_box.is_password() {
            ""
        } else {
            &text_box.text
        };
        self.prepare_font(style.font, visible);
        let (fonts, scale) = self.fonts.get_mut(&style.font).expect("just inserted");
        let clip = Clip::of(text_box);
        let size = if style.font_size > 0.0 {
            (style.font_size * *scale).clamp(1.0, 512.0)
        } else {
            (text_box.area[3] * 0.38).clamp(12.0, 28.0)
        };
        let color = match style.color.to_be_bytes() {
            [0, ..] => DEFAULT_COLOR,
            [alpha, red, green, blue] => [red, green, blue, alpha],
        };

        let characters = |end: usize| text_box.text[..end].chars().count();
        let cursor = characters(editor.cursor());
        let selection = editor.selection();
        let selection = (characters(selection.0), characters(selection.1));
        let first = cursor.saturating_sub(MAXIMUM_CHARACTERS / 2);
        let shown = text_box.text.chars().skip(first).take(MAXIMUM_CHARACTERS);
        let text: String = if text_box.is_password() {
            shown.map(|_| '•').collect()
        } else {
            shown.collect()
        };
        let length = text.chars().count();
        let within = |index: usize| index.saturating_sub(first).min(length);

        let available = clip.right - clip.left;
        let wraps = text_box.multiline || style.wrapped;
        let font = FontId::proportional(size);
        let mut job = LayoutJob::simple(text, font, Color32::WHITE, f32::INFINITY);
        if wraps {
            job.wrap.max_width = available;
            job.halign = match style.x_alignment {
                1 => Align::RIGHT,
                2 => Align::Center,
                _ => Align::LEFT,
            };
        }
        let mut view = fonts.with_pixels_per_point(1.0);
        let galley = view.layout_job(job);
        let cursor_area = galley.pos_from_cursor(CCursor::new(within(cursor)));

        let (width, height) = (galley.rect.width(), galley.rect.height());
        let offset = match (wraps, style.x_alignment) {
            (true, 1) => available,
            (true, 2) => available / 2.0,
            (true, _) => 0.0,
            // Too long for the box: keep the cursor in sight.
            _ if width > available => (available - 3.0 - cursor_area.left()).min(0.0),
            (false, 1) => available - width,
            (false, 2) => (available - width) / 2.0,
            (false, _) => 0.0,
        };
        let room = clip.bottom - clip.top - height;
        let mut top = match style.y_alignment {
            1 => (room / 2.0).max(0.0),
            2 => room.max(0.0),
            _ => 0.0,
        };
        top += (clip.bottom - clip.top - top - cursor_area.bottom()).min(0.0);
        let left = (clip.left + offset).round();
        let top = (clip.top + top).round();

        let mut output = Vec::new();
        let (begin, end) = (within(selection.0), within(selection.1));
        let composed = editor
            .composed()
            .map(|(begin, end)| (within(characters(begin)), within(characters(end))));
        let mut row_start = 0;
        for row in &galley.rows {
            let row_end = row_start + row.glyphs.len();
            let x = |index: usize| match row.glyphs.get(index - row_start) {
                Some(glyph) => glyph.pos.x,
                None => row.size.x,
            };
            let row_left = left + row.pos.x;
            let row_top = top + row.pos.y;
            if let Some((begin, end)) = composed {
                let (from, to) = (begin.max(row_start), end.min(row_end));
                if from < to {
                    let bottom = row_top + row.size.y;
                    let line = [row_left + x(from), bottom - 2.0, row_left + x(to), bottom];
                    clip.push(&mut output, line, color);
                }
            }
            let (from, to) = (begin.max(row_start), end.min(row_end));
            if from < to {
                let area = [
                    row_left + x(from),
                    row_top,
                    row_left + x(to),
                    row_top + row.size.y,
                ];
                clip.push(&mut output, area, SELECTION_COLOR);
            }
            row_start = row_end + usize::from(row.ends_with_newline);
        }

        let atlas = view.image();
        for row in &galley.rows {
            for glyph in row
                .glyphs
                .iter()
                .filter(|glyph| !glyph.uv_rect.is_nothing())
            {
                let origin = row.pos + glyph.pos.to_vec2() + glyph.uv_rect.offset;
                let (x, y) = ((left + origin.x).round(), (top + origin.y).round());
                let ([x0, y0], [x1, y1]) = (glyph.uv_rect.min, glyph.uv_rect.max);
                for line in y0..y1 {
                    let start = line as usize * atlas.size[0];
                    let pixels = &atlas.pixels[start + x0 as usize..start + x1 as usize];
                    let y = y + f32::from(line - y0);
                    let mut run_start = 0;
                    for run in pixels.chunk_by(|a, b| a == b) {
                        let shade = if glyph.is_color {
                            run[0].to_srgba_unmultiplied()
                        } else {
                            color
                        };
                        let alpha = (u16::from(run[0].a()) * u16::from(color[3]) / 255) as u8;
                        let from = x + run_start as f32;
                        let area = [from, y, from + run.len() as f32, y + 1.0];
                        clip.push(&mut output, area, [shade[0], shade[1], shade[2], alpha]);
                        run_start += run.len();
                    }
                }
            }
        }

        if !has_cursor {
            return output;
        }
        let cursor_left = (left + cursor_area.left()).clamp(clip.left, clip.right - 1.0);
        let cursor_top = top + cursor_area.top();
        let cursor_bottom = cursor_top + cursor_area.height().max(12.0);
        let area = [cursor_left, cursor_top, cursor_left + 1.0, cursor_bottom];
        clip.push(&mut output, area, color);
        output
    }
}

#[cfg(test)]
mod tests {
    use super::super::text_editor::{Clipboard, EditKey};
    use super::*;

    struct NoClipboard;

    impl Clipboard for NoClipboard {
        fn read(&mut self) -> Option<String> {
            None
        }
        fn write(&mut self, _: &str) {}
    }

    fn text_box(text: &str) -> TextBox {
        TextBox {
            handle: 1,
            text: text.to_string(),
            area: [100.0, 50.0, 200.0, 40.0],
            style: TextStyle {
                font_size: 25.0,
                color: 0xff11_2233_u32 as i32,
                y_alignment: 1,
                padding: [10.0, 0.0, 10.0, 0.0],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn draw(text_box: TextBox) -> Vec<Rectangle> {
        TextOverlay::new(Path::new("/nonexistent/content")).draw(&TextEditor::new(text_box))
    }

    fn assert_inside(drawn: &[Rectangle]) {
        for rectangle in drawn {
            let ([x, y], [width, height]) = (rectangle.position, rectangle.size);
            assert!(x >= 110 && x + width as i16 <= 290, "{rectangle:?}");
            assert!(y >= 50 && y + height as i16 <= 90, "{rectangle:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_font_is_asked_for_its_characters() {
        let fonts = FontDefinitions::default();
        let font = &fonts.font_data["Ubuntu-Light"];
        assert!(has_character(font, 'é') && !has_character(font, '한'));
    }

    #[test]
    fn an_empty_box_shows_only_a_cursor() {
        let drawn = draw(text_box(""));
        assert_eq!(drawn.len(), 1);
        assert_eq!((drawn[0].position[0], drawn[0].size[0]), (110, 1));
        assert_eq!(drawn[0].color, [0x11, 0x22, 0x33, 0xff]);
        let middle = drawn[0].position[1] + drawn[0].size[1] as i16 / 2;
        assert!((68..=72).contains(&middle), "{middle}");
    }

    #[test]
    fn long_text_stays_in_the_box_with_the_cursor_visible() {
        let drawn = draw(text_box(&"word ".repeat(100)));
        assert!(drawn.len() > 100);
        assert_inside(&drawn);
        assert!(drawn.last().unwrap().position[0] > 280);

        let mut wrapped = text_box(&"word ".repeat(100));
        wrapped.multiline = true;
        assert_inside(&draw(wrapped));
    }

    #[test]
    fn a_password_is_never_readable() {
        let password = |text: &str| TextBox {
            input_type: 5,
            ..text_box(text)
        };
        assert_eq!(draw(password("abc")), draw(password("W.i")));
        assert_ne!(draw(text_box("abc")), draw(text_box("W.i")));
    }

    #[cfg(unix)]
    #[test]
    fn charsets_are_lists_of_ranges() {
        assert!(is_in_charset("20-7e 65e5 ac00-d7a3", 0x65e5));
        assert!(is_in_charset("20-7e 65e5 ac00-d7a3", 0xac01));
        assert!(!is_in_charset("20-7e 65e5", 0x65e6));
        assert!(!is_in_charset("", 0x20));
    }

    #[test]
    fn a_preview_is_underlined() {
        let mut editor = TextEditor::new(text_box("ab"));
        let mut overlay = TextOverlay::new(Path::new("/nonexistent/content"));
        let is_line = |one: &&Rectangle| one.size[0] > 15 && one.size[1] == 2;
        assert_eq!(overlay.draw(&editor).iter().filter(is_line).count(), 0);
        editor.compose("mmm", None);
        assert_eq!(overlay.draw(&editor).iter().filter(is_line).count(), 1);
    }

    #[test]
    fn a_selection_is_highlighted_behind_the_text() {
        let mut editor = TextEditor::new(text_box("hello"));
        editor.key(EditKey::SelectAll, false, false, &mut NoClipboard);
        let drawn = TextOverlay::new(Path::new("/nonexistent/content")).draw(&editor);
        assert_eq!(drawn[0].color, SELECTION_COLOR);
        assert!(drawn[0].size[0] > 30);
        assert!(drawn[1..]
            .iter()
            .all(|other| other.color != SELECTION_COLOR));
    }
}
