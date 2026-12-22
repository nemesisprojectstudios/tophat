// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Tophat's window: starts and installs Roblox, and edits every setting in
//! `settings.rs`. A navigation panel, pages and a bottom action bar, as in
//! Ruststrap. One accent color marks state and nothing else.

mod flags;
mod profiles;

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, RichText, Stroke,
    TextStyle, Ui,
};

use crate::history::{self, PastServer};
use crate::settings::{self, Files, Group, Kind, Section, Setting};
use crate::{config, desktop, install, logger, memory, paths, progress, roblox_settings};

const BACKGROUND: Color32 = Color32::from_rgb(0x19, 0x1a, 0x1b);
const PANEL: Color32 = Color32::from_rgb(0x12, 0x13, 0x14);
const CONTROL: Color32 = Color32::from_rgb(0x2b, 0x2d, 0x2f);
const CONTROL_HOVERED: Color32 = Color32::from_rgb(0x38, 0x3b, 0x3d);
const FIELD: Color32 = Color32::from_rgb(0x0f, 0x10, 0x11);
const LINE: Color32 = Color32::from_rgb(0x2e, 0x30, 0x32);
const BORDER: Color32 = Color32::from_rgb(0x6c, 0x70, 0x74);
const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe7, 0xe8);
const MUTED: Color32 = Color32::from_rgb(0xa3, 0xa7, 0xab);
const ACCENT: Color32 = Color32::from_rgb(0x2c, 0x7a, 0x4b);
const ACCENT_TEXT: Color32 = Color32::from_rgb(0x7c, 0xc9, 0x98);
const WARNING: Color32 = Color32::from_rgb(0xe3, 0xb3, 0x5a);
const ERROR: Color32 = Color32::from_rgb(0xf0, 0x8a, 0x80);

const BUTTON: egui::Vec2 = egui::vec2(132.0, 34.0);
/// Four of these share the bottom bar with a message.
const ACTION: egui::Vec2 = egui::vec2(88.0, 34.0);
const CONTROL_COLUMN: f32 = 260.0;
const CONTENT_WIDTH: f32 = 760.0;
const LOG_BYTES: u64 = 64 * 1024;
const POLL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Play,
    Tophat,
    Roblox,
    Flags,
    Profiles,
    Log,
    About,
}

const PAGES: [(Page, &str); 7] = [
    (Page::Play, "Play"),
    (Page::Tophat, "Tophat settings"),
    (Page::Roblox, "Roblox settings"),
    (Page::Flags, "Fast flags"),
    (Page::Profiles, "Profiles"),
    (Page::Log, "Log"),
    (Page::About, "About"),
];

enum Message {
    Installed(Result<String, String>),
    Picked(Purpose, PathBuf),
    /// The file dialog was closed without a choice.
    PickedNothing,
    Known(crate::flags::Known),
    Updates([String; 2]),
}

/// What a picked file is for.
#[derive(Clone)]
enum Purpose {
    ImportSettings,
    ExportSettings,
    ImportFlags { replaces: bool },
    ExportFlags,
    ImportProfile,
    ExportProfile(String),
}

enum Notice {
    Done(String),
    Failed(String),
}

