// SPDX-License-Identifier: Apache-2.0

//! The browser ID Roblox gives every installation, ported from Nightcap's
//! browser_tracker_service.cc. Roblox refuses to sign in without one.

use std::hash::{BuildHasher, Hasher};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value};

use super::client_settings::replace_file;
use super::paths::RuntimePaths;
use super::ProcessEnvironment;
use crate::http::Http;
use crate::logger::{info, warn};

const URL: &str =
    "https://apis.roblox.com/browser-tracker-api/device/initialize?suggestedBrowserTrackerId=";
const TIMEOUT: Duration = Duration::from_secs(10);
const COOKIE: &str = "RBXEventTrackerV2";

fn valid_id(id: &str) -> bool {
    !id.starts_with('0')
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && id.parse::<u64>().is_ok()
}

/// The ID inside a tracker such as `CreateDate=…&rbxuid=&browserid=123`.
fn browser_id(tracker: &str) -> Option<&str> {
    tracker
        .split('&')
        .find_map(|field| field.strip_prefix("browserid="))
        .filter(|id| valid_id(id))
}

fn tracker_from_cookies(cookies: &[String]) -> Option<String> {
    cookies.iter().find_map(|cookie| {
        let value = cookie
            .trim_start()
            .strip_prefix(COOKIE)?
            .strip_prefix('=')?;
        let value = value.split(';').next()?;
        browser_id(value).map(|_| value.to_string())
    })
}

fn suggested_id() -> u64 {
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    1_000_000_000_000_000 + random % 9_000_000_000_000_000
}

fn request() -> Result<String, String> {
    let cookies =
        Http::shared().post_for_cookies(&format!("{URL}{}", suggested_id()), "{}", TIMEOUT)?;
    tracker_from_cookies(&cookies).ok_or_else(|| "the answer has no browser ID".to_string())
}

fn save(path: &Path, tracker: &str) -> std::io::Result<()> {
    // Created private before it holds anything.
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    std::io::Write::write_all(&mut options.open(path)?, tracker.as_bytes())
}

/// Roblox's own storage must name the same ID as the cookie.
fn store_in_app(path: &Path, id: &str) -> Result<(), String> {
    let mut storage: Map<String, Value> = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(error.to_string()),
    };
    if storage.get("BrowserTrackerId").and_then(Value::as_str) == Some(id) {
        return Ok(());
    }
    storage.insert("BrowserTrackerId".to_string(), id.into());
    let permissions = std::fs::metadata(path)
        .map(|metadata| metadata.permissions())
        .unwrap_or_else(|_| std::fs::Permissions::from_mode(0o600));
    replace_file(path, &Value::Object(storage).to_string())
        .and_then(|()| std::fs::set_permissions(path, permissions))
        .map_err(|error| error.to_string())
}

fn load() -> Option<String> {
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    let file = paths.data_root.join("browser_tracker.cookie");
    let saved = std::fs::read_to_string(&file)
        .ok()
        .filter(|tracker| browser_id(tracker).is_some());
    let tracker = match saved {
        Some(tracker) => tracker,
        None => {
            let tracker = request()
                .inspect_err(|error| {
                    warn(&format!(
                        "Cannot get a browser ID from Roblox ({error}); signing in may not work"
                    ))
                })
                .ok()?;
            if let Err(error) = save(&file, &tracker) {
                warn(&format!("Cannot save the browser ID: {error}"));
            }
            info("Got a new browser ID from Roblox");
            tracker
        }
    };
    let storage = paths
        .android_data_root
        .join("files/appData/LocalStorage/appStorage.json");
    if let Err(error) = store_in_app(&storage, browser_id(&tracker)?) {
        warn(&format!("Cannot store the browser ID for Roblox: {error}"));
    }
    Some(format!("{COOKIE}={tracker}"))
}

/// The cookie to start Roblox with.
pub fn cookie() -> Option<&'static str> {
    static CURRENT: OnceLock<Option<String>> = OnceLock::new();
    CURRENT.get_or_init(load).as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_tracker_with_a_real_id_is_accepted() {
        assert_eq!(
            browser_id("CreateDate=1/2/2026&rbxuid=&browserid=1234567890123456"),
            Some("1234567890123456")
        );
        for bad in [
            "",
            "browserid=",
            "browserid=0",
            "browserid=-5",
            "browserid=1x",
        ] {
            assert_eq!(browser_id(bad), None, "{bad}");
        }
        let cookies = [
            "other=1; path=/".to_string(),
            "RBXEventTrackerV2=CreateDate=x&browserid=77; domain=roblox.com; path=/".to_string(),
        ];
        assert_eq!(
            tracker_from_cookies(&cookies).as_deref(),
            Some("CreateDate=x&browserid=77")
        );
        assert!(valid_id(&suggested_id().to_string()));
    }

    #[test]
    fn app_storage_keeps_its_other_values() {
        let directory = std::env::temp_dir().join(format!("tophat-tracker-{}", std::process::id()));
        let file = directory.join("appStorage.json");
        store_in_app(&file, "5").unwrap();
        std::fs::write(&file, r#"{"BrowserTrackerId":"0","Theme":"dark"}"#).unwrap();
        store_in_app(&file, "77").unwrap();
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(stored["BrowserTrackerId"], "77");
        assert_eq!(stored["Theme"], "dark");
        std::fs::write(&file, "broken").unwrap();
        assert!(store_in_app(&file, "78").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "broken");
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
