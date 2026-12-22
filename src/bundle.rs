// SPDX-License-Identifier: Apache-2.0

//! Payload preparation from APK archives.
//!
//! Port of Nightcap's src/update/apk_bundle.cc: collects APK candidates from
//! provider output, matches them against the requested Roblox version,
//! verifies the base/split APK signatures against the Roblox trust manifest,
//! extracts libraries and assets into a prepared payload tree, validates the
//! libroblox.so ELF identity and exports, and writes roblox_payload.json.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::androidmanifest::{self, AndroidManifestIdentity};
use crate::apksig;
use crate::approval;
use crate::catalog::SupportedPayloadProfile;
use crate::elfid::{self, ElfFile};
use crate::integrity::{
    self, GUEST_APK_SPLIT_NAME, GUEST_SPLIT_APK_FILE, GUEST_SPLIT_APK_HASH_KEY,
};
use crate::provider::GUEST_ABI;
use crate::ziparchive;

const MAX_APK_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_ASSET_BYTES: usize = 2 * 1024 * 1024 * 1024;
const MAX_CANDIDATES: usize = 64;
const MAX_LIST_ENTRIES: usize = 100_000;

const REQUIRED_EXPORTS: [&str; 7] = [
    "JNI_OnLoad",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeGameGlobalInit",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeUpdateAdapterInit",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeStartLuaAppDM",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2StartAppWithParams",
    "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams",
];

#[derive(Default, Debug, Clone)]
pub struct ExpectedPayloadIdentity {
    pub version_name: String,
    pub version_code: u64,
    /// Exact Build ID for repository-reviewed versions; absent for a
    /// latest-version probation candidate.
    pub exact_build_id: Option<String>,
}

#[derive(Default, Debug)]
pub struct PreparedPayload {
    pub directory: PathBuf,
    pub payload_id: String,
    pub version_name: String,
    pub version_code: u64,
    pub build_id: String,
    pub error: String,
}