fn style(context: &egui::Context) {
    context.set_theme(egui::ThemePreference::Dark);
    context.all_styles_mut(|style| {
        let font = |size| FontId::new(size, FontFamily::Proportional);
        style.text_styles = [
            (TextStyle::Heading, font(24.0)),
            (TextStyle::Body, font(15.0)),
            (TextStyle::Button, font(15.0)),
            (TextStyle::Small, font(13.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.icon_width = 20.0;
        style.spacing.icon_width_inner = 12.0;
        style.spacing.slider_width = 130.0;
        style.spacing.combo_width = 170.0;
        // egui's scroll fade paints a band over the content.
        style.spacing.scroll.fade.strength = 0.0;
        let visuals = &mut style.visuals;
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = BACKGROUND;
        visuals.window_stroke = Stroke::new(1.0, LINE);
        visuals.extreme_bg_color = FIELD;
        visuals.faint_bg_color = PANEL;
        visuals.weak_text_color = Some(MUTED);
        visuals.warn_fg_color = WARNING;
        visuals.error_fg_color = ERROR;
        visuals.hyperlink_color = ACCENT_TEXT;
        visuals.selection.bg_fill = ACCENT;
        visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.slider_trailing_fill = true;
        style.spacing.window_margin = Margin::same(20);
        let visuals = &mut style.visuals;
        visuals.window_shadow = egui::Shadow::NONE;
        visuals.popup_shadow = egui::Shadow::NONE;
        let widgets = &mut visuals.widgets;
        for (widget, fill, border, text) in [
            (&mut widgets.noninteractive, BACKGROUND, LINE, TEXT),
            (&mut widgets.inactive, CONTROL, BORDER, TEXT),
            (&mut widgets.hovered, CONTROL_HOVERED, MUTED, Color32::WHITE),
            (&mut widgets.active, CONTROL, ACCENT_TEXT, Color32::WHITE),
            (&mut widgets.open, CONTROL_HOVERED, MUTED, Color32::WHITE),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.0, border);
            widget.fg_stroke = Stroke::new(1.5, text);
            widget.corner_radius = CornerRadius::same(4);
            widget.expansion = 0.0;
        }
    });
}

/// Opens the window, and a link in Roblox once that is up to date.
pub fn run(link: Option<String>) {
    // the graphics driver's set-up peak is handed back while the first
    // frame is still being drawn; see memory.rs
    memory::trim_after_graphics_setup();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("tophat")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([880.0, 460.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Tophat",
        options,
        Box::new(|creation| {
            style(&creation.egui_ctx);
            let mut app = TophatApp::new();
            if let Some(link) = link {
                app.play(&creation.egui_ctx, link);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        logger::error(&format!("UI failed: {e}"));
        eprintln!("UI error: {e}");
        std::process::exit(1);
    }
}

/// Wakes the window once Roblox has ended, so it can sleep until then.
#[cfg(unix)]
fn repaint_after(game: &Child, context: egui::Context) {
    let process = game.id();
    std::thread::spawn(move || {
        let mut ended: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // Leaves the exit status for `Child::try_wait`.
        let options = libc::WEXITED | libc::WNOWAIT;
        while unsafe { libc::waitid(libc::P_PID, process, &mut ended, options) } != 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
        context.request_repaint();
    });
}

fn button(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(text).min_size(BUTTON))
}

/// A button on its own line, with its text centered like in a row of them.
fn alone<T>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> T) -> T {
    ui.horizontal(add).inner
}

fn primary_button(ui: &mut Ui, text: &str) -> egui::Response {
    let text = RichText::new(text).color(Color32::WHITE);
    let look = egui::Button::new(text).fill(ACCENT);
    ui.add(look.stroke(Stroke::new(1.0, ACCENT)).min_size(BUTTON))
}

fn dialog(context: &egui::Context, name: &str) -> egui::Modal {
    let frame = egui::Frame::popup(&context.global_style()).inner_margin(Margin::same(20));
    egui::Modal::new(egui::Id::unique(name)).frame(frame)
}

fn text_field(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(Margin::symmetric(8, 8))
}

/// "1 flag", "2 flags".
fn count(number: usize, what: &str) -> String {
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {what}{end}")
}

fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).small().color(MUTED));
}

/// A number without needless digits, as it goes into a file.
fn number_text(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The control for one setting. Returns the new value once it changes.
fn control(ui: &mut Ui, setting: &Setting, value: &str) -> Option<String> {
    let number = value.replace(',', ".").parse::<f64>().unwrap_or(0.0);
    match setting.kind {
        Kind::Switch(on, off) => {
            let mut is_on = value.eq_ignore_ascii_case(on);
            let changed = ui.checkbox(&mut is_on, "").changed();
            changed.then(|| if is_on { on } else { off }.to_string())
        }
        Kind::Text(example, is_valid) => {
            let mut text = value.to_string();
            let is_wrong = !text.is_empty() && !is_valid(&text);
            let field = egui::TextEdit::singleline(&mut text)
                .hint_text(example)
                .desired_width(180.0)
                .text_color_opt(is_wrong.then_some(ERROR));
            ui.add(field).changed().then_some(text)
        }
        Kind::Choice(options) => {
            let selected = options.iter().find(|(_, option)| *option == value);
            let mut chosen = value;
            egui::ComboBox::from_id_salt(setting.label)
                .selected_text(selected.map_or(value, |(name, _)| name))
                .show_ui(ui, |ui| {
                    for (name, option) in options {
                        ui.selectable_value(&mut chosen, option, *name);
                    }
                });
            (chosen != value).then(|| chosen.to_string())
        }
        Kind::Slider {
            maximum,
            step,
            lowest,
        } => {
            let mut number = number.clamp(0.0, maximum);
            let slider = egui::Slider::new(&mut number, 0.0..=maximum)
                .step_by(step)
                .custom_formatter(move |number, _| match lowest {
                    Some(name) if number == 0.0 => name.to_string(),
                    _ => number_text(number),
                });
            let changed = ui.add(slider).changed();
            changed.then(|| number_text(number))
        }
        Kind::Number {
            maximum,
            step,
            zero,
            unit,
        } => {
            let mut number = number.clamp(0.0, maximum);
            let field = egui::DragValue::new(&mut number)
                .range(0.0..=maximum)
                .speed(step)
                .custom_formatter(move |number, _| match zero {
                    Some((_, name)) if number == 0.0 => name.to_string(),
                    _ => number_text(number) + unit,
                })
                .custom_parser(move |text| {
                    let digits = |c: &char| c.is_ascii_digit() || matches!(c, '.' | ',');
                    let digits: String = text.trim().chars().take_while(digits).collect();
                    let is_zero = zero.is_some_and(|(_, name)| name.eq_ignore_ascii_case(text));
                    if is_zero {
                        return Some(0.0);
                    }
                    digits.replace(',', ".").parse().ok()
                });
            let field = ui.add_sized([110.0, 32.0], field);
            let changed = field.on_hover_text("Drag, or click to type").changed();
            changed.then(|| match zero {
                Some((stored, _)) if number == 0.0 => stored.to_string(),
                _ => number_text(number),
            })
        }
    }
}

fn setting_row(ui: &mut Ui, files: &mut Files, setting: &'static Setting) {
    const GAP: f32 = 2.0;
    let value = files.get(setting);
    let is_edited = files.is_edited(setting);
    let width = ui.available_width();
    let text_width = width - CONTROL_COLUMN - 16.0;
    let height = |style: TextStyle, text: &str| {
        let font = style.resolve(ui.style());
        let text = text.to_string();
        ui.painter().layout(text, font, TEXT, text_width).size().y
    };
    let mut text_height = height(TextStyle::Body, setting.label);
    if !setting.hint.is_empty() {
        text_height += GAP + height(TextStyle::Small, setting.hint);
    }
    let size = egui::vec2(width, text_height.max(34.0) + 16.0);
    let (row, _) = ui.allocate_exact_size(size, egui::Sense::hover());

    let text = egui::Rect::from_min_size(
        egui::pos2(row.left(), row.center().y - text_height / 2.0),
        egui::vec2(text_width, text_height),
    );
    let texts = &mut ui.new_child(egui::UiBuilder::new().max_rect(text));
    texts.spacing_mut().item_spacing.y = GAP;
    let label = texts.label(setting.label);
    if !setting.hint.is_empty() {
        muted(texts, setting.hint);
    }

    let mut controls = row;
    controls.set_left(row.right() - CONTROL_COLUMN);
    let layout = Layout::left_to_right(Align::Center);
    let builder = egui::UiBuilder::new().max_rect(controls).layout(layout);
    let ui = &mut ui.new_child(builder);
    let control = ui.scope(|ui| control(ui, setting, &value));
    control.response.labelled_by(label.id);
    if let Some(value) = control.inner {
        files.set(setting, value);
    }
    let undo = egui::Button::new(RichText::new("Undo").small().color(ACCENT_TEXT));
    if is_edited
        && ui
            .add(undo.frame(false))
            .on_hover_text("Go back to the saved value")
            .clicked()
    {
        files.undo(setting);
    }
}

fn group_row(ui: &mut Ui, files: &mut Files, group: &'static Group) {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.set_min_height(34.0);
        let cell = |ui: &mut Ui, width: f32, add: &mut dyn FnMut(&mut Ui) -> egui::Response| {
            let layout = Layout::left_to_right(Align::Center);
            let response = ui.allocate_ui_with_layout(egui::vec2(width, 34.0), layout, |ui| {
                ui.set_min_width(width);
                add(ui)
            });
            response.inner
        };
        let label = cell(ui, 96.0, &mut |ui| ui.label(group.label));
        ui.horizontal_wrapped(|ui| {
            for (name, setting) in group.switches {
                let mut is_on = files.get(setting) == "true";
                let is_edited = files.is_edited(setting);
                let color = if is_edited { ACCENT_TEXT } else { TEXT };
                let name = RichText::new(*name).color(color);
                let switch = cell(ui, 124.0, &mut |ui| ui.checkbox(&mut is_on, name.clone()));
                if switch.labelled_by(label.id).changed() {
                    files.set(setting, is_on.to_string());
                }
            }
        });
    });
    ui.add_space(8.0);
}

