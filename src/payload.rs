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
//! canary probation and APK signature checks are later milestones.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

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
        let _lock = self.lock()?;
        let contents = manifest.to_json()?;
        no_pending_recovery(&self.root)?;

        let current_path = self.root.join(CURRENT);
        let current = read_manifest(&current_path)?;
        if current
            .as_ref()
            .is_none_or(|f| f.manifest.payload_id == manifest.payload_id)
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
