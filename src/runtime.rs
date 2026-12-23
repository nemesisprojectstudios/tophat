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

pub const DEFAULT_WINDOWED_APP_PARAMS: &str = "{\"launchMode\":\"normal\",\"placeId\":0}";

pub const DEFAULT_HEADLESS_APP_PARAMS: &str = "{\"launchMode\":\"headless\",\"placeId\":0}";

pub mod android_assets;

#[allow(dead_code)]
pub mod android_media;

#[allow(dead_code)]
pub mod android_stub;

#[allow(dead_code)]
pub mod android_system;

pub mod app_policy;

pub mod audio;

pub mod bionic_atfork;
#[allow(dead_code)]
mod thread_value;

pub mod bionic_dns;
#[allow(dead_code)]
pub mod bionic_fortify;

#[allow(dead_code)]
pub mod bionic_host;

#[allow(dead_code)]
pub mod bionic_large_file;

#[allow(dead_code)]
#[cfg(unix)]
pub mod bionic_locale;

#[allow(dead_code)]
pub mod bionic_path;

#[allow(dead_code)]
pub mod bionic_pthread;

#[allow(dead_code)]
pub mod bionic_pthread_primitives;

#[allow(dead_code)]
pub mod bionic_pthread_sync;

#[allow(dead_code)]
#[cfg(unix)]
pub mod bionic_signal;

#[allow(dead_code)]
#[cfg(unix)]
pub mod bionic_stdio;

#[allow(dead_code)]
pub mod bionic_sysconf;

pub mod browser_service;

pub mod browser_tracker;
#[allow(dead_code)]
pub mod client_settings;
#[allow(dead_code)]
pub mod dependency;

pub mod discord;
#[allow(dead_code)]
pub mod display_size;
#[allow(dead_code)]
pub mod elf_loader;
#[allow(dead_code)]
pub mod elf_mapper;

#[allow(dead_code)]
pub mod errno;

pub mod fullscreen;

#[cfg_attr(windows, path = "runtime/windows/game_mode.rs")]
pub mod game_mode;

pub mod gamepads;

pub mod games;

#[allow(dead_code)]
pub mod graphics_stub;
#[allow(dead_code)]
pub mod guest;
pub mod guest_abi;

pub mod guest_dl;

pub mod guest_images;

pub mod guest_lifecycle;

pub mod input;

pub mod instance;
#[allow(dead_code)]
pub mod jni_ffi;
#[allow(dead_code)]
pub mod jni_roblox;

#[allow(dead_code)]
pub mod jni_roblox_graph;
#[allow(dead_code)]
pub mod jni_runtime;
#[allow(dead_code)]
pub mod jni_string;

pub mod jni_text_box;
#[allow(dead_code)]
pub mod jnivm;
pub mod launch;
pub mod launch_uri;
#[allow(dead_code)]
pub mod linker;

pub mod links;

#[cfg(windows)]
pub mod local_stream;
pub mod message_bus;
#[cfg_attr(windows, path = "runtime/windows/opengl.rs")]
pub mod opengl;
pub mod paths;

pub mod performance;

pub mod server_info;

pub mod session;

pub mod startup_bridges;

pub mod stats_overlay;

pub mod store;

pub mod text_editor;

pub mod text_overlay;

pub mod voice_chat;

pub mod vulkan;
#[cfg(windows)]
#[path = "runtime/windows/vulkan_abi.rs"]
mod vulkan_abi;

pub mod vulkan_etc2;

mod vulkan_keep;

#[cfg(windows)]
#[path = "runtime/windows/vulkan_minimized.rs"]
mod vulkan_minimized;

pub mod vulkan_slow;

pub mod vulkan_text;
pub mod vulkan_textures;

pub mod web_pages;

pub mod web_protocol;

pub mod web_window;

pub mod window;

pub mod windowed;
#[cfg(windows)]
#[allow(clippy::missing_safety_doc)]
#[path = "runtime/windows/winlibc/mod.rs"]
pub mod winlibc;

/// A path as Roblox gets to see it. Only Windows' differ.
pub fn guest_path(path: &std::path::Path) -> String {
    #[cfg(windows)]
    return winlibc::guest_path(path);
    #[cfg(unix)]
    path.to_string_lossy().into_owned()
}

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
