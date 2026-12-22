// SPDX-License-Identifier: Apache-2.0

//! Editing state of the focused Roblox text box, ported from Nightcap's
//! roblox_text_editor.cc.
//!
//! On Android a system text field covers the box while it is edited and Roblox
//! only receives the result. This is that field without a picture of its own.

use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;

const MAXIMUM_BYTES: usize = 4 * 1024 * 1024;
const MAXIMUM_ECHOES: usize = 16;
// Android's textPassword, textVisiblePassword and numberPassword.
const PASSWORD_TYPES: [i32; 3] = [5, 9, 10];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextBox {
    pub handle: i64,
    pub text: String,
    pub multiline: bool,
    pub manual_focus_release: bool,
    pub input_type: i32,
    /// Left, top, width and height in window pixels.
    pub area: [f32; 4],
    pub style: TextStyle,
}

/// How Roblox draws the box's text when it is not being edited.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextStyle {
    pub font_size: f32,
    /// Roblox's font number.
    pub font: i32,
    /// Alpha, red, green and blue.
    pub color: i32,
    /// 0 is left, 1 right and 2 center.
    pub x_alignment: i32,
    /// 0 is top, 1 center and 2 bottom.
    pub y_alignment: i32,
    pub wrapped: bool,
    /// Left, top, right and bottom.
    pub padding: [f32; 4],
}

impl TextBox {
    pub fn is_password(&self) -> bool {
        PASSWORD_TYPES.contains(&self.input_type)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EditKey {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Enter,
    Escape,
    SelectAll,
    Copy,
    Cut,
    Paste,
}

/// What Roblox must be told after an edit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    None,
    Cursor,
    Text,
    /// Enter in a single-line box.
    Finish,
    /// Escape.
    Release,
}

pub trait Clipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: &str);
}

/// Text an input method still changes, and what it stands in for.
struct Composition {
    begin: usize,
    end: usize,
    replaced: String,
    cursor: usize,
    anchor: usize,
}

pub struct TextEditor {
    text_box: TextBox,
    cursor: usize,
    anchor: usize,
    // Texts sent to Roblox that it has not repeated back yet.
    echoes: VecDeque<String>,
    composition: Option<Composition>,
}

impl TextEditor {
    pub fn new(text_box: TextBox) -> TextEditor {
        let cursor = text_box.text.len();
        TextEditor {
            text_box,
            cursor,
            anchor: cursor,
            echoes: VecDeque::new(),
            composition: None,
        }
    }

    pub fn text_box(&self) -> &TextBox {
        &self.text_box
    }

