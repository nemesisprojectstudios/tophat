// SPDX-License-Identifier: Apache-2.0

//! Headless runtime foundations (port of Nightcap's runtime/ modules).
//!
//! The first usable state is a headless run: resolve the active payload from
//! the store, publish it under the guest's rbx_bin paths and load
//! libroblox.so. UI, audio and webview stay deferred.
//!
//! Tophat uses its own XDG roots and store layout (see src/paths.rs) instead
//! of Nightcap's mocktail names; Sober-compatible paths are kept for the
//! sober-aware fallbacks.

#[cfg(not(windows))]
pub const DEFAULT_WINDOWED_APP_PARAMS: &str = "{\"launchMode\":\"normal\",\"placeId\":0}";
#[cfg(not(windows))]
pub const DEFAULT_HEADLESS_APP_PARAMS: &str = "{\"launchMode\":\"headless\",\"placeId\":0}";

#[cfg(unix)]
pub mod android_assets;
#[cfg(unix)]
#[allow(dead_code)]
pub mod android_media;
#[cfg(unix)]
#[allow(dead_code)]
pub mod android_stub;
#[cfg(unix)]
#[allow(dead_code)]
pub mod android_system;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod app_policy;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod audio;
#[cfg(unix)]
#[allow(dead_code)]
pub mod bionic_atfork;
#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
pub mod bionic_dns;
#[allow(dead_code)]
pub mod bionic_fortify;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_host;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_large_file;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_locale;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_path;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_pthread;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_pthread_primitives;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_pthread_sync;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_signal;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub mod bionic_stdio;
#[cfg(unix)]
#[allow(dead_code)]
pub mod bionic_sysconf;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod browser_service;
#[cfg(target_os = "linux")]
pub mod browser_tracker;
#[allow(dead_code)]
pub mod client_settings;
#[cfg(all(unix, target_pointer_width = "64"))]
#[allow(dead_code)]
pub mod dependency;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod discord;
#[allow(dead_code)]
pub mod display_size;
#[allow(dead_code)]
pub mod elf_loader;
#[allow(dead_code)]
pub mod elf_mapper;
#[cfg(unix)]
#[allow(dead_code)]
pub mod errno;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod fullscreen;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod game_mode;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod gamepads;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod games;
#[cfg(unix)]
#[allow(dead_code)]
pub mod graphics_stub;
#[allow(dead_code)]
pub mod guest;
#[cfg(target_os = "linux")]
pub mod guest_dl;
#[cfg(unix)]
pub mod guest_images;
#[cfg(unix)]
pub mod guest_lifecycle;
#[cfg(target_os = "linux")]
pub mod input;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod instance;
#[allow(dead_code)]
pub mod jni_ffi;
#[allow(dead_code)]
pub mod jni_roblox;
#[cfg(target_pointer_width = "64")]
#[allow(dead_code)]
pub mod jni_roblox_graph;
#[allow(dead_code)]
pub mod jni_runtime;
#[allow(dead_code)]
pub mod jni_string;
#[cfg(target_os = "linux")]
pub mod jni_text_box;
#[allow(dead_code)]
pub mod jnivm;
pub mod launch;
pub mod launch_uri;
#[allow(dead_code)]
pub mod linker;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod links;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod message_bus;
#[cfg(target_os = "linux")]
pub mod opengl;
pub mod paths;
#[cfg(target_os = "linux")]
pub mod performance;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod server_info;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod session;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod startup_bridges;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod stats_overlay;
#[cfg(target_os = "linux")]
pub mod store;
#[cfg(target_os = "linux")]
pub mod text_editor;
#[cfg(target_os = "linux")]
pub mod text_overlay;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod voice_chat;
#[cfg(target_os = "linux")]
pub mod vulkan;
#[cfg(target_os = "linux")]
pub mod vulkan_etc2;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod vulkan_keep;
#[cfg(target_os = "linux")]
pub mod vulkan_slow;
#[cfg(target_os = "linux")]
pub mod vulkan_text;
#[cfg(target_os = "linux")]
pub mod vulkan_textures;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod web_pages;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod web_protocol;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod web_window;
#[cfg(target_os = "linux")]
pub mod window;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub mod windowed;

#[cfg(test)]
use std::collections::HashMap;

/// Read-only environment abstraction (Nightcap's runtime/environment.h).
/// Production uses the process environment; tests use a map.
pub trait Environment {
    fn get(&self, name: &str) -> Option<String>;

    fn has_non_empty(&self, name: &str) -> bool {
        self.get(name).is_some_and(|value| !value.is_empty())
    }

    fn get_or(&self, name: &str, default_value: &str) -> String {
        match self.get(name) {
            Some(value) if !value.is_empty() => value,
            _ => default_value.to_string(),
        }
    }
}

pub struct ProcessEnvironment;

impl Environment for ProcessEnvironment {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// Deterministic map-backed environment for tests.
#[cfg(test)]
#[derive(Default)]
pub struct MapEnvironment {
    pub values: HashMap<String, String>,
}

#[cfg(test)]
impl Environment for MapEnvironment {
    fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_environment_defaults() {
        let mut environment = MapEnvironment::default();
        environment
            .values
            .insert("PRESENT".to_string(), "value".to_string());
        environment
            .values
            .insert("EMPTY".to_string(), String::new());
        assert!(environment.has_non_empty("PRESENT"));
        assert!(!environment.has_non_empty("EMPTY"));
        assert!(!environment.has_non_empty("MISSING"));
        assert_eq!(environment.get_or("PRESENT", "fallback"), "value");
        assert_eq!(environment.get_or("EMPTY", "fallback"), "fallback");
        assert_eq!(environment.get_or("MISSING", "fallback"), "fallback");
    }
}
