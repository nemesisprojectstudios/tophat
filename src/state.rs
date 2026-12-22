// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Persistent JSON state stores (adapted from Ruststrap's state.rs).
//!
//! Only the storage machinery and the first-launch flag are ported so far;
//! the settings schema arrives with the milestone 1 config work.

use std::io;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::logger;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct State {
    pub is_first_launch: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            is_first_launch: true,
        }
    }
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str(&contents) {
            Ok(value) => value,
            Err(e) => {
                logger::error(&format!(
                    "Failed to parse {}: {e}; using defaults",
                    path.display()
                ));
                T::default()
            }
        },
        Err(_) => T::default(),
    }
}

pub fn save<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must be absolute",
        ));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let contents = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    write_atomic(path, contents.as_bytes())
}

/// Writes via temp file + rename so a crash never leaves a truncated store behind.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp: PathBuf = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&temp)?;
        io::Write::write_all(&mut file, bytes)?;
        io::Write::flush(&mut file)?;
        file.sync_all().ok();
    }
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip_pascal_case() {
        let state = State::default();
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"IsFirstLaunch\":true"));
        let back: State = serde_json::from_str(&json).unwrap();
        assert_eq!(back.is_first_launch, state.is_first_launch);

        let legacy: State = serde_json::from_str("{}").unwrap();
        assert!(legacy.is_first_launch);
    }

    #[test]
    fn save_requires_absolute_path() {
        let err = save(Path::new("relative.json"), &State::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn load_defaults_on_missing_or_broken_files() {
        let dir = std::env::temp_dir().join(format!("tophat-state-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("missing.json");
        let _ = std::fs::remove_file(&missing);
        let state: State = load(&missing);
        assert!(state.is_first_launch);

        let broken = dir.join("broken.json");
        std::fs::write(&broken, "{not json").unwrap();
        let state: State = load(&broken);
        assert!(state.is_first_launch);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
