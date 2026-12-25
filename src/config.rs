// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Tophat's own configuration file (`config.yaml`, Nightcap-based schema).
//!
//! Like Nightcap, the file is created once by `tophat init` and never
//! replaced: edits go through `src/yamlcfg.rs`, which preserves comments,
//! key order and unknown keys.

use std::path::PathBuf;

use crate::logger;
use crate::paths;
use crate::yamlcfg;

/// Nightcap-based default schema: the sections tophat understands so far,
/// with Nightcap's desktop-play options (overlays, custom assets, input).
const DEFAULT_CONFIG: &str = "\
# Tophat configuration (Nightcap-based schema, version 1).
# Created once by `tophat init`; tophat never replaces your edits.

version: 1
device: pc-windows-11

runtime:
  headless: false

appearance:
  theme: roblox

graphics:
  backend: direct-vulkan
  # frame_rate_limit: display
  vsync: auto

performance:
  multithreaded_rendering: false
  memory_limit_mb: 0
  # auto, fast or steady: how quickly Tophat answers Roblox
  main_thread: auto
  gamemode: auto

integrations:
  discord_rpc:
    enabled: false
    show_place_name: true
    show_elapsed_time: true

window:
  width: 1280
  height: 720
  high_dpi: false
  close_on_leave: false

input:
  raw_mouse: false
  system_cursor: false
  controller_deadzone: 5

audio:
  output_device: default
  # disabled turns the microphone off
  input_device: default

overlay:
  # each number has its own switch, and changes apply while Roblox runs
  fps: false
  fps_average: false
  fps_low_1: false
  fps_low_01: false
  frame_time: false
  frame_time_average: false
  frame_time_low_1: false
  frame_time_low_01: false
  graph: false
  ping: false
  cpu: false
  ram: false
  vram: false
  location: false
  position: bottom-left
  text_size: 24

assets:
  overlay: true
  # experimental: use the PNGs in the textures folder, see docs/textures.md
  texture_overrides: false
  # experimental: save Roblox's textures to textures/saved, which uses more video memory
  save_textures: false

network:
  # an HTTP proxy for websites, as host:port; games themselves do not use it
  proxy: ''

games:
  auto_rejoin: false
  history: true
";

pub fn config_file() -> PathBuf {
    paths::get().config_root.join("config.yaml")
}

pub fn load_text() -> String {
    std::fs::read_to_string(config_file()).unwrap_or_default()
}

pub fn save_text(text: &str) -> Result<(), String> {
    let path = config_file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        // Nightcap creates its config with mode 0600; credentials and tokens
        // can end up in integrations sections.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Creates the config file with the default schema when missing. Never
/// overwrites an existing file.
pub fn init() -> Result<(), String> {
    let path = config_file();
    if path.exists() {
        logger::info(&format!("Config already exists: {}", path.display()));
        return Ok(());
    }
    save_text(DEFAULT_CONFIG)?;
    logger::info(&format!("Created default config: {}", path.display()));
    Ok(())
}

fn require_text() -> Result<String, String> {
    if !config_file().exists() {
        return Err("no config.yaml yet; run `tophat init` first".to_string());
    }
    Ok(load_text())
}

pub fn get(path: &str) -> Result<Option<String>, String> {
    Ok(yamlcfg::get(&require_text()?, path))
}

pub fn set(path: &str, value: &str) -> Result<(), String> {
    let text = require_text()?;
    save_text(&yamlcfg::set(&text, path, value))
}

pub fn remove(path: &str) -> Result<(), String> {
    let text = require_text()?;
    save_text(&yamlcfg::remove(&text, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_nightcap_flavoured() {
        assert_eq!(
            yamlcfg::get(DEFAULT_CONFIG, "version"),
            Some("1".to_string())
        );
        assert_eq!(
            yamlcfg::get(DEFAULT_CONFIG, "graphics.backend"),
            Some("direct-vulkan".to_string())
        );
        // Nightcap-only sections are present
        for path in [
            "window.close_on_leave",
            "input.raw_mouse",
            "input.system_cursor",
            "overlay.fps",
            "overlay.ping",
            "overlay.location",
            "assets.overlay",
        ] {
            assert!(
                yamlcfg::get(DEFAULT_CONFIG, path).is_some(),
                "default config missing {path}"
            );
        }
        // editing the default round-trips and keeps comments
        let out = yamlcfg::set(DEFAULT_CONFIG, "graphics.frame_rate_limit", "display");
        assert_eq!(
            yamlcfg::get(&out, "graphics.frame_rate_limit"),
            Some("display".to_string())
        );
        assert!(out.contains("# Tophat configuration"));
    }
}
