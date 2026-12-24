// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

//! Payload store, ported from Nightcap's `update/payload_store.cc` and
//! `update/state_file.cc` (minimal slice).
//!
//! The store keeps Roblox client payloads under `payloads/<id>/` and two
//! JSON manifests, `current.json` and `previous_good.json`. Publishing a new
//! payload is crash-safe (Nightcap's PublishActivation): a recovery marker
//! records the previous state before the two manifests are swapped, and a
//! pending marker blocks any further mutation. Rollback and garbage
//! collection follow Nightcap's rules. Payload integrity verification,
//! the canary and the APK signature checks are in integrity.rs, canary.rs and
//! apksig.rs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::integrity::{self, PayloadMetadata};
use crate::lock::FileLock;
use crate::paths;

pub const CURRENT: &str = "current.json";
pub const PREVIOUS_GOOD: &str = "previous_good.json";
const PREVIOUS_RECOVERY: &str = ".previous_good-recovery.json";
const ABSENT_RECOVERY: &str = ".previous_good-recovery.absent";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Store root: `<data dir>/payload_store`.
pub fn default_root() -> PathBuf {
    paths::get().data_root.join("payload_store")
}

/// A payload manifest. Field names match Nightcap's JSON; unknown fields are
/// ignored so newer manifests still load.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub schema_version: u32,
    pub payload_id: String,
    pub payload_path: String,
    #[serde(default)]
    pub version_name: String,
    #[serde(default)]
    pub version_code: u64,
    #[serde(default)]
    pub build_id: String,
    #[serde(default)]
    pub library_sha256: String,
}

impl Manifest {
    pub fn new(payload_id: String) -> Manifest {
        Manifest {
            schema_version: 1,
            payload_path: format!("payloads/{payload_id}"),
            payload_id,
            version_name: String::new(),
            version_code: 0,
            build_id: String::new(),
            library_sha256: String::new(),
        }
    }

    fn to_json(&self) -> Result<String, String> {
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        Ok(text)
    }
}

/// Nightcap's payload id shape: digits, a dash, then exactly 40 lowercase
/// hex characters (a build id).
pub fn valid_payload_id(value: &str) -> bool {
    let Some(dash) = value.find('-') else {
        return false;
    };
    if dash == 0 || value.len() - dash - 1 != 40 {
        return false;
    }
    value.bytes().enumerate().all(|(index, byte)| {
        if index == dash {
            return true;
        }
        if index < dash {
            byte.is_ascii_digit()
        } else {
            byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
        }
    })
}

/// Reads a regular file (never a symlink), capped at `max_bytes`. Missing
/// files return Ok(None); anything else unusual is an error, because an
/// inspection failure must never authorize deletion.
fn read_regular(path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!("{} is too large", path.display()));
    }
    std::fs::read(path)
        .map(Some)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))
}

struct ManifestFile {
    manifest: Manifest,
    raw: String,
}

/// Reads and validates a manifest (Nightcap's ReadManifest): schema version
/// 1, a valid payload id, and `payload_path` pointing at `payloads/<id>`.
fn read_manifest(path: &Path) -> Result<Option<ManifestFile>, String> {
    let Some(bytes) = read_regular(path, MAX_MANIFEST_BYTES)? else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let raw =
        String::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", path.display()))?;
    let manifest: Manifest = serde_json::from_str(&raw)
        .map_err(|_| format!("{} is not a valid manifest", path.display()))?;
    if !valid_payload_id(&manifest.payload_id)
        || manifest.payload_path != format!("payloads/{}", manifest.payload_id)
    {
        return Err(format!(
            "{} has an invalid manifest identity",
            path.display()
        ));
    }
    Ok(Some(ManifestFile { manifest, raw }))
}

/// Atomic write: temp file in the same directory, fsync, rename, then fsync
/// the directory (Nightcap's WriteStateFile/WriteAtomic durability).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| -> Result<(), String> {
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&temp).map_err(|e| e.to_string())?;
            file.write_all(bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&temp, path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            if let Ok(handle) = std::fs::File::open(dir) {
                let _ = handle.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|e| format!("write {}: {e}", path.display()))
}

