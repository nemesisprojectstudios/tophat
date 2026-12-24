// SPDX-License-Identifier: Apache-2.0

//! Makes Roblox's app behave as on a desktop, ported from Nightcap's
//! roblox_desktop_app_policy.cc.
//!
//! The app's scripts read a policy that depends on the platform. Without a
//! change they get the one for phones.

use std::path::Path;
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use super::client_settings::replace_file;
use super::paths::RuntimePaths;
use super::ProcessEnvironment;
use crate::logger::warn;

const DEFAULT_POLICY: &str = "guac/defaultConfigs/GuacDefaultPolicy-GlobalDist.json";
const GUEST: &str = "GUAC:-1:app-policy";

static POLICY: OnceLock<String> = OnceLock::new();

fn object(text: &str) -> Option<Map<String, Value>> {
    serde_json::from_str(text).ok()
}

fn make_desktop(policy: &mut Map<String, Value>, theme: &str) {
    for (name, value) in [
        ("PlatformGroup", json!("Desktop")),
        ("UseGridHomePage", json!(true)),
        ("UseGridPageLayout", json!(true)),
        ("SystemBarPlacement", json!("Left")),
        ("ShouldSystemBarUsuallyBePresent", json!(true)),
        (
            "DevicePreferencesPersistentPresenceVariant",
            json!("windows"),
        ),
        ("ShowUncheckedBadge", json!(false)),
        ("AccountSwitcherEnabled", json!(true)),
        ("ExcludeAccountSwitcher", json!(false)),
        ("ForceTheme", json!(theme)),
        // Draws the menus at a few frames per second while nobody moves.
        ("ThrottleFramerate", json!(false)),
    ] {
        policy.insert(name.to_string(), value);
    }
}

/// Changes the policies Roblox saved in its storage, and returns the one for
/// this user. `fallback` is the policy Roblox ships.
fn apply(
    storage: &mut Map<String, Value>,
    fallback: Option<&str>,
    user: Option<i64>,
    theme: &str,
) -> Option<String> {
    let mut saved = match storage.get("AppConfiguration") {
        Some(saved) => object(saved.as_str()?)?,
        None => Map::new(),
    };
    let own = user.map(|user| format!("GUAC:{user}:app-policy"));
    for (name, policy) in &mut saved {
        if name.ends_with(":app-policy") {
            let mut changed = object(policy.as_str()?)?;
            make_desktop(&mut changed, theme);
            *policy = Value::Object(changed).to_string().into();
        }
    }
    let known = |name: &str| saved.get(name)?.as_str().map(str::to_string);
    let chosen = own.as_deref().and_then(known).or_else(|| known(GUEST));
    let chosen = chosen.or_else(|| {
        let mut policy = object(fallback?)?;
        make_desktop(&mut policy, theme);
        Some(Value::Object(policy).to_string())
    })?;
    for name in own.into_iter().chain([GUEST.to_string()]) {
        saved.insert(name, chosen.clone().into());
    }
    let saved = Value::Object(saved).to_string();
    storage.insert("AppConfiguration".to_string(), saved.into());
    Some(chosen)
}

/// Roblox points out three times that its menu moved to the side panel. With the
/// desktop's layout that hint hangs over the window's corner, so it counts as
/// seen.
fn hide_moved_hint(storage: &mut Map<String, Value>) {
    const HINT: &str = "IAFlyoutEntryPointTooltip";
    let shown = storage.get(HINT).and_then(Value::as_str);
    if shown.is_none_or(|shown| !shown.ends_with(",3,3")) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_secs());
        storage.insert(HINT.to_string(), format!("{now},3,3").into());
    }
}

/// Must run before Roblox gets its settings, and after the session is known.
pub fn prepare(asset_path: &str) {
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    let file = paths
        .android_data_root
        .join("files/appData/LocalStorage/appStorage.json");
    let config = crate::config::load_text();
    let theme = crate::yamlcfg::get(&config, "appearance.theme")
        .filter(|theme| theme == "light" || theme == "dark")
        .unwrap_or_default();
    let before = std::fs::read_to_string(&file).unwrap_or_else(|_| "{}".to_string());
    let fallback = std::fs::read_to_string(Path::new(asset_path).join(DEFAULT_POLICY)).ok();
    let user = super::session::known_account().map(|account| account.id);
    let Some(mut storage) = object(&before) else {
        return warn("Roblox's app storage cannot be read; its menus stay as on a phone");
    };
    let Some(policy) = apply(&mut storage, fallback.as_deref(), user, &theme) else {
        return warn("Roblox's app policy cannot be read; its menus stay as on a phone");
    };
    hide_moved_hint(&mut storage);
    let after = Value::Object(storage).to_string();
    if after != before {
        if let Err(error) = replace_file(&file, &after) {
            warn(&format!("Cannot save Roblox's app policy: {error}"));
        }
    }
    let _ = POLICY.set(policy);
}

/// The settings that go with the policy.
pub fn settings() -> Vec<(&'static str, String)> {
    let Some(policy) = POLICY.get() else {
        return Vec::new();
    };
    vec![
        ("FStringAppConfigurationOverrideAppPolicy", policy.clone()),
        // The desktop's side panel, which Roblox otherwise gives by experiment.
        ("FIntFlyoutTestVariantRollout12", "2".to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_moved_hint_counts_as_seen() {
        let mut storage = Map::new();
        hide_moved_hint(&mut storage);
        let seen = storage.clone();
        hide_moved_hint(&mut storage);
        assert_eq!(storage, seen);
        let value = seen["IAFlyoutEntryPointTooltip"].as_str().unwrap();
        assert!(value.ends_with(",3,3"), "{value}");
    }

    #[test]
    fn the_users_own_policy_becomes_a_desktop_one() {
        let policy = |mark: i32| json!({"PlatformGroup": "Phone", "mark": mark}).to_string();
        let saved =
            json!({"GUAC:-1:app-policy": policy(1), "GUAC:7:app-policy": policy(2), "x": "y"});
        let mut storage =
            object(&json!({"AppConfiguration": saved.to_string(), "a": 1}).to_string());
        let storage = storage.as_mut().unwrap();
        let chosen = object(&apply(storage, None, Some(7), "dark").unwrap()).unwrap();
        assert_eq!(
            (&chosen["mark"], &chosen["ForceTheme"]),
            (&json!(2), &json!("dark"))
        );
        assert_eq!(chosen["PlatformGroup"], "Desktop");
        assert_eq!(storage["a"], 1);
        let saved = object(storage["AppConfiguration"].as_str().unwrap()).unwrap();
        assert_eq!(saved["GUAC:-1:app-policy"], saved["GUAC:7:app-policy"]);
        assert_eq!(saved["x"], "y");
    }

    #[test]
    fn a_new_install_uses_the_shipped_policy() {
        let mut storage = Map::new();
        assert_eq!(apply(&mut storage, None, None, ""), None);
        let chosen = apply(&mut storage, Some(r#"{"b": 1}"#), None, "").unwrap();
        assert_eq!(object(&chosen).unwrap()["b"], 1);
        storage.insert("AppConfiguration".to_string(), json!(5));
        assert_eq!(apply(&mut storage, Some("{}"), None, ""), None);
    }
}
