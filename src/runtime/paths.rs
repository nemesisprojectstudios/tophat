// SPDX-License-Identifier: Apache-2.0

//! Runtime path resolution (port of Nightcap's runtime/runtime_paths.cc).
//!
//! Resolves the XDG roots, the active payload from the store's current.json
//! (with path confinement), and publishes the managed payload under the
//! guest's rbx_bin paths for the runtime.
//!
//! Tophat adaptations: roots follow src/paths.rs (Tophat XDG directories,
//! TOPHAT_* overrides instead of MOCKTAIL_*), and the payload store lives at
//! <data>/payload_store with current.json and payloads/<id> inside it.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::Environment;
use crate::integrity::GUEST_SPLIT_APK_FILE;

#[derive(Default, Debug)]
pub struct ActivePayloadPaths {
    pub active: bool,
    pub version_name: String,
    pub version_code: i64,
    pub root: PathBuf,
    pub roblox_library: PathBuf,
    pub base_apk: PathBuf,
    pub arch_split_apk: PathBuf,
    pub assets_content: PathBuf,
    pub compatibility_manifest: PathBuf,
    pub host_abi_profile: PathBuf,
    pub host_abi_approval_receipt: PathBuf,
    pub error: String,
}

impl ActivePayloadPaths {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

pub struct RuntimePaths {
    pub home: PathBuf,
    pub working_directory: PathBuf,
    pub sober_data_root: PathBuf,
    pub sober_cache_root: PathBuf,
    pub cache_root: PathBuf,
    pub config_root: PathBuf,
    pub data_root: PathBuf,
    pub state_root: PathBuf,
    pub auth_root: PathBuf,
    /// <data>/payload_store — the payload store root.
    pub store_root: PathBuf,
    pub payloads_root: PathBuf,
    pub downloads_root: PathBuf,
    pub logs_root: PathBuf,
    pub android_runtime_root: PathBuf,
    pub android_data_root: PathBuf,
    pub android_cache_root: PathBuf,
    pub vulkan_shader_cache_file: PathBuf,
    pub config_file: PathBuf,
    pub active_payload_manifest: PathBuf,
    pub cookie_file: PathBuf,
    pub asset_overlay_dir: PathBuf,
    pub texture_override_dir: PathBuf,
    pub use_real_sober_paths: bool,
}

fn legacy_enabled(environment: &dyn Environment, name: &str) -> bool {
    environment
        .get(name)
        .is_some_and(|value| !value.is_empty() && value != "0")
}

fn xdg_home(environment: &dyn Environment, variable: &str, fallback: &Path) -> PathBuf {
    let configured = environment.get_or(variable, "");
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        fallback.to_path_buf()
    }
}

