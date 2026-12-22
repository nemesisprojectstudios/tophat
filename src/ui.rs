// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! egui UI, layout reused from Ruststrap's src/ui.rs (nav panel + pages +
//! bottom action bar, uniform button sizes, scrollable pages).
//!
//! Pages: Home (status + log), Fast Flags (fflags.json editor), Settings
//! (Nightcap config.yaml options), About.

use eframe::egui;
use serde_json::Value;

use crate::config;
use crate::logger;
use crate::memory;
use crate::paths;
use crate::yamlcfg;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    FastFlags,
    Settings,
    About,
}

/// Every button uses this size so the layout stays uniform.
const BUTTON_SIZE: [f32; 2] = [150.0, 32.0];

pub fn run() {
    // the graphics driver's set-up peak is handed back while the first
    // frame is still being drawn; see memory.rs
    memory::trim_after_graphics_setup();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([820.0, 580.0])
            .with_min_inner_size([660.0, 460.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Tophat",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
            cc.egui_ctx.all_styles_mut(|style| {
                style.spacing.button_padding = egui::vec2(10.0, 6.0);
                // egui's scroll fade paints a translucent band over scrolled
                // content; clean clip edges instead.
                style.spacing.scroll.fade.strength = 0.0;
            });
            Ok(Box::new(TophatApp::new()))
        }),
    );
    if let Err(e) = result {
        logger::error(&format!("UI failed: {e}"));
        eprintln!("UI error: {e}");
        std::process::exit(1);
    }
}

/// Typed view of the Nightcap config.yaml options the Settings page exposes.
/// Empty strings mean "backend default" (key removed on save).
#[derive(Default, Clone)]
struct ConfigEdits {
    fps_limit: String,
    vsync: String,
    graphics: String,
    gamemode: String,
    theme: String,
    discord_rpc: bool,
    hidpi: bool,
    multithreaded: bool,
    memory_limit_mb: u32,
    overlay_fps: bool,
    overlay_ping: bool,
    overlay_location: bool,
    assets_overlay: bool,
    system_cursor: bool,
    raw_mouse: bool,
    close_on_leave: bool,
}

