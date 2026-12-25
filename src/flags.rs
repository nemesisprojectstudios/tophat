// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Fast flags outside the window: reading them from anything people share, what
//! is known about a name, and where other launchers keep theirs. The allowlist
//! and the idea of a lenient import are from Ruststrap's src/fastflags.rs.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::settings::flag_text;

pub type Flags = BTreeMap<String, String>;

/// The flags Roblox's desktop client accepts from its users, as of September
/// 2025 (devforum.roblox.com/t/3966569). Tophat applies every flag.
const ALLOWLIST: [&str; 18] = [
    "DFFlagDebugPauseVoxelizer",
    "DFFlagDisableDPIScale",
    "DFFlagTextureQualityOverrideEnabled",
    "DFIntCSGLevelOfDetailSwitchingDistance",
    "DFIntCSGLevelOfDetailSwitchingDistanceL12",
    "DFIntCSGLevelOfDetailSwitchingDistanceL23",
    "DFIntCSGLevelOfDetailSwitchingDistanceL34",
    "DFIntDebugFRMQualityLevelOverride",
    "DFIntTextureQualityOverride",
    "FFlagDebugGraphicsPreferD3D11",
    "FFlagDebugGraphicsPreferOpenGL",
    "FFlagDebugGraphicsPreferVulkan",
    "FFlagDebugSkyGray",
    "FFlagHandleAltEnterFullscreenManually",
    "FIntDebugForceMSAASamples",
    "FIntFRMMaxGrassDistance",
    "FIntFRMMinGrassDistance",
    "FIntGrassMovementReducedMotionFactor",
];

pub fn is_allowlisted(name: &str) -> bool {
    ALLOWLIST.contains(&name)
}

/// The type in a flag's name, and the name Roblox's library has for it.
fn split(name: &str) -> Option<(&str, &str)> {
    let rest = ["DF", "SF", "F"]
        .iter()
        .find_map(|scope| name.strip_prefix(scope))?;
    ["Flag", "Int", "String", "Log"]
        .iter()
        .find_map(|kind| Some((*kind, rest.strip_prefix(kind)?)))
        .filter(|(_, rest)| !rest.is_empty())
}

/// Roblox's variants of a flag for some places or an experiment.
fn without_variant(name: &str) -> (&str, bool) {
    [
        "_PlaceFilter",
        "_UniverseFilter",
        "_DataCenterFilter",
        "_IXP",
    ]
    .iter()
    .find_map(|suffix| name.strip_suffix(suffix))
    .map_or((name, false), |name| (name, true))
}

/// Every flag Roblox has, as sorted hashes: the names it publishes and those in
/// its library. Neither list is complete alone.
#[derive(Default)]
pub struct Known(Vec<u64>);