fn is_lower_hex_build_id(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl RuntimePaths {
    pub fn from_environment(
        environment: &dyn Environment,
        working_directory: Option<PathBuf>,
    ) -> RuntimePaths {
        #[cfg(unix)]
        let home = PathBuf::from(environment.get_or("HOME", "/root"));
        #[cfg(windows)]
        let home = PathBuf::from(environment.get_or("USERPROFILE", r"C:\"));
        let working_directory = working_directory
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let sober_data_root = home.join(".var/app/org.vinegarhq.Sober/data/sober");
        let sober_cache_root = home.join(".var/app/org.vinegarhq.Sober/cache/sober");
        #[cfg(unix)]
        let [default_config, default_data, default_state, default_cache] =
            [".config", ".local/share", ".local/state", ".cache"].map(|name| home.join(name));
        #[cfg(windows)]
        let [default_config, default_data, default_state, default_cache] =
            ["APPDATA", "APPDATA", "APPDATA", "LOCALAPPDATA"].map(|name| {
                if environment.has_non_empty(name) {
                    PathBuf::from(environment.get_or(name, ""))
                } else {
                    working_directory.clone()
                }
            });
        let config_root = if environment.has_non_empty("TOPHAT_CONFIG_ROOT") {
            PathBuf::from(environment.get_or("TOPHAT_CONFIG_ROOT", ""))
        } else {
            xdg_home(environment, "XDG_CONFIG_HOME", &default_config).join("Tophat")
        };
        let xdg_data_home = xdg_home(environment, "XDG_DATA_HOME", &default_data);
        let xdg_cache_home = xdg_home(environment, "XDG_CACHE_HOME", &default_cache);
        let xdg_state_home = xdg_home(environment, "XDG_STATE_HOME", &default_state);
        let data_root = if environment.has_non_empty("TOPHAT_DATA_ROOT") {
            PathBuf::from(environment.get_or("TOPHAT_DATA_ROOT", ""))
        } else {
            xdg_data_home.join("Tophat")
        };
        let cache_root = if environment.has_non_empty("TOPHAT_CACHE_ROOT") {
            PathBuf::from(environment.get_or("TOPHAT_CACHE_ROOT", ""))
        } else {
            xdg_cache_home.join("Tophat")
        };
        let state_root = if environment.has_non_empty("TOPHAT_STATE_ROOT") {
            PathBuf::from(environment.get_or("TOPHAT_STATE_ROOT", ""))
        } else {
            xdg_state_home.join("Tophat")
        };
        let auth_root = if environment.has_non_empty("TOPHAT_AUTH_ROOT") {
            PathBuf::from(environment.get_or("TOPHAT_AUTH_ROOT", ""))
        } else {
            data_root.join("auth")
        };
        let store_root = data_root.join("payload_store");
        let asset_overlay_dir = if environment.has_non_empty("TOPHAT_ASSET_OVERLAY_DIR") {
            PathBuf::from(environment.get_or("TOPHAT_ASSET_OVERLAY_DIR", ""))
        } else {
            Self::default_sober_aware_path_static(
                legacy_enabled(environment, "TOPHAT_USE_REAL_SOBER_PATHS"),
                &sober_data_root.join("asset_overlay"),
                &data_root.join("asset_overlay"),
            )
        };
        let texture_override_dir = if environment.has_non_empty("TOPHAT_TEXTURE_OVERRIDE_DIR") {
            PathBuf::from(environment.get_or("TOPHAT_TEXTURE_OVERRIDE_DIR", ""))
        } else {
            config_root.join("textures")
        };
        let payloads_root = store_root.join("payloads");
        let downloads_root = cache_root.join("downloads");
        let logs_root = state_root.join("Logs");
        let android_runtime_root = data_root.join("android");
        let android_data_root = data_root.join("android/data");
        let android_cache_root = cache_root.join("android");
        let vulkan_shader_cache_file = cache_root.join("graphics/shadercachevk.bin");
        let config_file = config_root.join("config.yaml");
        let active_payload_manifest = store_root.join("current.json");
        let cookie_file = auth_root.join("roblox.cookie");
        RuntimePaths {
            home,
            working_directory,
            sober_data_root,
            sober_cache_root,
            cache_root,
            config_root,
            data_root,
            state_root,
            auth_root,
            payloads_root,
            store_root,
            downloads_root,
            logs_root,
            android_runtime_root,
            android_data_root,
            android_cache_root,
            vulkan_shader_cache_file,
            config_file,
            active_payload_manifest,
            cookie_file,
            asset_overlay_dir,
            texture_override_dir,
            use_real_sober_paths: legacy_enabled(environment, "TOPHAT_USE_REAL_SOBER_PATHS"),
        }
    }

    fn default_sober_aware_path_static(
        use_real_sober_paths: bool,
        sober_path: &Path,
        fallback_path: &Path,
    ) -> PathBuf {
        if use_real_sober_paths && Self::exists(sober_path) {
            sober_path.to_path_buf()
        } else {
            fallback_path.to_path_buf()
        }
    }

    pub fn default_sober_aware_path(&self, sober_path: &Path, fallback_path: &Path) -> PathBuf {
        Self::default_sober_aware_path_static(self.use_real_sober_paths, sober_path, fallback_path)
    }

    pub fn custom_font_dir(&self) -> PathBuf {
        self.data_root.join("custom_font")
    }

    pub fn custom_font_overlay_dir(&self) -> PathBuf {
        self.data_root.join("custom_font_overlay")
    }

    pub fn default_asset_path(&self) -> PathBuf {
        let active = self.resolve_active_payload();
        if active.is_ok() && active.active {
            return active.assets_content;
        }
        let relative = PathBuf::from("rbx_bin/assets/content");
        if Self::exists(&self.working_directory.join(&relative)) {
            return relative;
        }
        self.default_sober_aware_path(&self.sober_data_root.join("assets/content"), &relative)
    }

    pub fn exists(path: &Path) -> bool {
        !path.as_os_str().is_empty() && path.exists()
    }

    pub fn ensure_directory(path: &Path) -> Result<(), String> {
        if path.as_os_str().is_empty() {
            return Err("cannot create an empty directory path".to_string());
        }
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        if !path.is_dir() {
            return Err(format!("not a directory: {}", path.display()));
        }
        Ok(())
    }

    /// Nightcap's ResolveActivePayload: reads current.json and resolves the
    /// active payload with full path confinement.
    pub fn resolve_active_payload(&self) -> ActivePayloadPaths {
        let mut result = ActivePayloadPaths::default();
        let manifest_status = std::fs::symlink_metadata(&self.active_payload_manifest);
        let Ok(manifest_status) = manifest_status else {
            return result;
        };
        if !manifest_status.is_file() {
            result.error = "active payload manifest is invalid or a symlink".to_string();
            return result;
        }
        let Ok(contents) = std::fs::read(&self.active_payload_manifest) else {
            result.error = "active payload manifest is invalid or a symlink".to_string();
            return result;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&contents) else {
            result.error = "active payload manifest is not valid JSON".to_string();
            return result;
        };
        if !manifest.is_object() {
            result.error = "active payload manifest is not valid JSON".to_string();
            return result;
        }
        let schema_ok = manifest.get("schema_version").and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|u| i64::try_from(u).ok()))
        }) == Some(1);
        let payload_id = manifest.get("payload_id").and_then(Value::as_str);
        let payload_path = manifest.get("payload_path").and_then(Value::as_str);
        let version_name = manifest.get("version_name").and_then(Value::as_str);
        let version_code = manifest.get("version_code").and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|u| i64::try_from(u).ok()))
        });
        let build_id = manifest.get("elf_build_id").and_then(Value::as_str);
        if !schema_ok
            || payload_id.is_none()
            || payload_path.is_none()
            || version_name.is_none_or(str::is_empty)
            || version_code.is_none_or(|code| code < 0)
            || build_id.is_none()
        {
            result.error = "active payload manifest has an unsupported schema".to_string();
            return result;
        }
        let (payload_id, payload_path, build_id) = (
            payload_id.unwrap(),
            payload_path.unwrap(),
            build_id.unwrap(),
        );
        let version_code = version_code.unwrap();
        let expected_id = format!("{version_code}-{build_id}");
        let relative = Path::new(payload_path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
            || relative.parent() != Some(Path::new("payloads"))
            || relative.file_name().and_then(|name| name.to_str()) != Some(payload_id)
            || payload_id != expected_id
            || !is_lower_hex_build_id(build_id)
        {
            result.error = "active payload path is not a direct payloads child".to_string();
            return result;
        }

        let root = self.store_root.join(relative);
        let root_status = std::fs::symlink_metadata(&root);
        if !root_status.map(|status| status.is_dir()).unwrap_or(false) {
            result.error = "active payload root is missing, invalid, or a symlink".to_string();
            return result;
        }
        let Ok(canonical_payloads) = weakly_canonical(&self.payloads_root) else {
            result.error = "cannot canonicalize payload storage".to_string();
            return result;
        };
        let Ok(canonical_root) = std::fs::canonicalize(&root) else {
            result.error = "active payload root is missing, invalid, or a symlink".to_string();
            return result;
        };
        if canonical_root.parent() != Some(canonical_payloads.as_path()) {
            result.error = "active payload escapes payload storage".to_string();
            return result;
        }

        let library = canonical_root.join("libroblox.so");
        let package_root = canonical_root.join("sober_apk");
        let base_apk = package_root.join("base.apk");
        let arch_split_apk = package_root.join(GUEST_SPLIT_APK_FILE);
        let assets_root = canonical_root.join("assets");
        let assets = canonical_root.join("assets/content");
        if !is_regular_nofollow(&library) {
            result.error = "active payload libroblox.so is missing or invalid".to_string();
            return result;
        }
        if !is_real_dir_nofollow(&package_root) {
            result.error = "active payload sober_apk root is missing or invalid".to_string();
            return result;
        }
        for (path, name) in [
            (&base_apk, "base.apk"),
            (&arch_split_apk, GUEST_SPLIT_APK_FILE),
        ] {
            if !is_regular_nofollow(path) {
                result.error = format!("active payload {name} is missing or invalid");
                return result;
            }
        }
        if !is_real_dir_nofollow(&assets_root) {
            result.error = "active payload assets root is missing or invalid".to_string();
            return result;
        }
        if !is_real_dir_nofollow(&assets) {
            result.error = "active payload assets/content is missing or invalid".to_string();
            return result;
        }

        result.active = true;
        result.version_name = version_name.unwrap_or_default().to_string();
        result.version_code = version_code;
        result.root = canonical_root;
        result.roblox_library = library;
        result.base_apk = base_apk;
        result.arch_split_apk = arch_split_apk;
        result.assets_content = assets;

        let compatibility_ref = manifest.get("compatibility_manifest_path");
        let profile_ref = manifest.get("host_abi_profile_path");
        let receipt_ref = manifest.get("approval_path");
        let has_compatibility = compatibility_ref.is_some();
        let has_profile = profile_ref.is_some();
        let has_receipt = receipt_ref.is_some();
        if has_compatibility || has_profile || has_receipt {
            let (Some(compatibility), Some(profile), Some(receipt)) =
                (compatibility_ref, profile_ref, receipt_ref)
            else {
                result.error =
                    "active payload approval references must be a complete string set".to_string();
                result.active = false;
                return result;
            };
            let (Some(compatibility), Some(profile), Some(receipt)) =
                (compatibility.as_str(), profile.as_str(), receipt.as_str())
            else {
                result.error =
                    "active payload approval references must be a complete string set".to_string();
                result.active = false;
                return result;
            };
            let compatibility_generation = approval_generation(
                Path::new(compatibility),
                "compatibility_profiles",
                payload_id,
                &mut result.error,
            );
            let profile_generation = approval_generation(
                Path::new(profile),
                "host_abi_profiles",
                payload_id,
                &mut result.error,
            );
            let receipt_generation = approval_generation(
                Path::new(receipt),
                "approvals",
                payload_id,
                &mut result.error,
            );
            let (
                Some(compatibility_generation),
                Some(profile_generation),
                Some(receipt_generation),
            ) = (
                compatibility_generation,
                profile_generation,
                receipt_generation,
            )
            else {
                if result.error.is_empty() {
                    result.error =
                        "active payload approval references use different generations".to_string();
                }
                result.active = false;
                return result;
            };
            if compatibility_generation != profile_generation
                || compatibility_generation != receipt_generation
            {
                result.error =
                    "active payload approval references use different generations".to_string();
                result.active = false;
                return result;
            }
            if resolve_approval_file(
                &self.store_root,
                Path::new(compatibility),
                "compatibility_profiles",
                payload_id,
                &compatibility_generation,
                &mut result.compatibility_manifest,
                &mut result.error,
            )
            .is_err()
                || resolve_approval_file(
                    &self.store_root,
                    Path::new(profile),
                    "host_abi_profiles",
                    payload_id,
                    &profile_generation,
                    &mut result.host_abi_profile,
                    &mut result.error,
                )
                .is_err()
                || resolve_approval_file(
                    &self.store_root,
                    Path::new(receipt),
                    "approvals",
                    payload_id,
                    &receipt_generation,
                    &mut result.host_abi_approval_receipt,
                    &mut result.error,
                )
                .is_err()
            {
                result.active = false;
                return result;
            }
        }
        result
    }
}

