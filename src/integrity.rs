// SPDX-License-Identifier: Apache-2.0

//! Payload integrity: prepared-payload layout checks, metadata schema
//! validation and SHA-256 verification of libraries, APKs and the asset
//! tree. Port of Nightcap's src/update/payload_integrity.cc.
//!
//! Not ported yet: Nightcap's digest-record cache
//! (compat::file_digest_record), which avoids rehashing unchanged archives.
//! Every verification currently rehashes, which is simpler and keeps the
//! payload store's memory footprint flat.

use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Android split-APK file name and metadata hash key for the host ABI
/// (Nightcap's compat::kGuestSplitApkFile / kGuestSplitApkHashKey).
#[cfg(target_arch = "aarch64")]
pub const GUEST_SPLIT_APK_FILE: &str = "split_config.arm64_v8a.apk";
#[cfg(target_arch = "aarch64")]
pub const GUEST_SPLIT_APK_HASH_KEY: &str = "arm64_v8a_split_apk";
#[cfg(target_arch = "x86_64")]
pub const GUEST_SPLIT_APK_FILE: &str = "split_config.x86_64.apk";
#[cfg(target_arch = "x86_64")]
pub const GUEST_SPLIT_APK_HASH_KEY: &str = "x86_64_split_apk";
/// APK split-config name carrying the guest native libraries
/// (Nightcap's compat::kGuestApkSplitName).
#[cfg(target_arch = "aarch64")]
pub const GUEST_APK_SPLIT_NAME: &str = "config.arm64_v8a";
#[cfg(target_arch = "x86_64")]
pub const GUEST_APK_SPLIT_NAME: &str = "config.x86_64";

const MAX_METADATA_BYTES: u64 = 1024 * 1024;

pub(crate) fn is_lower_hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Lowercase hex, optionally truncated to `max_chars` (0 = untruncated),
/// matching Nightcap's FormatHex.
fn format_hex(data: &[u8], max_chars: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let limit = if max_chars > 0 && max_chars < data.len() * 2 {
        max_chars
    } else {
        data.len() * 2
    };
    let mut hex = String::with_capacity(limit);
    for &byte in data {
        if hex.len() >= limit {
            break;
        }
        hex.push(HEX[(byte >> 4) as usize] as char);
        if hex.len() < limit {
            hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    hex
}

/// SHA-256 of a byte blob as lowercase hex.
pub fn hash_bytes(bytes: &[u8]) -> String {
    hash_bytes_truncated(bytes, 64)
}

pub fn hash_bytes_truncated(bytes: &[u8], max_chars: usize) -> String {
    format_hex(&Sha256::digest(bytes), max_chars)
}

/// Nightcap's HashText: SHA-256 of a text blob as lowercase hex.
pub fn hash_text(text: &str) -> String {
    hash_bytes(text.as_bytes())
}

pub fn hash_text_truncated(text: &str, max_chars: usize) -> String {
    hash_bytes_truncated(text.as_bytes(), max_chars)
}

/// Opens read-only without following symlinks (O_NOFOLLOW where available).
pub(crate) fn open_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    options.open(path)
}

/// Nightcap's HashRegularFile: streaming SHA-256 of a regular file, refusing
/// symlinks and non-regular files.
pub fn hash_regular_file(path: &Path) -> Result<String, String> {
    let file = open_nofollow(path)
        .map_err(|_| format!("cannot open regular file for hashing: {}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|_| format!("hash input is not a regular file: {}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "hash input is not a regular file: {}",
            path.display()
        ));
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut file = file;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| format!("cannot hash regular file: {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format_hex(&hasher.finalize(), 64))
}

/// Paths relative to `root`, with '/' separators (generic_string equivalent).
fn generic_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn collect_asset_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|_| "cannot enumerate asset tree".to_string())?;
    for entry in entries {
        let entry = entry.map_err(|_| "cannot enumerate asset tree".to_string())?;
        let path = entry.path();
        // symlink_metadata does not follow links: a symlink is neither a
        // file nor a directory here, so it is rejected explicitly.
        let status = std::fs::symlink_metadata(&path)
            .map_err(|_| "cannot enumerate asset tree".to_string())?;
        let file_type = status.file_type();
        if file_type.is_symlink() {
            return Err("asset tree contains a symbolic link".to_string());
        }
        if file_type.is_file() {
            out.push(path);
        } else if file_type.is_dir() {
            collect_asset_files(&path, out)?;
        } else {
            return Err("asset tree contains a non-regular entry".to_string());
        }
    }
    Ok(())
}