fn hash(name: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

impl Known {
    /// Reads about 120 MB; not for the window's thread.
    pub fn load(published: &Path, library: Option<&Path>) -> Known {
        let published = std::fs::read_to_string(published).unwrap_or_default();
        let library = library.and_then(|library| std::fs::read(library).ok());
        Known::new(&published, &library.unwrap_or_default())
    }

    fn new(published: &str, library: &[u8]) -> Known {
        let mut hashes = Vec::new();
        let document: Value = serde_json::from_str(published).unwrap_or_default();
        if let Some(flags) = document["applicationSettings"].as_object() {
            hashes.extend(flags.keys().map(|name| hash(name.as_bytes())));
        }
        let is_name = |text: &&[u8]| {
            (4..=200).contains(&text.len())
                && text.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        };
        let names = library.split(|byte| *byte == 0).filter(is_name);
        hashes.extend(names.map(hash));
        hashes.sort_unstable();
        hashes.dedup();
        Known(hashes)
    }

    fn has(&self, name: &str) -> bool {
        self.0.binary_search(&hash(name.as_bytes())).is_ok()
    }

    fn has_flag(&self, name: &str) -> bool {
        let (plain, _) = without_variant(name);
        self.has(name) || self.has(plain) || split(plain).is_some_and(|(_, rest)| self.has(rest))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    /// Why Roblox cannot use it.
    Invalid(&'static str),
    Allowlisted,
    Unknown,
    /// Exists, or nothing is known yet.
    Plain,
}

pub fn status(name: &str, value: &str, known: &Known) -> Status {
    let is_name = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    if name.is_empty() || !name.bytes().all(is_name) {
        return Status::Invalid("A name has only letters, digits and underscores");
    }
    let (plain, is_variant) = without_variant(name);
    let Some((kind, _)) = split(plain) else {
        // Roblox has a few old names without a type.
        return if known.has(name) {
            Status::Plain
        } else {
            Status::Invalid("A name starts with its type, like FFlag, DFInt or FString")
        };
    };
    let value = value.trim();
    match kind {
        _ if is_variant => {}
        "Flag"
            if !["true", "false"]
                .iter()
                .any(|b| value.eq_ignore_ascii_case(b)) =>
        {
            return Status::Invalid("The value must be True or False");
        }
        "Int" if value.parse::<i32>().is_err() => {
            return Status::Invalid("The value must be a whole number");
        }
        // Like "Warning", "6" or "Warning,6".
        "Log" if value.is_empty() || !value.split(',').all(|part| part.bytes().all(is_name)) => {
            return Status::Invalid("The value must be a level, like Info or 6");
        }
        _ => {}
    }
    // Some flags on the allowlist are gone from Roblox by now.
    if !known.0.is_empty() && !known.has_flag(name) {
        Status::Unknown
    } else if is_allowlisted(name) {
        Status::Allowlisted
    } else {
        Status::Plain
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Import {
    pub flags: Flags,
    /// Entries that are no text, number or boolean.
    pub skipped: usize,
}

#[derive(Debug, PartialEq)]
enum Token {
    Text(String),
    Mark(char),
}

fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() || c == '\u{feff}' || c == '`' => {}
            '#' => drop(chars.by_ref().find(|c| *c == '\n')),
            '/' if chars.peek() == Some(&'/') => drop(chars.by_ref().find(|c| *c == '\n')),
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            '"' | '\'' | '“' | '”' => {
                let ends = |c| match c {
                    '“' | '”' => ['“', '”'],
                    c => [c, c],
                };
                let (ends, mut word) = (ends(c), String::new());
                while let Some(c) = chars.next_if(|c| *c != '\n') {
                    match c {
                        c if ends.contains(&c) => break,
                        '\\' => match chars.next() {
                            Some('n') => word.push('\n'),
                            Some('t') => word.push('\t'),
                            Some(c) => word.push(c),
                            None => {}
                        },
                        c => word.push(c),
                    }
                }
                tokens.push(Token::Text(word));
            }
            '{' | '}' | '[' | ']' | ':' | '=' | ',' => tokens.push(Token::Mark(c)),
            c => {
                let mut word = String::from(c);
                let is_word = |c: &char| !c.is_whitespace() && !"{}[]:=,\"'“”".contains(*c);
                while let Some(c) = chars.next_if(is_word) {
                    word.push(c);
                }
                tokens.push(Token::Text(word));
            }
        }
    }
    tokens
}

const WRAPPERS: [&str; 4] = ["fflags", "applicationSettings", "flags", "fastFlags"];

fn from_map(map: &Map<String, Value>) -> Import {
    for name in WRAPPERS {
        if let Some(Value::Object(inner)) = map.get(name) {
            return from_map(inner);
        }
    }
    let mut import = Import::default();
    for (name, value) in map {
        match value {
            Value::String(_) | Value::Number(_) | Value::Bool(_) => {
                let name = name.trim().to_string();
                import.flags.insert(name, spelled(&flag_text(value)));
            }
            _ => import.skipped += 1,
        }
    }
    import
}

/// Booleans the way Roblox writes them.
fn spelled(value: &str) -> String {
    match value {
        "true" => "True".to_string(),
        "false" => "False".to_string(),
        value => value.to_string(),
    }
}

/// Pairs of a name and a value, whatever stands around them: comments, missing
/// or extra commas and braces, other quotes, `name = value` lines or a section
/// of a TOML file.
fn from_tokens(text: &str) -> Import {
    let tokens = tokens(text);
    // Only what a wrapper holds, if there is one.
    let is_wrapper = |token: &Token| {
        matches!(token, Token::Text(name)
            if WRAPPERS.contains(&name.rsplit('.').next().unwrap_or_default()))
    };
    let start = tokens.windows(3).position(|next| {
        is_wrapper(&next[0])
            && (next[1] == Token::Mark(']')
                || (matches!(next[1], Token::Mark(':' | '=')) && next[2] == Token::Mark('{')))
    });
    let (mut at, is_section) = match start {
        Some(at) if tokens[at + 1] == Token::Mark(']') => (at + 2, true),
        Some(at) => (at + 3, false),
        None => (0, false),
    };
    let mut import = Import::default();
    let mut depth = 0;
    while at < tokens.len() {
        match (&tokens[at], tokens.get(at + 1), tokens.get(at + 2)) {
            (Token::Text(name), Some(Token::Mark(':' | '=')), Some(Token::Text(value)))
                if depth <= 1 =>
            {
                let name = name.trim().to_string();
                import.flags.insert(name, spelled(value.trim()));
                at += 3;
                continue;
            }
            (Token::Text(_), Some(Token::Mark(':' | '=')), Some(Token::Mark('{' | '['))) => {
                import.skipped += 1;
                depth += 2;
                at += 3;
                continue;
            }
            (Token::Mark('['), ..) if is_section && depth == 0 => break,
            (Token::Mark('{'), ..) => depth += 1,
            (Token::Mark('}' | ']'), ..) if start.is_some() && depth == 0 => break,
            (Token::Mark('}' | ']'), ..) => depth = if depth >= 2 { depth - 2 } else { 0 },
            _ => {}
        }
        at += 1;
    }
    import
}

pub fn parse(text: &str) -> Result<Import, String> {
    let import = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(map)) => from_map(&map),
        Ok(_) => return Err("this is JSON, but not a list of names and values".to_string()),
        Err(_) => from_tokens(text),
    };
    if import.flags.is_empty() {
        return Err("no flags found; expected lines like \"FFlagName\": \"True\"".to_string());
    }
    Ok(import)
}

