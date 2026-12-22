// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Roblox's own settings file, from Ruststrap's src/gbs.rs. Edits happen on the
//! text, so every property Tophat does not know stays as it is.

use std::path::{Path, PathBuf};

const TEMPLATE: &str = "<roblox version=\"4\">\r\n  <Item class=\"UserGameSettings\" referent=\"RBX0\">\r\n    <Properties>\r\n    </Properties>\r\n  </Item>\r\n</roblox>\r\n";

pub fn file_in(android_data_root: &Path) -> PathBuf {
    android_data_root.join("files/appData/GlobalBasicSettings_13.xml")
}

/// The file's text, or an empty document that Roblox fills with its defaults.
pub fn load(file: &Path) -> Result<String, String> {
    match std::fs::read_to_string(file) {
        Ok(text) => check(text).map_err(|error| format!("{}: {error}", file.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(TEMPLATE.to_string()),
        Err(error) => Err(format!("{}: {error}", file.display())),
    }
}

pub fn check(text: String) -> Result<String, String> {
    if text.contains("class=\"UserGameSettings\"") && text.contains("</Properties>") {
        Ok(text)
    } else {
        Err("not a Roblox settings file".to_string())
    }
}

/// Replaces the file in one step and keeps it read-only if it was.
pub fn save(file: &Path, text: &str) -> Result<(), String> {
    let read_only = is_read_only(file);
    let explain = |error: std::io::Error| format!("{}: {error}", file.display());
    if read_only {
        set_read_only(file, false)?;
    }
    crate::runtime::client_settings::replace_file(file, text).map_err(explain)?;
    if read_only {
        set_read_only(file, true)?;
    }
    Ok(())
}

pub fn is_read_only(file: &Path) -> bool {
    file.metadata()
        .is_ok_and(|data| data.permissions().readonly())
}

pub fn set_read_only(file: &Path, read_only: bool) -> Result<(), String> {
    let explain = |error: std::io::Error| format!("{}: {error}", file.display());
    let mut permissions = file.metadata().map_err(explain)?.permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut permissions,
        if read_only { 0o400 } else { 0o600 },
    );
    #[cfg(not(unix))]
    permissions.set_readonly(read_only);
    std::fs::set_permissions(file, permissions).map_err(explain)
}

/// Where a value is: its element's type and name, and the axis in a Vector2.
#[derive(Clone, Copy)]
pub struct Property {
    pub kind: &'static str,
    pub name: &'static str,
    pub axis: Option<&'static str>,
}

fn element(text: &str, kind: &str, name: &str) -> Option<std::ops::Range<usize>> {
    let open = format!("<{kind} name=\"{name}\">");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&format!("</{kind}>"))?;
    Some(start..end)
}

impl Property {
    fn range(&self, text: &str) -> Option<std::ops::Range<usize>> {
        let whole = element(text, self.kind, self.name)?;
        let Some(axis) = self.axis else {
            return Some(whole);
        };
        let open = format!("<{axis}>");
        let start = whole.start + text[whole.clone()].find(&open)? + open.len();
        let end = start + text[start..whole.end].find(&format!("</{axis}>"))?;
        Some(start..end)
    }

    pub fn get<'a>(&self, text: &'a str) -> Option<&'a str> {
        self.range(text).map(|range| text[range].trim())
    }

    /// Changes the value and adds the property if the file lacks it.
    pub fn set(&self, text: &str, value: &str) -> String {
        let mut text = text.to_string();
        if self.range(&text).is_none() {
            let Self { kind, name, .. } = self;
            // Roblox's default for both axes, the only vectors Tophat edits.
            let empty = self.axis.map_or("", |_| "<X>1</X><Y>1</Y>");
            let property = format!("  <{kind} name=\"{name}\">{empty}</{kind}>\r\n    ");
            if let Some(end) = text.find("</Properties>") {
                text.insert_str(end, &property);
            }
        }
        if let Some(range) = self.range(&text) {
            text.replace_range(range, value);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOLUME: Property = Property {
        kind: "float",
        name: "MasterVolume",
        axis: None,
    };
    const TURN_Y: Property = Property {
        kind: "Vector2",
        name: "MouseSensitivityFirstPerson",
        axis: Some("Y"),
    };

    #[test]
    fn known_values_change_and_the_rest_stays() {
        let old = "<Item class=\"UserGameSettings\">\n<Properties>\n<float name=\"MasterVolume\">1</float>\n<token name=\"Unknown\">7</token>\n</Properties>";
        let new = VOLUME.set(old, "0.5");
        assert_eq!(new, old.replace(">1<", ">0.5<"));
        assert_eq!(VOLUME.get(&new), Some("0.5"));
        assert_eq!(TURN_Y.get(&new), None);
    }

    #[test]
    fn missing_values_are_added_to_an_empty_file() {
        let text = TURN_Y.set(&VOLUME.set(TEMPLATE, "0.2"), "2.5");
        assert_eq!(VOLUME.get(&text), Some("0.2"));
        assert_eq!(TURN_Y.get(&text), Some("2.5"));
        let turn_x = Property {
            axis: Some("X"),
            ..TURN_Y
        };
        assert_eq!(turn_x.get(&text), Some("1"));
        assert_eq!(text.matches("<Properties>").count(), 1);
        assert!(check(text).is_ok());
        assert!(check("<html>".to_string()).is_err());
    }

    #[test]
    fn a_read_only_file_is_saved_and_stays_read_only() {
        let folder = std::env::temp_dir().join(format!("tophat-gbs-{}", std::process::id()));
        let file = file_in(&folder);
        assert_eq!(load(&file).unwrap(), TEMPLATE);
        save(&file, TEMPLATE).unwrap();
        assert!(!is_read_only(&file));
        set_read_only(&file, true).unwrap();
        let louder = VOLUME.set(TEMPLATE, "0.9");
        save(&file, &louder).unwrap();
        assert!(is_read_only(&file));
        assert_eq!(load(&file).unwrap(), louder);
        set_read_only(&file, false).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
