// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! The fast flags page: a table to edit flags in, and the windows that add them.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use eframe::egui::{self, Align, Color32, CornerRadius, Key, Layout, RichText, Stroke, Ui};

use super::{
    alone, button, count, dialog, muted, primary_button, text_field, Message, Purpose, TophatApp,
    ACCENT_TEXT, BUTTON, CONTROL, ERROR, LINE, MUTED, TEXT, WARNING,
};
use crate::flag_catalog::{self, Offer, Suggestion};
use crate::flags::{self, Import, Known, Source, Status};
use crate::settings::FlagEdits;

const ROW: f32 = 38.0;
const MARK_COLUMN: f32 = 44.0;
const VALUE_COLUMN: f32 = 200.0;
const SELECTED: Color32 = Color32::from_rgb(0x24, 0x3a, 0x2d);

#[derive(Default)]
pub struct View {
    known: Known,
    listed: Option<Rc<Listed>>,
    asked_known: bool,
    selected: BTreeSet<String>,
    /// Where a range starts.
    anchor: Option<String>,
    filter: String,
    /// A flag's name while the user changes it.
    renaming: Option<(String, String)>,
    before: Option<FlagEdits>,
    window: Option<Window>,
}

impl View {
    pub fn set_known(&mut self, known: Known) {
        self.known = known;
        self.listed = None;
    }
}

/// What the page shows, kept until the flags or the filter change.
struct Listed {
    revision: u64,
    filter: String,
    flags: flags::Flags,
    shown: Vec<String>,
    invalid: Vec<String>,
    not_allowlisted: Vec<String>,
    unknown: usize,
    allowlisted: usize,
}

enum Window {
    /// Numbers the user has not added yet, by flag.
    Browse(BTreeMap<&'static str, i32>),
    Add(Add),
    Load(Load),
}

#[derive(Default)]
struct Add {
    is_json: bool,
    name: String,
    value: String,
    text: String,
    replaces: bool,
    error: Option<String>,
    was_shown: bool,
}

struct Load {
    sources: Vec<Source>,
    chosen: usize,
    replaces: bool,
}

fn look(status: Status) -> (&'static str, Color32, &'static str) {
    match status {
        Status::Invalid(reason) => ("[ ! ]", ERROR, reason),
        Status::Unknown => ("[ ? ]", WARNING, "Roblox has no flag with this name"),
        // `paint_mark` draws the check, which not every font has.
        Status::Allowlisted => ("[    ]", ACCENT_TEXT, "Roblox's own PC app accepts it too"),
        Status::Plain => ("", TEXT, ""),
    }
}

fn paint_mark(ui: &Ui, center: egui::Pos2, status: Status) {
    let (mark, color, _) = look(status);
    let font = egui::TextStyle::Body.resolve(ui.style());
    let align = egui::Align2::CENTER_CENTER;
    ui.painter().text(center, align, mark, font, color);
    if status == Status::Allowlisted {
        let points = [(-4.5, 0.5), (-1.5, 3.5), (4.5, -4.0)];
        let points = points.map(|(x, y)| center + egui::vec2(x, y)).to_vec();
        ui.painter().line(points, Stroke::new(2.0, color));
    }
}

/// A mark with what it means.
fn legend(ui: &mut Ui, status: Status, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (space, _) = ui.allocate_exact_size(egui::vec2(28.0, 20.0), egui::Sense::hover());
        paint_mark(ui, space.center(), status);
        ui.colored_label(look(status).1, text);
    });
}

fn name_id(name: &str) -> egui::Id {
    egui::Id::unique(("flag name", name))
}

/// A window's title, and its tabs or explanation below.
fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(18.0));
    ui.add_space(4.0);
}

