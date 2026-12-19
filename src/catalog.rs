// SPDX-License-Identifier: Apache-2.0

//! Compatibility catalog loading.
//!
//! Port of Nightcap's src/update/compatibility_catalog.cc: reads the bounded
//! JSON manifest, selects default-supported payload profiles for the guest
//! ABI, and derives host-ABI sidecar references for probation candidates.

use std::io::Read;
use std::path::Path;

use serde_json::Value;

use crate::integrity;
use crate::provider::GUEST_ABI;

const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct SupportedPayloadProfile {
    pub version_name: String,
    pub version_code: u64,
    pub elf_build_id: String,
}

#[derive(Debug, Clone)]
pub struct CatalogReference {
    pub profile: SupportedPayloadProfile,
    pub payload_id: String,
    /// JSON text of the host-ABI sidecar the deriver reads.
    pub sidecar: String,
}

fn read_manifest(path: &Path) -> Result<Vec<u8>, String> {
    let file = integrity::open_nofollow(path)
        .map_err(|_| format!("compatibility manifest is unavailable: {}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|_| "compatibility manifest is not a bounded regular file".to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return Err("compatibility manifest is not a bounded regular file".to_string());
    }
    let mut contents = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| "cannot read compatibility manifest".to_string())?;
    Ok(contents)
}

/// Nightcap's ReadCompatibilityCatalog: bounded read plus schema check.
pub fn read_compatibility_catalog(path: &Path) -> Result<Value, String> {
    let contents = read_manifest(path)?;
    let document: Value = serde_json::from_slice(&contents)
        .map_err(|_| "compatibility manifest has an unsupported schema".to_string())?;
    let schema_version = &document["schema_version"];
    if !document.is_object()
        || (!schema_version.is_i64() && !schema_version.is_u64())
        || schema_version.as_i64() != Some(1)
        || !document["profiles"].is_array()
    {
        return Err("compatibility manifest has an unsupported schema".to_string());
    }
    Ok(document)
}

fn is_lower_build_id(value: &str) -> bool {
    integrity::is_lower_hex(value, 40)
}