/// Reads the user's own file, in which having no flags is no mistake.
pub fn parse_own(text: &str) -> Result<Import, String> {
    let rest = text.trim_start_matches('\u{feff}');
    let is_empty = rest.chars().all(|c| c.is_whitespace() || "{}".contains(c));
    if is_empty {
        return Ok(Import::default());
    }
    parse(text)
}

/// Makes Roblox show these flags and their values in the top left corner.
pub const SHOW_FLAGS: &str = "FStringDebugShowFlagState";

pub fn shown_in_game<'a>(names: impl Iterator<Item = &'a String>) -> String {
    let names = names.filter(|name| *name != SHOW_FLAGS);
    let names: Vec<_> = names.filter_map(|name| Some(split(name)?.1)).collect();
    names.join(",")
}

pub fn read(file: &Path) -> Result<Import, String> {
    let bytes = std::fs::read(file).map_err(|error| format!("{}: {error}", file.display()))?;
    // Notepad's "Unicode".
    let text = match bytes.strip_prefix(&[0xff, 0xfe]) {
        Some(wide) => {
            let units = wide
                .as_chunks()
                .0
                .iter()
                .map(|unit| u16::from_le_bytes(*unit));
            String::from_utf16_lossy(&units.collect::<Vec<_>>())
        }
        None => String::from_utf8_lossy(&bytes).into_owned(),
    };
    parse(&text).map_err(|error| format!("{}: {error}", file.display()))
}

pub fn to_json(flags: &Flags) -> String {
    serde_json::to_string_pretty(flags).unwrap_or_default()
}

/// Flags another launcher has.
pub struct Source {
    pub name: String,
    pub file: PathBuf,
    pub flags: Flags,
}

/// Launchers made from Bloxstrap, which all keep its folders.
const BLOXSTRAPS: [&str; 6] = [
    "Bloxstrap",
    "Corestrap",
    "Fishstrap",
    "Froststrap",
    "Voidstrap",
    "Ruststrap",
];

fn subfolders(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut folders: Vec<_> = entries.map(|entry| entry.path()).collect();
    folders.sort();
    folders
}

fn bloxstrap_files(name: &str, folder: &Path) -> Vec<(String, PathBuf)> {
    let own = "ClientSettings/ClientAppSettings.json";
    let mut files = vec![
        (name.to_string(), folder.join("Modifications").join(own)),
        (name.to_string(), folder.join("Roblox/Player").join(own)),
    ];
    for profile in subfolders(&folder.join("SavedFlagProfiles")) {
        let title = profile.file_stem().unwrap_or_default().to_string_lossy();
        files.push((format!("{name}, profile “{title}”"), profile));
    }
    files
}

