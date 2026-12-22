// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Tophat in the desktop's app menu, which also opens Roblox's links.

use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "tophat.desktop";
const LINKS: [&str; 2] = ["x-scheme-handler/roblox", "x-scheme-handler/roblox-player"];

fn file() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|path| !path.is_empty());
    let data = data.map(PathBuf::from);
    let data = data.unwrap_or_else(|| crate::paths::home_dir().join(".local/share"));
    data.join("applications").join(NAME)
}

fn entry(program: &str) -> String {
    let mut quoted = String::new();
    for c in program.chars() {
        match c {
            '"' | '`' | '$' => quoted.push_str("\\\\"),
            // Once for the argument and once for the value.
            '\\' => quoted.push_str("\\\\\\"),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    let links = LINKS.join(";");
    format!(
        "[Desktop Entry]\nType=Application\nName=Tophat\nGenericName=Roblox Player\n\
         Comment=Play Roblox on Linux\nExec=\"{quoted}\" open %u\nIcon=input-gaming\n\
         StartupWMClass=tophat\nCategories=Game;\nTerminal=false\nMimeType={links};\n"
    )
}

fn program() -> Result<String, String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let program = program.into_os_string().into_string();
    program.map_err(|_| "Tophat's folder has an unusual name".to_string())
}

/// Whether the menu starts this copy of Tophat.
pub fn is_added() -> bool {
    program().is_ok_and(|program| {
        std::fs::read_to_string(file()).is_ok_and(|text| text == entry(&program))
    })
}

fn write(file: &Path, text: &str) -> Result<(), String> {
    let folder = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(file, text))
        .map_err(|error| format!("{}: {error}", file.display()))
}

/// Adds the menu entry. Returns whether links open with it too.
pub fn add() -> Result<bool, String> {
    write(&file(), &entry(&program()?))?;
    let result = Command::new("xdg-mime")
        .arg("default")
        .arg(NAME)
        .args(LINKS)
        .status();
    Ok(result.is_ok_and(|status| status.success()))
}

pub fn remove() -> Result<(), String> {
    let file = file();
    std::fs::remove_file(&file).map_err(|error| format!("{}: {error}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_quoted_as_desktops_expect() {
        let text = entry("/opt/my games/100%/tophat");
        assert!(text.contains("\nExec=\"/opt/my games/100%%/tophat\" open %u\n"));
        assert!(entry("/a$b").contains("\"/a\\\\$b\""));
        assert!(text.ends_with("x-scheme-handler/roblox-player;\n"));
    }
}