fn yaml_bool(value: Option<String>) -> bool {
    value.is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

impl ConfigEdits {
    fn load() -> ConfigEdits {
        let text = config::load_text();
        let get = |path: &str| yamlcfg::get(&text, path);
        ConfigEdits {
            fps_limit: get("graphics.frame_rate_limit").unwrap_or_default(),
            vsync: get("graphics.vsync").unwrap_or_default(),
            graphics: get("graphics.backend").unwrap_or_default(),
            gamemode: get("performance.gamemode").unwrap_or_default(),
            theme: get("appearance.theme").unwrap_or_default(),
            discord_rpc: yaml_bool(get("integrations.discord_rpc.enabled")),
            hidpi: yaml_bool(get("window.high_dpi")),
            multithreaded: yaml_bool(get("performance.multithreaded_rendering")),
            memory_limit_mb: get("performance.memory_limit_mb")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            overlay_fps: yaml_bool(get("overlay.fps")),
            overlay_ping: yaml_bool(get("overlay.ping")),
            overlay_location: yaml_bool(get("overlay.location")),
            assets_overlay: yaml_bool(get("assets.overlay")),
            system_cursor: yaml_bool(get("input.system_cursor")),
            raw_mouse: yaml_bool(get("input.raw_mouse")),
            close_on_leave: yaml_bool(get("window.close_on_leave")),
        }
    }

    /// Writes the edits into config.yaml, preserving comments and unknown
    /// keys. Refuses to create the file: run `tophat init` first.
    fn save(&self) -> Result<(), String> {
        if !config::config_file().exists() {
            return Err("no config.yaml yet; run `tophat init` first".to_string());
        }
        let mut text = config::load_text();
        let mut set = |path: &str, value: &str| {
            if value.is_empty() {
                text = yamlcfg::remove(&text, path);
            } else {
                text = yamlcfg::set(&text, path, value);
            }
        };
        set("graphics.frame_rate_limit", &self.fps_limit);
        set("graphics.vsync", &self.vsync);
        set("graphics.backend", &self.graphics);
        set("performance.gamemode", &self.gamemode);
        set("appearance.theme", &self.theme);
        set(
            "integrations.discord_rpc.enabled",
            if self.discord_rpc { "true" } else { "false" },
        );
        set("window.high_dpi", if self.hidpi { "true" } else { "false" });
        set(
            "performance.multithreaded_rendering",
            if self.multithreaded { "true" } else { "false" },
        );
        if self.memory_limit_mb == 0 {
            set("performance.memory_limit_mb", "");
        } else {
            let mb = self.memory_limit_mb.to_string();
            set("performance.memory_limit_mb", &mb);
        }
        set(
            "overlay.fps",
            if self.overlay_fps { "true" } else { "false" },
        );
        set(
            "overlay.ping",
            if self.overlay_ping { "true" } else { "false" },
        );
        set(
            "overlay.location",
            if self.overlay_location {
                "true"
            } else {
                "false"
            },
        );
        set(
            "assets.overlay",
            if self.assets_overlay { "true" } else { "false" },
        );
        set(
            "input.system_cursor",
            if self.system_cursor { "true" } else { "false" },
        );
        set(
            "input.raw_mouse",
            if self.raw_mouse { "true" } else { "false" },
        );
        set(
            "window.close_on_leave",
            if self.close_on_leave { "true" } else { "false" },
        );
        config::save_text(&text)
    }
}

struct TophatApp {
    page: Page,
    edits: ConfigEdits,
    dirty: bool,
    fflags: serde_json::Map<String, Value>,
    flag_edits: std::collections::HashMap<String, String>,
    flag_selected: std::collections::HashSet<String>,
    flag_search: String,
    flag_dirty: bool,
    add_open: bool,
    add_name: String,
    add_value: String,
    add_error: Option<String>,
}

impl TophatApp {
    fn new() -> TophatApp {
        TophatApp {
            page: Page::Home,
            edits: ConfigEdits::load(),
            dirty: false,
            fflags: load_fflags(),
            flag_edits: Default::default(),
            flag_selected: Default::default(),
            flag_search: String::new(),
            flag_dirty: false,
            add_open: false,
            add_name: String::new(),
            add_value: String::new(),
            add_error: None,
        }
    }

    fn save_all(&mut self) {
        if self.dirty {
            match self.edits.save() {
                Ok(()) => {
                    self.dirty = false;
                    logger::info("Config saved");
                }
                Err(e) => logger::error(&format!("Failed to save config: {e}")),
            }
        }
        if self.flag_dirty {
            match save_fflags(&self.fflags) {
                Ok(()) => {
                    self.flag_dirty = false;
                    logger::info("Fast flags saved");
                }
                Err(e) => logger::error(&format!("Failed to save fast flags: {e}")),
            }
        }
    }

    fn home_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Tophat");
        ui.add_space(8.0);
        ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
        ui.add_space(8.0);
        let busy_note = "Roblox runtime port pending (milestone 3)";
        ui.horizontal(|ui| {
            ui.add_enabled(
                false,
                egui::Button::new("Launch Player").min_size(BUTTON_SIZE.into()),
            );
            ui.add_enabled(
                false,
                egui::Button::new("Launch Studio").min_size(BUTTON_SIZE.into()),
            );
        });
        ui.weak(busy_note);

        ui.add_space(16.0);
        ui.separator();
        ui.add_space(8.0);
        ui.heading("Log");
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .max_height(300.0)
            .show(ui, |ui| {
                for line in logger::recent() {
                    ui.monospace(line);
                }
            });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.add_space(8.0);
        if !config::config_file().exists() {
            ui.weak("No config.yaml yet; run `tophat init` first.");
        }
        let edits = &mut self.edits;
        let dirty = &mut self.dirty;
        edit_combo(
            ui,
            "fps-limit",
            "Frame-rate cap",
            &mut edits.fps_limit,
            &[
                ("Roblox default", ""),
                ("Match display", "display"),
                ("Unlimited", "unlimited"),
            ],
            dirty,
        );
        edit_combo(
            ui,
            "vsync",
            "VSync",
            &mut edits.vsync,
            &[
                ("Backend default", ""),
                ("Auto", "auto"),
                ("On", "on"),
                ("Off", "off"),
            ],
            dirty,
        );
        edit_combo(
            ui,
            "graphics",
            "Graphics backend",
            &mut edits.graphics,
            &[
                ("Backend default", ""),
                ("Vulkan", "direct-vulkan"),
                ("OpenGL", "opengl"),
            ],
            dirty,
        );
        edit_combo(
            ui,
            "gamemode",
            "GameMode",
            &mut edits.gamemode,
            &[
                ("Backend default", ""),
                ("Auto", "auto"),
                ("On", "on"),
                ("Off", "off"),
            ],
            dirty,
        );
        edit_combo(
            ui,
            "theme",
            "Theme",
            &mut edits.theme,
            &[
                ("Backend default", ""),
                ("Roblox account", "roblox"),
                ("Dark", "dark"),
                ("Light", "light"),
                ("System", "system"),
            ],
            dirty,
        );
        bool_row(ui, "Discord RPC", &mut edits.discord_rpc, dirty);
        bool_row(ui, "HiDPI", &mut edits.hidpi, dirty);
        bool_row(
            ui,
            "Multithreaded rendering",
            &mut edits.multithreaded,
            dirty,
        );
        ui.horizontal(|ui| {
            ui.label("Memory limit (MiB, 0 = off)");
            if ui
                .add(egui::Slider::new(&mut edits.memory_limit_mb, 0..=16384))
                .changed()
            {
                *dirty = true;
            }
        });
        ui.separator();
        bool_row(ui, "FPS overlay", &mut edits.overlay_fps, dirty);
        bool_row(ui, "Ping overlay", &mut edits.overlay_ping, dirty);
        bool_row(
            ui,
            "Server location overlay",
            &mut edits.overlay_location,
            dirty,
        );
        bool_row(
            ui,
            "Custom assets overlay",
            &mut edits.assets_overlay,
            dirty,
        );
        bool_row(ui, "System cursor theme", &mut edits.system_cursor, dirty);
        bool_row(ui, "Raw mouse input", &mut edits.raw_mouse, dirty);
        bool_row(ui, "Close on leave", &mut edits.close_on_leave, dirty);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_sized(BUTTON_SIZE, egui::Button::new("Save settings"))
                .clicked()
            {
                self.save_all();
            }
            if ui
                .add_sized(BUTTON_SIZE, egui::Button::new("Open config folder"))
                .clicked()
            {
                open_folder(paths::get().config_root.clone());
            }
        });
    }

    fn fast_flags_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Fast Flags");
        ui.label("Stored in fflags.json next to config.yaml. Applies on next launch.");
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("Search:");
            ui.text_edit_singleline(&mut self.flag_search);
            if ui
                .add_sized(BUTTON_SIZE, egui::Button::new("Add flag..."))
                .clicked()
            {
                self.add_error = None;
                self.add_open = true;
            }
            let have_selection = !self.flag_selected.is_empty();
            if ui
                .add_enabled(
                    have_selection,
                    egui::Button::new(format!("Delete selected ({})", self.flag_selected.len()))
                        .min_size(BUTTON_SIZE.into()),
                )
                .clicked()
            {
                for key in self.flag_selected.drain() {
                    self.fflags.remove(&key);
                    self.flag_edits.remove(&key);
                }
                self.flag_dirty = true;
            }
            if ui
                .add_enabled(
                    self.flag_dirty,
                    egui::Button::new("Save flags").min_size(BUTTON_SIZE.into()),
                )
                .clicked()
            {
                self.save_all();
            }
        });

        if self.add_open {
            let mut open = self.add_open;
            egui::Window::new("Add flag")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label("Name:");
                    ui.text_edit_singleline(&mut self.add_name);
                    ui.label("Value:");
                    ui.text_edit_singleline(&mut self.add_value);
                    if let Some(error) = &self.add_error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    if ui.button("Add").clicked() {
                        let name = self.add_name.trim().to_string();
                        if name.is_empty() {
                            self.add_error = Some("name must not be empty".to_string());
                        } else if self.fflags.contains_key(&name) {
                            self.add_error = Some("flag already exists".to_string());
                        } else {
                            self.fflags
                                .insert(name.clone(), Value::String(self.add_value.clone()));
                            self.flag_dirty = true;
                            self.add_open = false;
                            self.add_name.clear();
                            self.add_value.clear();
                            logger::info(&format!("Added flag {name}"));
                        }
                    }
                });
            self.add_open = open;
        }

        egui::ScrollArea::vertical()
            .id_salt("fflags")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("fflags-grid")
                    .striped(true)
                    .num_columns(3)
                    .show(ui, |ui| {
                        let search = self.flag_search.to_ascii_lowercase();
                        let mut keys: Vec<String> = self
                            .fflags
                            .keys()
                            .filter(|k| {
                                search.is_empty() || k.to_ascii_lowercase().contains(&search)
                            })
                            .cloned()
                            .collect();
                        keys.sort();
                        for key in keys {
                            let mut selected = self.flag_selected.contains(&key);
                            if ui.checkbox(&mut selected, "").changed() {
                                if selected {
                                    self.flag_selected.insert(key.clone());
                                } else {
                                    self.flag_selected.remove(&key);
                                }
                            }
                            ui.label(&key);
                            let current = self
                                .flag_edits
                                .get(&key)
                                .cloned()
                                .or_else(|| self.fflags.get(&key).map(value_to_string))
                                .unwrap_or_default();
                            let mut edit = current;
                            if ui.text_edit_singleline(&mut edit).changed() {
                                self.flag_edits.insert(key.clone(), edit);
                                self.flag_dirty = true;
                            }
                            ui.end_row();
                        }
                    });
            });
    }

    fn about_page(&self, ui: &mut egui::Ui) {
        ui.heading("Tophat");
        ui.add_space(8.0);
        ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
        ui.label("A Rust port of the Nightcap Roblox launcher for Linux.");
        ui.add_space(8.0);
        if ui.button("Nightcap on GitHub").clicked() {
            open_url("https://github.com/CoderDayton/nightcap");
        }
        ui.add_space(8.0);
        ui.weak("New Tophat code is Apache-2.0; foundations reused from Ruststrap remain MPL-2.0.");
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(inner) => inner.clone(),
        other => other.to_string(),
    }
}