fn is_regular_nofollow(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|status| status.is_file())
        .unwrap_or(false)
}

fn is_real_dir_nofollow(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|status| status.is_dir())
        .unwrap_or(false)
}

fn weakly_canonical(path: &Path) -> Result<PathBuf, String> {
    // std's canonicalize requires the path to exist; the payloads root is
    // created by the store before activation, so plain canonicalize suffices.
    std::fs::canonicalize(path).map_err(|e| e.to_string())
}

/// Nightcap's ApprovalGeneration: validates a generated direct-child
/// reference and extracts its generation.
fn approval_generation(
    relative: &Path,
    directory_name: &str,
    payload_id: &str,
    error: &mut String,
) -> Option<String> {
    let filename = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let prefix = format!("{payload_id}-");
    let valid_shape = !relative.is_absolute()
        && relative.parent() == Some(Path::new(directory_name))
        && filename.len() == prefix.len() + 40 + ".json".len()
        && filename.starts_with(&prefix)
        && filename.ends_with(".json");
    if !valid_shape {
        *error = format!(
            "active payload approval path is not a generated direct {directory_name} child"
        );
        return None;
    }
    let generation = &filename[prefix.len()..prefix.len() + 40];
    if !is_lower_hex_build_id(generation) {
        *error = "active payload approval generation is invalid".to_string();
        return None;
    }
    Some(generation.to_string())
}