/// Rows whose name or explanation contains `search`. Returns whether any did.
fn sections(ui: &mut Ui, files: &mut Files, sections: &'static [Section], search: &str) -> bool {
    let mut has_any = false;
    for section in sections {
        let matches = |setting: &&Setting| {
            [setting.label, setting.hint, section.title]
                .iter()
                .any(|text| text.to_lowercase().contains(search))
        };
        let shown: Vec<_> = section.settings.iter().filter(matches).collect();
        let groups = section.groups.iter().filter(|group| {
            let switches = group.switches.iter().map(|(_, setting)| setting);
            group.label.to_lowercase().contains(search) || { switches }.any(|one| matches(&one))
        });
        let groups: Vec<_> = groups.collect();
        if shown.is_empty() && groups.is_empty() {
            continue;
        }
        ui.add_space(if has_any { 20.0 } else { 8.0 });
        has_any = true;
        ui.label(RichText::new(section.title).size(18.0));
        ui.add_space(2.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for group in groups {
                let line = Stroke::new(1.0, LINE);
                let top = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), top, line);
                group_row(ui, files, group);
            }
            for setting in shown {
                let line = Stroke::new(1.0, LINE);
                let top = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), top, line);
                setting_row(ui, files, setting);
            }
        });
    }
    has_any
}