/// Nightcap's HashAssetTree: SHA-256 over the sorted per-file digests and
/// generic relative paths. Returns the file count and the tree digest.
/// Per-file hashing spreads over at most 8 worker threads; the fold is
/// sequential, so the result does not depend on scheduling.
pub fn hash_asset_tree(root: &Path) -> Result<(usize, String), String> {
    let root_status = std::fs::symlink_metadata(root)
        .map_err(|_| "asset root is not a real directory".to_string())?;
    if !root_status.is_dir() || root_status.file_type().is_symlink() {
        return Err("asset root is not a real directory".to_string());
    }
    let mut files = Vec::new();
    collect_asset_files(root, &mut files)?;
    files.sort_by_key(|path| generic_relative(root, path));

    fn hash_range(
        next: &std::sync::atomic::AtomicUsize,
        digests: &std::sync::Mutex<Vec<Option<String>>>,
        first_error: &std::sync::Mutex<Option<String>>,
        files: &[PathBuf],
    ) {
        loop {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if index >= files.len() || first_error.lock().unwrap().is_some() {
                return;
            }
            match hash_regular_file(&files[index]) {
                Ok(digest) => digests.lock().unwrap()[index] = Some(digest),
                Err(error) => {
                    let mut guard = first_error.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(error);
                    }
                    return;
                }
            }
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let digests = std::sync::Mutex::new(vec![None::<String>; files.len()]);
    let first_error = std::sync::Mutex::new(None::<String>);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(8)
        .min(files.len());
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(|| hash_range(&next, &digests, &first_error, &files));
        }
        hash_range(&next, &digests, &first_error, &files);
    });
    if let Some(error) = first_error.lock().unwrap().take() {
        return Err(error);
    }
    let digests = digests
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|digest| digest.unwrap_or_default())
        .collect::<Vec<_>>();

    let mut tree = Sha256::new();
    for (path, digest) in files.iter().zip(digests.iter()) {
        tree.update(digest.as_bytes());
        tree.update(b"  ");
        tree.update(generic_relative(root, path).as_bytes());
        tree.update([0u8]);
    }
    Ok((files.len(), format_hex(&tree.finalize(), 64)))
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct PayloadMetadata {
    pub package_name: String,
    pub version_name: String,
    pub version_code: u64,
    pub build_id: String,
    pub library_sha256: String,
    pub base_apk_sha256: String,
    pub split_apk_sha256: String,
    /// librobloxwebrtc.so, which 2.749 and later ship; empty when absent.
    pub webrtc_library_sha256: String,
    pub asset_file_count: usize,
    pub asset_tree_sha256: String,
}

#[derive(Default, Debug)]
pub struct PayloadIntegrityResult {
    pub metadata: PayloadMetadata,
    pub payload_id: String,
    pub error: String,
}

