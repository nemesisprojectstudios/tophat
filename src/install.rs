// SPDX-License-Identifier: Apache-2.0

//! Downloads, checks and activates the newest Roblox version Tophat supports,
//! for the window's Install button. Windows gets Roblox's own app instead.

#[cfg(not(windows))]
use std::path::Path;

use crate::{apksig, payload, provider};
#[cfg(not(windows))]
use crate::{bundle, catalog, logger, paths, progress};

/// Nightcap's list of supported versions.
const SUPPORTED: &str = include_str!("../config/roblox_compatibility.json");

/// Why the first archive is not a genuine Roblox app, or nothing.
pub fn reject_archive(result: &provider::ProviderDownloadResult) -> String {
    let Some(archive) = result.archives.first() else {
        return "no archive to verify".to_string();
    };
    match apksig::verify_apk(archive) {
        Ok(hashes) => match apksig::is_trusted(&hashes) {
            Ok(true) => String::new(),
            Ok(false) => format!("APK signer is not a pinned Roblox certificate: {hashes:?}"),
            Err(error) => error,
        },
        Err(error) => error,
    }
}

#[cfg(windows)]
pub use crate::windows_client::{install, installed_version, newest_version};

/// The newest version `install` can get.
#[cfg(not(windows))]
pub fn newest_version() -> Result<String, String> {
    supported_version().ok_or_else(|| "this Tophat supports no Roblox version".to_string())
}

/// The version that is active now.
#[cfg(not(windows))]
pub fn installed_version() -> Option<String> {
    let current = payload::PayloadStore::new(payload::default_root()).current();
    Some(current.ok()??.version_name)
}

/// Roblox's own code, of the active version.
pub fn library() -> Option<std::path::PathBuf> {
    let root = payload::default_root();
    let current = payload::PayloadStore::new(root.clone()).current().ok()??;
    let folder = root.join("payloads").join(current.payload_id);
    Some(folder.join("libroblox.so"))
}

/// The version `install` gets.
pub fn supported_version() -> Option<String> {
    let document: serde_json::Value = serde_json::from_str(SUPPORTED).ok()?;
    let profiles = document["profiles"].as_array()?;
    let newest = profiles
        .iter()
        .filter(|profile| profile["default_allowed"] == true)
        .max_by_key(|profile| profile["version_code"].as_u64())?;
    Some(newest["version_name"].as_str()?.to_string())
}

#[cfg(not(windows))]
fn install_in(folder: &Path) -> Result<String, String> {
    let supported = folder.join("supported.json");
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&supported, SUPPORTED))
        .map_err(|error| format!("{}: {error}", folder.display()))?;
    let profiles = catalog::load_compatibility_catalog(&supported)?;
    let profile = catalog::preferred_supported_profile(&profiles)
        .ok_or("this Tophat supports no Roblox version")?;

    progress::set("Looking for the download");
    let version = provider::ProviderVersion {
        version_name: profile.version_name.clone(),
        version_code: profile.version_code,
        error: String::new(),
    };
    let check = |result: &provider::ProviderDownloadResult| {
        progress::set("Checking Roblox's signature");
        reject_archive(result)
    };
    let downloads = folder.join("download");
    let download = provider::ApkPureProvider::download_verified(&version, &downloads, Some(&check));
    if !download.is_ok() {
        return Err(download.error);
    }

    progress::set("Unpacking");
    let expected = bundle::ExpectedPayloadIdentity {
        version_name: profile.version_name.clone(),
        version_code: profile.version_code,
        exact_build_id: None,
    };
    let workspace = folder.join("workspace");
    let prepared = bundle::prepare_payload_from_archives(
        &download.archives,
        &expected,
        None,
        &workspace,
        "window",
    );
    if !prepared.is_ok() {
        return Err(prepared.error);
    }

    progress::set("Installing");
    let store = payload::PayloadStore::new(payload::default_root());
    let imported = store.import(&prepared.directory, &supported);
    if !imported.is_ok() {
        return Err(imported.error);
    }
    Ok(profile.version_name)
}

/// Returns the installed version. A failed download is not kept.
#[cfg(not(windows))]
pub fn install() -> Result<String, String> {
    let folder = paths::get().data_root.join("install");
    let result = install_in(&folder);
    progress::clear();
    if let Err(error) = std::fs::remove_dir_all(&folder) {
        logger::warn(&format!("Cannot remove {}: {error}", folder.display()));
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_supported_version_is_known() {
        assert_eq!(super::supported_version().as_deref(), Some("2.749.1427"));
    }
}