/// Both recovery markers must be absent. A dangling symlink counts as
/// present, and an inspection failure never authorizes deletion.
fn no_pending_recovery(root: &Path) -> Result<(), String> {
    for name in [PREVIOUS_RECOVERY, ABSENT_RECOVERY] {
        match std::fs::symlink_metadata(root.join(name)) {
            Ok(_) => {
                return Err(format!(
                    "previous_good recovery is pending: {}",
                    root.join(name).display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!("cannot inspect previous_good recovery: {e}"));
            }
        }
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() && !meta.file_type().is_symlink() {
                total += dir_size(&path);
            } else if meta.is_file() {
                total += meta.len();
            }
        }
    }
    total
}

pub struct PayloadStore {
    root: PathBuf,
}

impl PayloadStore {
    pub fn new(root: PathBuf) -> PayloadStore {
        let _ = std::fs::create_dir_all(&root);
        PayloadStore { root }
    }

    fn lock(&self) -> Result<FileLock, String> {
        FileLock::try_acquire(&self.root, "PayloadStore")
            .ok_or_else(|| "payload store is locked by another process".to_string())
    }

    pub fn current(&self) -> Result<Option<Manifest>, String> {
        let _lock = self.lock()?;
        Ok(read_manifest(&self.root.join(CURRENT))?.map(|f| f.manifest))
    }

    pub fn previous_good(&self) -> Result<Option<Manifest>, String> {
        let _lock = self.lock()?;
        Ok(read_manifest(&self.root.join(PREVIOUS_GOOD))?.map(|f| f.manifest))
    }

    /// Crash-safe activation of a new manifest (Nightcap's PublishActivation).
    /// The previous `current.json` becomes `previous_good.json`; a recovery
    /// marker records the prior state until both writes succeed.
    pub fn publish(&self, manifest: &Manifest) -> Result<(), String> {
        let contents = manifest.to_json()?;
        let _lock = self.lock()?;
        self.publish_activation_inner(&manifest.payload_id, &contents)
    }

    /// Nightcap's PublishActivation on raw manifest contents. The caller must
    /// hold the store lock.
    fn publish_activation_inner(&self, payload_id: &str, contents: &str) -> Result<(), String> {
        no_pending_recovery(&self.root)?;

        let current_path = self.root.join(CURRENT);
        let current = read_manifest(&current_path)?;
        if current
            .as_ref()
            .is_none_or(|f| f.manifest.payload_id == payload_id)
        {
            return write_atomic(&current_path, contents.as_bytes());
        }
        let current_raw = current.map(|f| f.raw).unwrap_or_default();

        let previous_path = self.root.join(PREVIOUS_GOOD);
        let previous_present = std::fs::symlink_metadata(&previous_path).is_ok();
        let previous_raw = if previous_present {
            read_regular(&previous_path, MAX_MANIFEST_BYTES)?.unwrap_or_default()
        } else {
            Vec::new()
        };
        let recovery = self.root.join(if previous_present {
            PREVIOUS_RECOVERY
        } else {
            ABSENT_RECOVERY
        });
        write_atomic(
            &recovery,
            if previous_present {
                &previous_raw
            } else {
                b"absent\n"
            },
        )?;
        if let Err(e) = write_atomic(&previous_path, current_raw.as_bytes()) {
            let _ = std::fs::remove_file(&recovery);
            return Err(e);
        }
        if let Err(e) = write_atomic(&current_path, contents.as_bytes()) {
            let restore = if previous_present {
                write_atomic(&previous_path, &previous_raw)
            } else {
                remove_file_if_exists(&previous_path)
            };
            return match restore {
                Ok(()) => {
                    let _ = std::fs::remove_file(&recovery);
                    Err(e)
                }
                Err(restore_error) => Err(format!(
                    "{e}; previous_good restoration failed: {restore_error}; \
                     recovery retained at {}",
                    recovery.display()
                )),
            };
        }
        std::fs::remove_file(&recovery).map_err(|e| {
            format!(
                "cannot remove previous_good recovery: {e}; recovery retained at {}",
                recovery.display()
            )
        })?;
        Ok(())
    }

    /// Makes `previous_good.json` current again (Nightcap's Rollback, minus
    /// payload integrity and canary approval, which are later milestones).
    pub fn rollback(&self) -> Result<Manifest, String> {
        let _lock = self.lock()?;
        let previous = read_manifest(&self.root.join(PREVIOUS_GOOD))?
            .ok_or_else(|| "no previous-good payload".to_string())?;
        let payload_dir = self
            .root
            .join("payloads")
            .join(&previous.manifest.payload_id);
        if !payload_dir.is_dir() {
            return Err(format!(
                "previous-good payload directory missing: {}",
                payload_dir.display()
            ));
        }
        write_atomic(&self.root.join(CURRENT), previous.raw.as_bytes())?;
        Ok(previous.manifest)
    }