fn tab(ui: &mut Ui, text: &str, is_open: bool) -> bool {
    let color = if is_open { Color32::WHITE } else { MUTED };
    let look = egui::Button::new(RichText::new(text).color(color))
        .fill(if is_open {
            CONTROL
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .min_size(BUTTON);
    let tab = ui.add(look);
    if is_open {
        let mut mark = tab.rect;
        mark.set_top(mark.bottom() - 2.0);
        ui.painter().rect_filled(mark, 0.0, ACCENT_TEXT);
    }
    tab.clicked()
}

impl TophatApp {
    fn load_known(&mut self, context: &egui::Context) {
        if std::mem::replace(&mut self.flags.asked_known, true) {
            return;
        }
        let (sender, context) = (self.sender.clone(), context.clone());
        std::thread::spawn(move || {
            let published = crate::runtime::client_settings::cache_file();
            let library = crate::install::library();
            let known = Known::load(&published, library.as_deref());
            let _ = sender.send(Message::Known(known));
            context.request_repaint();
        });
    }

    /// Remembers the flags for the undo button next to `note`.
    fn change_flags(&mut self, note: String, change: impl FnOnce(&mut Self)) {
        let before = self.files.flag_edits();
        change(self);
        self.flags.before = Some(before);
        self.note = Some(note);
    }

    fn delete_flags(&mut self, names: Vec<String>) {
        let note = format!("Deleted {}.", count(names.len(), "flag"));
        self.change_flags(note, |app| {
            for name in &names {
                app.files.set_flag(name, None);
                app.flags.selected.remove(name);
            }
        });
    }

    /// Roblox itself then shows which flags it took. Uses the selected ones, if any.
    fn show_flags_in_game(&mut self, flags: &flags::Flags, is_shown: bool) {
        if is_shown {
            self.files.set_flag(flags::SHOW_FLAGS, None);
            self.note = Some("Roblox no longer shows your flags.".to_string());
            return;
        }
        let names = match self.flags.selected.is_empty() {
            true => flags::shown_in_game(flags.keys()),
            false => flags::shown_in_game(self.flags.selected.iter()),
        };
        let note = "Roblox shows them with their values at the next launch.";
        self.change_flags(note.to_string(), |app| {
            app.files.set_flag(flags::SHOW_FLAGS, Some(names));
        });
    }

    fn browse_window(&mut self, ui: &mut Ui, numbers: &mut BTreeMap<&'static str, i32>) -> bool {
        title(ui, "Suggested flags");
        let flags = self.files.flags();
        let scroll = egui::ScrollArea::vertical().max_height(400.0);
        scroll.auto_shrink([false, true]).show(ui, |ui| {
            for (group, suggestions) in flag_catalog::GROUPS {
                ui.add_space(8.0);
                ui.label(RichText::new(*group).size(16.0));
                for suggestion in *suggestions {
                    ui.add_space(6.0);
                    self.suggestion_row(ui, suggestion, &flags, numbers);
                }
            }
        });
        ui.add_space(8.0);
        !alone(ui, |ui| button(ui, "Close")).clicked()
    }

    fn suggestion_row(
        &mut self,
        ui: &mut Ui,
        suggestion: &'static Suggestion,
        flags: &flags::Flags,
        numbers: &mut BTreeMap<&'static str, i32>,
    ) {
        let names = suggestion.names;
        let mut chosen: Option<Option<Vec<String>>> = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(300.0);
                ui.label(suggestion.label).on_hover_text(names.join("\n"));
                if !suggestion.hint.is_empty() {
                    muted(ui, suggestion.hint);
                }
            });
            match &suggestion.offer {
                Offer::Choices(choices) => {
                    for (label, values) in *choices {
                        let mut pairs = names.iter().zip(*values);
                        let is_set = pairs.all(|(name, value)| {
                            let stored = flags.get(*name);
                            stored.is_some_and(|stored| stored.eq_ignore_ascii_case(value))
                        });
                        if ui.selectable_label(is_set, *label).clicked() {
                            let values = values.iter().map(|value| value.to_string());
                            chosen = Some((!is_set).then(|| values.collect()));
                        }
                    }
                }
                Offer::Number {
                    minimum,
                    maximum,
                    usual,
                } => {
                    let stored = flags.get(names[0]);
                    let current = stored.and_then(|value| value.parse().ok());
                    let mut number =
                        current.unwrap_or_else(|| *numbers.get(names[0]).unwrap_or(usual));
                    let field = egui::DragValue::new(&mut number).range(*minimum..=*maximum);
                    if ui.add(field).changed() {
                        numbers.insert(names[0], number);
                        if stored.is_some() {
                            chosen = Some(Some(vec![number.to_string()]));
                        }
                    }
                    if ui.selectable_label(stored.is_some(), "On").clicked() {
                        chosen = Some(stored.is_none().then(|| vec![number.to_string()]));
                    }
                }
            }
        });
        let Some(values) = chosen else {
            return;
        };
        self.change_flags(format!("Changed “{}”.", suggestion.label), |app| {
            for (index, name) in names.iter().enumerate() {
                let value = values.as_ref().map(|values| values[index].clone());
                app.files.set_flag(name, value);
            }
        });
    }

    pub fn add_import(&mut self, import: Import, replaces: bool) {
        let mut note = format!("Added {}", count(import.flags.len(), "flag"));
        if import.skipped > 0 {
            let skipped = count(import.skipped, "entry").replace("entrys", "entries");
            note += &format!(" and skipped {skipped} with no usable value");
        }
        self.flags.window = None;
        self.change_flags(note + ".", |app| {
            app.files.add_flags(&import.flags, replaces);
        });
    }

    /// Gives a flag the name the user typed.
    pub fn finish_rename(&mut self) {
        let Some((old, new)) = self.flags.renaming.take() else {
            return;
        };
        let new = new.trim().to_string();
        let flags = self.files.flags();
        let Some(value) = flags.get(&old).filter(|_| new != old) else {
            return;
        };
        if new.is_empty() || flags.contains_key(&new) {
            self.flags.before = None;
            self.note = Some(match new.is_empty() {
                true => format!("{old} keeps its name, because the new one was empty."),
                false => format!("{old} keeps its name, because {new} is already in the list."),
            });
            return;
        }
        let value = value.clone();
        self.change_flags(format!("Renamed {old}."), |app| {
            app.files.set_flag(&old, None);
            app.files.set_flag(&new, Some(value));
            if app.flags.selected.remove(&old) {
                app.flags.selected.insert(new);
            }
        });
    }

    pub fn flags_page(&mut self, ui: &mut Ui) {
        self.load_known(ui.ctx());
        let listed = self.listed_flags();
        let flags = &listed.flags;

        ui.heading("Fast flags");
        muted(
            ui,
            "Roblox's hidden switches. Tophat passes on every flag, on the allowlist or not. A wrong one can break the game; delete it to go back.",
        );
        ui.add_space(4.0);
        self.flag_buttons(ui, &listed);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let field = text_field(&mut self.flags.filter).hint_text("Filter");
            ui.add(field.desired_width(200.0));
            if !flags.is_empty() {
                ui.label(count(flags.len(), "flag"));
            }
            for (number, status, name) in [
                (listed.invalid.len(), Status::Invalid(""), "invalid"),
                (listed.unknown, Status::Unknown, "not in Roblox"),
                (
                    listed.allowlisted,
                    Status::Allowlisted,
                    "on Roblox's PC allowlist",
                ),
            ] {
                if number > 0 {
                    legend(ui, status, &format!("{number} {name}"));
                }
            }
        });
        if let Some(note) = self.note.clone() {
            ui.horizontal(|ui| {
                ui.label(note);
                let undo = egui::Button::new(RichText::new("Undo").color(ACCENT_TEXT)).frame(false);
                if self.flags.before.is_some() && ui.add(undo).clicked() {
                    if let Some(before) = self.flags.before.take() {
                        self.files.restore_flags(before);
                    }
                    self.note = None;
                }
            });
        }
        if flags.is_empty() {
            ui.add_space(8.0);
            ui.label("No flags yet.");
            muted(
                ui,
                "Add one, paste a list or take them over from another launcher.",
            );
        } else if listed.shown.is_empty() {
            ui.label("No flag matches the filter.");
        } else {
            self.flag_table(ui, flags, &listed.shown);
        }
        self.flag_keys(ui, &listed.shown);
    }

    fn listed_flags(&mut self) -> Rc<Listed> {
        let revision = self.files.flag_revision();
        let filter = self.flags.filter.trim().to_lowercase();
        if let Some(listed) = &self.flags.listed {
            if listed.revision == revision && listed.filter == filter {
                return listed.clone();
            }
        }
        let flags = self.files.flags();
        let mut listed = Listed {
            revision,
            filter,
            shown: Vec::new(),
            invalid: Vec::new(),
            not_allowlisted: Vec::new(),
            unknown: 0,
            allowlisted: 0,
            flags: Default::default(),
        };
        for (name, value) in &flags {
            match flags::status(name, value, &self.flags.known) {
                Status::Invalid(_) => listed.invalid.push(name.clone()),
                Status::Unknown => listed.unknown += 1,
                Status::Allowlisted => listed.allowlisted += 1,
                _ => {}
            }
            if !flags::is_allowlisted(name) {
                listed.not_allowlisted.push(name.clone());
            }
            if name.to_lowercase().contains(&listed.filter) {
                listed.shown.push(name.clone());
            }
        }
        self.flags.selected.retain(|name| flags.contains_key(name));
        listed.flags = flags;
        let listed = Rc::new(listed);
        self.flags.listed = Some(listed.clone());
        listed
    }

    fn flag_buttons(&mut self, ui: &mut Ui, listed: &Listed) {
        let flags = &listed.flags;
        let can_pick = !self.has_dialog;
        let when = |ui: &mut Ui, is_on: bool, text: &str| {
            let look = egui::Button::new(text).min_size(BUTTON);
            ui.add_enabled(is_on, look).clicked()
        };
        let has_any = !flags.is_empty();
        ui.horizontal_wrapped(|ui| {
            if primary_button(ui, "Add new…").clicked() {
                self.flags.window = Some(Window::Add(Add::default()));
            }
            if button(ui, "Suggestions…").clicked() {
                self.flags.window = Some(Window::Browse(BTreeMap::new()));
            }
            if when(ui, can_pick, "Import JSON") {
                self.pick_file(ui.ctx(), Purpose::ImportFlags { replaces: false });
            }
            if when(ui, can_pick && has_any, "Export JSON") {
                self.pick_file(ui.ctx(), Purpose::ExportFlags);
            }
            if when(ui, has_any, "Copy JSON") {
                ui.ctx().copy_text(flags::to_json(flags));
                self.flags.before = None;
                self.note = Some(format!("Copied {}.", count(flags.len(), "flag")));
            }
            if button(ui, "Load from…").clicked() {
                self.flags.window = Some(Window::Load(Load {
                    sources: flags::sources(),
                    chosen: 0,
                    replaces: false,
                }));
            }
        });
        ui.horizontal_wrapped(|ui| {
            if when(ui, !self.flags.selected.is_empty(), "Delete selected") {
                self.delete_flags(self.flags.selected.iter().cloned().collect());
            }
            let is_shown = flags.contains_key(flags::SHOW_FLAGS);
            let text = if is_shown {
                "Hide in Roblox"
            } else {
                "Show in Roblox"
            };
            if when(ui, has_any, text) {
                self.show_flags_in_game(flags, is_shown);
            }
            if when(ui, has_any, "Delete all") {
                self.delete_flags(flags.keys().cloned().collect());
            }
            for (text, names) in [
                ("Clear invalid", &listed.invalid),
                ("Clear non-allowlisted", &listed.not_allowlisted),
            ] {
                if when(ui, !names.is_empty(), text) {
                    self.delete_flags(names.clone());
                }
            }
        });
    }

    fn flag_table(&mut self, ui: &mut Ui, flags: &flags::Flags, shown: &[String]) {
        let line = Stroke::new(1.0, LINE);
        let width = ui.available_width();
        ui.add_space(4.0);
        let (header, _) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
        for (text, left) in [
            ("Name", header.left() + MARK_COLUMN + 8.0),
            ("Value", header.right() - VALUE_COLUMN - 8.0),
        ] {
            let at = egui::pos2(left, header.center().y);
            let font = egui::TextStyle::Small.resolve(ui.style());
            ui.painter()
                .text(at, egui::Align2::LEFT_CENTER, text, font, MUTED);
        }
        ui.painter().hline(header.x_range(), header.bottom(), line);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .id_salt("flags")
            .auto_shrink([false, false])
            .show_rows(ui, ROW, shown.len(), |ui, rows| {
                for name in &shown[rows] {
                    self.flag_row(ui, name, &flags[name], shown);
                }
            });
        let is_typing = |old: &str| ui.memory(|memory| memory.has_focus(name_id(old)));
        if self
            .flags
            .renaming
            .as_ref()
            .is_some_and(|(old, _)| !is_typing(old))
        {
            self.finish_rename();
        }
    }

    fn flag_row(&mut self, ui: &mut Ui, name: &str, value: &str, shown: &[String]) {
        let size = egui::vec2(ui.available_width(), ROW);
        let (row, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        if self.flags.selected.contains(name) {
            ui.painter()
                .rect_filled(row, CornerRadius::same(4), SELECTED);
        }
        let mut typed = match &self.flags.renaming {
            Some((old, new)) if old == name => new.clone(),
            _ => name.to_string(),
        };
        let status = flags::status(typed.trim(), value, &self.flags.known);
        let (_, color, reason) = look(status);
        let center = egui::pos2(row.left() + MARK_COLUMN / 2.0, row.center().y);
        paint_mark(ui, center, status);
        let cells = row.shrink2(egui::vec2(8.0, 2.0));
        let layout = Layout::left_to_right(Align::Center);
        let builder = egui::UiBuilder::new()
            .max_rect(cells)
            .layout(layout)
            .id_salt(name);
        let fields = &mut ui.new_child(builder);
        fields.add_space(MARK_COLUMN - 8.0);
        let name_width = cells.width() - MARK_COLUMN - VALUE_COLUMN - 8.0;
        let field = text_field(&mut typed)
            .id(name_id(name))
            .font(egui::TextStyle::Monospace)
            .text_color(color)
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 8)))
            .desired_width(name_width - 16.0);
        let mut edited = fields.add(field);
        if !reason.is_empty() {
            edited = edited.on_hover_text(reason);
        }
        if edited.changed() {
            self.flags.renaming = Some((name.to_string(), typed));
        }
        let mut value = value.to_string();
        let field = text_field(&mut value)
            .id(egui::Id::unique(("flag value", name)))
            .font(egui::TextStyle::Monospace)
            .desired_width(VALUE_COLUMN - 24.0);
        if fields.add(field).labelled_by(edited.id).changed() {
            self.files.set_flag(name, Some(value));
        }

        let (clicked, modifiers) =
            ui.input(|input| (input.pointer.primary_clicked(), input.modifiers));
        if !clicked || !ui.rect_contains_pointer(row) {
            return;
        }
        let picks_many = modifiers.command || modifiers.shift;
        let view = &mut self.flags;
        if modifiers.shift {
            let at = |wanted: &str| shown.iter().position(|name| name == wanted);
            let end = at(name).unwrap_or(0);
            let start = view.anchor.as_deref().and_then(at).unwrap_or(end);
            if !modifiers.command {
                view.selected.clear();
            }
            let range = start.min(end)..=start.max(end);
            view.selected.extend(shown[range].iter().cloned());
        } else {
            if !modifiers.command {
                view.selected.clear();
            }
            if !view.selected.remove(name) {
                view.selected.insert(name.to_string());
            }
            view.anchor = Some(name.to_string());
        }
        if picks_many {
            // The click was not meant for the text below it.
            ui.memory_mut(|memory| memory.stop_text_input());
        }
    }

    fn flag_keys(&mut self, ui: &mut Ui, shown: &[String]) {
        let is_typing = ui.ctx().text_edit_focused();
        if is_typing || self.flags.window.is_some() {
            return;
        }
        let (all, delete, escape) = ui.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::COMMAND, Key::A),
                input.key_pressed(Key::Delete),
                input.key_pressed(Key::Escape),
            )
        });
        if all {
            self.flags.selected.extend(shown.iter().cloned());
        }
        if escape {
            self.flags.selected.clear();
        }
        if delete && !self.flags.selected.is_empty() {
            self.delete_flags(self.flags.selected.iter().cloned().collect());
        }
    }

    /// The window over the page, if one is open.
    pub fn flag_window(&mut self, context: &egui::Context) {
        let Some(mut window) = self.flags.window.take() else {
            return;
        };
        let mut stays = true;
        let modal = dialog(context, "flag window").show(context, |ui| {
            ui.set_width(540.0);
            match &mut window {
                Window::Browse(numbers) => stays = self.browse_window(ui, numbers),
                Window::Add(add) => stays = self.add_window(ui, add),
                Window::Load(load) => stays = self.load_window(ui, load),
            }
        });
        if stays && !modal.should_close() {
            self.flags.window = Some(window);
        }
    }

    /// Returns whether the window stays open.
    fn add_window(&mut self, ui: &mut Ui, add: &mut Add) -> bool {
        title(ui, "Add fast flags");
        ui.horizontal(|ui| {
            for (text, is_json) in [("One flag", false), ("From JSON", true)] {
                if tab(ui, text, add.is_json == is_json) {
                    (add.is_json, add.error) = (is_json, None);
                }
            }
        });
        ui.add_space(8.0);
        let mut confirms = false;
        if add.is_json {
            let label = ui.label("Paste flags, or open a .json or .txt file");
            egui::ScrollArea::vertical()
                .max_height(220.0)
                .show(ui, |ui| {
                    let field = egui::TextEdit::multiline(&mut add.text)
                        .font(egui::TextStyle::Monospace)
                        .hint_text("{\n  \"FFlagDebugSkyGray\": \"True\"\n}")
                        .margin(egui::Margin::same(8))
                        .desired_rows(10)
                        .desired_width(f32::INFINITY);
                    ui.add(field).labelled_by(label.id);
                });
            muted(
                ui,
                "Comments, missing commas and lists without braces are fine.",
            );
            ui.checkbox(&mut add.replaces, "Replace the flags I have now");
        } else {
            for (text, value, hint) in [
                ("Name", &mut add.name, "FFlagDebugSkyGray"),
                ("Value", &mut add.value, "True"),
            ] {
                let label = ui.label(text);
                let field = text_field(value)
                    .hint_text(hint)
                    .font(egui::TextStyle::Monospace);
                let field = ui
                    .add(field.desired_width(f32::INFINITY))
                    .labelled_by(label.id);
                if !std::mem::replace(&mut add.was_shown, true) {
                    field.request_focus();
                }
                confirms |= field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            }
            let (name, value) = (add.name.trim(), add.value.trim());
            if !name.is_empty() && !value.is_empty() {
                let status = flags::status(name, value, &self.flags.known);
                if status != Status::Plain {
                    legend(ui, status, look(status).2);
                }
            }
        }
        if let Some(error) = &add.error {
            ui.colored_label(ERROR, error);
        }
        ui.add_space(8.0);
        let mut stays = true;
        ui.horizontal(|ui| {
            confirms |=
                primary_button(ui, if add.is_json { "Add flags" } else { "Add flag" }).clicked();
            if add.is_json {
                let open = egui::Button::new("Open file…").min_size(BUTTON);
                if ui.add_enabled(!self.has_dialog, open).clicked() {
                    let replaces = add.replaces;
                    self.pick_file(ui.ctx(), Purpose::ImportFlags { replaces });
                    stays = false;
                }
            }
            stays &= !button(ui, "Cancel").clicked();
        });
        if !confirms {
            return stays;
        }
        if add.is_json {
            match flags::parse(&add.text) {
                Ok(import) => self.add_import(import, add.replaces),
                Err(error) => {
                    add.error = Some(format!("Nothing was added: {error}."));
                    return true;
                }
            }
        } else {
            let name = add.name.trim().to_string();
            if name.is_empty() {
                add.error = Some("Enter a name first.".to_string());
                return true;
            }
            let value = add.value.trim().to_string();
            self.change_flags(format!("Added {name}."), |app| {
                app.files.set_flag(&name, Some(value));
            });
        }
        false
    }

    fn load_window(&mut self, ui: &mut Ui, load: &mut Load) -> bool {
        title(ui, "Load flags from another launcher");
        if load.sources.is_empty() {
            ui.label("No launcher with fast flags was found on this computer.");
            muted(
                ui,
                "Tophat looks for Bloxstrap, Corestrap, Fishstrap, Froststrap, Voidstrap, Ruststrap, Sober, Vinegar, Nightcap, Mocktail and Roblox itself. Import JSON opens files from elsewhere.",
            );
            ui.add_space(8.0);
            return !alone(ui, |ui| button(ui, "Close")).clicked();
        }
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                for (index, source) in load.sources.iter().enumerate() {
                    let text = format!("{} ({})", source.name, count(source.flags.len(), "flag"));
                    ui.radio_value(&mut load.chosen, index, text)
                        .on_hover_text(source.file.display().to_string());
                }
            });
        if let Some(source) = load.sources.get(load.chosen) {
            muted(ui, source.file.display().to_string());
        }
        ui.checkbox(&mut load.replaces, "Replace the flags I have now");
        ui.add_space(8.0);
        let mut stays = true;
        ui.horizontal(|ui| {
            if primary_button(ui, "Load flags").clicked() {
                let flags = load.sources[load.chosen].flags.clone();
                self.add_import(Import { flags, skipped: 0 }, load.replaces);
                stays = false;
            }
            stays &= !button(ui, "Cancel").clicked();
        });
        stays
    }
}