fn fflags_file() -> std::path::PathBuf {
    paths::get().config_root.join("fflags.json")
}

fn load_fflags() -> serde_json::Map<String, Value> {
    let path = fflags_file();
    match std::fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => Default::default(),
    }
}

fn save_fflags(flags: &serde_json::Map<String, Value>) -> Result<(), String> {
    let path = fflags_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let strings: serde_json::Map<String, Value> = flags
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value_to_string(value))))
        .collect();
    let contents =
        serde_json::to_string_pretty(&Value::Object(strings)).map_err(|e| e.to_string())?;
    std::fs::write(&path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

fn bool_row(ui: &mut egui::Ui, label: &str, value: &mut bool, dirty: &mut bool) {
    if ui.checkbox(value, label).changed() {
        *dirty = true;
    }
}

/// Labeled combo for a ConfigEdits string field; empty value = backend default.
fn edit_combo(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    value: &mut String,
    options: &[(&'static str, &'static str)],
    dirty: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(label);
        let selected = options
            .iter()
            .find(|(_, v)| *v == value.as_str())
            .map(|(text, _)| (*text).to_string())
            .unwrap_or_else(|| value.clone());
        let changed = egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .width(140.0)
            .show_ui(ui, |ui| {
                for (text, val) in options {
                    ui.selectable_value(value, val.to_string(), *text);
                }
            })
            .response
            .changed();
        if changed {
            *dirty = true;
        }
    });
}

