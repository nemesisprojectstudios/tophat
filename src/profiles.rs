// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Saved sets of fast flags and settings, one JSON file each. Flags are under
//! `fflags`, so other launchers can read them too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::flags::{self, Flags};
use crate::{paths, settings::flag_text};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub flags: Option<Flags>,
    pub settings: Option<BTreeMap<String, String>>,
}

impl Profile {
    fn to_json(&self) -> String {
        let mut document = json!({});
        if let Some(flags) = &self.flags {
            document["fflags"] = json!(flags);
        }
        if let Some(settings) = &self.settings {
            document["settings"] = json!(settings);
        }
        serde_json::to_string_pretty(&document).unwrap_or_default()
    }

    /// Also takes a plain list of flags.
    fn parse(text: &str) -> Result<Profile, String> {
        let document: Value = serde_json::from_str(text).unwrap_or_default();
        let settings = document["settings"].as_object().map(|settings| {
            let texts = settings
                .iter()
                .map(|(name, value)| (name.clone(), flag_text(value)));
            texts.collect()
        });
        let flags = match document["fflags"].as_object() {
            Some(flags) if flags.is_empty() => Some(Flags::new()),
            None if settings.is_some() => None,
            _ => Some(flags::parse(text)?.flags),
        };
        Ok(Profile { flags, settings })
    }

    pub fn summary(&self) -> String {
        let flags = self.flags.as_ref().map(|flags| match flags.len() {
            1 => "1 flag".to_string(),
            count => format!("{count} flags"),
        });
        let settings = self.settings.as_ref().map(|_| "all settings".to_string());
        let parts: Vec<_> = [flags, settings].into_iter().flatten().collect();
        parts.join(" and ")
    }
}

pub fn folder() -> PathBuf {
    paths::get().config_root.join("profiles")
}

fn file(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    let is_bad = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    if name.is_empty() || name.starts_with('.') || name.contains(is_bad) || name.len() > 100 {
        return Err(
            "A profile's name cannot be empty, start with a dot or contain / \\ : * ? \" < > |"
                .to_string(),
        );
    }
    Ok(folder.join(format!("{name}.json")))
}

pub fn exists(folder: &Path, name: &str) -> bool {
    file(folder, name).is_ok_and(|file| file.exists())
}

pub fn list(folder: &Path) -> Vec<(String, Profile)> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut profiles: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|file| file.extension().is_some_and(|end| end == "json"))
        .filter_map(|file| {
            let name = file.file_stem()?.to_str()?.to_string();
            Some((name, read(&file).ok()?))
        })
        .collect();
    profiles.sort_by_key(|(name, _)| name.to_lowercase());
    profiles
}

pub fn read(file: &Path) -> Result<Profile, String> {
    let explain = |error: String| format!("{}: {error}", file.display());
    let text = std::fs::read_to_string(file).map_err(|error| explain(error.to_string()))?;
    Profile::parse(&text).map_err(explain)
}

pub fn write(file: &Path, profile: &Profile) -> Result<(), String> {
    crate::runtime::client_settings::replace_file(file, &profile.to_json())
        .map_err(|error| format!("{}: {error}", file.display()))
}

pub fn save(folder: &Path, name: &str, profile: &Profile) -> Result<(), String> {
    write(&file(folder, name)?, profile)
}

/// Adds a file under its own name, or a numbered one if that is taken.
pub fn import(folder: &Path, source: &Path) -> Result<String, String> {
    let profile = read(source)?;
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let mut name = stem.trim().to_string();
    let mut number = 2;
    while exists(folder, &name) {
        name = format!("{} {number}", stem.trim());
        number += 1;
    }
    save(folder, &name, &profile)?;
    Ok(name)
}

pub fn delete(folder: &Path, name: &str) -> Result<(), String> {
    let file = file(folder, name)?;
    std::fs::remove_file(&file).map_err(|error| format!("{}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_saved_listed_imported_and_deleted() {
        let folder = std::env::temp_dir().join(format!("tophat-profiles-{}", std::process::id()));
        let flags = Flags::from([("FFlagA".to_string(), "True".to_string())]);
        let settings = BTreeMap::from([("window.width".to_string(), "5".to_string())]);
        let both = Profile {
            flags: Some(flags.clone()),
            settings: Some(settings),
        };
        let empty = Profile {
            flags: Some(Flags::new()),
            settings: None,
        };
        save(&folder, " Fast ", &both).unwrap();
        save(&folder, "empty", &empty).unwrap();
        let shared = folder.join("Fast.json");
        assert_eq!(import(&folder, &shared).unwrap(), "Fast 2");
        let plain = folder.join("plain.txt");
        std::fs::write(&plain, "FFlagA = true").unwrap();
        assert_eq!(import(&folder, &plain).unwrap(), "plain");
        let only_flags = Profile {
            flags: Some(flags),
            settings: None,
        };
        let expected = [
            ("empty", empty),
            ("Fast", both.clone()),
            ("Fast 2", both),
            ("plain", only_flags),
        ]
        .map(|(name, profile)| (name.to_string(), profile));
        assert_eq!(list(&folder), expected);
        assert_eq!(expected[1].1.summary(), "1 flag and all settings");
        delete(&folder, "Fast").unwrap();
        assert!(!exists(&folder, "Fast"));
        for name in ["", "../x", ".hidden", "a/b", "a:b"] {
            assert!(save(&folder, name, &Profile::default()).is_err(), "{name}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
