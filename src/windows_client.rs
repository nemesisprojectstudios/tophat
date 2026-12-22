// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Roblox's own Windows app: installing it, the flags it reads and starting it.
//! The package list and its folders are from Ruststrap's src/manifest.rs. The
//! app itself is never changed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::http::Http;
use crate::logger::{info, warn};
use crate::{config, deployment, progress, settings, yamlcfg, ziparchive};

const PROGRAM: &str = "RobloxPlayerBeta.exe";
const SERVERS: [&str; 4] = [
    "https://setup.rbxcdn.com",
    "https://setup-aws.rbxcdn.com",
    "https://roblox-setup.cachefly.net",
    "https://s3.amazonaws.com/setup.roblox.com",
];
const TIMEOUT: Duration = Duration::from_secs(15);
const WORKERS: usize = 4;
const MAXIMUM_PACKAGE_BYTES: u64 = 2 << 30;
const APP_SETTINGS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<Settings>\r\n\t\
    <ContentFolder>content</ContentFolder>\r\n\t<BaseUrl>http://www.roblox.com</BaseUrl>\r\n\
    </Settings>\r\n";
/// Where each package belongs in the app's folder.
const FOLDERS: [(&str, &str); 23] = [
    ("RobloxApp.zip", ""),
    ("WebView2.zip", ""),
    ("WebView2RuntimeInstaller.zip", "WebView2RuntimeInstaller"),
    ("shaders.zip", "shaders"),
    ("ssl.zip", "ssl"),
    ("content-avatar.zip", "content/avatar"),
    ("content-configs.zip", "content/configs"),
    ("content-fonts.zip", "content/fonts"),
    ("content-models.zip", "content/models"),
    ("content-sky.zip", "content/sky"),
    ("content-sounds.zip", "content/sounds"),
    ("content-textures2.zip", "content/textures"),
    ("content-textures3.zip", "PlatformContent/pc/textures"),
    ("content-terrain.zip", "PlatformContent/pc/terrain"),
    ("content-platform-fonts.zip", "PlatformContent/pc/fonts"),
    (
        "content-platform-dictionaries.zip",
        "PlatformContent/pc/shared_compression_dictionaries",
    ),
    ("extracontent-luapackages.zip", "ExtraContent/LuaPackages"),
    ("extracontent-translations.zip", "ExtraContent/translations"),
    ("extracontent-models.zip", "ExtraContent/models"),
    ("extracontent-textures.zip", "ExtraContent/textures"),
    ("extracontent-places.zip", "ExtraContent/places"),
    ("Libraries.zip", ""),
    ("redist.zip", ""),
];
const RENDERER_FLAGS: [(&str, &str); 2] = [
    ("d3d11", "FFlagDebugGraphicsPreferD3D11"),
    ("vulkan", "FFlagDebugGraphicsPreferVulkan"),
];

#[derive(Clone, Debug, PartialEq)]
struct Package {
    name: String,
    md5: String,
    size: u64,
}

fn parse_packages(text: &str) -> Result<Vec<Package>, String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    if lines.next() != Some("v0") {
        return Err("Roblox's package list has an unknown format".to_string());
    }
    let mut packages = Vec::new();
    while let Some(name) = lines.next() {
        let (Some(md5), Some(size), Some(_)) = (lines.next(), lines.next(), lines.next()) else {
            return Err("Roblox's package list is cut off".to_string());
        };
        packages.push(Package {
            name: name.to_string(),
            md5: md5.to_string(),
            size: size.parse().map_err(|_| "a package has no size")?,
        });
    }
    Ok(packages)
}

fn local_data() -> PathBuf {
    let folder = std::env::var_os("LOCALAPPDATA").filter(|folder| !folder.is_empty());
    folder.map_or_else(|| crate::paths::get().data_root.clone(), PathBuf::from)
}

fn root() -> PathBuf {
    local_data().join("Tophat").join("Roblox")
}

/// The settings file Roblox's in-game menu changes.
pub fn settings_file() -> PathBuf {
    local_data().join("Roblox/GlobalBasicSettings_13.xml")
}

/// The installed version and its folder.
fn installed_in(root: &Path) -> Option<(String, PathBuf)> {
    let text = std::fs::read_to_string(root.join("installed.json")).ok()?;
    let document: Value = serde_json::from_str(&text).ok()?;
    let folder = root.join(document["folder"].as_str()?);
    let version = document["version"].as_str()?.to_string();
    folder.join(PROGRAM).is_file().then_some((version, folder))
}