impl PreparedPayload {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

fn guest_lib_entry_name() -> String {
    format!("lib/{GUEST_ABI}/libroblox.so")
}

fn read_regular(path: &Path, maximum: u64) -> Result<Vec<u8>, String> {
    let file = integrity::open_nofollow(path)
        .map_err(|_| format!("cannot open regular file: {}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|_| format!("file exceeds its size limit: {}", path.display()))?;
    if !metadata.is_file() || metadata.len() > maximum {
        return Err(format!("file exceeds its size limit: {}", path.display()));
    }
    let mut contents = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut contents)
        .map_err(|_| format!("cannot read regular file: {}", path.display()))?;
    Ok(contents)
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "cannot create payload metadata".to_string())?;
    let result = (|| -> Result<(), String> {
        file.write_all(contents)
            .map_err(|_| "cannot write payload metadata".to_string())?;
        if file.sync_all().is_err() {
            return Err("cannot persist payload metadata".to_string());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn copy_regular(source: &Path, destination: &Path) -> Result<(), String> {
    let status = std::fs::symlink_metadata(source)
        .map_err(|_| "APK candidate is not a regular file".to_string())?;
    if !status.is_file() {
        return Err("APK candidate is not a regular file".to_string());
    }
    let size = status.len();
    if size == 0 || size > MAX_APK_BYTES {
        return Err("APK candidate exceeds its size limit".to_string());
    }
    // Hard links avoid several hundred MiB of transient copies when the
    // workspace is on the same filesystem; fall back to a plain copy.
    if std::fs::hard_link(source, destination).is_ok() {
        return Ok(());
    }
    std::fs::copy(source, destination)
        .map(|_| ())
        .map_err(|_| "cannot snapshot APK candidate".to_string())
}

fn collect_candidates(archives: &[PathBuf], directory: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(directory)
        .map_err(|_| "cannot create APK candidate directory".to_string())?;
    let mut candidates = Vec::new();
    let mut candidate_number = 0usize;
    for archive in archives {
        let list = ziparchive::list_zip_entries(archive, MAX_LIST_ENTRIES)?;
        if list.iter().any(|entry| entry.name == "AndroidManifest.xml") {
            candidate_number += 1;
            if candidate_number > MAX_CANDIDATES {
                return Err("provider produced too many APK candidates".to_string());
            }
            let destination = directory.join(format!("candidate-{candidate_number}.apk"));
            copy_regular(archive, &destination)?;
            candidates.push(destination);
            continue;
        }
        for entry in &list {
            if entry.directory || !entry.name.ends_with(".apk") {
                continue;
            }
            candidate_number += 1;
            if candidate_number > MAX_CANDIDATES || entry.uncompressed_size > MAX_APK_BYTES {
                return Err("provider bundle has excessive APK candidates".to_string());
            }
            let destination = directory.join(format!("candidate-{candidate_number}.apk"));
            ziparchive::extract_zip_entry(
                archive,
                &entry.name,
                &destination,
                MAX_APK_BYTES as usize,
            )?;
            candidates.push(destination);
        }
    }
    if candidates.is_empty() {
        return Err("provider output contains no APK candidates".to_string());
    }
    Ok(candidates)
}

struct ApkCandidate {
    path: PathBuf,
    identity: AndroidManifestIdentity,
    has_guest_library: bool,
    has_assets: bool,
}

fn inspect_candidates(
    paths: &[PathBuf],
    expected: &ExpectedPayloadIdentity,
) -> Result<Vec<ApkCandidate>, String> {
    let mut candidates = Vec::new();
    for path in paths {
        let Ok(list) = ziparchive::list_zip_entries(path, MAX_LIST_ENTRIES) else {
            continue;
        };
        let Ok(manifest) =
            ziparchive::read_zip_entry(path, "AndroidManifest.xml", MAX_MANIFEST_BYTES)
        else {
            continue;
        };
        let identity = androidmanifest::parse_android_manifest(&manifest);
        if !identity.is_ok()
            || identity.package_name != "com.roblox.client"
            || identity.version_code != expected.version_code
            || (identity.version_name != expected.version_name
                && !(identity.version_name.is_empty() && !identity.split_name.is_empty()))
        {
            continue;
        }
        candidates.push(ApkCandidate {
            path: path.clone(),
            has_guest_library: list
                .iter()
                .any(|entry| entry.name == guest_lib_entry_name()),
            has_assets: list
                .iter()
                .any(|entry| entry.name.len() > 7 && entry.name.starts_with("assets/")),
            identity,
        });
    }
    if candidates.is_empty() {
        return Err("no APK matches the requested Roblox version".to_string());
    }
    Ok(candidates)
}

/// Nightcap's TrustedCertificates: strict loading of a signing trust
/// manifest from disk.
fn trusted_certificates_from(path: &Path) -> Result<Vec<String>, String> {
    let contents = read_regular(path, 1024 * 1024)?;
    let document: Value = serde_json::from_slice(&contents)
        .map_err(|_| "Roblox signing trust manifest is invalid".to_string())?;
    let schema_version = &document["schema_version"];
    if !document.is_object()
        || (!schema_version.is_i64() && !schema_version.is_u64())
        || schema_version.as_i64() != Some(1)
        || document["package"].as_str() != Some("com.roblox.client")
        || !document["trusted_sha256"].is_array()
    {
        return Err("Roblox signing trust manifest is invalid".to_string());
    }
    let mut trusted = Vec::new();
    for value in document["trusted_sha256"].as_array().unwrap() {
        let Some(digest) = value.as_str() else {
            return Err("Roblox signing trust manifest contains a non-string digest".to_string());
        };
        let digest = digest.to_lowercase();
        if !integrity::is_lower_hex(&digest, 64) {
            return Err("Roblox signing trust manifest contains an invalid digest".to_string());
        }
        if !trusted.contains(&digest) {
            trusted.push(digest);
        }
    }
    if trusted.is_empty() {
        return Err("Roblox signing trust manifest is empty".to_string());
    }
    Ok(trusted)
}

fn common_trusted_certificates(
    base: &Path,
    split: &Path,
    trusted: &[String],
) -> Result<Vec<String>, String> {
    let base_signature =
        apksig::verify_apk(base).map_err(|error| format!("base APK signature: {error}"))?;
    let split_signature = if base == split {
        base_signature.clone()
    } else {
        apksig::verify_apk(split).map_err(|error| format!("{GUEST_ABI} APK signature: {error}"))?
    };
    let accepted: Vec<String> = base_signature
        .iter()
        .filter(|certificate| {
            trusted.contains(certificate) && split_signature.contains(certificate)
        })
        .cloned()
        .collect();
    if accepted.is_empty() {
        return Err("APK pair has no common trusted Roblox signing certificate".to_string());
    }
    Ok(accepted)
}

/// Nightcap's ValidateElf: guest architecture, Android identity note,
/// required JNI exports and a 20-byte Build ID.
fn validate_elf(path: &Path) -> Result<String, String> {
    let elf = match ElfFile::open(path) {
        Ok(elf) => elf,
        Err(_) => {
            return Err(if path.exists() {
                "extracted libroblox.so is not ELF".to_string()
            } else {
                "cannot open extracted libroblox.so".to_string()
            });
        }
    };
    if !elf.is_64() || elf.machine != elfid::GUEST_ELF_MACHINE {
        return Err(format!("libroblox.so is not a {GUEST_ABI} ELF"));
    }
    if !elf.has_section(".note.android.ident") {
        return Err("libroblox.so has no Android identity note".to_string());
    }
    let exports = elf.dynamic_exports();
    for required in REQUIRED_EXPORTS {
        if !exports.iter().any(|export| export == required) {
            return Err(format!(
                "libroblox.so is missing required export: {required}"
            ));
        }
    }
    match elf.build_id() {
        Some(build_id) if build_id.len() == 40 => Ok(build_id),
        Some(_) => Err("libroblox.so Build ID is not 20 bytes".to_string()),
        None => Err("libroblox.so has no GNU build ID".to_string()),
    }
}

/// Nightcap's PreparePayloadFromArchives. `signing_trust_manifest` of None
/// uses the certificates embedded in the binary.
pub fn prepare_payload_from_archives(
    archives: &[PathBuf],
    expected: &ExpectedPayloadIdentity,
    signing_trust_manifest: Option<&Path>,
    workspace: &Path,
    source: &str,
) -> PreparedPayload {
    let mut result = PreparedPayload::default();
    if archives.is_empty() {
        result.error = "provider returned no archives".to_string();
        return result;
    }
    let workspace_empty = std::fs::create_dir_all(workspace).is_ok()
        && std::fs::read_dir(workspace)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
    if !workspace_empty {
        result.error = "payload preparation workspace must be empty".to_string();
        return result;
    }
    let candidate_paths = match collect_candidates(archives, &workspace.join("candidates")) {
        Ok(paths) => paths,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let candidates = match inspect_candidates(&candidate_paths, expected) {
        Ok(candidates) => candidates,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let base = candidates
        .iter()
        .find(|candidate| candidate.identity.split_name.is_empty() && candidate.has_assets);
    let split = candidates.iter().find(|candidate| {
        candidate.has_guest_library
            && (candidate.identity.split_name == GUEST_APK_SPLIT_NAME
                || candidate.identity.split_name.is_empty())
    });
    let (Some(base), Some(split)) = (base, split) else {
        result.error = format!("no matching Roblox base and {GUEST_ABI} APK pair was found");
        return result;
    };
    let trusted = match signing_trust_manifest {
        Some(path) => trusted_certificates_from(path),
        None => apksig::trusted_certificates(),
    };
    let trusted = match trusted {
        Ok(trusted) => trusted,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let accepted = match common_trusted_certificates(&base.path, &split.path, &trusted) {
        Ok(accepted) => accepted,
        Err(error) => {
            result.error = error;
            return result;
        }
    };

    let prepared = workspace.join("prepared");
    if std::fs::create_dir_all(prepared.join("sober_apk")).is_err()
        || copy_regular(&base.path, &prepared.join("sober_apk/base.apk")).is_err()
        || copy_regular(
            &split.path,
            &prepared.join("sober_apk").join(GUEST_SPLIT_APK_FILE),
        )
        .is_err()
    {
        result.error = "cannot create prepared payload".to_string();
        return result;
    }
    if let Err(error) = ziparchive::extract_zip_entry(
        &split.path,
        &guest_lib_entry_name(),
        &prepared.join("libroblox.so"),
        MAX_APK_BYTES as usize,
    ) {
        result.error = error;
        return result;
    }
    // Roblox 2.749 and later dlopen voice chat from next to libroblox.so.
    let webrtc_entry = format!("lib/{GUEST_ABI}/librobloxwebrtc.so");
    let split_entries = match ziparchive::list_zip_entries(&split.path, MAX_LIST_ENTRIES) {
        Ok(entries) => entries,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let has_webrtc = split_entries.iter().any(|entry| entry.name == webrtc_entry);
    if has_webrtc {
        if let Err(error) = ziparchive::extract_zip_entry(
            &split.path,
            &webrtc_entry,
            &prepared.join("librobloxwebrtc.so"),
            MAX_APK_BYTES as usize,
        ) {
            result.error = error;
            return result;
        }
    }
    let asset_count = match ziparchive::extract_zip_prefix(
        &base.path,
        "assets/",
        &prepared.join("assets"),
        MAX_ASSET_BYTES,
    ) {
        Ok(count) => count,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    if asset_count == 0 {
        result.error = "base APK contains no assets".to_string();
        return result;
    }
    let build_id = match validate_elf(&prepared.join("libroblox.so")) {
        Ok(build_id) => build_id,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    if let Some(exact) = &expected.exact_build_id {
        if build_id != *exact {
            result.error = "downloaded Roblox Build ID is not exact-supported".to_string();
            return result;
        }
    }
    let (asset_count_verified, asset_tree_hash) =
        match integrity::hash_asset_tree(&prepared.join("assets")) {
            Ok(result) => result,
            Err(error) => {
                result.error = error;
                return result;
            }
        };
    macro_rules! hash_file {
        ($path:expr) => {
            match integrity::hash_regular_file(&$path) {
                Ok(hash) => hash,
                Err(error) => {
                    result.error = error;
                    return result;
                }
            }
        };
    }
    let library_hash = hash_file!(prepared.join("libroblox.so"));
    let base_hash = hash_file!(prepared.join("sober_apk/base.apk"));
    let split_hash = hash_file!(prepared.join("sober_apk").join(GUEST_SPLIT_APK_FILE));
    let webrtc_hash = if has_webrtc {
        hash_file!(prepared.join("librobloxwebrtc.so"))
    } else {
        String::new()
    };
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut metadata = serde_json::json!({
        "schema_version": 1,
        "package": "com.roblox.client",
        "version_name": expected.version_name,
        "version_code": expected.version_code,
        "abi": GUEST_ABI,
        "elf_build_id": build_id,
        "sha256": {
            "libroblox": library_hash,
            "base_apk": base_hash,
            (GUEST_SPLIT_APK_HASH_KEY): split_hash,
        },
        "signing_certificates_sha256": accepted,
        "assets": {
            "file_count": asset_count_verified,
            "sha256_tree": asset_tree_hash,
        },
        "source": source,
        "imported_at": approval::utc_timestamp(epoch),
        "compatibility_status": if expected.exact_build_id.is_some() {
            "exact-supported"
        } else {
            "verified-candidate"
        },
        "apk_layout": if base.path == split.path { "monolithic" } else { "split" },
    });
    if has_webrtc {
        metadata["sha256"]["librobloxwebrtc"] = Value::from(webrtc_hash);
    }
    if let Err(error) = write_private_file(
        &prepared.join("roblox_payload.json"),
        format!("{}\n", serde_json::to_string_pretty(&metadata).unwrap()).as_bytes(),
    ) {
        result.error = error;
        return result;
    }
    // The hashes above were computed from these exact bytes; the shape,
    // schema and identity guard still runs here. PayloadStore::Stage
    // re-hashes everything when the tree reaches the immutable store.
    let verified = integrity::inspect_prepared_payload(&prepared);
    let expected_payload_id = format!("{}-{build_id}", expected.version_code);
    if !verified.is_ok() || verified.payload_id != expected_payload_id {
        result.error = if verified.is_ok() {
            "prepared payload identity changed".to_string()
        } else {
            verified.error
        };
        return result;
    }
    result.directory = prepared;
    result.payload_id = expected_payload_id;
    result.version_name = expected.version_name.clone();
    result.version_code = expected.version_code;
    result.build_id = build_id;
    result
}

/// Nightcap's ExactPayloadIdentity.
pub fn exact_payload_identity(profile: &SupportedPayloadProfile) -> ExpectedPayloadIdentity {
    ExpectedPayloadIdentity {
        version_name: profile.version_name.clone(),
        version_code: profile.version_code,
        exact_build_id: Some(profile.elf_build_id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let path =
                std::env::temp_dir().join(format!("tophat-bundle-{name}-{}", std::process::id()));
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

    #[test]
    fn trust_manifest_loading() {
        let temp = TempDir::new("trust");
        let digest = "A".repeat(64);
        let path = temp.0.join("trust.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "schema_version": 1,
                "package": "com.roblox.client",
                "trusted_sha256": [digest],
            })
            .to_string(),
        )
        .unwrap();
        let trusted = trusted_certificates_from(&path).unwrap();
        assert_eq!(trusted, vec!["a".repeat(64)]);

        std::fs::write(
            &path,
            serde_json::json!({ "schema_version": 2 }).to_string(),
        )
        .unwrap();
        assert_eq!(
            trusted_certificates_from(&path).unwrap_err(),
            "Roblox signing trust manifest is invalid"
        );
        std::fs::write(
            &path,
            serde_json::json!({
                "schema_version": 1,
                "package": "com.roblox.client",
                "trusted_sha256": [5],
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            trusted_certificates_from(&path).unwrap_err(),
            "Roblox signing trust manifest contains a non-string digest"
        );
        std::fs::write(
            &path,
            serde_json::json!({
                "schema_version": 1,
                "package": "com.roblox.client",
                "trusted_sha256": [],
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            trusted_certificates_from(&path).unwrap_err(),
            "Roblox signing trust manifest is empty"
        );
    }

    /// Minimal ELF64 LE shared object with a build ID note, an Android
    /// identity note section and a dynamic symbol table.
    fn synthetic_library(exports: &[&str], machine: u16) -> Vec<u8> {
        struct Section {
            name: &'static str,
            section_type: u32,
            data: Vec<u8>,
            link: u32,
            entry_size: u64,
        }
        let build_id = [0xabu8; 20];
        let mut note = Vec::new();
        note.extend_from_slice(&4u32.to_le_bytes());
        note.extend_from_slice(&(build_id.len() as u32).to_le_bytes());
        note.extend_from_slice(&3u32.to_le_bytes());
        note.extend_from_slice(b"GNU\0");
        note.extend_from_slice(&build_id);

        let mut dynstr = vec![0u8];
        let mut dynsym = vec![0u8; 24]; // null symbol
        for export in exports {
            let name_offset = dynstr.len() as u32;
            dynstr.extend_from_slice(export.as_bytes());
            dynstr.push(0);
            let mut symbol = vec![0u8; 24];
            symbol[0..4].copy_from_slice(&name_offset.to_le_bytes());
            symbol[6..8].copy_from_slice(&1u16.to_le_bytes()); // defined section
            dynsym.extend_from_slice(&symbol);
        }

        let sections = vec![
            Section {
                name: "",
                section_type: 0,
                data: Vec::new(),
                link: 0,
                entry_size: 0,
            },
            Section {
                name: ".note",
                section_type: 7,
                data: note,
                link: 0,
                entry_size: 0,
            },
            Section {
                name: ".note.android.ident",
                section_type: 7,
                data: vec![0u8; 16],
                link: 0,
                entry_size: 0,
            },
            Section {
                name: ".dynsym",
                section_type: 11,
                data: dynsym,
                link: 4,
                entry_size: 24,
            },
            Section {
                name: ".dynstr",
                section_type: 3,
                data: dynstr,
                link: 0,
                entry_size: 0,
            },
            Section {
                name: ".shstrtab",
                section_type: 3,
                data: Vec::new(),
                link: 0,
                entry_size: 0,
            },
        ];
        // section-name string table
        let mut shstrtab = vec![0u8];
        let mut name_offsets = Vec::new();
        for section in &sections {
            name_offsets.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(section.name.as_bytes());
            shstrtab.push(0);
        }

        let mut bytes = vec![0u8; 64];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2; // ELFCLASS64
        bytes[5] = 1; // little endian
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        let mut offsets = Vec::new();
        for section in &sections {
            offsets.push(bytes.len() as u64);
            bytes.extend_from_slice(&section.data);
        }
        let shstrtab_offset = bytes.len() as u64;
        bytes.extend_from_slice(&shstrtab);
        let section_offset = bytes.len();
        bytes.resize(section_offset + sections.len() * 64, 0);
        for (index, section) in sections.iter().enumerate() {
            let header = section_offset + index * 64;
            bytes[header..header + 4].copy_from_slice(&name_offsets[index].to_le_bytes());
            bytes[header + 4..header + 8].copy_from_slice(&section.section_type.to_le_bytes());
            bytes[header + 24..header + 32].copy_from_slice(&offsets[index].to_le_bytes());
            bytes[header + 32..header + 40]
                .copy_from_slice(&(section.data.len() as u64).to_le_bytes());
            bytes[header + 40..header + 44].copy_from_slice(&section.link.to_le_bytes());
            bytes[header + 56..header + 64].copy_from_slice(&section.entry_size.to_le_bytes());
        }
        // shstrtab section header data
        let shstrtab_index = sections.len() - 1;
        let header = section_offset + shstrtab_index * 64;
        bytes[header + 24..header + 32].copy_from_slice(&shstrtab_offset.to_le_bytes());
        bytes[header + 32..header + 40].copy_from_slice(&(shstrtab.len() as u64).to_le_bytes());
        bytes[0x28..0x30].copy_from_slice(&(section_offset as u64).to_le_bytes());
        bytes[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        bytes[0x3c..0x3e].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        bytes[0x3e..0x40].copy_from_slice(&(shstrtab_index as u16).to_le_bytes());
        bytes
    }

    #[test]
    fn validate_elf_accepts_valid_library() {
        let temp = TempDir::new("elf-valid");
        let path = temp.0.join("libroblox.so");
        std::fs::write(
            &path,
            synthetic_library(&REQUIRED_EXPORTS, elfid::GUEST_ELF_MACHINE),
        )
        .unwrap();
        let build_id = validate_elf(&path).unwrap();
        assert_eq!(build_id, "ab".repeat(20));
    }

    #[test]
    fn validate_elf_rejects_bad_library() {
        let temp = TempDir::new("elf-invalid");
        let path = temp.0.join("libroblox.so");
        // missing one required export
        std::fs::write(
            &path,
            synthetic_library(&REQUIRED_EXPORTS[1..], elfid::GUEST_ELF_MACHINE),
        )
        .unwrap();
        assert!(validate_elf(&path)
            .unwrap_err()
            .contains("missing required export: JNI_OnLoad"));
        // wrong machine
        std::fs::write(&path, synthetic_library(&REQUIRED_EXPORTS, 40)).unwrap(); // EM_ARM
        assert!(validate_elf(&path).unwrap_err().contains("is not a"));
        // not an ELF at all
        std::fs::write(&path, b"not an elf").unwrap();
        assert_eq!(
            validate_elf(&path).unwrap_err(),
            "extracted libroblox.so is not ELF"
        );
    }
}