impl PayloadIntegrityResult {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

/// Reads the metadata file bounded to 1 MiB, without following symlinks.
fn read_metadata(path: &Path) -> Result<Vec<u8>, String> {
    let file = open_nofollow(path).map_err(|_| "payload metadata is unavailable".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "payload metadata is not a bounded regular file".to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_METADATA_BYTES {
        return Err("payload metadata is not a bounded regular file".to_string());
    }
    let mut contents = Vec::new();
    file.take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| "cannot read payload metadata".to_string())?;
    Ok(contents)
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
}

/// Nightcap's InspectPreparedPayload: validates the immutable payload layout
/// and roblox_payload.json without rehashing archives or the asset tree.
pub fn inspect_prepared_payload(directory: &Path) -> PayloadIntegrityResult {
    let mut result = PayloadIntegrityResult::default();
    if !is_real_dir(directory) {
        result.error = "payload root is not a real directory".to_string();
        return result;
    }
    let split_apk = format!("sober_apk/{GUEST_SPLIT_APK_FILE}");
    for relative in [
        "libroblox.so".to_string(),
        "sober_apk/base.apk".to_string(),
        split_apk.clone(),
        "roblox_payload.json".to_string(),
    ] {
        if !is_regular_file(&directory.join(&relative)) {
            result.error = format!("payload is missing regular file: {relative}");
            return result;
        }
    }
    for relative in ["assets", "assets/content"] {
        if !is_real_dir(&directory.join(relative)) {
            result.error = format!("payload is missing real directory: {relative}");
            return result;
        }
    }
    let contents = match read_metadata(&directory.join("roblox_payload.json")) {
        Ok(contents) => contents,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let document: serde_json::Value = match serde_json::from_slice(&contents) {
        Ok(document) => document,
        Err(_) => {
            result.error = "payload metadata schema is invalid".to_string();
            return result;
        }
    };
    let schema_invalid = |result: &mut PayloadIntegrityResult| {
        result.error = "payload metadata schema is invalid".to_string();
    };
    let identity_invalid = |result: &mut PayloadIntegrityResult| {
        result.error = "payload metadata identity or hashes are invalid".to_string();
    };
    let schema_version = &document["schema_version"];
    if (!schema_version.is_i64() && !schema_version.is_u64())
        || schema_version.as_i64() != Some(1)
        || !document["version_code"].is_u64()
        || !document["sha256"].is_object()
        || !document["assets"].is_object()
    {
        schema_invalid(&mut result);
        return result;
    }
    for field in ["package", "version_name", "elf_build_id"] {
        if !document[field].is_string() {
            identity_invalid(&mut result);
            return result;
        }
    }
    for field in ["libroblox", "base_apk", GUEST_SPLIT_APK_HASH_KEY] {
        if !document["sha256"][field].is_string() {
            identity_invalid(&mut result);
            return result;
        }
    }
    if !document["assets"]["sha256_tree"].is_string() {
        identity_invalid(&mut result);
        return result;
    }
    let file_count = &document["assets"]["file_count"];
    if !file_count.is_u64() || usize::try_from(file_count.as_u64().unwrap_or(0)).is_err() {
        result.error = "payload metadata asset count is invalid".to_string();
        return result;
    }
    result.metadata.package_name = document["package"].as_str().unwrap_or("").to_string();
    result.metadata.version_name = document["version_name"].as_str().unwrap_or("").to_string();
    result.metadata.version_code = document["version_code"].as_u64().unwrap_or(0);
    result.metadata.build_id = document["elf_build_id"].as_str().unwrap_or("").to_string();
    result.metadata.library_sha256 = document["sha256"]["libroblox"]
        .as_str()
        .unwrap_or("")
        .to_string();
    result.metadata.base_apk_sha256 = document["sha256"]["base_apk"]
        .as_str()
        .unwrap_or("")
        .to_string();
    result.metadata.split_apk_sha256 = document["sha256"][GUEST_SPLIT_APK_HASH_KEY]
        .as_str()
        .unwrap_or("")
        .to_string();
    result.metadata.asset_file_count = file_count.as_u64().unwrap_or(0) as usize;
    result.metadata.asset_tree_sha256 = document["assets"]["sha256_tree"]
        .as_str()
        .unwrap_or("")
        .to_string();
    if document["sha256"].get("librobloxwebrtc").is_some() {
        let webrtc = &document["sha256"]["librobloxwebrtc"];
        let Some(webrtc_hash) = webrtc.as_str() else {
            identity_invalid(&mut result);
            return result;
        };
        if !is_lower_hex(webrtc_hash, 64) {
            identity_invalid(&mut result);
            return result;
        }
        if !is_regular_file(&directory.join("librobloxwebrtc.so")) {
            result.error = "payload is missing regular file: librobloxwebrtc.so".to_string();
            return result;
        }
        result.metadata.webrtc_library_sha256 = webrtc_hash.to_string();
    }
    if result.metadata.package_name != "com.roblox.client"
        || result.metadata.version_name.is_empty()
        || result.metadata.version_code == 0
        || !is_lower_hex(&result.metadata.build_id, 40)
        || !is_lower_hex(&result.metadata.library_sha256, 64)
        || !is_lower_hex(&result.metadata.base_apk_sha256, 64)
        || !is_lower_hex(&result.metadata.split_apk_sha256, 64)
        || !is_lower_hex(&result.metadata.asset_tree_sha256, 64)
    {
        identity_invalid(&mut result);
        return result;
    }
    result.payload_id = format!(
        "{}-{}",
        result.metadata.version_code, result.metadata.build_id
    );
    result
}

/// Nightcap's VerifyPreparedPayload: inspects the layout and metadata, then
/// rehashes every archived file and the complete asset tree and compares the
/// digests against the metadata.
pub fn verify_prepared_payload(directory: &Path) -> PayloadIntegrityResult {
    let mut result = inspect_prepared_payload(directory);
    if !result.is_ok() {
        return result;
    }
    let mut files = vec![
        (
            "libroblox.so".to_string(),
            result.metadata.library_sha256.clone(),
        ),
        (
            "sober_apk/base.apk".to_string(),
            result.metadata.base_apk_sha256.clone(),
        ),
        (split_apk_path(), result.metadata.split_apk_sha256.clone()),
    ];
    if !result.metadata.webrtc_library_sha256.is_empty() {
        files.push((
            "librobloxwebrtc.so".to_string(),
            result.metadata.webrtc_library_sha256.clone(),
        ));
    }
    for (relative, expected) in files {
        match hash_regular_file(&directory.join(&relative)) {
            Ok(actual) => {
                if actual != expected {
                    result.error = format!("payload hash mismatch: {relative}");
                    return result;
                }
            }
            Err(error) => {
                result.error = error;
                return result;
            }
        }
    }
    match hash_asset_tree(&directory.join("assets")) {
        Ok((count, tree)) => {
            if count != result.metadata.asset_file_count
                || tree != result.metadata.asset_tree_sha256
            {
                result.error = "payload asset tree does not match metadata".to_string();
            }
        }
        Err(error) => result.error = error,
    }
    result
}

fn split_apk_path() -> String {
    format!("sober_apk/{GUEST_SPLIT_APK_FILE}")
}


/// Builds a verifiable prepared-payload tree for tests (port of the
/// fixture in Nightcap's native_update_test.cc).
#[cfg(test)]
pub(crate) fn make_test_payload(root: &Path) {
    fn write(path: &Path, contents: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    write(&root.join("libroblox.so"), b"library");
    write(&root.join("sober_apk/base.apk"), b"base");
    write(&root.join(format!("sober_apk/{GUEST_SPLIT_APK_FILE}")), b"split");
    write(&root.join("assets/content/fixture"), b"asset");
    let (count, tree) = hash_asset_tree(&root.join("assets")).unwrap();
    let metadata = serde_json::json!({
        "schema_version": 1,
        "package": "com.roblox.client",
        "version_name": "2.749.0",
        "version_code": 749,
        "elf_build_id": "c".repeat(40),
        "sha256": {
            "libroblox": hash_regular_file(&root.join("libroblox.so")).unwrap(),
            "base_apk": hash_regular_file(&root.join("sober_apk/base.apk")).unwrap(),
            (GUEST_SPLIT_APK_HASH_KEY): hash_regular_file(&root.join(format!("sober_apk/{GUEST_SPLIT_APK_FILE}"))).unwrap(),
        },
        "assets": { "file_count": count, "sha256_tree": tree },
    });
    write(
        &root.join("roblox_payload.json"),
        metadata.to_string().as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(name: &str) -> TempTree {
            let path = std::env::temp_dir().join(format!(
                "tophat-integrity-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempTree(path)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, contents: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Port of the prepared-payload fixture in Nightcap's
    /// native_update_test.cc.
    fn write_fixture(root: &Path) {
        make_test_payload(root);
    }

    #[test]
    fn file_hash_reference_vector() {
        let temp = TempTree::new("hash-vector");
        let path = temp.0.join("abc.txt");
        write(&path, b"abc");
        assert_eq!(
            hash_regular_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn inspect_and_verify_valid_payload() {
        let temp = TempTree::new("valid");
        write_fixture(&temp.0);
        let inspected = inspect_prepared_payload(&temp.0);
        assert!(inspected.is_ok(), "{}", inspected.error);
        assert_eq!(inspected.payload_id, format!("749-{}", "c".repeat(40)));
        assert_eq!(inspected.metadata.asset_file_count, 1);
        assert!(inspected.metadata.webrtc_library_sha256.is_empty());
        let verified = verify_prepared_payload(&temp.0);
        assert!(verified.is_ok(), "{}", verified.error);
    }

    #[test]
    fn tampered_library_fails_verification() {
        let temp = TempTree::new("tampered-lib");
        write_fixture(&temp.0);
        write(&temp.0.join("libroblox.so"), b"tampered");
        assert!(inspect_prepared_payload(&temp.0).is_ok());
        let verified = verify_prepared_payload(&temp.0);
        assert_eq!(verified.error, "payload hash mismatch: libroblox.so");
    }

    #[test]
    fn tampered_asset_fails_verification() {
        let temp = TempTree::new("tampered-asset");
        write_fixture(&temp.0);
        write(&temp.0.join("assets/content/fixture"), b"tampered");
        let verified = verify_prepared_payload(&temp.0);
        assert_eq!(verified.error, "payload asset tree does not match metadata");
    }

    #[test]
    fn invalid_metadata_schema_is_rejected() {
        let temp = TempTree::new("schema");
        write_fixture(&temp.0);
        let path = temp.0.join("roblox_payload.json");
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["schema_version"] = serde_json::json!(2);
        write(&path, document.to_string().as_bytes());
        assert_eq!(
            inspect_prepared_payload(&temp.0).error,
            "payload metadata schema is invalid"
        );
        document["schema_version"] = serde_json::json!(1);
        document["package"] = serde_json::json!("com.example.other");
        write(&path, document.to_string().as_bytes());
        assert_eq!(
            inspect_prepared_payload(&temp.0).error,
            "payload metadata identity or hashes are invalid"
        );
    }

    #[test]
    fn webrtc_library_is_optional_but_checked() {
        let temp = TempTree::new("webrtc");
        write_fixture(&temp.0);
        write(&temp.0.join("librobloxwebrtc.so"), b"webrtc");
        let path = temp.0.join("roblox_payload.json");
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["sha256"]["librobloxwebrtc"] = serde_json::json!(hash_regular_file(
            &temp.0.join("librobloxwebrtc.so")
        )
        .unwrap());
        write(&path, document.to_string().as_bytes());
        let inspected = inspect_prepared_payload(&temp.0);
        assert!(inspected.is_ok(), "{}", inspected.error);
        assert!(!inspected.metadata.webrtc_library_sha256.is_empty());
        assert!(verify_prepared_payload(&temp.0).is_ok());
        std::fs::remove_file(temp.0.join("librobloxwebrtc.so")).unwrap();
        assert_eq!(
            inspect_prepared_payload(&temp.0).error,
            "payload is missing regular file: librobloxwebrtc.so"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_rejected() {
        use std::os::unix::fs::symlink;

        let temp = TempTree::new("symlink");
        write_fixture(&temp.0);
        symlink(
            temp.0.join("assets/content/fixture"),
            temp.0.join("assets/content/link"),
        )
        .unwrap();
        assert_eq!(
            hash_asset_tree(&temp.0.join("assets")).unwrap_err(),
            "asset tree contains a symbolic link"
        );
        std::fs::remove_file(temp.0.join("assets/content/link")).unwrap();

        let target = TempTree::new("symlink-target");
        write_fixture(&target.0);
        let link = temp.0.join("payload-link");
        symlink(&target.0, &link).unwrap();
        assert_eq!(
            inspect_prepared_payload(&link).error,
            "payload root is not a real directory"
        );
    }
}