/// The files that may exist below these folders. `bases` hold one folder for
/// each launcher.
fn candidates(home: &Path, config: &Path, bases: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    for base in bases {
        for name in BLOXSTRAPS {
            files.extend(bloxstrap_files(name, &base.join(name)));
        }
        for version in subfolders(&base.join("Roblox/Versions")) {
            let file = version.join("ClientSettings/ClientAppSettings.json");
            files.push(("Roblox".to_string(), file));
        }
    }
    let flatpaks = home.join(".var/app");
    let sober = "org.vinegarhq.Sober/config/sober/config.json";
    let vinegar = "org.vinegarhq.Vinegar/config/vinegar/config.toml";
    for (name, file) in [
        ("Sober", flatpaks.join(sober)),
        ("Nightcap or Mocktail", config.join("mocktail/fflags.json")),
        ("Vinegar", flatpaks.join(vinegar)),
        ("Vinegar", config.join("vinegar/config.toml")),
    ] {
        files.push((name.to_string(), file));
    }
    files
}

/// Where Windows says a launcher was installed, if not in the usual folder.
#[cfg(windows)]
fn installed_folder(name: &str) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let key = format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{name}");
    let output = std::process::Command::new("reg")
        .args(["query", &key, "/v", "InstallLocation"])
        .creation_flags(NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (_, folder) = text.split_once("REG_SZ")?;
    Some(PathBuf::from(folder.lines().next()?.trim()))
}

