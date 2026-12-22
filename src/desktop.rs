// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Opening Roblox's links with Tophat, which on Linux also adds it to the
//! desktop's app menu.

#[cfg(not(windows))]
pub use linux::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use std::collections::BTreeMap;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    const SCHEMES: [&str; 2] = ["roblox", "roblox-player"];
    pub(crate) const WITHOUT_CONSOLE: u32 = 0x0800_0000;

    pub(crate) fn reg(arguments: &[&str]) -> Option<String> {
        let mut command = Command::new("reg");
        let output = command.args(arguments).creation_flags(WITHOUT_CONSOLE);
        let output = output.output().ok()?;
        let is_done = output.status.success();
        is_done.then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn key(scheme: &str) -> String {
        format!("HKCU\\Software\\Classes\\{scheme}")
    }

    /// What Windows runs for a link now.
    fn handler(scheme: &str) -> Option<String> {
        let text = reg(&[
            "query",
            &format!("{}\\shell\\open\\command", key(scheme)),
            "/ve",
        ])?;
        let (_, value) = text.split_once("REG_SZ")?;
        Some(value.trim().to_string()).filter(|value| !value.is_empty())
    }

    fn set_handler(scheme: &str, command: &str) -> Result<(), String> {
        let (root, name) = (key(scheme), format!("URL:{scheme}"));
        let open = format!("{root}\\shell\\open\\command");
        let add = |arguments: &[&str]| reg(&[&["add"], arguments, &["/f"]].concat());
        add(&[&root, "/ve", "/d", &name])
            .and_then(|_| add(&[&root, "/v", "URL Protocol", "/d", ""]))
            .and_then(|_| add(&[&open, "/ve", "/d", command]))
            .map(|_| ())
            .ok_or_else(|| "Windows refused to change what opens Roblox links".to_string())
    }

    fn own_handler() -> Result<String, String> {
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        Ok(format!("\"{}\" open \"%1\"", program.display()))
    }

    /// What opened links before Tophat did.
    fn backup() -> PathBuf {
        crate::paths::get().config_root.join("roblox-links.json")
    }

    /// Whether Roblox links open with this copy of Tophat.
    pub fn is_added() -> bool {
        own_handler().is_ok_and(|own| {
            let mut schemes = SCHEMES.iter();
            schemes.all(|scheme| handler(scheme).as_deref() == Some(&own))
        })
    }

    /// Makes Roblox links open with Tophat. Always returns true.
    pub fn add() -> Result<bool, String> {
        let own = own_handler()?;
        let is_foreign = |command: &String| !command.to_lowercase().contains("tophat");
        let before: BTreeMap<_, _> = SCHEMES
            .iter()
            .filter_map(|scheme| Some((*scheme, handler(scheme).filter(is_foreign)?)))
            .collect();
        if !before.is_empty() {
            let text = serde_json::to_string(&before).map_err(|error| error.to_string())?;
            std::fs::write(backup(), text)
                .map_err(|error| format!("{}: {error}", backup().display()))?;
        }
        for scheme in SCHEMES {
            set_handler(scheme, &own)?;
        }
        Ok(true)
    }

    /// Gives links back to what opened them before.
    pub fn remove() -> Result<(), String> {
        let text = std::fs::read_to_string(backup()).unwrap_or_default();
        let before: BTreeMap<String, String> = serde_json::from_str(&text).unwrap_or_default();
        for scheme in SCHEMES {
            match before.get(scheme) {
                Some(command) => set_handler(scheme, command)?,
                None => {
                    reg(&["delete", &key(scheme), "/f"])
                        .ok_or("Windows refused to change what opens Roblox links")?;
                }
            }
        }
        let _ = std::fs::remove_file(backup());
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Changes this user's registry, so it only runs when asked for.
        #[test]
        #[ignore]
        fn links_go_to_tophat_and_back() {
            crate::paths::init();
            set_handler("roblox-player", "\"C:\\Other App\\other.exe\" %1").unwrap();
            let before = handler("roblox-player");
            assert!(add().unwrap() && is_added());
            assert!(handler("roblox").unwrap().ends_with("\" open \"%1\""));
            remove().unwrap();
            assert!(!is_added());
            assert_eq!(handler("roblox-player"), before);
            assert_eq!(handler("roblox"), None);
        }
    }
}

#[cfg(not(windows))]
mod linux {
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
}
