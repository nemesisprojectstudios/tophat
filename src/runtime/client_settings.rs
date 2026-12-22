// SPDX-License-Identifier: Apache-2.0

//! The feature settings Roblox publishes for its Android app, ported from
//! Nightcap's client_settings_service.cc. Without them the app runs on built-in
//! defaults that its scripts and servers no longer expect.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value};

use super::paths::RuntimePaths;
use super::ProcessEnvironment;
use crate::http::Http;
use crate::logger::{info, warn};

const APPLICATION: &str = if cfg!(windows) {
    "PCDesktopClient"
} else {
    "GoogleAndroidApp"
};
const TIMEOUT: Duration = Duration::from_secs(20);
// Nightcap's overrides. Roblox must not compile shaders on several threads with
// NVIDIA's driver (vendor 4318), its newer HTTP client and default retries
// misbehave outside Android, and nothing may upload crash reports. The first ones
// are what Roblox gives its desktop app where the Android values suit phones.
const OVERRIDES: &str = include_str!("client_settings_overrides.json");
const FALLBACK: &str = r#"{
  "applicationSettings": {
    "BeginScheduledFlagFetch3": "False",
    "BeginScheduledFlagFetch5": "false",
    "RetryFlagPrefetchOnBackgroundFailure": "false",
    "FFlagEnableVersionCheckFromClientSettingsCDN": "False",
    "FIntScheduledFlagFetchPeriodMinutes": "1000000",
    "FIntScheduledFlagFetchPeriodFlexMinutes": "0",
    "DFFlagFetchAndWriteFlagsAfterSuccessfulCachedFlagsLoad": "False",
    "DFFlagWriteFlagCacheAfterDynamicFetch": "False",
    "DFFlagWriteFlagCacheAfterFlagFetch": "False",
    "DFFlagWriteFlagCacheAfterFlagFetch2": "False",
    "DFFlagEnableAppPlatformQoSEmergencyOnStartup3": "False",
    "DFFlagEnableAppPlatformQoSEmergencyOnFlagReload3": "False",
    "DFFlagEnableAppPlatformQoSEmergencyOnFlagReload4": "False",
    "FFlagAndroidEnableQoS": "False",
    "FFlagEnableNetworkStatusObserving": "False",
    "DFFlagDontReportAccumulatedStatsInHttpClientDestroy2": "True",
    "FFlagEnableJNIAppbridgeStartMilestone": "False"
  }
}"#;

fn setting_count(json: &str) -> Option<usize> {
    let document: Value = serde_json::from_str(json).ok()?;
    let settings = document.get("applicationSettings")?.as_object()?;
    (!settings.is_empty()).then_some(settings.len())
}

/// Writes the whole file, private to the user, or leaves the old one.
pub(crate) fn replace_file(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&temporary)?, contents.as_bytes())?;
    std::fs::rename(&temporary, path)
}

fn resolve(download: Result<String, String>, cache: &Path) -> String {
    let problem = match download {
        Ok(json) => match setting_count(&json) {
            Some(count) => {
                info(&format!("Loaded {count} current Roblox settings"));
                if let Err(error) = replace_file(cache, &json) {
                    warn(&format!("Cannot save Roblox's settings: {error}"));
                }
                return json;
            }
            None => "the answer is not a settings file".to_string(),
        },
        Err(error) => error,
    };
    if let Ok(json) = std::fs::read_to_string(cache) {
        if let Some(count) = setting_count(&json) {
            warn(&format!(
                "Cannot load Roblox's current settings ({problem}); using {count} saved ones"
            ));
            return json;
        }
    }
    warn(&format!(
        "Cannot load Roblox's settings ({problem}); signing in may not work"
    ));
    FALLBACK.to_string()
}

/// Where the last settings are kept.
pub fn cache_file() -> PathBuf {
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    paths
        .cache_root
        .join(format!("clientsettings/{APPLICATION}.json"))
}

/// Roblox's settings, downloaded once per launch.
pub fn current() -> &'static str {
    static CURRENT: OnceLock<String> = OnceLock::new();
    CURRENT.get_or_init(|| {
        if let Ok(json) = std::env::var("MOCKTAIL_CLIENT_SETTINGS_JSON") {
            return json;
        }
        let url =
            format!("https://clientsettingscdn.roblox.com/v2/settings/application/{APPLICATION}");
        resolve(
            Http::shared().get_string_within(&url, TIMEOUT),
            &cache_file(),
        )
    })
}

fn merge(host: Vec<(&str, String)>, user: &str) -> Result<String, String> {
    let mut merged: Map<String, Value> =
        serde_json::from_str(OVERRIDES).map_err(|error| error.to_string())?;
    let host = host.into_iter();
    merged.extend(host.map(|(name, value)| (name.to_string(), Value::String(value))));
    let user: Map<String, Value> = serde_json::from_str(user).map_err(|error| error.to_string())?;
    for (name, value) in user {
        let text = match value {
            Value::String(text) => text,
            Value::Bool(true) => "True".to_string(),
            Value::Bool(false) => "False".to_string(),
            Value::Number(number) => number.to_string(),
            _ => return Err(format!("{name} must be a text, number or boolean")),
        };
        merged.insert(name, Value::String(text));
    }
    Ok(Value::Object(merged).to_string())
}

/// Tophat's own settings, with the user's fflags.json on top.
pub fn overrides() -> String {
    if let Ok(json) = std::env::var("MOCKTAIL_CLIENT_SETTINGS_OVERRIDES_JSON") {
        return json;
    }
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    #[cfg(target_os = "linux")]
    let host = {
        super::performance::write_frame_rate_cap(&paths.android_data_root);
        let mut host = super::performance::settings();
        host.extend(super::app_policy::settings());
        host
    };
    #[cfg(not(target_os = "linux"))]
    let host = Vec::new();
    std::fs::read_to_string(paths.config_root.join("fflags.json"))
        .ok()
        .and_then(|user| {
            merge(host.clone(), &user)
                .inspect_err(|error| warn(&format!("fflags.json is ignored: {error}")))
                .ok()
        })
        .or_else(|| merge(host, "{}").ok())
        .unwrap_or_else(|| OVERRIDES.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_download_uses_the_last_good_settings() {
        let directory =
            std::env::temp_dir().join(format!("tophat-settings-{}", std::process::id()));
        let cache = directory.join("settings.json");
        let live = r#"{"applicationSettings":{"FFlagA":"True"}}"#;
        assert_eq!(resolve(Err("offline".into()), &cache), FALLBACK);
        assert_eq!(resolve(Ok(live.into()), &cache), live);
        assert_eq!(resolve(Ok("<html>".into()), &cache), live);
        assert_eq!(resolve(Err("offline".into()), &cache), live);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn user_flags_win_and_become_text() {
        let merged = merge(
            Vec::new(),
            r#"{"FFlagLuaAppChartsAppPage": true, "FIntMine": 5}"#,
        )
        .unwrap();
        let merged: Map<String, Value> = serde_json::from_str(&merged).unwrap();
        assert_eq!(merged["FFlagLuaAppChartsAppPage"], "True");
        assert_eq!(merged["FIntMine"], "5");
        assert_eq!(merged["FFlagUseCrashpad"], "False");
        assert!(merge(Vec::new(), r#"{"FFlagA": []}"#).is_err());
        assert!(merge(Vec::new(), "[]").is_err());
    }
}