    /// Deletes payload trees nothing points at: anything not in `keep`, not
    /// current, not previous-good, plus leftover `.stage-*` workspaces and
    /// the quarantine directory. Refuses while a recovery is pending or the
    /// manifests cannot be read. Returns (removed names, freed bytes).
    /// Nightcap's PayloadStore::Stage: copies a prepared payload tree into
    /// the immutable store after re-verifying the copied bytes. Restaging
    /// identical content is a no-op; a conflicting tree is quarantined.
    pub fn stage(&self, prepared_payload: &Path) -> StageResult {
        let mut result = StageResult::default();
        let _lock = match self.lock() {
            Ok(lock) => lock,
            Err(error) => {
                result.error = error;
                return result;
            }
        };
        if std::fs::create_dir_all(self.root.join("payloads")).is_err() {
            result.error = "cannot create payload store".to_string();
            return result;
        }
        let verified = integrity::inspect_prepared_payload(prepared_payload);
        if !verified.is_ok() {
            result.error = verified.error;
            return result;
        }
        result.payload_id = verified.payload_id.clone();
        result.payload_directory = self.root.join("payloads").join(&result.payload_id);
        result.version_name = verified.metadata.version_name.clone();
        result.version_code = verified.metadata.version_code;
        result.build_id = verified.metadata.build_id.clone();
        if std::fs::symlink_metadata(&result.payload_directory).is_ok() {
            let existing = integrity::verify_prepared_payload(&result.payload_directory);
            if existing.is_ok()
                && existing.payload_id == result.payload_id
                && same_payload_content(&existing.metadata, &verified.metadata)
            {
                return result;
            }
            if let Err(error) = quarantine_payload_collision(
                &self.root,
                &result.payload_directory,
                &result.payload_id,
            ) {
                result.error = error;
                return result;
            }
        }
        let staging = self.root.join("payloads").join(format!(
            ".stage-{}-{}",
            result.payload_id,
            std::process::id()
        ));
        remove_payload_tree(&staging);
        if let Err(error) = copy_tree(prepared_payload, &staging) {
            remove_payload_tree(&staging);
            result.error = error;
            return result;
        }
        let staged = integrity::verify_prepared_payload(&staging);
        if !staged.is_ok() || staged.payload_id != result.payload_id {
            remove_payload_tree(&staging);
            result.error = if staged.is_ok() {
                "staged payload identity changed".to_string()
            } else {
                staged.error
            };
            return result;
        }
        if std::fs::rename(&staging, &result.payload_directory).is_err() {
            result.error = "cannot publish immutable payload".to_string();
        }
        result
    }

    /// Nightcap's PayloadStore::Promote: verifies the staged payload, checks
    /// it is an exact default-supported profile and publishes the activation
    /// manifest.
    pub fn promote(&self, payload_id: &str, compatibility_manifest: &Path) -> StageResult {
        let mut result = StageResult::default();
        if !valid_payload_id(payload_id) {
            result.error = "invalid payload ID".to_string();
            return result;
        }
        let _lock = match self.lock() {
            Ok(lock) => lock,
            Err(error) => {
                result.error = error;
                return result;
            }
        };
        result.payload_id = payload_id.to_string();
        result.payload_directory = self.root.join("payloads").join(payload_id);
        let payload = integrity::verify_prepared_payload(&result.payload_directory);
        if !payload.is_ok() || payload.payload_id != payload_id {
            result.error = if payload.is_ok() {
                "payload directory identity mismatch".to_string()
            } else {
                payload.error
            };
            return result;
        }
        if let Err(error) = exact_supported(compatibility_manifest, &payload.metadata) {
            result.error = error;
            return result;
        }
        result.version_name = payload.metadata.version_name.clone();
        result.version_code = payload.metadata.version_code;
        result.build_id = payload.metadata.build_id.clone();
        let contents = activation_manifest_json(&payload);
        if let Err(error) = self.publish_activation_inner(payload_id, &contents) {
            result.error = error;
        }
        result
    }