/// The end of a log other processes write to.
fn log_tail(file: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(file)?;
        let start = file.metadata()?.len().saturating_sub(LOG_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(LOG_BYTES).read_to_end(&mut bytes)?;
        if start > 0 {
            let line = bytes.iter().position(|byte| *byte == b'\n');
            bytes.drain(..line.map_or(0, |end| end + 1));
        }
        Ok(bytes)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// What the last game was like, as the log reports it when a game ends.
fn last_game(log: &str) -> Option<&str> {
    log.lines()
        .rev()
        .find_map(|line| line.split_once("In the game: "))
        .map(|(_, report)| report)
}

struct TophatApp {
    page: Page,
    files: Files,
    search: String,
    notice: Option<Notice>,
    installed: Option<String>,
    is_installing: bool,
    is_checking: bool,
    #[cfg(target_os = "linux")]
    is_shown: bool,
    /// What the last look for updates found.
    updates: Option<[String; 2]>,
    /// A link to open once the installation is done; empty opens the home page.
    queued: Option<String>,
    game: Option<Child>,
    link: String,
    log: String,
    log_changed: Option<SystemTime>,
    polled: Option<Instant>,
    flags: flags::View,
    profiles: profiles::View,
    servers: Vec<PastServer>,
    shows_all_servers: bool,
    is_in_menu: bool,
    /// What just happened to the flags or profiles.
    note: Option<String>,
    has_dialog: bool,
    is_closing: bool,
    sender: mpsc::Sender<Message>,
    messages: mpsc::Receiver<Message>,
}

impl TophatApp {
    fn new() -> TophatApp {
        let (sender, messages) = mpsc::channel();
        let mut app = TophatApp {
            page: Page::Play,
            files: Files::default(),
            search: String::new(),
            notice: None,
            installed: install::installed_version(),
            is_installing: false,
            is_checking: false,
            #[cfg(target_os = "linux")]
            is_shown: false,
            updates: None,
            queued: None,
            game: None,
            link: String::new(),
            log: String::new(),
            log_changed: None,
            polled: None,
            flags: Default::default(),
            profiles: Default::default(),
            servers: history::load(&history::file()),
            shows_all_servers: false,
            is_in_menu: desktop::is_added(),
            note: None,
            has_dialog: false,
            is_closing: false,
            sender,
            messages,
        };
        let loaded = config::init().and_then(|()| app.files.reload());
        app.report(loaded.map(|()| None));
        app
    }

    /// Shows a result in the bottom bar.
    fn report(&mut self, result: Result<Option<&str>, String>) {
        match result {
            Ok(None) => {}
            Ok(Some(done)) => self.notice = Some(Notice::Done(done.to_string())),
            Err(error) => {
                logger::error(&error);
                self.notice = Some(Notice::Failed(error));
            }
        }
    }

    fn save(&mut self) -> bool {
        self.finish_rename();
        let result = self.files.save();
        let is_saved = result.is_ok();
        let done = if self.game.is_some() && cfg!(windows) {
            "Saved. Changes apply when Roblox starts again."
        } else if self.game.is_some() {
            "Saved. The overlay changes now, the rest when Roblox starts again."
        } else {
            "Saved."
        };
        self.report(result.map(|()| Some(done)));
        is_saved
    }

    /// Starts Roblox. On Windows it updates first, as Roblox's servers only
    /// accept the newest version.
    fn play(&mut self, context: &egui::Context, link: String) {
        if cfg!(windows) {
            self.queued = Some(link);
            self.install(context);
        } else {
            self.launch(context, &link);
        }
    }

    fn launch(&mut self, context: &egui::Context, link: &str) {
        let started = std::env::current_exe().and_then(|tophat| {
            let mut command = Command::new(tophat);
            command
                .arg("launch")
                .args((!link.is_empty()).then_some(link));
            command.stdin(Stdio::null()).spawn()
        });
        match started {
            Ok(game) => {
                #[cfg(unix)]
                repaint_after(&game, context.clone());
                #[cfg(not(unix))]
                let _ = context;
                self.game = Some(game);
                self.notice = None;
                // Roblox can use the room while it is in front.
                #[cfg(windows)]
                memory::release_unused_memory();
            }
            Err(error) => self.report(Err(format!("Cannot start Roblox: {error}"))),
        }
    }

    fn install(&mut self, context: &egui::Context) {
        self.is_installing = true;
        self.notice = None;
        let (sender, context) = (self.sender.clone(), context.clone());
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(install::install)
                .unwrap_or_else(|_| Err("The installation crashed; see the log".to_string()));
            let _ = sender.send(Message::Installed(result));
            context.request_repaint();
        });
    }

    fn check_updates(&mut self, context: &egui::Context) {
        self.is_checking = true;
        let (sender, context) = (self.sender.clone(), context.clone());
        std::thread::spawn(move || {
            let _ = sender.send(Message::Updates(crate::updates::check()));
            context.request_repaint();
        });
    }

    fn update_check(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        ui.label(RichText::new("Updates").size(18.0));
        for found in self.updates.iter().flatten() {
            ui.label(found);
        }
        let name = if self.is_checking {
            "Checking…"
        } else {
            "Check for updates"
        };
        let look = egui::Button::new(name).min_size(BUTTON);
        if alone(ui, |ui| ui.add_enabled(!self.is_checking, look)).clicked() {
            self.check_updates(ui.ctx());
        }
    }

    /// The desktop's dialog blocks until the user picks a file.
    fn pick_file(&mut self, context: &egui::Context, purpose: Purpose) {
        self.has_dialog = true;
        let (sender, context) = (self.sender.clone(), context.clone());
        std::thread::spawn(move || {
            let wanted = purpose.clone();
            let picked = std::panic::catch_unwind(|| {
                let dialog = rfd::FileDialog::new();
                let settings = ("Roblox settings", ["xml"].as_slice());
                let json = ("JSON", ["json"].as_slice());
                let any = ("JSON or text", ["json", "txt"].as_slice());
                let ((label, endings), saved_name) = match wanted {
                    Purpose::ImportSettings => (settings, None),
                    Purpose::ExportSettings => {
                        (settings, Some("GlobalBasicSettings_13.xml".into()))
                    }
                    Purpose::ImportFlags { .. } | Purpose::ImportProfile => (any, None),
                    Purpose::ExportFlags => (json, Some("fflags.json".into())),
                    Purpose::ExportProfile(name) => (json, Some(format!("{name}.json"))),
                };
                let dialog = dialog.add_filter(label, endings);
                match saved_name {
                    Some(name) => dialog.set_file_name(name).save_file(),
                    None => dialog.pick_file(),
                }
            });
            let _ = sender.send(match picked.unwrap_or(None) {
                Some(file) => Message::Picked(purpose, file),
                None => Message::PickedNothing,
            });
            context.request_repaint();
        });
    }

    fn picked(&mut self, purpose: Purpose, file: &Path) {
        let write = |text: String| {
            std::fs::write(file, text).map_err(|error| format!("{}: {error}", file.display()))
        };
        let result = match purpose {
            Purpose::ImportSettings => self
                .import(file)
                .map(|()| "Imported. The old settings are in GlobalBasicSettings_13.xml.bak."),
            Purpose::ExportSettings => roblox_settings::load(&Files::roblox_file())
                .and_then(write)
                .map(|()| "Exported."),
            Purpose::ImportFlags { replaces } => match crate::flags::read(file) {
                Ok(import) => return self.add_import(import, replaces),
                Err(error) => Err(error),
            },
            Purpose::ExportFlags => {
                write(crate::flags::to_json(&self.files.flags())).map(|()| "Exported.")
            }
            Purpose::ImportProfile => return self.import_profile(file),
            Purpose::ExportProfile(name) => self.export_profile(&name, file).map(|()| "Exported."),
        };
        self.report(result.map(Some));
    }

    fn import(&mut self, source: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(source)
            .map_err(|error| error.to_string())
            .and_then(roblox_settings::check)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        let file = Files::roblox_file();
        if file.exists() {
            let backup = file.with_extension("xml.bak");
            let _ = std::fs::remove_file(&backup);
            std::fs::copy(&file, &backup).map_err(|error| format!("cannot back up: {error}"))?;
        }
        roblox_settings::save(&file, &text)?;
        self.files.reload()
    }

    fn poll(&mut self, context: &egui::Context) {
        while let Ok(message) = self.messages.try_recv() {
            match message {
                Message::Installed(result) => {
                    self.is_installing = false;
                    self.installed = install::installed_version();
                    let done = result.map(|version| format!("Installed Roblox {version}."));
                    let queued = self.queued.take();
                    match (done, queued) {
                        (Ok(_), Some(link)) => self.launch(context, &link),
                        (Ok(done), None) => self.report(Ok(Some(&done))),
                        (Err(error), _) => {
                            self.report(Err(format!("Cannot install Roblox: {error}")));
                        }
                    }
                }
                Message::PickedNothing => self.has_dialog = false,
                Message::Picked(purpose, file) => {
                    self.has_dialog = false;
                    self.picked(purpose, &file);
                }
                Message::Updates(found) => {
                    self.is_checking = false;
                    self.updates = Some(found);
                }
                Message::Known(known) => self.flags.set_known(known),
            }
        }
        if let Some(Ok(Some(status))) = self.game.as_mut().map(Child::try_wait) {
            self.game = None;
            self.servers = history::load(&history::file());
            if !status.success() {
                let error = format!("Roblox ended with an error ({status}). The log says more.");
                self.report(Err(error));
            }
            let reloaded = self.files.reload();
            self.report(reloaded.map(|()| None));
        }
        let polls_game = cfg!(not(unix)) && self.game.is_some();
        if polls_game || self.is_installing || self.page == Page::Log {
            context.request_repaint_after(POLL);
        }
        let shows_log = matches!(self.page, Page::Play | Page::Log);
        if shows_log && self.polled.is_none_or(|last| last.elapsed() >= POLL) {
            self.polled = Some(Instant::now());
            let file = logger::file_path().unwrap_or_default();
            let changed = file.metadata().and_then(|data| data.modified()).ok();
            if changed != self.log_changed {
                self.log_changed = changed;
                self.log = log_tail(&file);
            }
        }
        // Roblox may have changed its file meanwhile.
        if context.input(|input| input.events.contains(&egui::Event::WindowFocused(true))) {
            self.servers = history::load(&history::file());
            let reloaded = self.files.reload();
            self.report(reloaded.map(|()| None));
        }
    }

    fn recent_servers(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Recent servers").size(18.0));
            let clear = egui::Button::new(RichText::new("Clear").color(ACCENT_TEXT)).frame(false);
            if ui.add(clear).clicked() {
                let result = history::clear(&history::file());
                self.report(result.map(|()| None));
                self.servers.clear();
            }
        });
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        let mut rejoined = None;
        const FEW: usize = 5;
        let shown = if self.shows_all_servers {
            usize::MAX
        } else {
            FEW
        };
        for server in self.servers.iter().take(shown) {
            let top = ui.cursor().top();
            let line = Stroke::new(1.0, LINE);
            ui.painter().hline(ui.max_rect().x_range(), top, line);
            let size = egui::vec2(ui.available_width(), 52.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                ui.set_min_height(52.0);
                let join = egui::Button::new("Join again").min_size(BUTTON);
                let join = ui.add_enabled(server.can_rejoin(), join);
                if join
                    .on_disabled_hover_text("Another game sent you there, so there is no way back")
                    .clicked()
                {
                    rejoined = Some(server.reference());
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add_space(4.0);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let name = match server.name.as_str() {
                        "" => format!("Place {}", server.place_id),
                        name => name.to_string(),
                    };
                    ui.add(egui::Label::new(name).truncate());
                    let kind = if server.is_private() {
                        "Private server, "
                    } else {
                        ""
                    };
                    let age = history::age(now.saturating_sub(server.last_played));
                    muted(ui, format!("{kind}{age}"));
                });
            });
        }
        if self.servers.len() > shown {
            let text = format!("Show all {}", self.servers.len());
            if alone(ui, |ui| button(ui, &text)).clicked() {
                self.shows_all_servers = true;
            }
        }
        if let Some(reference) = rejoined {
            self.launch(ui.ctx(), &reference);
        }
    }

    fn menu_entry(&mut self, ui: &mut Ui) {
        ui.add_space(24.0);
        if cfg!(windows) {
            ui.label(RichText::new("Roblox links").size(18.0));
            let (text, name) = if self.is_in_menu {
                ("Roblox links open with Tophat.", "Undo")
            } else {
                (
                    "Starts Tophat when you press Play on Roblox's website.",
                    "Open links with Tophat",
                )
            };
            ui.label(text);
            if alone(ui, |ui| button(ui, name)).clicked() {
                let result = if self.is_in_menu {
                    desktop::remove()
                } else {
                    desktop::add().map(|_| ())
                };
                self.report(result.map(|()| Some("Done.")));
                self.is_in_menu = desktop::is_added();
            }
            return;
        }
        ui.label(RichText::new("App menu and links").size(18.0));
        if self.is_in_menu {
            ui.label("Tophat is in your app menu and opens Roblox links.");
            if alone(ui, |ui| button(ui, "Remove")).clicked() {
                let result = desktop::remove();
                self.report(result.map(|()| Some("Removed from the app menu.")));
                self.is_in_menu = desktop::is_added();
            }
            return;
        }
        ui.label("Starts Tophat from your app menu, and when you press Play on Roblox's website.");
        if alone(ui, |ui| button(ui, "Add to app menu")).clicked() {
            let result = desktop::add().map(|opens_links| match opens_links {
                true => "Added. Roblox links open with Tophat now.",
                false => "Added. Links need xdg-utils, which is not installed.",
            });
            self.report(result.map(Some));
            self.is_in_menu = desktop::is_added();
        }
    }

    fn play_page(&mut self, ui: &mut Ui) {
        ui.heading("Play Roblox");
        ui.add_space(8.0);
        let installed = self.installed.clone();
        // Windows updates by itself when Roblox starts.
        let supported = if cfg!(windows) {
            installed.clone()
        } else {
            install::supported_version()
        };
        let supported = supported.unwrap_or_default();
        if self.is_installing {
            self.install_progress(ui);
        } else if let Some(version) = &installed {
            if self.game.is_some() {
                ui.label("Roblox is running.");
                let text = if cfg!(windows) {
                    "Changed settings apply the next time it starts."
                } else {
                    "The overlay follows your changes at once. Other settings apply the next time it starts."
                };
                muted(ui, text);
            } else {
                ui.label(format!("Version {version} is installed."));
                ui.add_space(8.0);
                if alone(ui, |ui| primary_button(ui, "Play")).clicked() {
                    self.play(ui.ctx(), String::new());
                }
                ui.add_space(24.0);
                let label = ui.label("Open a game link");
                ui.horizontal(|ui| {
                    let field = egui::TextEdit::singleline(&mut self.link)
                        .desired_width(420.0)
                        .margin(Margin::symmetric(8, 8))
                        .hint_text("https://www.roblox.com/games/…");
                    ui.add(field).labelled_by(label.id);
                    let has_link = !self.link.trim().is_empty();
                    if ui
                        .add_enabled(has_link, egui::Button::new("Open").min_size(BUTTON))
                        .clicked()
                    {
                        let link = self.link.trim().to_string();
                        self.play(ui.ctx(), link);
                    }
                });
                muted(
                    ui,
                    "Game pages, private servers and links that join a friend.",
                );
            }
            if *version != supported {
                ui.add_space(24.0);
                ui.label(format!("Version {supported} is available."));
                if self.game.is_none() && alone(ui, |ui| button(ui, "Update Roblox")).clicked() {
                    self.install(ui.ctx());
                }
            }
        } else {
            ui.label("Roblox is not installed yet.");
            let text = if cfg!(windows) {
                "Downloads Roblox's own app, about 250 MB, and keeps it up to date.".to_string()
            } else {
                format!(
                    "Downloads version {supported}, about 240 MB, and checks Roblox's signature."
                )
            };
            muted(ui, text);
            ui.add_space(8.0);
            if alone(ui, |ui| primary_button(ui, "Install Roblox")).clicked() {
                self.install(ui.ctx());
            }
        }
        self.update_check(ui);
        if let Some(report) = last_game(&self.log) {
            ui.add_space(24.0);
            ui.label(RichText::new("Last game").size(18.0));
            ui.label(report);
        }
        if !self.servers.is_empty() && self.game.is_none() && installed.is_some() {
            self.recent_servers(ui);
        }
        if cfg!(any(target_os = "linux", windows)) {
            self.menu_entry(ui);
        }
        ui.add_space(24.0);
        ui.label(RichText::new("Good to know").size(18.0));
        ui.label("F11 switches fullscreen while playing.");
        ui.label(if cfg!(windows) {
            "Roblox's own app only accepts the fast flags on its allowlist."
        } else {
            "Unofficial clients carry some ban risk."
        });
    }

    fn install_progress(&self, ui: &mut Ui) {
        const MEGABYTE: u64 = 1_000_000;
        let current = progress::snapshot();
        let stage = current
            .as_ref()
            .map_or("Starting", |now| now.stage.as_str());
        ui.label(format!("{stage}…"));
        let bar = match &current {
            Some(now) if now.total > 0 => {
                let done = format!("{} of {} MB", now.done / MEGABYTE, now.total / MEGABYTE);
                egui::ProgressBar::new(now.done as f32 / now.total as f32).text(done)
            }
            Some(now) if now.done > 0 => {
                egui::ProgressBar::new(0.0).text(format!("{} MB", now.done / MEGABYTE))
            }
            _ => {
                ui.spinner();
                return;
            }
        };
        ui.add(bar.desired_width(420.0).fill(ACCENT));
    }

    fn roblox_page(&mut self, ui: &mut Ui) {
        ui.heading("Roblox settings");
        muted(
            ui,
            "Saved in Roblox's own settings file, the one its in-game menu changes.",
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let can_pick = !self.has_dialog && self.game.is_none();
            if button(ui, "Reload").clicked() {
                self.files.discard();
                let reloaded = self.files.reload();
                self.report(reloaded.map(|()| Some("Reloaded.")));
            }
            for (name, purpose) in [
                ("Import XML", Purpose::ImportSettings),
                ("Export XML", Purpose::ExportSettings),
            ] {
                let button = egui::Button::new(name).min_size(BUTTON);
                if ui.add_enabled(can_pick, button).clicked() {
                    self.pick_file(ui.ctx(), purpose);
                }
            }
            if button(ui, "Open folder").clicked() {
                open(Files::roblox_file().parent().unwrap_or(Path::new(".")));
            }
        });
        let file = Files::roblox_file();
        let mut read_only = roblox_settings::is_read_only(&file);
        let text = "Read-only: keep Roblox from changing these settings";
        let is_there = file.exists();
        if ui
            .add_enabled(is_there, egui::Checkbox::new(&mut read_only, text))
            .changed()
        {
            let result = roblox_settings::set_read_only(&file, read_only);
            self.report(result.map(|()| None));
        }
        muted(
            ui,
            if is_there {
                "While this is on, changes you make in Roblox's own menu are lost when it closes."
            } else {
                "Available after the first save."
            },
        );
        sections(ui, &mut self.files, settings::ROBLOX, "");
    }

    fn log_page(&mut self, ui: &mut Ui) {
        ui.heading("Log");
        ui.horizontal(|ui| {
            if button(ui, "Copy").clicked() {
                ui.ctx().copy_text(self.log.clone());
                self.report(Ok(Some("Copied.")));
            }
            if button(ui, "Open folder").clicked() {
                open(&paths::get().logs);
            }
        });
        ui.add_space(4.0);
        egui::ScrollArea::both()
            .id_salt("log")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for line in self.log.lines() {
                    let color = match line {
                        line if line.contains("[ERROR]") => ERROR,
                        line if line.contains("[WARN]") => WARNING,
                        _ => TEXT,
                    };
                    let text = RichText::new(line).monospace().color(color);
                    ui.add(egui::Label::new(text).extend());
                }
            });
    }

    fn about_page(&self, ui: &mut Ui) {
        ui.heading("About");
        ui.label(format!("Tophat {}", env!("CARGO_PKG_VERSION")));
        ui.label(if cfg!(windows) {
            "Installs, sets up and starts Roblox's own Windows app."
        } else {
            "Runs Roblox's Android app on Linux. A Rust port of Nightcap, which builds on Mocktail."
        });
        ui.add_space(8.0);
        ui.hyperlink_to(
            "Tophat on GitHub",
            "https://github.com/nemesisprojectstudios/tophat",
        );
        ui.hyperlink_to(
            "Nightcap on GitHub",
            "https://github.com/CoderDayton/nightcap",
        );
        ui.hyperlink_to(
            "Mocktail on GitHub",
            "https://github.com/komaruworld/mocktail",
        );
        ui.hyperlink_to(
            "Ruststrap on GitHub",
            "https://github.com/nemesisprojectstudios/Ruststrap",
        );
        ui.add_space(8.0);
        muted(
            ui,
            "Apache-2.0. Parts from Ruststrap are MPL-2.0. Not made or endorsed by Roblox.",
        );
    }

    fn navigation(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        let search = egui::TextEdit::singleline(&mut self.search)
            .hint_text("Find a setting")
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(8, 8));
        ui.add(search);
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        for (page, name) in PAGES {
            let is_open = self.page == page && self.search.is_empty();
            let text = RichText::new(name).color(if is_open { Color32::WHITE } else { TEXT });
            let fill = if is_open { CONTROL } else { PANEL };
            let entry = egui::Button::new(text)
                .fill(fill)
                .stroke(Stroke::NONE)
                .min_size(egui::vec2(ui.available_width(), 36.0))
                .right_text("");
            let entry = ui.add(entry);
            if is_open {
                let mut mark = entry.rect;
                mark.set_width(3.0);
                ui.painter().rect_filled(mark, 0.0, ACCENT_TEXT);
            }
            if entry.clicked() {
                self.finish_rename();
                self.note = None;
                self.profiles.open();
                self.page = page;
                self.search.clear();
            }
        }
    }

    fn action_bar(&mut self, ui: &mut Ui) {
        let count = self.files.edit_count();
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let action = |ui: &mut Ui, name, is_enabled| {
                let look = egui::Button::new(name).min_size(ACTION);
                ui.add_enabled(is_enabled, look).clicked()
            };
            if action(ui, "Exit", true) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if action(ui, "Discard", count > 0) {
                self.files.discard();
            }
            if action(ui, "Save changes", count > 0) {
                self.save();
            }
            let can_launch = self.game.is_none()
                && !self.is_installing
                && (cfg!(windows) || self.installed.is_some());
            let launches = ui.add_enabled_ui(can_launch, |ui| {
                primary_button(ui, "Save and Launch").clicked()
            });
            if launches.inner && (count == 0 || self.save()) {
                self.play(ui.ctx(), String::new());
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                match (&self.notice, count) {
                    (Some(Notice::Failed(error)), _) => {
                        ui.add(egui::Label::new(RichText::new(error).color(ERROR)).truncate());
                    }
                    (_, 1) => drop(ui.label("1 unsaved change")),
                    (_, 2..) => drop(ui.label(format!("{count} unsaved changes"))),
                    (Some(Notice::Done(done)), 0) => drop(ui.label(done)),
                    (None, 0) => {}
                }
            });
        });
    }

    /// Asks about unsaved changes before the window closes.
    fn guard_close(&mut self, context: &egui::Context) {
        let wants_close = context.input(|input| input.viewport().close_requested());
        if wants_close && self.files.edit_count() > 0 {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.is_closing = true;
        }
        if !self.is_closing {
            return;
        }
        let modal = dialog(context, "unsaved").show(context, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Save your changes?").size(18.0));
            ui.label("Some settings are not saved yet.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if primary_button(ui, "Save").clicked() {
                    self.is_closing = false;
                    if self.save() {
                        context.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                if button(ui, "Don't save").clicked() {
                    self.files.discard();
                    context.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if button(ui, "Keep editing").clicked() {
                    self.is_closing = false;
                }
            });
        });
        if modal.should_close() {
            self.is_closing = false;
        }
    }

    fn page(&mut self, ui: &mut Ui) {
        // The scroll bar lies over the right edge.
        ui.set_max_width(CONTENT_WIDTH.min(ui.available_width() - 12.0));
        let search = self.search.trim().to_lowercase();
        if !search.is_empty() {
            ui.heading("Settings found");
            let in_tophat = sections(ui, &mut self.files, settings::TOPHAT, &search);
            let in_roblox = sections(ui, &mut self.files, settings::ROBLOX, &search);
            if !in_tophat && !in_roblox {
                ui.label(format!("No setting matches “{}”.", self.search.trim()));
            }
            return;
        }
        match self.page {
            Page::Play => self.play_page(ui),
            Page::Tophat => {
                ui.heading("Tophat settings");
                muted(ui, "How Tophat runs Roblox. Saved in config.yaml.");
                if alone(ui, |ui| button(ui, "Open folder")).clicked() {
                    open(&paths::get().config_root);
                }
                if cfg!(windows) {
                    ui.add_space(8.0);
                    muted(
                        ui,
                        "Plainest look and up to 240 fps. Press Save and Launch to use it.",
                    );
                    if alone(ui, |ui| primary_button(ui, "Set to fastest")).clicked() {
                        self.files.set_fastest();
                    }
                }
                sections(ui, &mut self.files, settings::TOPHAT, "");
            }
            Page::Roblox => self.roblox_page(ui),
            Page::Profiles => self.profiles_page(ui),
            // Those scroll by themselves.
            Page::Flags | Page::Log => {}
            Page::About => self.about_page(ui),
        }
        ui.add_space(16.0);
    }
}