pub fn installed_version() -> Option<String> {
    installed_in(&root()).map(|(version, _)| version)
}

fn find_packages(folder: &str) -> Result<(&'static str, Vec<Package>), String> {
    let mut problem = String::new();
    for server in SERVERS {
        let address = format!("{server}/{folder}-rbxPkgManifest.txt");
        match Http::shared().get_string_within(&address, TIMEOUT) {
            Ok(text) => return Ok((server, parse_packages(&text)?)),
            Err(error) => {
                warn(&format!("{server} does not answer: {error}"));
                problem = error;
            }
        }
    }
    Err(format!(
        "Roblox's download servers do not answer: {problem}"
    ))
}

fn install_package(address: &str, package: &Package, target: &Path) -> Result<(), String> {
    let known = FOLDERS.iter().find(|(name, _)| *name == package.name);
    let Some((_, folder)) = known else {
        // Roblox's own installer is the only one expected here.
        if package.name.ends_with(".zip") {
            warn(&format!("{} is new and was left out", package.name));
        }
        return Ok(());
    };
    let archive = target.join(format!("{}.download", package.name));
    Http::shared().download(address, &archive, Some(&package.md5))?;
    let folder = target.join(folder);
    ziparchive::extract_windows_zip(&archive, &folder, MAXIMUM_PACKAGE_BYTES)
        .map_err(|error| format!("{}: {error}", package.name))?;
    std::fs::remove_file(&archive).map_err(|error| format!("{}: {error}", archive.display()))
}

fn install_in(root: &Path, latest: &deployment::ClientVersion) -> Result<(), String> {
    let explain = |error: std::io::Error| format!("{}: {error}", root.display());
    let name = &latest.version_guid;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
    if name.is_empty() || !name.chars().all(is_plain) {
        return Err("Roblox named an unusual version".to_string());
    }
    let (server, packages) = find_packages(name)?;
    let (target, unfinished) = (root.join(name), root.join(format!("{name}.partial")));
    for folder in [&target, &unfinished] {
        if folder.exists() {
            std::fs::remove_dir_all(folder).map_err(explain)?;
        }
    }
    std::fs::create_dir_all(&unfinished).map_err(explain)?;

    const STAGE: &str = "Downloading Roblox";
    let total = packages.iter().map(|package| package.size).sum();
    progress::set_counted(STAGE, 0, total);
    let done = AtomicU64::new(0);
    let mut waiting = packages.clone();
    waiting.sort_by_key(|package| package.size);
    let (waiting, problem) = (Mutex::new(waiting), Mutex::new(None));
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| loop {
                let package = waiting.lock().ok().and_then(|mut waiting| waiting.pop());
                let Some(package) = package else { break };
                let address = format!("{server}/{name}-{}", package.name);
                if let Err(error) = install_package(&address, &package, &unfinished) {
                    waiting.lock().iter_mut().for_each(|left| left.clear());
                    *problem.lock().unwrap_or_else(|lock| lock.into_inner()) = Some(error);
                    break;
                }
                let done = done.fetch_add(package.size, Ordering::Relaxed) + package.size;
                progress::set_counted(STAGE, done, total);
            });
        }
    });
    let problem = problem
        .into_inner()
        .unwrap_or_else(|lock| lock.into_inner());
    if let Some(problem) = problem {
        let _ = std::fs::remove_dir_all(&unfinished);
        return Err(problem);
    }
    if !unfinished.join(PROGRAM).is_file() {
        return Err(format!("the download has no {PROGRAM}"));
    }
    std::fs::write(unfinished.join("AppSettings.xml"), APP_SETTINGS).map_err(explain)?;
    std::fs::rename(&unfinished, &target).map_err(explain)?;
    let record = json!({"version": latest.version, "folder": name}).to_string();
    crate::runtime::client_settings::replace_file(&root.join("installed.json"), &record)
        .map_err(explain)?;
    remove_others(root, name);
    Ok(())
}