/// Nightcap's ResolveApprovalFile: confines an approval reference to its
/// generated directory inside the store root.
fn resolve_approval_file(
    store_root: &Path,
    relative: &Path,
    directory_name: &str,
    payload_id: &str,
    generation: &str,
    resolved: &mut PathBuf,
    error: &mut String,
) -> Result<(), String> {
    let expected_filename = format!("{payload_id}-{generation}.json");
    if relative.is_absolute()
        || relative.parent() != Some(Path::new(directory_name))
        || relative.file_name().and_then(|name| name.to_str()) != Some(expected_filename.as_str())
    {
        *error = format!("active payload approval path is not a direct {directory_name} child");
        return Err(error.clone());
    }
    let candidate = store_root.join(relative);
    if !is_regular_nofollow(&candidate) {
        *error = "active payload approval file is missing, invalid, or a symlink".to_string();
        return Err(error.clone());
    }
    let approval_directory = store_root.join(directory_name);
    if !is_real_dir_nofollow(&approval_directory) {
        *error = "active payload approval directory is missing, invalid, or a symlink".to_string();
        return Err(error.clone());
    }
    let Ok(canonical_root) = std::fs::canonicalize(store_root) else {
        *error = "cannot canonicalize active payload data root".to_string();
        return Err(error.clone());
    };
    let Ok(canonical_directory) = std::fs::canonicalize(&approval_directory) else {
        *error = "cannot canonicalize active payload data root".to_string();
        return Err(error.clone());
    };
    if canonical_directory.parent() != Some(canonical_root.as_path()) {
        *error = "active payload approval directory escapes the data root".to_string();
        return Err(error.clone());
    }
    let Ok(canonical_candidate) = std::fs::canonicalize(&candidate) else {
        *error = "active payload approval file escapes its storage directory".to_string();
        return Err(error.clone());
    };
    if canonical_candidate.parent() != Some(canonical_directory.as_path()) {
        *error = "active payload approval file escapes its storage directory".to_string();
        return Err(error.clone());
    }
    *resolved = canonical_candidate;
    Ok(())
}