    /// Stages and activates a payload that no catalog has to list yet. Only for
    /// the store of a canary's throwaway profile.
    pub(crate) fn import_for_canary(&self, prepared_payload: &Path) -> Result<(), String> {
        let staged = self.stage(prepared_payload);
        if !staged.is_ok() {
            return Err(staged.error);
        }
        let _lock = self.lock()?;
        let payload = integrity::inspect_prepared_payload(&staged.payload_directory);
        if !payload.is_ok() {
            return Err(payload.error);
        }
        self.publish_activation_inner(&staged.payload_id, &activation_manifest_json(&payload))
    }

    /// Nightcap's PayloadStore::Import: stage a prepared payload, then
    /// promote it.
    pub fn import(&self, prepared_payload: &Path, compatibility_manifest: &Path) -> StageResult {
        let staged = self.stage(prepared_payload);
        if !staged.is_ok() {
            return staged;
        }
        self.promote(&staged.payload_id, compatibility_manifest)
    }

    pub fn collect_garbage(&self, keep: &[String]) -> Result<(Vec<String>, u64), String> {
        let _lock = self.lock()?;
        no_pending_recovery(&self.root)?;
        let mut retained: std::collections::HashSet<String> = keep.iter().cloned().collect();
        for name in [CURRENT, PREVIOUS_GOOD] {
            if let Some(file) = read_manifest(&self.root.join(name))? {
                retained.insert(file.manifest.payload_id);
            }
        }

        let mut removed = Vec::new();
        let mut freed = 0u64;
        let mut collect = |dir: &Path, staged: bool| {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    continue;
                }
                let collectable = staged
                    || ((valid_payload_id(&name) && !retained.contains(&name))
                        || name.starts_with(".stage-"));
                if collectable {
                    freed += dir_size(&path);
                    if std::fs::remove_dir_all(&path).is_ok() {
                        removed.push(name);
                    }
                }
            }
        };
        collect(&self.root.join("payloads"), false);
        collect(&self.root.join("quarantine"), true);
        Ok((removed, freed))
    }

    /// Status document for the UI and `tophat payload status`.
    pub fn status_json(&self) -> Result<String, String> {
        let _lock = self.lock()?;
        let current = read_manifest(&self.root.join(CURRENT))?;
        let previous = read_manifest(&self.root.join(PREVIOUS_GOOD))?;
        let document = serde_json::json!({
            "current": current.map(|f| f.manifest),
            "previous_good": previous.map(|f| f.manifest),
        });
        let mut text = serde_json::to_string_pretty(&document).map_err(|e| e.to_string())?;
        text.push('\n');
        Ok(text)
    }
}

/// Nightcap's ActivationManifest JSON, including the activation timestamp.
fn activation_manifest_json(payload: &integrity::PayloadIntegrityResult) -> String {
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let manifest = serde_json::json!({
        "schema_version": 1,
        "payload_id": payload.payload_id,
        "payload_path": format!("payloads/{}", payload.payload_id),
        "version_name": payload.metadata.version_name,
        "version_code": payload.metadata.version_code,
        "elf_build_id": payload.metadata.build_id,
        "payload_sha256": payload.metadata.library_sha256,
        "activated_at_epoch": epoch,
    });
    format!("{}\n", serde_json::to_string_pretty(&manifest).unwrap())
}

/// Nightcap's ExactSupported: the payload must match a default-supported
/// catalog profile exactly (version name, code and Build ID).
fn exact_supported(compatibility: &Path, metadata: &PayloadMetadata) -> Result<(), String> {
    let profiles = crate::catalog::load_compatibility_catalog(compatibility)?;
    let found = profiles.iter().any(|profile| {
        profile.version_code == metadata.version_code
            && profile.version_name == metadata.version_name
            && profile.elf_build_id == metadata.build_id
    });
    if !found {
        return Err("payload is not an exact default-supported profile".to_string());
    }
    Ok(())
}

/// Result of staging a prepared payload into the store.
#[derive(Default, Debug)]
pub struct StageResult {
    pub payload_id: String,
    pub payload_directory: PathBuf,
    pub version_name: String,
    pub version_code: u64,
    pub build_id: String,
    pub error: String,
}

impl StageResult {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

#[cfg(unix)]
fn add_owner_write(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(permissions.mode() | 0o200);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn add_owner_write(path: &Path) {
    // Windows uses the readonly flag to remove owner write access.
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

fn collect_dirs(root: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if std::fs::symlink_metadata(&path)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false)
            {
                out.push(path.clone());
                collect_dirs(&path, out);
            }
        }
    }
}