fn open(folder: &Path) {
    std::fs::create_dir_all(folder).ok();
    let program = if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    if let Err(error) = Command::new(program).arg(folder).spawn() {
        logger::error(&format!("Cannot open {}: {error}", folder.display()));
    }
}

impl eframe::App for TophatApp {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let context = root.ctx().clone();
        #[cfg(target_os = "linux")]
        if self.is_shown {
            crate::startup::reached(crate::startup::Step::Window);
        } else {
            // The second pass runs once the first one is on the screen.
            self.is_shown = true;
            context.request_repaint();
        }
        self.poll(&context);
        let saves = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);
        if context.input_mut(|input| input.consume_shortcut(&saves)) && self.files.edit_count() > 0
        {
            self.save();
        }
        let frame = |fill, margin| egui::Frame::new().fill(fill).inner_margin(margin);
        egui::Panel::left("navigation")
            .resizable(false)
            .exact_size(200.0)
            .frame(frame(PANEL, Margin::same(12)))
            .show(root, |ui| self.navigation(ui));
        egui::Panel::bottom("actions")
            .exact_size(58.0)
            .frame(frame(PANEL, Margin::symmetric(24, 12)))
            .show(root, |ui| self.action_bar(ui));
        egui::CentralPanel::default()
            .frame(frame(BACKGROUND, Margin::symmetric(24, 20)))
            .show(root, |ui| {
                match self.page {
                    _ if !self.search.is_empty() => {}
                    Page::Log => return self.log_page(ui),
                    Page::Flags => return self.flags_page(ui),
                    _ => {}
                }
                egui::ScrollArea::vertical()
                    .id_salt(self.page as u8)
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.page(ui));
            });
        self.flag_window(&context);
        self.guard_close(&context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_game_is_found_in_the_log() {
        let log = "[INFO] In the game: 5 frame(s)\n[INFO] In the game: 9 frame(s)\n[INFO] In the menus: 1\n";
        assert_eq!(last_game(log), Some("9 frame(s)"));
        assert_eq!(last_game("[INFO] In the menus: 1"), None);
    }

    #[test]
    fn numbers_are_written_as_short_as_possible() {
        assert_eq!(number_text(0.30000000000000004), "0.3");
        assert_eq!(number_text(120.0), "120");
        assert_eq!(number_text(0.0), "0");
    }
}