/// Every launcher on this computer that has flags.
pub fn sources() -> Vec<Source> {
    let variable = |name: &str| {
        let value = std::env::var_os(name).filter(|value| !value.is_empty());
        value.map(PathBuf::from)
    };
    let home = crate::paths::home_dir();
    let config = variable("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let data = variable("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
    let mut bases: Vec<_> = ["LOCALAPPDATA", "APPDATA"]
        .into_iter()
        .filter_map(variable)
        .collect();
    if cfg!(not(windows)) {
        bases.extend([data, config.clone()]);
        // Launchers for Windows, run with Wine.
        let prefix = variable("WINEPREFIX").unwrap_or_else(|| home.join(".wine"));
        for user in subfolders(&prefix.join("drive_c/users")) {
            bases.push(user.join("AppData/Local"));
        }
    }
    #[allow(unused_mut)]
    let mut files = candidates(&home, &config, &bases);
    #[cfg(windows)]
    for name in BLOXSTRAPS {
        if let Some(folder) = installed_folder(name) {
            files.extend(bloxstrap_files(name, &folder));
        }
    }
    let mut seen = std::collections::HashSet::new();
    files.retain(|(_, file)| file.is_file() && seen.insert(file.clone()));
    let read = |(name, file): (String, PathBuf)| {
        let flags = read(&file).ok()?.flags;
        Some(Source { name, file, flags })
    };
    files.into_iter().filter_map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(text: &str) -> Vec<(String, String)> {
        parse(text).unwrap().flags.into_iter().collect()
    }

    #[test]
    fn a_status_says_what_is_wrong_first() {
        let published = r#"{"applicationSettings":{"FFlagReal":"True","OldName":"5"}}"#;
        let known = Known::new(published, b"\0DebugSkyGray\0HiddenLimit\0no name\0");
        let of = |name: &str, value: &str| status(name, value, &known);
        assert_eq!(of("FFlagReal", "true"), Status::Plain);
        assert_eq!(of("DFIntHiddenLimit", "-4"), Status::Plain);
        assert_eq!(of("DFIntHiddenLimit_PlaceFilter", "4;1818"), Status::Plain);
        assert_eq!(of("OldName", "x"), Status::Plain);
        assert_eq!(of("DFLogReal", "Warning,6"), Status::Unknown);
        assert_eq!(of("FFlagDebugSkyGray", "False"), Status::Allowlisted);
        assert_eq!(of("FFlagMadeUp", "True"), Status::Unknown);
        assert_eq!(of("DFIntTextureQualityOverride", "1"), Status::Unknown);
        for (name, value) in [
            ("FFlagReal", "1"),
            ("FFlagDebugSkyGray", "yes"),
            ("DFIntHiddenLimit", "4.5"),
            ("DFIntHiddenLimit", "99999999999"),
            ("FFlag Real", "True"),
            ("FFlag", "True"),
            ("NewName", "True"),
            ("", "True"),
        ] {
            assert!(matches!(of(name, value), Status::Invalid(_)), "{name}");
        }
        // Without a list nothing is called unknown.
        let nothing = Known::default();
        assert_eq!(status("FFlagMadeUp", "True", &nothing), Status::Plain);
    }

    #[test]
    fn every_shape_people_share_is_read() {
        let expected = [
            ("DFIntB".to_string(), "5".to_string()),
            ("FFlagA".to_string(), "True".to_string()),
        ];
        for text in [
            r#"{"FFlagA": "True", "DFIntB": 5}"#,
            "\u{feff}{\r\n\r\n  \"FFlagA\": true, // on\r\n  /* b */ \"DFIntB\": \"5\",\r\n}",
            "\"FFlagA\": \"True\",\n\"DFIntB\": \"5\"",
            "{\"FFlagA\": \"True\"\n\"DFIntB\": \"5\"",
            "```json\n{'FFlagA': True, 'DFIntB': 5}\n```",
            "{“FFlagA”: “True”, “DFIntB”: “5”}",
            "# mine\nFFlagA=true\nDFIntB = 5\n",
            r#"{"api": {"x": 1}, "fflags": {"FFlagA": true, "DFIntB": 5}}"#,
            "{\"x\": 1, \"fflags\": {\"FFlagA\": true, \"DFIntB\": 5,}, \"y\": 2,}",
            "[env]\nZ = \"1\"\n[player.fflags]\nFFlagA = true\nDFIntB = 5\n[studio]\nw = 2\n",
        ] {
            assert_eq!(flags(text), expected, "{text}");
        }
    }

    #[test]
    fn the_own_file_may_be_empty_or_hold_comments() {
        for text in ["", " \n", "{}", "\u{feff}{\n}\n"] {
            assert_eq!(parse_own(text), Ok(Import::default()), "{text}");
        }
        let import = parse_own("{\n // mine\n \"FFlagA\": true, \"x\": [1],\n}").unwrap();
        assert_eq!((import.flags.len(), import.skipped), (1, 1));
        assert!(parse_own("hello").is_err());
        let names = ["DFIntB", "FFlagA", SHOW_FLAGS].map(String::from);
        assert_eq!(shown_in_game(names.iter()), "B,A");
    }

    #[test]
    fn what_is_no_flag_is_skipped_and_counted() {
        let strict = parse(r#"{"FFlagA": "True", "x": [1], "y": {"z": 1}, "n": null}"#).unwrap();
        assert_eq!((strict.flags.len(), strict.skipped), (1, 3));
        let loose = parse(r#"{"y": {"z": 1}, "FFlagA": "True",}"#).unwrap();
        assert_eq!((loose.flags.len(), loose.skipped), (1, 1));
        for text in ["", "hello", "[1, 2]", "\"text\"", "{", "<html>"] {
            assert!(parse(text).is_err(), "{text}");
        }
        let kept = flags(r#"{"FStringUrl": "https://a.b/c", "FStringEmpty": ""}"#);
        assert_eq!(kept[1].1, "https://a.b/c");
        assert_eq!(kept[0].1, "");
        let exported = to_json(&parse("FFlagA=true").unwrap().flags);
        assert_eq!(flags(&exported), flags("FFlagA=True"));
    }

    #[test]
    fn launchers_are_found_in_their_folders() {
        let root = std::env::temp_dir().join(format!("tophat-sources-{}", std::process::id()));
        let local = root.join("local");
        for file in [
            "local/Fishstrap/Modifications/ClientSettings/ClientAppSettings.json",
            "local/Bloxstrap/SavedFlagProfiles/Fast.json",
            "local/Roblox/Versions/version-1/ClientSettings/ClientAppSettings.json",
            ".var/app/org.vinegarhq.Sober/config/sober/config.json",
            ".config/mocktail/fflags.json",
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, r#"{"FFlagA": "True"}"#).unwrap();
        }
        let mut names: Vec<_> = candidates(&root, &root.join(".config"), &[local])
            .into_iter()
            .filter(|(_, file)| read(file).is_ok())
            .map(|(name, _)| name)
            .collect();
        names.sort();
        std::fs::remove_dir_all(&root).unwrap();
        let expected = [
            "Bloxstrap, profile “Fast”",
            "Fishstrap",
            "Nightcap or Mocktail",
            "Roblox",
            "Sober",
        ];
        assert_eq!(names, expected);
    }
}