fn open_folder(path: std::path::PathBuf) {
    std::fs::create_dir_all(&path).ok();
    let result = if cfg!(windows) {
        std::process::Command::new("explorer")
            .arg(&path)
            .spawn()
            .map(|_| ())
    } else {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map(|_| ())
    };
    if let Err(e) = result {
        logger::error(&format!("Cannot open {}: {e}", path.display()));
    }
}

fn open_url(url: &str) {
    let result = if cfg!(windows) {
        std::process::Command::new("explorer")
            .arg(url)
            .spawn()
            .map(|_| ())
    } else {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
    };
    if let Err(e) = result {
        logger::error(&format!("Cannot open {url}: {e}"));
    }
}

impl eframe::App for TophatApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::left("nav").resizable(false).show(root, |ui| {
            ui.add_space(12.0);
            ui.heading("Tophat");
            ui.add_space(12.0);
            for (page, label) in [
                (Page::Home, "Home"),
                (Page::FastFlags, "Fast Flags"),
                (Page::Settings, "Settings"),
                (Page::About, "About"),
            ] {
                let fill = if self.page == page {
                    ui.visuals().selection.bg_fill
                } else {
                    ui.visuals().widgets.inactive.bg_fill
                };
                if ui
                    .add_sized(BUTTON_SIZE, egui::Button::new(label).fill(fill))
                    .clicked()
                {
                    self.page = page;
                }
                ui.add_space(2.0);
            }
        });

        egui::Panel::bottom("actions")
            .exact_size(56.0)
            .show(root, |ui| {
                ui.add_space(4.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let dirty = self.dirty || self.flag_dirty;
                    if ui
                        .add_enabled(
                            dirty,
                            egui::Button::new("Save all").min_size(BUTTON_SIZE.into()),
                        )
                        .clicked()
                    {
                        self.save_all();
                    }
                    if ui
                        .add_sized(BUTTON_SIZE, egui::Button::new("Exit"))
                        .clicked()
                    {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });

        egui::CentralPanel::default_margins().show(root, |ui| {
            if let Some(p) = crate::progress::snapshot() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(&p.stage);
                    if p.total > 0 {
                        ui.add(
                            egui::ProgressBar::new(p.done as f32 / p.total.max(1) as f32)
                                .show_percentage()
                                .desired_width(220.0),
                        );
                        ui.label(format!("{}/{}", p.done, p.total));
                    }
                });
                ui.add_space(8.0);
            }
            egui::ScrollArea::vertical()
                .id_salt("page")
                .auto_shrink([false, false])
                .show(ui, |ui| match self.page {
                    Page::Home => self.home_page(ui),
                    Page::FastFlags => self.fast_flags_page(ui),
                    Page::Settings => self.settings_page(ui),
                    Page::About => self.about_page(ui),
                });
        });
    }
}