/// Nightcap's LoadCompatibilityCatalog: default-supported profiles for the
/// guest ABI, in manifest order.
pub fn load_compatibility_catalog(path: &Path) -> Result<Vec<SupportedPayloadProfile>, String> {
    let document = read_compatibility_catalog(path)?;
    let mut profiles = Vec::new();
    for profile in document["profiles"].as_array().unwrap() {
        if !profile.is_object() {
            continue;
        }
        let invalid_flags = |profile: &Value| {
            (profile.get("status").is_some() && !profile["status"].is_string())
                || (profile.get("default_allowed").is_some()
                    && !profile["default_allowed"].is_boolean())
                || (profile.get("allow_legacy_binary_patches").is_some()
                    && !profile["allow_legacy_binary_patches"].is_boolean())
        };
        if invalid_flags(profile) {
            return Err("compatibility profile flags have invalid types".to_string());
        }
        let status = profile.get("status").and_then(Value::as_str).unwrap_or("");
        let default_allowed = profile
            .get("default_allowed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let allow_legacy = profile
            .get("allow_legacy_binary_patches")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if status != "supported" || !default_allowed || allow_legacy {
            continue;
        }
        let incomplete = || "supported compatibility profile is incomplete".to_string();
        let abi = match profile.get("abi") {
            Some(value) => value.as_str().ok_or_else(incomplete)?,
            None => "x86_64",
        };
        if abi != GUEST_ABI {
            continue;
        }
        let (Some(version_name), Some(version_code), Some(elf_build_id)) = (
            profile.get("version_name").and_then(Value::as_str),
            profile.get("version_code").and_then(Value::as_u64),
            profile.get("elf_build_id").and_then(Value::as_str),
        ) else {
            return Err(incomplete());
        };
        let elf_build_id = elf_build_id.to_lowercase();
        if version_name.is_empty() || version_code == 0 || !is_lower_build_id(&elf_build_id) {
            return Err("supported compatibility profile has invalid identity".to_string());
        }
        profiles.push(SupportedPayloadProfile {
            version_name: version_name.to_string(),
            version_code,
            elf_build_id,
        });
    }
    if profiles.is_empty() {
        return Err("compatibility manifest has no default-supported payload".to_string());
    }
    Ok(profiles)
}

/// Nightcap's PreferredSupportedProfile: the highest version code (first on
/// ties, like std::max_element).
pub fn preferred_supported_profile(
    profiles: &[SupportedPayloadProfile],
) -> Option<SupportedPayloadProfile> {
    let mut preferred: Option<&SupportedPayloadProfile> = None;
    for profile in profiles {
        if preferred
            .map(|current| profile.version_code > current.version_code)
            .unwrap_or(true)
        {
            preferred = Some(profile);
        }
    }
    preferred.cloned()
}

/// Nightcap's FindSupportedProfile: first match on version name, and on
/// version code when a nonzero code is given.
pub fn find_supported_profile(
    profiles: &[SupportedPayloadProfile],
    version_name: &str,
    version_code: u64,
) -> Option<SupportedPayloadProfile> {
    profiles
        .iter()
        .find(|profile| {
            profile.version_name == version_name
                && (version_code == 0 || profile.version_code == version_code)
        })
        .cloned()
}

/// Nightcap's LoadCatalogReferences. Invalid entries are skipped and named
/// in the returned error string; valid references are still returned.
pub fn load_catalog_references(path: &Path) -> (Vec<CatalogReference>, String) {
    let mut references = Vec::new();
    let mut error = String::new();
    let document = match read_compatibility_catalog(path) {
        Ok(document) => document,
        Err(message) => return (references, message),
    };
    for entry in document["profiles"].as_array().unwrap() {
        let abi = entry.get("abi").and_then(Value::as_str).unwrap_or("x86_64");
        if !entry.is_object() || entry.get("host_abi_reference").is_none() || abi != GUEST_ABI {
            continue;
        }
        let reference = &entry["host_abi_reference"];
        let version_name = entry.get("version_name").and_then(Value::as_str);
        let elf_build_id = entry.get("elf_build_id").and_then(Value::as_str);
        let version_code = entry.get("version_code").and_then(Value::as_u64);
        let valid = reference.is_object()
            && entry
                .get("host_abi_profile")
                .map(Value::is_object)
                .unwrap_or(false)
            && version_name.is_some()
            && elf_build_id.map(is_lower_build_id).unwrap_or(false)
            && version_code.is_some();
        if !valid {
            let name = version_name.unwrap_or("?");
            let code = entry
                .get("version_code")
                .map(|value| value.to_string())
                .unwrap_or_else(|| "?".to_string());
            if !error.is_empty() {
                error.push_str("; ");
            }
            error.push_str(&format!("invalid host_abi_reference for {name} ({code})"));
            continue;
        }
        let profile = SupportedPayloadProfile {
            version_name: version_name.unwrap().to_string(),
            version_code: version_code.unwrap(),
            elf_build_id: elf_build_id.unwrap().to_string(),
        };
        let payload_id = format!("{}-{}", profile.version_code, profile.elf_build_id);
        let mut sidecar = reference.clone();
        sidecar["schema_version"] = Value::from(1);
        sidecar["elf_build_id"] = Value::from(profile.elf_build_id.clone());
        sidecar["payload_id"] = Value::from(payload_id.clone());
        sidecar["payload_path"] = Value::from(format!("payloads/{payload_id}"));
        sidecar["profile"] = entry["host_abi_profile"].clone();
        references.push(CatalogReference {
            profile,
            payload_id,
            sidecar: format!("{}\n", serde_json::to_string_pretty(&sidecar).unwrap()),
        });
    }
    (references, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let path =
                std::env::temp_dir().join(format!("tophat-catalog-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_catalog(temp: &TempDir, document: &Value) -> std::path::PathBuf {
        let path = temp.0.join("catalog.json");
        std::fs::write(&path, document.to_string()).unwrap();
        path
    }

    fn supported_profile(name: &str, code: u64, build_id: &str) -> Value {
        serde_json::json!({
            "status": "supported",
            "default_allowed": true,
            "allow_legacy_binary_patches": false,
            "abi": GUEST_ABI,
            "version_name": name,
            "version_code": code,
            "elf_build_id": build_id,
        })
    }

    #[test]
    fn loads_supported_profiles_and_finds_preferred() {
        let temp = TempDir::new("load");
        let build_a = "a".repeat(40);
        let build_b = "b".repeat(40);
        let mut other_abi = supported_profile("2.0.0", 200, &build_b);
        other_abi["abi"] = Value::from(if GUEST_ABI == "x86_64" {
            "arm64-v8a"
        } else {
            "x86_64"
        });
        let path = write_catalog(
            &temp,
            &serde_json::json!({
                "schema_version": 1,
                "profiles": [
                    supported_profile("1.0.0", 100, &build_a),
                    other_abi,
                    supported_profile("2.0.0", 200, &build_b),
                    { "status": "experimental", "version_name": "3.0.0" },
                ],
            }),
        );
        let profiles = load_compatibility_catalog(&path).unwrap();
        assert_eq!(profiles.len(), 2);
        let preferred = preferred_supported_profile(&profiles).unwrap();
        assert_eq!(preferred.version_code, 200);
        let found = find_supported_profile(&profiles, "1.0.0", 0).unwrap();
        assert_eq!(found.elf_build_id, build_a);
        assert!(find_supported_profile(&profiles, "1.0.0", 999).is_none());
        assert!(find_supported_profile(&profiles, "9.9.9", 0).is_none());
    }

    #[test]
    fn rejects_bad_schemas_and_empty_selection() {
        let temp = TempDir::new("schemas");
        let path = write_catalog(
            &temp,
            &serde_json::json!({ "schema_version": 2, "profiles": [] }),
        );
        assert_eq!(
            load_compatibility_catalog(&path).unwrap_err(),
            "compatibility manifest has an unsupported schema"
        );
        let path = write_catalog(
            &temp,
            &serde_json::json!({
                "schema_version": 1,
                "profiles": [{ "status": "experimental" }],
            }),
        );
        assert_eq!(
            load_compatibility_catalog(&path).unwrap_err(),
            "compatibility manifest has no default-supported payload"
        );
        let path = write_catalog(
            &temp,
            &serde_json::json!({
                "schema_version": 1,
                "profiles": [{ "status": 5, "default_allowed": true }],
            }),
        );
        assert_eq!(
            load_compatibility_catalog(&path).unwrap_err(),
            "compatibility profile flags have invalid types"
        );
    }

    #[test]
    fn catalog_references_derive_sidecars() {
        let temp = TempDir::new("references");
        let build_id = "c".repeat(40);
        let path = write_catalog(
            &temp,
            &serde_json::json!({
                "schema_version": 1,
                "profiles": [
                    {
                        "abi": GUEST_ABI,
                        "status": "experimental",
                        "version_name": "2.749.0",
                        "version_code": 749,
                        "elf_build_id": build_id,
                        "host_abi_profile": { "graphics": "direct-vulkan" },
                        "host_abi_reference": { "custom": true },
                    },
                    {
                        "abi": GUEST_ABI,
                        "version_name": "broken",
                        "version_code": 1,
                        "elf_build_id": "not-a-build-id",
                        "host_abi_profile": {},
                        "host_abi_reference": {},
                    },
                ],
            }),
        );
        let (references, error) = load_catalog_references(&path);
        assert_eq!(references.len(), 1);
        assert!(error.contains("invalid host_abi_reference for broken (1)"));
        let reference = &references[0];
        assert_eq!(reference.payload_id, format!("749-{build_id}"));
        let sidecar: Value = serde_json::from_str(&reference.sidecar).unwrap();
        assert_eq!(sidecar["schema_version"], 1);
        assert_eq!(sidecar["payload_id"], reference.payload_id);
        assert_eq!(
            sidecar["payload_path"],
            format!("payloads/{}", reference.payload_id)
        );
        assert_eq!(sidecar["custom"], true);
        assert_eq!(sidecar["profile"]["graphics"], "direct-vulkan");
    }
}