/// Nightcap's RemovePayloadTree: store trees are read-only, so owner write
/// is restored before removal.
pub(crate) fn remove_payload_tree(path: &Path) -> bool {
    if std::fs::symlink_metadata(path).is_err() {
        return true;
    }
    add_owner_write(path);
    let mut dirs = Vec::new();
    collect_dirs(path, &mut dirs);
    for dir in dirs {
        add_owner_write(&dir);
    }
    let mut files = Vec::new();
    collect_files(path, &mut files);
    for file in files {
        add_owner_write(&file);
    }
    std::fs::remove_dir_all(path).is_ok()
}

#[cfg(unix)]
fn make_tree_read_only(root: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut dirs = vec![root.to_path_buf()];
    collect_dirs(root, &mut dirs);
    for dir in dirs {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555))
            .map_err(|_| "cannot make staged payload immutable".to_string())?;
    }
    let mut files = Vec::new();
    collect_files(root, &mut files);
    for file in files {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444))
            .map_err(|_| "cannot make staged payload immutable".to_string())?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_tree_read_only(root: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    for file in files {
        let mut permissions = std::fs::metadata(&file)
            .map_err(|_| "cannot make staged payload immutable".to_string())?
            .permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions)
            .map_err(|_| "cannot make staged payload immutable".to_string())?;
    }
    Ok(())
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                collect_files(&path, out);
            } else if metadata.is_file() {
                out.push(path);
            }
        }
    }
}

fn copy_tree_inner(source: &Path, destination: &Path) -> Result<(), String> {
    let cannot_copy = || "cannot copy payload into immutable store".to_string();
    for entry in std::fs::read_dir(source).map_err(|_| cannot_copy())? {
        let entry = entry.map_err(|_| cannot_copy())?;
        let path = entry.path();
        let status = std::fs::symlink_metadata(&path).map_err(|_| cannot_copy())?;
        let file_type = status.file_type();
        if file_type.is_symlink() || (!file_type.is_dir() && !file_type.is_file()) {
            return Err("payload tree contains an unsafe entry".to_string());
        }
        let output = destination.join(entry.file_name());
        if file_type.is_dir() {
            std::fs::create_dir(&output).map_err(|_| cannot_copy())?;
            copy_tree_inner(&path, &output)?;
        } else {
            std::fs::copy(&path, &output).map_err(|_| cannot_copy())?;
        }
    }
    Ok(())
}

/// Nightcap's CopyTree: recursive copy rejecting symlinks and special files,
/// then the published tree is made read-only.
fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir(destination)
        .map_err(|_| "cannot create immutable payload staging directory".to_string())?;
    copy_tree_inner(source, destination)?;
    make_tree_read_only(destination)
}

/// Nightcap's SamePayloadContent: identity by content hashes, not by the
/// metadata file's bytes (which record preparation time).
fn same_payload_content(left: &PayloadMetadata, right: &PayloadMetadata) -> bool {
    left.library_sha256 == right.library_sha256
        && left.base_apk_sha256 == right.base_apk_sha256
        && left.split_apk_sha256 == right.split_apk_sha256
        && left.webrtc_library_sha256 == right.webrtc_library_sha256
        && left.asset_tree_sha256 == right.asset_tree_sha256
        && left.asset_file_count == right.asset_file_count
}