/// Old versions stay while they run and go with the next update.
fn remove_others(root: &Path, current: &str) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("version-") && name != current {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn latest() -> Result<deployment::ClientVersion, String> {
    deployment::resolve_version(Http::shared(), crate::paths::DEFAULT_CHANNEL)
        .map_err(|error| error.to_string())
}

pub fn newest_version() -> Result<String, String> {
    latest().map(|latest| latest.version)
}

/// Whether Roblox can start without a download.
pub fn is_current() -> bool {
    let Some((version, _)) = installed_in(&root()) else {
        return false;
    };
    latest().map_or(true, |latest| latest.version == version)
}

/// Installs the newest Roblox if it is not there yet, and returns its version.
/// Without a connection the installed one has to do.
pub fn install() -> Result<String, String> {
    progress::set("Looking for updates");
    let installed = installed_in(&root());
    let result = match (latest(), installed) {
        (Ok(latest), Some((version, _))) if version == latest.version => Ok(version),
        (Ok(latest), _) => {
            info(&format!("Installing Roblox {}", latest.version));
            install_in(&root(), &latest).map(|()| latest.version)
        }
        (Err(error), Some((version, _))) => {
            warn(&format!("Cannot look for updates: {error}"));
            Ok(version)
        }
        (Err(error), None) => Err(error),
    };
    progress::clear();
    result
}

/// The user's flags and the chosen renderer, as the app reads them.
fn client_flags(mut flags: Map<String, Value>, renderer: &str) -> Map<String, Value> {
    if RENDERER_FLAGS.iter().any(|(name, _)| *name == renderer) {
        flags.remove("FFlagDebugGraphicsPreferOpenGL");
        for (name, flag) in RENDERER_FLAGS {
            if name == renderer {
                flags.insert(flag.to_string(), json!("True"));
            } else {
                flags.remove(flag);
            }
        }
    }
    flags
}

/// What the app is started with for a link, or for none.
fn link_argument(link: &str) -> Result<String, String> {
    if link.is_empty() {
        return Ok("--app".to_string());
    }
    if link.chars().any(|c| c.is_control() || c == '"') {
        return Err("This link has characters no Roblox link has".to_string());
    }
    let lower = link.to_ascii_lowercase();
    if ["roblox:", "roblox-player:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
    {
        return Ok(link.to_string());
    }
    let unknown = || "This is not a link to a Roblox game".to_string();
    let address = url::Url::parse(link).map_err(|_| unknown())?;
    let host = address.host_str().unwrap_or_default();
    if address.scheme() != "https" || !(host == "roblox.com" || host.ends_with(".roblox.com")) {
        return Err(unknown());
    }
    let find = |wanted: &str| {
        let mut pairs = address.query_pairs();
        pairs.find_map(|(name, value)| (name == wanted).then(|| value.into_owned()))
    };
    let encode = |name: &str, value: &str| {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair(name, value)
            .finish()
    };
    let mut path = address.path_segments().into_iter().flatten().peekable();
    // Pages in other languages start with it, like /de/games/….
    if path.peek().is_some_and(|part| part.len() == 2) {
        path.next();
    }
    match path.next() {
        Some("games") => {
            let place = path.next().filter(|id| id.parse::<u64>().is_ok());
            let mut argument = format!(
                "roblox://experiences/start?placeId={}",
                place.ok_or_else(unknown)?
            );
            if let Some(code) = find("privateServerLinkCode") {
                argument += &format!("&{}", encode("linkCode", &code));
            }
            Ok(argument)
        }
        Some("share") | Some("share-links") => {
            let code = find("code").ok_or_else(unknown)?;
            let kind = find("type").unwrap_or_else(|| "ExperienceDetails".to_string());
            Ok(format!(
                "roblox://navigation/share_links?{}&{}",
                encode("code", &code),
                encode("type", &kind)
            ))
        }
        _ => Err(unknown()),
    }
}

/// Roblox shows its sign-in checks with Microsoft's WebView2, which some
/// computers lack. Its installer comes with Roblox.
#[cfg(windows)]
fn install_web_view(folder: &Path) {
    use std::os::windows::process::CommandExt;
    const CLIENT: &str = "Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
    let has = |root: &str| {
        let key = format!("{root}\\{CLIENT}");
        crate::desktop::reg(&["query", &key, "/v", "pv"]).is_some()
    };
    let roots = [
        "HKLM\\SOFTWARE\\WOW6432Node",
        "HKLM\\SOFTWARE",
        "HKCU\\Software",
    ];
    let installer = folder.join("WebView2RuntimeInstaller/MicrosoftEdgeWebview2Setup.exe");
    if roots.into_iter().any(has) || !installer.is_file() {
        return;
    }
    info("Installing Microsoft's WebView2 for Roblox's sign-in checks");
    let status = std::process::Command::new(installer)
        .args(["/silent", "/install"])
        .creation_flags(crate::desktop::WITHOUT_CONSOLE)
        .status();
    if !status.is_ok_and(|status| status.success()) {
        warn("WebView2 could not be installed; signing in may not work");
    }
}

/// Starts the installed app and waits until it closes.
pub fn launch(link: &str) -> Result<(), String> {
    let argument = link_argument(link)?;
    let (version, folder) = installed_in(&root()).ok_or("Roblox is not installed yet")?;
    let renderer = yamlcfg::get(&config::load_text(), "windows.renderer");
    let renderer = renderer.as_deref().unwrap_or("d3d11");
    let flags = client_flags(settings::load_flags()?, renderer);
    let count = flags.len();
    let file = folder.join("ClientSettings/ClientAppSettings.json");
    crate::runtime::client_settings::replace_file(&file, &Value::Object(flags).to_string())
        .map_err(|error| format!("{}: {error}", file.display()))?;
    info(&format!(
        "Starting Roblox {version} with {count} flag(s), graphics: {renderer}"
    ));
    #[cfg(windows)]
    install_web_view(&folder);
    let started = std::time::Instant::now();
    let mut roblox = std::process::Command::new(folder.join(PROGRAM));
    roblox.arg(argument).current_dir(&folder);
    #[cfg(windows)]
    if yamlcfg::get(&config::load_text(), "windows.high_priority").as_deref() == Some("true") {
        use std::os::windows::process::CommandExt;
        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;
        roblox.creation_flags(ABOVE_NORMAL_PRIORITY_CLASS);
    }
    let status = roblox
        .status()
        .map_err(|error| format!("cannot start Roblox: {error}"))?;
    info(&format!(
        "Roblox closed after {} s ({status})",
        started.elapsed().as_secs()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_lists_are_read_whole_or_not_at_all() {
        let text = "v0\r\nRobloxApp.zip\r\nabc\r\n10\r\n20\r\nssl.zip\r\ndef\r\n5\r\n6\r\n";
        let packages = parse_packages(text).unwrap();
        assert_eq!(packages.len(), 2);
        assert_eq!((packages[1].md5.as_str(), packages[1].size), ("def", 5));
        assert!(parse_packages("v1\r\n").is_err());
        assert!(parse_packages("v0\r\nssl.zip\r\nabc\r\n").is_err());
    }

    #[test]
    fn the_renderer_replaces_other_choices() {
        let user = json!({"FFlagDebugGraphicsPreferVulkan": "True", "FFlagOther": "1"});
        let flags = |renderer| client_flags(user.as_object().unwrap().clone(), renderer);
        let d3d11 = json!({"FFlagDebugGraphicsPreferD3D11": "True", "FFlagOther": "1"});
        assert_eq!(Value::Object(flags("d3d11")), d3d11);
        assert_eq!(Value::Object(flags("vulkan")), user);
        assert_eq!(Value::Object(flags("auto")), user);
    }

    #[test]
    fn links_become_what_the_app_understands() {
        let start = "roblox://experiences/start?placeId=";
        for (link, expected) in [
            ("", "--app".to_string()),
            (
                "roblox-player:1+launchmode:play",
                "roblox-player:1+launchmode:play".into(),
            ),
            (
                "https://www.roblox.com/games/286090429/Arsenal",
                format!("{start}286090429"),
            ),
            ("https://www.roblox.com/de/games/5", format!("{start}5")),
            (
                "https://www.roblox.com/games/5/x?privateServerLinkCode=a%26b",
                format!("{start}5&linkCode=a%26b"),
            ),
            (
                "https://www.roblox.com/share?code=ab12&type=Server",
                "roblox://navigation/share_links?code=ab12&type=Server".into(),
            ),
        ] {
            assert_eq!(link_argument(link), Ok(expected), "{link}");
        }
        for wrong in [
            "https://example.com/games/5",
            "https://notroblox.com/games/5",
            "http://www.roblox.com/games/5",
            "https://www.roblox.com/games/x",
            "https://www.roblox.com/home",
            "roblox:\" --other",
            "--help",
        ] {
            assert!(link_argument(wrong).is_err(), "{wrong}");
        }
    }

    /// Downloads about 250 MB.
    #[test]
    #[ignore]
    fn the_newest_version_installs() {
        crate::paths::init();
        let root = std::env::temp_dir().join(format!("tophat-client-{}", std::process::id()));
        let latest = latest().unwrap();
        install_in(&root, &latest).unwrap();
        let (version, folder) = installed_in(&root).unwrap();
        assert_eq!(version, latest.version);
        assert!(folder.join("content/sounds/action_jump.mp3").is_file());
        assert!(folder.join("WebView2Loader.dll").is_file());
        println!("{}", folder.display());
    }
}
