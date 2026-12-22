// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! The profiles page: saves, loads and shares flags and settings.

use std::path::Path;

use eframe::egui::{self, Align, Key, Layout, RichText, Stroke, Ui};

use super::{
    button, count, muted, primary_button, text_field, Purpose, TophatApp, ACTION, BUTTON, LINE,
};
use crate::profiles::{self, Profile};

pub struct View {
    list: Vec<(String, Profile)>,
    name: String,
    has_flags: bool,
    has_settings: bool,
    /// Asked for once, and deleted when asked again.
    deleting: Option<String>,
}

impl Default for View {
    fn default() -> View {
        View {
            list: Vec::new(),
            name: String::new(),
            has_flags: true,
            has_settings: true,
            deleting: None,
        }
    }
}

impl View {
    pub fn open(&mut self) {
        self.list = profiles::list(&profiles::folder());
        self.deleting = None;
    }
}

enum Action {
    Load,
    Update,
    Export,
    AskDelete,
    Delete,
}

fn small_button(ui: &mut Ui, text: &str, is_enabled: bool) -> egui::Response {
    ui.add_enabled(is_enabled, egui::Button::new(text).min_size(ACTION))
}

impl TophatApp {
    pub fn import_profile(&mut self, file: &Path) {
        match profiles::import(&profiles::folder(), file) {
            Ok(name) => self.note = Some(format!("Imported “{name}”. Load it to use it.")),
            Err(error) => self.report(Err(error)),
        }
        self.profiles.open();
    }

    pub fn export_profile(&self, name: &str, file: &Path) -> Result<(), String> {
        let profile = self.profiles.list.iter().find(|(one, _)| one == name);
        profile.map_or(Ok(()), |(_, profile)| profiles::write(file, profile))
    }

    fn save_profile(&mut self) {
        self.finish_rename();
        let view = &self.profiles;
        let profile = Profile {
            flags: view.has_flags.then(|| self.files.flags()),
            settings: view.has_settings.then(|| self.files.values()),
        };
        let name = view.name.trim().to_string();
        match profiles::save(&profiles::folder(), &name, &profile) {
            Ok(()) => {
                self.note = Some(format!("Saved “{name}”."));
                self.profiles.name.clear();
                self.profiles.open();
            }
            Err(error) => self.report(Err(error)),
        }
    }

    /// The current flags and settings, as far as `profile` keeps them.
    fn updated(&self, profile: &Profile) -> Profile {
        Profile {
            flags: profile.flags.as_ref().map(|_| self.files.flags()),
            settings: profile.settings.as_ref().map(|_| self.files.values()),
        }
    }

    fn update_profile(&mut self, name: &str, profile: &Profile) {
        match profiles::save(&profiles::folder(), name, &self.updated(profile)) {
            Ok(()) => self.note = Some(format!("Updated “{name}” to what you have now.")),
            Err(error) => self.report(Err(error)),
        }
        self.profiles.open();
    }

    fn load_profile(&mut self, name: &str, profile: &Profile) {
        let mut unused = 0;
        if let Some(flags) = &profile.flags {
            self.files.add_flags(flags, true);
        }
        if let Some(settings) = &profile.settings {
            unused = self.files.set_values(settings);
        }
        let mut note = match self.files.edit_count() {
            0 => format!("“{name}” is what you have already."),
            _ => format!("Loaded “{name}”. Save the changes to use it."),
        };
        if unused > 0 {
            note += &format!(" {} did not fit this version.", count(unused, "setting"));
        }
        self.note = Some(note);
    }

    pub fn profiles_page(&mut self, ui: &mut Ui) {
        ui.heading("Profiles");
        muted(
            ui,
            "Keep several sets of fast flags and settings, and share them as files.",
        );
        ui.add_space(8.0);
        ui.label(RichText::new("Save what you have now").size(18.0));
        ui.horizontal_wrapped(|ui| {
            let label = ui.label("Name");
            let field = ui
                .add(text_field(&mut self.profiles.name).desired_width(200.0))
                .labelled_by(label.id);
            ui.checkbox(&mut self.profiles.has_flags, "Fast flags");
            ui.checkbox(&mut self.profiles.has_settings, "Settings");
            let view = &self.profiles;
            let can_save = !view.name.trim().is_empty() && (view.has_flags || view.has_settings);
            let is_there = profiles::exists(&profiles::folder(), &view.name);
            let text = if is_there {
                "Overwrite"
            } else {
                "Save profile"
            };
            let save = ui.add_enabled(can_save, egui::Button::new(text).min_size(BUTTON));
            let enters = field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            if save.clicked() || (enters && can_save && !is_there) {
                self.save_profile();
            }
        });
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Your profiles").size(18.0));
            let import = egui::Button::new("Import profile").min_size(BUTTON);
            if ui.add_enabled(!self.has_dialog, import).clicked() {
                self.pick_file(ui.ctx(), Purpose::ImportProfile);
            }
        });
        if let Some(note) = &self.note {
            ui.label(note);
        }
        if self.profiles.list.is_empty() {
            muted(
                ui,
                "None yet. A list of fast flags can be imported as a profile too.",
            );
        }
        let mut action = None;
        for (index, (name, profile)) in self.profiles.list.iter().enumerate() {
            let top = ui.cursor().top();
            ui.painter()
                .hline(ui.max_rect().x_range(), top, Stroke::new(1.0, LINE));
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 56.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.set_min_height(56.0);
                    if self.profiles.deleting.as_ref() == Some(name) {
                        if button(ui, "Delete for good").clicked() {
                            action = Some((index, Action::Delete));
                        }
                    } else if small_button(ui, "Delete", true).clicked() {
                        action = Some((index, Action::AskDelete));
                    }
                    if small_button(ui, "Export", !self.has_dialog).clicked() {
                        action = Some((index, Action::Export));
                    }
                    let differs = self.updated(profile) != *profile;
                    let update = small_button(ui, "Update", differs)
                        .on_hover_text("Replaces what is in this profile with what you have now.")
                        .on_disabled_hover_text("This profile is what you have now.");
                    if update.clicked() {
                        action = Some((index, Action::Update));
                    }
                    if primary_button(ui, "Load").clicked() {
                        action = Some((index, Action::Load));
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(egui::Label::new(name).truncate());
                        muted(ui, profile.summary());
                    });
                },
            );
        }
        let Some((index, action)) = action else {
            return;
        };
        let (name, profile) = self.profiles.list[index].clone();
        match action {
            Action::Update => self.update_profile(&name, &profile),
            Action::Load => self.load_profile(&name, &profile),
            Action::Export => self.pick_file(ui.ctx(), Purpose::ExportProfile(name)),
            Action::AskDelete => self.profiles.deleting = Some(name),
            Action::Delete => {
                let result = profiles::delete(&profiles::folder(), &name);
                self.report(result.map(|()| None));
                self.note = Some(format!("Deleted “{name}”."));
                self.profiles.open();
            }
        }
    }
}