/// Nightcap's QuarantinePayloadCollision: moves a conflicting payload tree
/// aside instead of deleting it.
fn quarantine_payload_collision(
    root: &Path,
    payload: &Path,
    payload_id: &str,
) -> Result<(), String> {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let quarantine = root
        .join("quarantine")
        .join(format!("{payload_id}-{suffix}"));
    if let Some(parent) = quarantine.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create corrupt payload quarantine: {e}"))?;
    }
    let read_only_directory = std::fs::symlink_metadata(payload)
        .map(|metadata| {
            metadata.is_dir() && {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode() & 0o200 == 0
                }
                #[cfg(not(unix))]
                {
                    metadata.permissions().readonly()
                }
            }
        })
        .unwrap_or(false);
    if read_only_directory {
        add_owner_write(payload);
    }
    std::fs::rename(payload, &quarantine).map_err(|e| {
        if read_only_directory {
            add_owner_write(payload);
        }
        format!("cannot quarantine corrupt payload collision: {e}")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempStore(PathBuf);

    impl TempStore {
        fn new(name: &str) -> TempStore {
            let base = std::env::temp_dir()
                .join(format!("tophat-payload-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(&base).unwrap();
            TempStore(base)
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn id(digits: &str, hex: &str) -> String {
        format!("{digits}-{hex}")
    }

    const HEX_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HEX_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HEX_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    #[test]
    fn payload_id_shape() {
        assert!(valid_payload_id(&id("123", HEX_A)));
        assert!(!valid_payload_id("no-dash-here"));
        assert!(!valid_payload_id(&id("", HEX_A)));
        assert!(!valid_payload_id(&id("12a", HEX_A)));
        assert!(!valid_payload_id(&id("123", "short")));
        assert!(!valid_payload_id(&id("123", &HEX_A.to_uppercase())));
    }

    #[test]
    fn publish_then_rollback_restores() {
        let temp = TempStore::new("publish");
        let store = PayloadStore::new(temp.0.clone());
        let first = Manifest::new(id("123", HEX_A));
        let second = Manifest::new(id("456", HEX_B));

        store.publish(&first).unwrap();
        assert_eq!(store.current().unwrap(), Some(first.clone()));
        assert_eq!(store.previous_good().unwrap(), None);

        std::fs::create_dir_all(temp.0.join("payloads").join(id("123", HEX_A))).unwrap();
        store.publish(&second).unwrap();
        assert_eq!(store.current().unwrap(), Some(second.clone()));
        assert_eq!(store.previous_good().unwrap(), Some(first.clone()));
        // no recovery marker left behind
        assert!(no_pending_recovery(&temp.0).is_ok());

        let restored = store.rollback().unwrap();
        assert_eq!(restored, first);
        assert_eq!(store.current().unwrap(), Some(first));
    }

    #[test]
    fn pending_recovery_blocks_publish_and_garbage() {
        let temp = TempStore::new("recovery");
        let store = PayloadStore::new(temp.0.clone());
        std::fs::write(temp.0.join(PREVIOUS_RECOVERY), b"{}").unwrap();
        let manifest = Manifest::new(id("123", HEX_A));
        assert!(store.publish(&manifest).is_err());
        assert!(store.collect_garbage(&[]).is_err());
    }

    #[test]
    fn garbage_collects_only_unreferenced_trees() {
        let temp = TempStore::new("garbage");
        let store = PayloadStore::new(temp.0.clone());
        let current = Manifest::new(id("123", HEX_A));
        let previous = Manifest::new(id("456", HEX_B));
        store.publish(&current).unwrap();
        store.publish(&previous).unwrap();

        let payloads = temp.0.join("payloads");
        for name in [
            id("123", HEX_A),
            id("456", HEX_B),
            id("789", HEX_C),
            ".stage-leftover".to_string(),
        ] {
            let dir = payloads.join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("libroblox.so"), b"payload").unwrap();
        }
        let (removed, freed) = store.collect_garbage(&[]).unwrap();
        assert!(removed.contains(&id("789", HEX_C)));
        assert!(removed.contains(&".stage-leftover".to_string()));
        assert!(!removed.contains(&id("123", HEX_A)));
        assert!(!removed.contains(&id("456", HEX_B)));
        assert!(freed > 0);
        assert!(payloads.join(id("123", HEX_A)).is_dir());
        assert!(!payloads.join(id("789", HEX_C)).exists());
    }

    #[test]
    fn stage_copies_and_verifies_payload() {
        let temp = TempStore::new("stage");
        let prepared = temp.0.join("prepared");
        std::fs::create_dir_all(&prepared).unwrap();
        crate::integrity::make_test_payload(&prepared);
        let store = PayloadStore::new(temp.0.join("store"));
        let result = store.stage(&prepared);
        assert!(result.is_ok(), "{}", result.error);
        assert_eq!(result.payload_id, format!("749-{HEX_C}"));
        assert!(result.payload_directory.is_dir());
        let verified = crate::integrity::verify_prepared_payload(&result.payload_directory);
        assert!(verified.is_ok(), "{}", verified.error);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(result.payload_directory.join("libroblox.so"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o444);
        }
        // restaging identical content is a no-op
        let again = store.stage(&prepared);
        assert!(again.is_ok(), "{}", again.error);
        assert!(!temp.0.join("store/quarantine").exists());
    }

    #[test]
    fn stage_quarantines_conflicting_payload() {
        let temp = TempStore::new("quarantine");
        let prepared = temp.0.join("prepared");
        std::fs::create_dir_all(&prepared).unwrap();
        crate::integrity::make_test_payload(&prepared);
        let store = PayloadStore::new(temp.0.join("store"));
        let first = store.stage(&prepared);
        assert!(first.is_ok(), "{}", first.error);
        // tamper with the staged tree so it no longer matches the prepared one
        let library = first.payload_directory.join("libroblox.so");
        add_owner_write(&library);
        std::fs::write(library, b"tampered").unwrap();
        let second = store.stage(&prepared);
        assert!(second.is_ok(), "{}", second.error);
        let quarantine = temp.0.join("store/quarantine");
        assert!(std::fs::read_dir(&quarantine).unwrap().count() == 1);
        let verified = crate::integrity::verify_prepared_payload(&second.payload_directory);
        assert!(verified.is_ok(), "{}", verified.error);
    }

    #[test]
    fn stage_rejects_unsafe_trees() {
        let temp = TempStore::new("unsafe-stage");
        let prepared = temp.0.join("prepared");
        std::fs::create_dir_all(&prepared).unwrap();
        crate::integrity::make_test_payload(&prepared);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                prepared.join("libroblox.so"),
                prepared.join("assets/content/link"),
            )
            .unwrap();
            let store = PayloadStore::new(temp.0.join("store"));
            let result = store.stage(&prepared);
            assert_eq!(result.error, "payload tree contains an unsafe entry");
        }
    }

    fn write_catalog(temp: &TempStore, matching: bool) -> PathBuf {
        let build_id = if matching { HEX_C } else { HEX_A };
        let catalog = serde_json::json!({
            "schema_version": 1,
            "profiles": [{
                "status": "supported",
                "default_allowed": true,
                "allow_legacy_binary_patches": false,
                "abi": crate::provider::GUEST_ABI,
                "version_name": "2.749.0",
                "version_code": 749,
                "elf_build_id": build_id,
            }],
        });
        let path = temp.0.join("catalog.json");
        std::fs::write(&path, catalog.to_string()).unwrap();
        path
    }

    #[test]
    fn import_stages_and_promotes() {
        let temp = TempStore::new("import");
        let prepared = temp.0.join("prepared");
        std::fs::create_dir_all(&prepared).unwrap();
        crate::integrity::make_test_payload(&prepared);
        let catalog = write_catalog(&temp, true);
        let store = PayloadStore::new(temp.0.join("store"));
        let result = store.import(&prepared, &catalog);
        assert!(result.is_ok(), "{}", result.error);
        let current = store.current().unwrap().expect("current manifest");
        assert_eq!(current.payload_id, result.payload_id);
        let raw = std::fs::read_to_string(temp.0.join("store").join(CURRENT)).unwrap();
        let document: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(document["elf_build_id"], HEX_C);
        assert!(document["payload_sha256"].is_string());
        assert!(document["activated_at_epoch"].is_number());
        assert_eq!(
            document["payload_path"],
            format!("payloads/{}", result.payload_id)
        );
    }

    #[test]
    fn promote_rejects_unsupported_payload() {
        let temp = TempStore::new("promote-reject");
        let prepared = temp.0.join("prepared");
        std::fs::create_dir_all(&prepared).unwrap();
        crate::integrity::make_test_payload(&prepared);
        let catalog = write_catalog(&temp, false);
        let store = PayloadStore::new(temp.0.join("store"));
        let staged = store.stage(&prepared);
        assert!(staged.is_ok(), "{}", staged.error);
        let result = store.promote(&staged.payload_id, &catalog);
        assert_eq!(
            result.error,
            "payload is not an exact default-supported profile"
        );
        assert!(store.current().unwrap().is_none());
    }

    #[test]
    fn invalid_manifest_identity_is_rejected() {
        let temp = TempStore::new("identity");
        let store = PayloadStore::new(temp.0.clone());
        let mut manifest = Manifest::new(id("123", HEX_A));
        manifest.payload_path = "payloads/elsewhere".to_string();
        let raw = serde_json::to_string(&manifest).unwrap();
        std::fs::write(temp.0.join(CURRENT), raw).unwrap();
        assert!(store.current().is_err());
    }
}