fn set_environment_default(name: &str, value: &Path) -> Result<(), String> {
    if std::env::var_os(name).is_some_and(|existing| !existing.is_empty()) {
        return Ok(());
    }
    std::env::set_var(name, value);
    Ok(())
}

/// Nightcap's ExportRuntimePathEnvironment: creates the runtime directories
/// and publishes TOPHAT_* defaults for the guest shims.
pub fn export_runtime_path_environment(paths: &RuntimePaths) -> Result<(), String> {
    for directory in [
        &paths.android_runtime_root,
        &paths.android_cache_root,
        &paths.asset_overlay_dir,
    ] {
        RuntimePaths::ensure_directory(directory).map_err(|_| {
            format!(
                "cannot create resolved runtime path: {}",
                directory.display()
            )
        })?;
    }
    if let Some(parent) = paths.vulkan_shader_cache_file.parent() {
        RuntimePaths::ensure_directory(parent)
            .map_err(|_| format!("cannot create resolved runtime path: {}", parent.display()))?;
    }
    set_environment_default("TOPHAT_RUNTIME_ROOT", &paths.android_runtime_root)?;
    set_environment_default("TOPHAT_ANDROID_CACHE_HOST_ROOT", &paths.android_cache_root)?;
    set_environment_default(
        "TOPHAT_VULKAN_SHADER_CACHE_HOST_PATH",
        &paths.vulkan_shader_cache_file,
    )?;
    set_environment_default("TOPHAT_TEXTURE_OVERRIDE_DIR", &paths.texture_override_dir)?;
    set_environment_default("TOPHAT_ASSET_OVERLAY_DIR", &paths.asset_overlay_dir)?;
    Ok(())
}