    /// The cursor as Java counts it.
    pub fn cursor_utf16(&self) -> i32 {
        self.text_box.text[..self.cursor].encode_utf16().count() as i32
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Takes over a new place and look without touching the text.
    pub fn restyle(&mut self, area: [f32; 4], style: TextStyle) -> bool {
        let changed = self.text_box.area != area || self.text_box.style != style;
        self.text_box.area = area;
        self.text_box.style = style;
        changed
    }

    pub fn selection(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }

    pub fn insert(&mut self, text: &str) -> Change {
        let (begin, end) = self.selection();
        self.replace(begin, end, text)
    }

    /// Shows an input method's preview at the cursor, which is at `cursor`
    /// inside it. An empty one brings back what was there.
    pub fn compose(&mut self, text: &str, cursor: Option<usize>) -> Change {
        let composition = match self.composition.take() {
            Some(composition) => composition,
            None if text.is_empty() => return Change::None,
            None => {
                let (begin, end) = self.selection();
                Composition {
                    begin,
                    end,
                    replaced: self.text_box.text[begin..end].to_string(),
                    cursor: self.cursor,
                    anchor: self.anchor,
                }
            }
        };
        let (begin, end) = (composition.begin, composition.end);
        if text.is_empty() {
            let change = self.replace(begin, end, &composition.replaced);
            (self.cursor, self.anchor) = (composition.cursor, composition.anchor);
            return change;
        }
        let change = self.replace(begin, end, text);
        if change == Change::Text {
            let cursor = cursor.filter(|cursor| text.is_char_boundary(*cursor));
            self.cursor = begin + cursor.unwrap_or(text.len());
            self.anchor = self.cursor;
            self.composition = Some(Composition {
                end: begin + text.len(),
                ..composition
            });
        }
        change
    }

    /// Where the preview is.
    pub fn composed(&self) -> Option<(usize, usize)> {
        let composition = self.composition.as_ref()?;
        Some((composition.begin, composition.end))
    }

    fn replace(&mut self, begin: usize, end: usize, text: &str) -> Change {
        let kept = self.text_box.text.len() - (end - begin);
        if (begin == end && text.is_empty()) || text.len() > MAXIMUM_BYTES - kept {
            return Change::None;
        }
        self.text_box.text.replace_range(begin..end, text);
        self.cursor = begin + text.len();
        self.anchor = self.cursor;
        if self.echoes.len() == MAXIMUM_ECHOES {
            self.echoes.pop_front();
        }
        self.echoes.push_back(self.text_box.text.clone());
        Change::Text
    }

    /// Takes over a text Roblox set itself. It also repeats what was typed, and
    /// a late repeat must not undo newer typing.
    pub fn replace_from_roblox(&mut self, text: String) {
        if text.is_empty() {
            // Scripts clear a box after using its text, which always wins.
            self.echoes.retain(|echo| !echo.is_empty());
        } else if let Some(index) = self.echoes.iter().position(|echo| *echo == text) {
            self.echoes.remove(index);
            return;
        }
        if text != self.text_box.text {
            self.composition = None;
            self.cursor = text.len();
            self.anchor = self.cursor;
            self.text_box.text = text;
        }
    }

    fn move_to(&mut self, cursor: usize, select: bool) -> Change {
        let moved = cursor != self.cursor;
        self.cursor = cursor;
        if !select {
            self.anchor = cursor;
        }
        if moved {
            Change::Cursor
        } else {
            Change::None
        }
    }

    /// The nearest stop beside the cursor: a character, or a word past any
    /// spaces.
    fn stop(&self, forward: bool, word: bool) -> usize {
        let (before, after) = self.text_box.text.split_at(self.cursor);
        let is_space = |part: &str| part.chars().all(char::is_whitespace);
        if forward {
            let length = if word {
                let mut found = false;
                after
                    .split_word_bounds()
                    .take_while(|part| !std::mem::replace(&mut found, !is_space(part)))
                    .map(str::len)
                    .sum()
            } else {
                after.graphemes(true).next().map_or(0, str::len)
            };
            self.cursor + length
        } else {
            let length = if word {
                let mut found = false;
                before
                    .split_word_bounds()
                    .rev()
                    .take_while(|part| !std::mem::replace(&mut found, !is_space(part)))
                    .map(str::len)
                    .sum()
            } else {
                before.graphemes(true).next_back().map_or(0, str::len)
            };
            self.cursor - length
        }
    }

    pub fn key(
        &mut self,
        key: EditKey,
        word: bool,
        select: bool,
        clipboard: &mut dyn Clipboard,
    ) -> Change {
        let (begin, end) = self.selection();
        let has_selection = begin != end;
        match key {
            EditKey::Backspace if has_selection => self.replace(begin, end, ""),
            EditKey::Backspace => self.replace(self.stop(false, word), end, ""),
            EditKey::Delete if has_selection => self.replace(begin, end, ""),
            EditKey::Delete => self.replace(begin, self.stop(true, word), ""),
            EditKey::Left if has_selection && !select && !word => self.move_to(begin, false),
            EditKey::Left => self.move_to(self.stop(false, word), select),
            EditKey::Right if has_selection && !select && !word => self.move_to(end, false),
            EditKey::Right => self.move_to(self.stop(true, word), select),
            EditKey::Home => self.move_to(0, select),
            EditKey::End => self.move_to(self.text_box.text.len(), select),
            EditKey::SelectAll => {
                self.anchor = 0;
                self.move_to(self.text_box.text.len(), true)
            }
            EditKey::Copy | EditKey::Cut => {
                if !has_selection || self.text_box.is_password() {
                    return Change::None;
                }
                clipboard.write(&self.text_box.text[begin..end]);
                if key == EditKey::Cut {
                    self.replace(begin, end, "")
                } else {
                    Change::None
                }
            }
            EditKey::Paste => match clipboard.read() {
                Some(text) => self.insert(&text),
                None => Change::None,
            },
            EditKey::Enter if self.text_box.multiline => self.insert("\n"),
            EditKey::Enter => Change::Finish,
            EditKey::Escape => Change::Release,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory(Option<String>);

    impl Clipboard for Memory {
        fn read(&mut self) -> Option<String> {
            self.0.clone()
        }

        fn write(&mut self, text: &str) {
            self.0 = Some(text.to_string());
        }
    }

    fn editor(text: &str) -> TextEditor {
        TextEditor::new(TextBox {
            handle: 1,
            text: text.to_string(),
            ..Default::default()
        })
    }

    fn press(editor: &mut TextEditor, key: EditKey) -> Change {
        editor.key(key, false, false, &mut Memory::default())
    }

    #[test]
    fn typing_and_deleting_work_on_whole_characters() {
        let mut editor = editor("a👨‍👩‍👧");
        assert_eq!(editor.cursor_utf16(), 9);
        assert_eq!(press(&mut editor, EditKey::Left), Change::Cursor);
        assert_eq!(editor.cursor_utf16(), 1);
        assert_eq!(editor.insert("é"), Change::Text);
        assert_eq!(press(&mut editor, EditKey::Delete), Change::Text);
        assert_eq!(editor.text_box().text, "aé");
        assert_eq!(press(&mut editor, EditKey::Delete), Change::None);
        press(&mut editor, EditKey::Backspace);
        press(&mut editor, EditKey::Backspace);
        assert_eq!(press(&mut editor, EditKey::Backspace), Change::None);
        assert_eq!(editor.text_box().text, "");
    }

    #[test]
    fn a_preview_gives_way_to_the_final_text() {
        let mut editor = editor("abc");
        editor.key(EditKey::SelectAll, false, false, &mut Memory::default());
        assert_eq!(editor.compose("", None), Change::None);
        assert_eq!(editor.compose("に", None), Change::Text);
        assert_eq!(editor.compose("にほ", Some(3)), Change::Text);
        assert_eq!(editor.text_box().text, "にほ");
        assert_eq!(
            (editor.composed(), editor.cursor_utf16()),
            (Some((0, 6)), 1)
        );
        // Cancelled: the selected text is back.
        assert_eq!(editor.compose("", None), Change::Text);
        assert_eq!(
            (editor.text_box().text.as_str(), editor.selection()),
            ("abc", (0, 3))
        );
        editor.compose("にほん", None);
        editor.compose("", None);
        assert_eq!(editor.insert("日本"), Change::Text);
        assert_eq!(
            (editor.text_box().text.as_str(), editor.composed()),
            ("日本", None)
        );
        // Not a boundary, so the cursor goes to the end.
        editor.compose("é", Some(1));
        assert_eq!(editor.cursor_utf16(), 3);
    }

    #[test]
    fn word_keys_skip_spaces_first() {
        let mut editor = editor("one two  ");
        let mut clipboard = Memory::default();
        editor.key(EditKey::Backspace, true, false, &mut clipboard);
        assert_eq!(editor.text_box().text, "one ");
        editor.key(EditKey::Left, true, false, &mut clipboard);
        assert_eq!(editor.cursor_utf16(), 0);
        editor.key(EditKey::Right, true, false, &mut clipboard);
        assert_eq!(editor.cursor_utf16(), 3);
    }

    #[test]
    fn selections_are_replaced_and_passwords_never_copied() {
        let mut clipboard = Memory::default();
        let mut editor = editor("hello");
        editor.key(EditKey::SelectAll, false, false, &mut clipboard);
        assert_eq!(
            editor.key(EditKey::Cut, false, false, &mut clipboard),
            Change::Text
        );
        assert_eq!(clipboard.0.as_deref(), Some("hello"));
        assert_eq!(
            editor.key(EditKey::Paste, false, false, &mut clipboard),
            Change::Text
        );
        assert_eq!(editor.text_box().text, "hello");

        editor.text_box.input_type = 5;
        clipboard.0 = None;
        editor.key(EditKey::SelectAll, false, false, &mut clipboard);
        editor.key(EditKey::Copy, false, false, &mut clipboard);
        assert_eq!(clipboard.0, None);
        editor.insert("x");
        assert_eq!(editor.text_box().text, "x");
    }

    #[test]
    fn enter_depends_on_the_box() {
        let mut editor = editor("hi");
        assert_eq!(press(&mut editor, EditKey::Enter), Change::Finish);
        assert_eq!(press(&mut editor, EditKey::Escape), Change::Release);
        editor.text_box.multiline = true;
        assert_eq!(press(&mut editor, EditKey::Enter), Change::Text);
        assert_eq!(editor.text_box().text, "hi\n");
    }

    #[test]
    fn late_echoes_do_not_undo_typing_but_scripts_can_change_the_text() {
        let mut editor = editor("");
        editor.insert("a");
        editor.insert("b");
        editor.replace_from_roblox("a".to_string());
        assert_eq!(editor.text_box().text, "ab");
        editor.replace_from_roblox("filtered".to_string());
        assert_eq!(editor.text_box().text, "filtered");
        editor.replace_from_roblox(String::new());
        assert_eq!((editor.text_box().text.as_str(), editor.cursor), ("", 0));
    }
}