struct ManagedPayloadBinding {
    target: PathBuf,
    link: PathBuf,
    name: &'static str,
    directory: bool,
}

fn resolve_managed_payload_binding(binding: &mut ManagedPayloadBinding) -> Result<(), String> {
    let target_status = std::fs::symlink_metadata(&binding.target);
    let expected_type = if binding.directory {
        target_status
            .as_ref()
            .map(|status| status.is_dir())
            .unwrap_or(false)
    } else {
        target_status
            .as_ref()
            .map(|status| status.is_file())
            .unwrap_or(false)
    };
    if !expected_type {
        return Err(format!(
            "managed payload {} target is missing, invalid, or a symlink: {}",
            binding.name,
            binding.target.display()
        ));
    }
    binding.target = std::fs::canonicalize(&binding.target).map_err(|e| {
        format!(
            "cannot canonicalize managed payload {} target: {e}",
            binding.name
        )
    })?;
    match std::fs::symlink_metadata(&binding.link) {
        Ok(link_status) => {
            if !link_status.file_type().is_symlink() {
                return Err(format!(
                    "refusing to replace non-symlink managed payload {} path: {}",
                    binding.name,
                    binding.link.display()
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot inspect managed payload {} path: {error}",
            binding.name
        )),
    }
}

#[cfg(unix)]
fn publish_managed_payload_binding(binding: &ManagedPayloadBinding) -> Result<(), String> {
    use std::os::unix::fs::symlink;
    match std::fs::read_link(&binding.link) {
        Ok(current_target) if current_target == binding.target => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot read managed payload {} link: {error}",
                binding.name
            ));
        }
    }
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary_link = PathBuf::from(format!(
        "{}.tophat-next-{}-{}",
        binding.link.display(),
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if std::fs::symlink_metadata(&temporary_link).is_ok() {
        return Err(format!(
            "managed payload temporary link already exists: {}",
            temporary_link.display()
        ));
    }
    let _ = binding.directory; // unix symlink() handles both files and directories
    if symlink(&binding.target, &temporary_link).is_err()
        || std::fs::rename(&temporary_link, &binding.link).is_err()
    {
        let _ = std::fs::remove_file(&temporary_link);
        return Err(format!(
            "cannot publish managed payload {} link: {}",
            binding.name,
            binding.link.display()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn publish_managed_payload_binding(_binding: &ManagedPayloadBinding) -> Result<(), String> {
    // `bionic_path` leads these paths to the payload instead of links.
    Ok(())
}

/// Nightcap's PrepareManagedPayloadWorkingDirectory: links the active
/// payload's assets, sober_apk and libroblox.so into <data>/rbx_bin and makes
/// it the working directory.
pub fn prepare_managed_payload_working_directory(
    paths: &RuntimePaths,
    active: &ActivePayloadPaths,
) -> Result<(), String> {
    if !active.active {
        return Ok(());
    }
    let rbx_root = paths.data_root.join("rbx_bin");
    RuntimePaths::ensure_directory(&rbx_root).map_err(|_| {
        format!(
            "cannot prepare managed payload working directory: {}",
            rbx_root.display()
        )
    })?;
    if !is_real_dir_nofollow(&rbx_root) {
        return Err(format!(
            "managed payload rbx_bin root is invalid or a symlink: {}",
            rbx_root.display()
        ));
    }
    let mut bindings = [
        ManagedPayloadBinding {
            target: active.root.join("assets"),
            link: rbx_root.join("assets"),
            name: "assets",
            directory: true,
        },
        ManagedPayloadBinding {
            target: active.root.join("sober_apk"),
            link: rbx_root.join("sober_apk"),
            name: "APK directory",
            directory: true,
        },
        ManagedPayloadBinding {
            target: active.root.join("libroblox.so"),
            link: rbx_root.join("libroblox.so"),
            name: "native library",
            directory: false,
        },
    ];
    // Validate all destinations before publishing any of them.
    for binding in &mut bindings {
        resolve_managed_payload_binding(binding)?;
    }
    for binding in &bindings {
        publish_managed_payload_binding(binding)?;
    }
    std::env::set_current_dir(&paths.data_root)
        .map_err(|e| format!("cannot activate managed payload working directory: {e}"))?;
    Ok(())
}

/// Nightcap's ResolveAdjacentRobloxAssetPath.
pub fn resolve_adjacent_roblox_asset_path(
    roblox_library: &Path,
    working_directory: &Path,
) -> PathBuf {
    if roblox_library.as_os_str().is_empty() || working_directory.as_os_str().is_empty() {
        return PathBuf::new();
    }
    let mut resolved_library = roblox_library.to_path_buf();
    if !resolved_library.is_absolute() {
        resolved_library = working_directory.join(resolved_library);
    }
    let resolved_library = normalize_lexically(&resolved_library);
    if !resolved_library.is_absolute() || resolved_library.parent().is_none() {
        return PathBuf::new();
    }
    normalize_lexically(&resolved_library.parent().unwrap().join("assets/content"))
}

/// Minimal lexical normalization (resolves "." and resolves ".." without
/// touching the filesystem), matching std::filesystem::path::lexically_normal
/// for the paths handled here.
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::MapEnvironment;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let path = std::env::temp_dir().join(format!(
                "tophat-runtime-paths-{name}-{}",
                std::process::id()
            ));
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

    fn environment_for(temp: &TempDir) -> MapEnvironment {
        let mut environment = MapEnvironment::default();
        environment.values.insert(
            "XDG_DATA_HOME".to_string(),
            temp.0.join("data").to_string_lossy().into_owned(),
        );
        environment.values.insert(
            "XDG_CONFIG_HOME".to_string(),
            temp.0.join("config").to_string_lossy().into_owned(),
        );
        environment.values.insert(
            "XDG_CACHE_HOME".to_string(),
            temp.0.join("cache").to_string_lossy().into_owned(),
        );
        environment.values.insert(
            "XDG_STATE_HOME".to_string(),
            temp.0.join("state").to_string_lossy().into_owned(),
        );
        environment
    }

    /// Builds store_root/payloads/<id> with a verifiable payload and an
    /// activation current.json, then returns the paths and payload id.
    fn activated_store(temp: &TempDir) -> (RuntimePaths, String) {
        let environment = environment_for(temp);
        let paths = RuntimePaths::from_environment(&environment, None);
        let payload_id = format!("749-{}", "c".repeat(40));
        let payload_dir = paths.payloads_root.join(&payload_id);
        std::fs::create_dir_all(&payload_dir).unwrap();
        crate::integrity::make_test_payload(&payload_dir);
        let manifest = serde_json::json!({
            "schema_version": 1,
            "payload_id": payload_id,
            "payload_path": format!("payloads/{payload_id}"),
            "version_name": "2.749.0",
            "version_code": 749,
            "elf_build_id": "c".repeat(40),
            "payload_sha256": "0".repeat(64),
            "activated_at_epoch": 1,
        });
        std::fs::write(&paths.active_payload_manifest, manifest.to_string()).unwrap();
        (paths, payload_id)
    }

    #[test]
    fn resolves_xdg_roots() {
        let temp = TempDir::new("roots");
        let environment = environment_for(&temp);
        let paths = RuntimePaths::from_environment(&environment, None);
        assert_eq!(paths.config_root, temp.0.join("config/Tophat"));
        assert_eq!(paths.data_root, temp.0.join("data/Tophat"));
        assert_eq!(paths.store_root, temp.0.join("data/Tophat/payload_store"));
        assert_eq!(
            paths.active_payload_manifest,
            temp.0.join("data/Tophat/payload_store/current.json")
        );
        assert_eq!(paths.logs_root, temp.0.join("state/Tophat/Logs"));
    }

    #[test]
    fn resolves_active_payload() {
        let temp = TempDir::new("active");
        let (paths, payload_id) = activated_store(&temp);
        let active = paths.resolve_active_payload();
        assert!(active.is_ok(), "{}", active.error);
        assert!(active.active);
        assert!(active.roblox_library.ends_with("libroblox.so"));
        assert!(active.assets_content.ends_with("assets/content"));
        assert!(active.base_apk.ends_with("base.apk"));
        assert!(active.arch_split_apk.ends_with(GUEST_SPLIT_APK_FILE));
        assert!(active.root.ends_with(&payload_id));
        assert_eq!(active.version_name, "2.749.0");
        assert_eq!(active.version_code, 749);
    }

    #[test]
    fn inactive_without_manifest() {
        let temp = TempDir::new("inactive");
        let environment = environment_for(&temp);
        let paths = RuntimePaths::from_environment(&environment, None);
        let active = paths.resolve_active_payload();
        assert!(active.is_ok());
        assert!(!active.active);
    }

    #[test]
    fn rejects_escaping_payload_path() {
        let temp = TempDir::new("escape");
        let (paths, _) = activated_store(&temp);
        let manifest = serde_json::json!({
            "schema_version": 1,
            "payload_id": format!("749-{}", "c".repeat(40)),
            "payload_path": "payloads/../escape",
            "version_name": "2.749.0",
            "version_code": 749,
            "elf_build_id": "c".repeat(40),
        });
        std::fs::write(&paths.active_payload_manifest, manifest.to_string()).unwrap();
        let active = paths.resolve_active_payload();
        assert_eq!(
            active.error,
            "active payload path is not a direct payloads child"
        );
        assert!(!active.active);
    }

    #[cfg(unix)]
    #[test]
    fn managed_payload_bindings_publish_symlinks() {
        let temp = TempDir::new("bindings");
        let (paths, _) = activated_store(&temp);
        let active = paths.resolve_active_payload();
        assert!(active.active);
        prepare_managed_payload_working_directory(&paths, &active).unwrap();
        let rbx_root = paths.data_root.join("rbx_bin");
        assert!(std::fs::symlink_metadata(rbx_root.join("libroblox.so"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(std::fs::symlink_metadata(rbx_root.join("assets"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(rbx_root.join("libroblox.so").is_file());
        // a non-symlink destination is refused
        let stray = rbx_root.join("sober_apk");
        std::fs::remove_file(&stray).unwrap();
        std::fs::create_dir(&stray).unwrap();
        let error = prepare_managed_payload_working_directory(&paths, &active).unwrap_err();
        assert!(error.contains("refusing to replace non-symlink"));
    }

    #[test]
    fn adjacent_asset_path_resolution() {
        #[cfg(unix)]
        {
            assert_eq!(
                resolve_adjacent_roblox_asset_path(
                    Path::new("/payload/libroblox.so"),
                    Path::new("/work")
                ),
                PathBuf::from("/payload/assets/content")
            );
            assert_eq!(
                resolve_adjacent_roblox_asset_path(
                    Path::new("lib/libroblox.so"),
                    Path::new("/work")
                ),
                PathBuf::from("/work/lib/assets/content")
            );
        }
        #[cfg(windows)]
        {
            let working = Path::new(r"C:\work");
            assert_eq!(
                resolve_adjacent_roblox_asset_path(Path::new(r"C:\payload\libroblox.so"), working),
                Path::new(r"C:\payload").join("assets").join("content")
            );
            assert_eq!(
                resolve_adjacent_roblox_asset_path(Path::new("lib/libroblox.so"), working),
                working.join("lib").join("assets").join("content")
            );
        }
        assert!(
            resolve_adjacent_roblox_asset_path(Path::new(""), Path::new("/work"))
                .as_os_str()
                .is_empty()
        );
    }
}
