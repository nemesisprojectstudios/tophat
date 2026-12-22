// SPDX-License-Identifier: Apache-2.0

//! Candidate approval receipts for verified payloads.
//!
//! Port of Nightcap's src/update/candidate_approval.cc: binds a payload, a
//! derived host-ABI profile, a compatibility manifest and two canary run
//! attestations into an immutable approval generation, and validates
//! activation manifests against that evidence.
//!
//! The readiness canary itself (spawning the runtime) is intentionally not
//! ported yet; it becomes meaningful once the Android runtime exists.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::elfid;
use crate::integrity::{self, PayloadIntegrityResult};

const MAX_APPROVAL_BYTES: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// Platform glue (ownership/mode policy is unix; Windows keeps type/size checks)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn ownership_and_permissions_valid(metadata: &std::fs::Metadata, require_immutable: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() }
        && metadata.mode() & 0o022 == 0
        && (!require_immutable || metadata.mode() & 0o200 == 0)
}

#[cfg(not(unix))]
fn ownership_and_permissions_valid(metadata: &std::fs::Metadata, require_immutable: bool) -> bool {
    !require_immutable || metadata.permissions().readonly()
}

#[cfg(unix)]
fn set_mode(file: &std::fs::File, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(file: &std::fs::File, mode: u32) -> std::io::Result<()> {
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(mode == 0o444);
    file.set_permissions(permissions)
}

// ---------------------------------------------------------------------------
// Approval artifacts
// ---------------------------------------------------------------------------

fn read_regular(path: &Path, require_immutable: bool) -> Result<Vec<u8>, String> {
    let file = integrity::open_nofollow(path)
        .map_err(|_| format!("cannot open approval artifact: {}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|_| "approval artifact ownership or permissions are invalid".to_string())?;
    if !metadata.is_file()
        || metadata.len() > MAX_APPROVAL_BYTES
        || !ownership_and_permissions_valid(&metadata, require_immutable)
    {
        return Err("approval artifact ownership or permissions are invalid".to_string());
    }
    let mut contents = Vec::new();
    file.take(MAX_APPROVAL_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| "cannot read approval artifact".to_string())?;
    Ok(contents)
}

fn parse_json(contents: &[u8]) -> Result<Value, String> {
    match serde_json::from_slice::<Value>(contents) {
        Ok(document) if document.is_object() => Ok(document),
        _ => Err("approval artifact is not a JSON object".to_string()),
    }
}

fn write_exclusive(path: &Path, contents: &[u8], mode: u32) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|_| "cannot create approval artifact directory".to_string())?;
    }
    if path.exists() {
        return match read_regular(path, mode == 0o444) {
            Ok(existing) if existing == contents => Ok(()),
            _ => Err("immutable approval generation collision".to_string()),
        };
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temporary = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".approval-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600);
    }
    let result = (|| -> Result<(), String> {
        let mut file = options
            .open(&temporary)
            .map_err(|_| "cannot create approval artifact".to_string())?;
        file.write_all(contents)
            .map_err(|_| "cannot write approval artifact".to_string())?;
        set_mode(&file, mode)
            .and_then(|()| file.sync_all())
            .map_err(|_| "cannot make approval artifact immutable".to_string())?;
        drop(file);
        std::fs::rename(&temporary, path)
            .map_err(|_| "cannot publish approval artifact".to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn copy_immutable(source: &Path, destination: &Path) -> Result<(), String> {
    let contents = read_regular(source, false)?;
    write_exclusive(destination, &contents, 0o444)
}

/// Formats seconds since the epoch as ISO-8601 UTC (Nightcap's UtcTimestamp),
/// without pulling in a date library.
pub(crate) fn utc_timestamp(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let seconds = epoch.rem_euclid(86_400);
    let (hour, minute, second) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

// ---------------------------------------------------------------------------
// JSON comparison helpers (fail closed on missing or mistyped fields)
// ---------------------------------------------------------------------------

fn int_eq(document: &Value, key: &str, expected: u64) -> bool {
    document.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_i64().and_then(|i| u64::try_from(i).ok()))
    }) == Some(expected)
}

fn str_eq(document: &Value, key: &str, expected: &str) -> bool {
    document.get(key).and_then(Value::as_str) == Some(expected)
}

fn bool_eq(document: &Value, key: &str, expected: bool) -> bool {
    document.get(key).and_then(Value::as_bool) == Some(expected)
}

fn extract_generation(
    relative: &str,
    directory: &str,
    payload_id: &str,
    suffix: &str,
) -> Option<String> {
    let prefix = format!("{directory}/{payload_id}-");
    if relative.len() != prefix.len() + 40 + suffix.len()
        || !relative.starts_with(&prefix)
        || !relative.ends_with(suffix)
    {
        return None;
    }
    let generation = &relative[prefix.len()..prefix.len() + 40];
    if integrity::is_lower_hex(generation, 40) {
        Some(generation.to_string())
    } else {
        None
    }
}

fn validate_relative_approval_path(
    root: &Path,
    path: &str,
    directory: &str,
    payload_id: &str,
    generation: &str,
    resolved: &mut PathBuf,
) -> Result<(), String> {
    let expected = Path::new(directory).join(format!("{payload_id}-{generation}.json"));
    let candidate = Path::new(path);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::RootDir | Component::Prefix(_)))
        || candidate != expected
    {
        return Err("approval reference is outside its generated directory".to_string());
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|_| "approval store root cannot be resolved safely".to_string())?;
    let canonical = std::fs::canonicalize(root.join(candidate))
        .map_err(|_| "approval reference cannot be resolved safely".to_string())?;
    if canonical.parent() != Some(canonical_root.join(directory).as_path())
        || canonical.file_name() != expected.file_name()
    {
        return Err("approval reference cannot be resolved safely".to_string());
    }
    *resolved = canonical;
    Ok(())
}

fn validate_profile_binding(
    profile: &Value,
    compatibility: &Value,
    payload: &PayloadIntegrityResult,
) -> Result<(), String> {
    let bound = int_eq(profile, "schema_version", 1)
        && str_eq(profile, "payload_id", &payload.payload_id)
        && str_eq(
            profile,
            "payload_path",
            &format!("payloads/{}", payload.payload_id),
        )
        && str_eq(profile, "elf_build_id", &payload.metadata.build_id)
        && str_eq(profile, "payload_sha256", &payload.metadata.library_sha256)
        && profile
            .get("profile")
            .map(Value::is_object)
            .unwrap_or(false)
        && str_eq(
            &profile["profile"],
            "elf_build_id",
            &payload.metadata.build_id,
        )
        && profile
            .get("reference")
            .map(Value::is_object)
            .unwrap_or(false)
        && compatibility.is_object()
        && int_eq(compatibility, "schema_version", 1)
        && compatibility
            .get("profiles")
            .and_then(Value::as_array)
            .map(|profiles| profiles.len() == 1)
            .unwrap_or(false);
    if !bound {
        return Err("derived approval profile is not bound to exact payload bytes".to_string());
    }
    let entry = &compatibility["profiles"][0];
    let exact = entry.is_object()
        && str_eq(entry, "version_name", &payload.metadata.version_name)
        && int_eq(entry, "version_code", payload.metadata.version_code)
        && str_eq(entry, "elf_build_id", &payload.metadata.build_id)
        && str_eq(entry, "status", "experimental")
        && bool_eq(entry, "default_allowed", true)
        && bool_eq(entry, "allow_legacy_binary_patches", false)
        && bool_eq(entry, "allow_host_abi_bridges", false)
        && bool_eq(entry, "allow_host_constructor_replay", false);
    if !exact {
        return Err("candidate compatibility manifest is not exact probation metadata".to_string());
    }
    Ok(())
}

/// Nightcap's PayloadRuntimeFingerprint: a SHA-256 over the payload identity
/// and the hashes of its exact bytes.
pub fn payload_runtime_fingerprint(
    payload_directory: &Path,
    payload: &PayloadIntegrityResult,
) -> Result<String, String> {
    if !payload.is_ok() || payload.payload_id.is_empty() {
        return Err("cannot fingerprint an invalid payload".to_string());
    }
    let metadata = integrity::hash_regular_file(&payload_directory.join("roblox_payload.json"))?;
    let evidence = format!(
        "payload_id={}\nmetadata={}\nlibroblox={}\nbase_apk={}\n{}_split={}\nassets={}\n",
        payload.payload_id,
        metadata,
        payload.metadata.library_sha256,
        payload.metadata.base_apk_sha256,
        crate::provider::GUEST_ABI,
        payload.metadata.split_apk_sha256,
        payload.metadata.asset_tree_sha256
    );
    Ok(integrity::hash_text(&evidence))
}

#[derive(Default)]
pub struct CandidateApprovalOptions {
    pub store_root: PathBuf,
    pub payload_directory: PathBuf,
    pub profile: PathBuf,
    pub compatibility_manifest: PathBuf,
    pub runtime_binary: PathBuf,
    /// Empty path = a run that did not pass; both must differ when set.
    pub canary_logs: [PathBuf; 2],
}

#[derive(Default, Debug)]
pub struct CandidateApprovalResult {
    pub generation: String,
    pub profile: PathBuf,
    pub compatibility_manifest: PathBuf,
    pub receipt: PathBuf,
    pub error: String,
}

impl CandidateApprovalResult {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty() && !self.generation.is_empty()
    }
}

/// Nightcap's CreateCandidateApproval.
pub fn create_candidate_approval(
    options: &CandidateApprovalOptions,
    verified_payload: &PayloadIntegrityResult,
) -> CandidateApprovalResult {
    let mut result = CandidateApprovalResult::default();
    let payload = verified_payload;
    if !payload.is_ok()
        || payload.payload_id.is_empty()
        || options
            .payload_directory
            .file_name()
            .and_then(|n| n.to_str())
            != Some(payload.payload_id.as_str())
    {
        result.error = "candidate approval requires a preverified exact payload".to_string();
        return result;
    }
    // An empty log is a run that did not pass. The build is approved either
    // way: an older one cannot play either.
    if !options.canary_logs[0].as_os_str().is_empty()
        && options.canary_logs[0] == options.canary_logs[1]
    {
        result.error = "candidate approval requires two distinct canary logs".to_string();
        return result;
    }
    let profile_bytes = match read_regular(&options.profile, false) {
        Ok(bytes) => bytes,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let compatibility_bytes = match read_regular(&options.compatibility_manifest, false) {
        Ok(bytes) => bytes,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let profile_json = match parse_json(&profile_bytes) {
        Ok(document) => document,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let compatibility_json = match parse_json(&compatibility_bytes) {
        Ok(document) => document,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    if let Err(error) = validate_profile_binding(&profile_json, &compatibility_json, payload) {
        result.error = error;
        return result;
    }
    let profile_sha256 = integrity::hash_bytes(&profile_bytes);
    let compatibility_sha256 = integrity::hash_bytes(&compatibility_bytes);
    let runtime_sha256 = match integrity::hash_regular_file(&options.runtime_binary) {
        Ok(hash) => hash,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let runtime_build_id = match elfid::read_elf_build_id(&options.runtime_binary) {
        Ok(build_id) if integrity::is_lower_hex(&build_id, 40) => build_id,
        Ok(_) => {
            result.error = "runtime ELF build ID is not 40 lowercase hex characters".to_string();
            return result;
        }
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let fingerprint = match payload_runtime_fingerprint(&options.payload_directory, payload) {
        Ok(fingerprint) => fingerprint,
        Err(error) => {
            result.error = error;
            return result;
        }
    };
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut attestations: [Vec<u8>; 2] = Default::default();
    let mut attestation_hashes: [String; 2] = Default::default();
    let mut successful_runs = 0;
    for (index, log) in options.canary_logs.iter().enumerate() {
        let passed = !log.as_os_str().is_empty();
        let log_sha256 = if passed {
            match integrity::hash_regular_file(log) {
                Ok(hash) => hash,
                Err(error) => {
                    result.error = error;
                    return result;
                }
            }
        } else {
            String::new()
        };
        if passed {
            successful_runs += 1;
        }
        let run = index + 1;
        let run_id = format!(
            "{}-{run}-{epoch}-{}",
            payload.payload_id,
            std::process::id()
        );
        let attestation = serde_json::json!({
            "schema_version": 1,
            "status": if passed { "passed" } else { "not-passed" },
            "canary_tier": "C",
            "run": run,
            "run_id": run_id,
            "payload_id": payload.payload_id,
            "payload_fingerprint": fingerprint,
            "profile_sha256": profile_sha256,
            "compatibility_manifest_sha256": compatibility_sha256,
            "runtime_sha256": runtime_sha256,
            "runtime_build_id": runtime_build_id,
            "readiness_log_sha256": log_sha256,
        });
        let bytes =
            format!("{}\n", serde_json::to_string_pretty(&attestation).unwrap()).into_bytes();
        attestation_hashes[index] = integrity::hash_bytes(&bytes);
        attestations[index] = bytes;
    }
    let generation_evidence = format!(
        "runtime_build_id={runtime_build_id}\npayload={fingerprint}\nprofile={profile_sha256}\ncompatibility={compatibility_sha256}\ncanary_1={}\ncanary_2={}\n",
        attestation_hashes[0], attestation_hashes[1]
    );
    result.generation = integrity::hash_text_truncated(&generation_evidence, 40);
    let stem = format!("{}-{}", payload.payload_id, result.generation);
    result.profile = options
        .store_root
        .join("host_abi_profiles")
        .join(format!("{stem}.json"));
    result.compatibility_manifest = options
        .store_root
        .join("compatibility_profiles")
        .join(format!("{stem}.json"));
    result.receipt = options
        .store_root
        .join("approvals")
        .join(format!("{stem}.json"));
    let attestation_paths = [
        options
            .store_root
            .join("approvals")
            .join(format!("{stem}.canary-1.json")),
        options
            .store_root
            .join("approvals")
            .join(format!("{stem}.canary-2.json")),
    ];
    if let Err(error) = copy_immutable(&options.profile, &result.profile)
        .and_then(|()| {
            copy_immutable(
                &options.compatibility_manifest,
                &result.compatibility_manifest,
            )
        })
        .and_then(|()| write_exclusive(&attestation_paths[0], &attestations[0], 0o444))
        .and_then(|()| write_exclusive(&attestation_paths[1], &attestations[1], 0o444))
    {
        result.error = error;
        return result;
    }
    let canonical_library =
        match std::fs::canonicalize(options.payload_directory.join("libroblox.so")) {
            Ok(path) => path,
            Err(_) => {
                result.error = "cannot canonicalize approved payload library".to_string();
                return result;
            }
        };
    let receipt = serde_json::json!({
        "schema_version": 1,
        "status": "approved",
        "payload_id": payload.payload_id,
        "generation": result.generation,
        "payload_path": canonical_library.to_string_lossy(),
        "elf_build_id": payload.metadata.build_id,
        "payload_sha256": payload.metadata.library_sha256,
        "payload_fingerprint": fingerprint,
        "profile_sha256": profile_sha256,
        "compatibility_manifest_sha256": compatibility_sha256,
        "canary_runtime_sha256": runtime_sha256,
        "runtime_sha256": runtime_sha256,
        "runtime_build_id": runtime_build_id,
        "canary_tier": "C",
        "successful_runs": successful_runs,
        "canary_attestation_sha256": [attestation_hashes[0], attestation_hashes[1]],
        "approved_at": utc_timestamp(epoch),
    });
    if let Err(error) = write_exclusive(
        &result.receipt,
        format!("{}\n", serde_json::to_string_pretty(&receipt).unwrap()).as_bytes(),
        0o444,
    ) {
        result.error = error;
    }
    result
}

/// Nightcap's ValidateCandidateApproval: checks an activation manifest's
/// references and re-verifies every piece of approval evidence.
pub fn validate_candidate_approval(
    store_root: &Path,
    activation_json: &[u8],
    payload: &PayloadIntegrityResult,
) -> Result<CandidateApprovalResult, String> {
    let activation = parse_json(activation_json)?;
    let approval_ref = activation
        .get("approval_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let profile_ref = activation
        .get("host_abi_profile_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let compatibility_ref = activation
        .get("compatibility_manifest_path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let generation = extract_generation(approval_ref, "approvals", &payload.payload_id, ".json");
    let invalid_references =
        || "approved payload manifest has invalid approval references".to_string();
    let Some(generation) = generation else {
        return Err(invalid_references());
    };
    if profile_ref != format!("host_abi_profiles/{}-{generation}.json", payload.payload_id)
        || compatibility_ref
            != format!(
                "compatibility_profiles/{}-{generation}.json",
                payload.payload_id
            )
    {
        return Err(invalid_references());
    }
    let mut result = CandidateApprovalResult {
        generation: generation.clone(),
        ..CandidateApprovalResult::default()
    };
    validate_relative_approval_path(
        store_root,
        approval_ref,
        "approvals",
        &payload.payload_id,
        &generation,
        &mut result.receipt,
    )?;
    validate_relative_approval_path(
        store_root,
        profile_ref,
        "host_abi_profiles",
        &payload.payload_id,
        &generation,
        &mut result.profile,
    )?;
    validate_relative_approval_path(
        store_root,
        compatibility_ref,
        "compatibility_profiles",
        &payload.payload_id,
        &generation,
        &mut result.compatibility_manifest,
    )?;
    let receipt_bytes = read_regular(&result.receipt, true)?;
    let profile_bytes = read_regular(&result.profile, true)?;
    let compatibility_bytes = read_regular(&result.compatibility_manifest, true)?;
    let receipt = parse_json(&receipt_bytes)?;
    let profile = parse_json(&profile_bytes)?;
    let compatibility = parse_json(&compatibility_bytes)?;
    validate_profile_binding(&profile, &compatibility, payload)?;
    let fingerprint = payload_runtime_fingerprint(
        &store_root.join("payloads").join(&payload.payload_id),
        payload,
    )?;
    let profile_sha256 = integrity::hash_bytes(&profile_bytes);
    let compatibility_sha256 = integrity::hash_bytes(&compatibility_bytes);
    let canary_runtime_sha256 = receipt
        .get("canary_runtime_sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let runtime_sha256 = receipt
        .get("runtime_sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let runtime_build_id = receipt
        .get("runtime_build_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let canonical_library = std::fs::canonicalize(
        store_root
            .join("payloads")
            .join(&payload.payload_id)
            .join("libroblox.so"),
    )
    .map_err(|_| "cannot canonicalize approved payload library".to_string())?;
    let attestation_list = receipt
        .get("canary_attestation_sha256")
        .and_then(Value::as_array);
    let receipt_valid = int_eq(&receipt, "schema_version", 1)
        && str_eq(&receipt, "status", "approved")
        && str_eq(&receipt, "payload_id", &payload.payload_id)
        && str_eq(&receipt, "generation", &generation)
        && receipt.get("payload_path").and_then(Value::as_str)
            == Some(canonical_library.to_string_lossy().as_ref())
        && str_eq(&receipt, "elf_build_id", &payload.metadata.build_id)
        && str_eq(&receipt, "payload_sha256", &payload.metadata.library_sha256)
        && str_eq(&receipt, "payload_fingerprint", &fingerprint)
        && str_eq(&receipt, "profile_sha256", &profile_sha256)
        && str_eq(
            &receipt,
            "compatibility_manifest_sha256",
            &compatibility_sha256,
        )
        && integrity::is_lower_hex(&canary_runtime_sha256, 64)
        && runtime_sha256 == canary_runtime_sha256
        && integrity::is_lower_hex(&runtime_build_id, 40)
        && str_eq(&receipt, "canary_tier", "C")
        && receipt
            .get("successful_runs")
            .map(|value| value.is_i64() || value.is_u64())
            .unwrap_or(false)
        && attestation_list
            .map(|list| list.len() == 2)
            .unwrap_or(false);
    if !receipt_valid {
        return Err("approval receipt does not authorize exact payload evidence".to_string());
    }
    let attestation_list = attestation_list.unwrap();
    let mut attestation_hashes: [String; 2] = Default::default();
    let mut run_ids: [String; 2] = Default::default();
    let mut passed_runs = 0;
    for index in 0..2 {
        let attestation_path = store_root.join("approvals").join(format!(
            "{}-{generation}.canary-{}.json",
            payload.payload_id,
            index + 1
        ));
        let bytes = read_regular(&attestation_path, true)?;
        let attestation = parse_json(&bytes)?;
        attestation_hashes[index] = integrity::hash_bytes(&bytes);
        run_ids[index] = attestation
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = attestation
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("");
        let log_sha256 = attestation
            .get("readiness_log_sha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        let passed = status == "passed";
        if passed {
            passed_runs += 1;
        }
        let attestation_valid = int_eq(&attestation, "schema_version", 1)
            && (if passed {
                integrity::is_lower_hex(log_sha256, 64)
            } else {
                status == "not-passed" && log_sha256.is_empty()
            })
            && str_eq(&attestation, "canary_tier", "C")
            && int_eq(&attestation, "run", (index + 1) as u64)
            && str_eq(&attestation, "payload_id", &payload.payload_id)
            && str_eq(&attestation, "payload_fingerprint", &fingerprint)
            && str_eq(&attestation, "profile_sha256", &profile_sha256)
            && str_eq(
                &attestation,
                "compatibility_manifest_sha256",
                &compatibility_sha256,
            )
            && str_eq(&attestation, "runtime_sha256", &canary_runtime_sha256)
            && str_eq(&attestation, "runtime_build_id", &runtime_build_id)
            && attestation_list[index].as_str() == Some(attestation_hashes[index].as_str());
        if !attestation_valid {
            return Err("canary attestation does not match approval evidence".to_string());
        }
    }
    if receipt.get("successful_runs").and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|u| i64::try_from(u).ok()))
    }) != Some(passed_runs)
    {
        return Err("approval receipt does not match its canary runs".to_string());
    }
    if run_ids[0].is_empty() || run_ids[0] == run_ids[1] {
        return Err("approval canaries do not have distinct run identities".to_string());
    }
    let generation_evidence = format!(
        "runtime_build_id={runtime_build_id}\npayload={fingerprint}\nprofile={profile_sha256}\ncompatibility={compatibility_sha256}\ncanary_1={}\ncanary_2={}\n",
        attestation_hashes[0], attestation_hashes[1]
    );
    let computed_generation = integrity::hash_text_truncated(&generation_evidence, 40);
    if computed_generation != generation {
        return Err("approval evidence generation does not match".to_string());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(name: &str) -> TempTree {
            let path =
                std::env::temp_dir().join(format!("tophat-approval-{name}-{}", std::process::id()));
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

    #[cfg_attr(not(unix), allow(clippy::permissions_set_readonly_false))]
    fn write(path: &Path, contents: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        #[cfg(not(unix))]
        if let Ok(metadata) = std::fs::symlink_metadata(path) {
            // Tamper fixtures must be writable after approval creation.
            let mut permissions = metadata.permissions();
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
        std::fs::write(path, contents).unwrap();
    }

    const BUILD_ID: &str = "cccccccccccccccccccccccccccccccccccccccc";

    /// Builds store_root/payloads/<payload_id> with a verifiable payload and
    /// returns the verified integrity result.
    fn fixture_payload(store_root: &Path) -> PayloadIntegrityResult {
        let payload_id = format!("749-{BUILD_ID}");
        let root = store_root.join("payloads").join(&payload_id);
        write(&root.join("libroblox.so"), b"library");
        write(&root.join("sober_apk/base.apk"), b"base");
        write(
            &root.join(format!("sober_apk/{}", integrity::GUEST_SPLIT_APK_FILE)),
            b"split",
        );
        write(&root.join("assets/content/fixture"), b"asset");
        let (count, tree) = integrity::hash_asset_tree(&root.join("assets")).unwrap();
        let metadata = serde_json::json!({
            "schema_version": 1,
            "package": "com.roblox.client",
            "version_name": "2.749.0",
            "version_code": 749,
            "elf_build_id": BUILD_ID,
            "sha256": {
                "libroblox": integrity::hash_regular_file(&root.join("libroblox.so")).unwrap(),
                "base_apk": integrity::hash_regular_file(&root.join("sober_apk/base.apk")).unwrap(),
                (integrity::GUEST_SPLIT_APK_HASH_KEY): integrity::hash_regular_file(&root.join(format!("sober_apk/{}", integrity::GUEST_SPLIT_APK_FILE))).unwrap(),
            },
            "assets": { "file_count": count, "sha256_tree": tree },
        });
        write(
            &root.join("roblox_payload.json"),
            metadata.to_string().as_bytes(),
        );
        let verified = integrity::verify_prepared_payload(&root);
        assert!(verified.is_ok(), "{}", verified.error);
        verified
    }

    fn write_profile_and_compatibility(
        dir: &Path,
        payload: &PayloadIntegrityResult,
    ) -> (PathBuf, PathBuf) {
        let profile = serde_json::json!({
            "schema_version": 1,
            "payload_id": payload.payload_id,
            "payload_path": format!("payloads/{}", payload.payload_id),
            "elf_build_id": payload.metadata.build_id,
            "payload_sha256": payload.metadata.library_sha256,
            "profile": { "elf_build_id": payload.metadata.build_id },
            "reference": {},
        });
        let compatibility = serde_json::json!({
            "schema_version": 1,
            "profiles": [{
                "version_name": payload.metadata.version_name,
                "version_code": payload.metadata.version_code,
                "elf_build_id": payload.metadata.build_id,
                "status": "experimental",
                "default_allowed": true,
                "allow_legacy_binary_patches": false,
                "allow_host_abi_bridges": false,
                "allow_host_constructor_replay": false,
            }],
        });
        let profile_path = dir.join("profile.json");
        let compatibility_path = dir.join("compatibility.json");
        write(&profile_path, profile.to_string().as_bytes());
        write(&compatibility_path, compatibility.to_string().as_bytes());
        (profile_path, compatibility_path)
    }

    struct Fixture {
        _temp: TempTree,
        store_root: PathBuf,
        payload: PayloadIntegrityResult,
        options: CandidateApprovalOptions,
    }

    fn fixture(name: &str, second_log: bool) -> Fixture {
        let temp = TempTree::new(name);
        let store_root = temp.0.clone();
        let payload = fixture_payload(&store_root);
        let (profile, compatibility) = write_profile_and_compatibility(&temp.0, &payload);
        let runtime = temp.0.join("runtime.so");
        write(&runtime, &elfid::synthetic_elf64_for_tests(&[0xabu8; 20]));
        let log1 = temp.0.join("canary-1.log");
        write(&log1, b"first canary run");
        let log2 = if second_log {
            let log2 = temp.0.join("canary-2.log");
            write(&log2, b"second canary run");
            log2
        } else {
            PathBuf::new()
        };
        let payload_directory = store_root.join("payloads").join(&payload.payload_id);
        let options = CandidateApprovalOptions {
            store_root: store_root.clone(),
            payload_directory,
            profile,
            compatibility_manifest: compatibility,
            runtime_binary: runtime,
            canary_logs: [log1, log2],
        };
        Fixture {
            _temp: temp,
            store_root,
            payload,
            options,
        }
    }

    fn activation_for(result: &CandidateApprovalResult, payload_id: &str) -> Vec<u8> {
        let stem = format!("{payload_id}-{}", result.generation);
        serde_json::json!({
            "approval_path": format!("approvals/{stem}.json"),
            "host_abi_profile_path": format!("host_abi_profiles/{stem}.json"),
            "compatibility_manifest_path": format!("compatibility_profiles/{stem}.json"),
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn utc_timestamp_formats_epoch() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_735_689_600), "2025-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_797_712_675), "2026-12-19T20:37:55Z");
    }

    #[test]
    fn create_and_validate_approval() {
        let fixture = fixture("roundtrip", true);
        let result = create_candidate_approval(&fixture.options, &fixture.payload);
        assert!(result.is_ok(), "{}", result.error);
        assert!(result.receipt.exists());
        assert!(result.profile.exists());
        assert!(result.compatibility_manifest.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&result.receipt)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o444);
        }
        let activation = activation_for(&result, &fixture.payload.payload_id);
        let validated =
            validate_candidate_approval(&fixture.store_root, &activation, &fixture.payload)
                .unwrap();
        assert_eq!(validated.generation, result.generation);
    }

    #[test]
    fn not_passed_run_is_approved_but_counted() {
        let fixture = fixture("not-passed", false);
        let result = create_candidate_approval(&fixture.options, &fixture.payload);
        assert!(result.is_ok(), "{}", result.error);
        let receipt: Value =
            serde_json::from_slice(&std::fs::read(&result.receipt).unwrap()).unwrap();
        assert_eq!(receipt["successful_runs"], 1);
        let activation = activation_for(&result, &fixture.payload.payload_id);
        assert!(
            validate_candidate_approval(&fixture.store_root, &activation, &fixture.payload).is_ok()
        );
    }

    #[test]
    fn identical_canary_logs_are_rejected() {
        let mut fixture = fixture("same-logs", true);
        fixture.options.canary_logs[1] = fixture.options.canary_logs[0].clone();
        let result = create_candidate_approval(&fixture.options, &fixture.payload);
        assert_eq!(
            result.error,
            "candidate approval requires two distinct canary logs"
        );
    }

    #[test]
    fn tampered_receipt_fails_validation() {
        let fixture = fixture("tampered", true);
        let result = create_candidate_approval(&fixture.options, &fixture.payload);
        assert!(result.is_ok(), "{}", result.error);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&result.receipt).unwrap().permissions();
            permissions.set_mode(0o644);
            std::fs::set_permissions(&result.receipt, permissions).unwrap();
        }
        write(&result.receipt, b"{\"status\":\"approved\"}");
        let activation = activation_for(&result, &fixture.payload.payload_id);
        assert!(
            validate_candidate_approval(&fixture.store_root, &activation, &fixture.payload)
                .is_err()
        );
    }

    #[test]
    fn escaping_approval_reference_is_rejected() {
        let fixture = fixture("escape", true);
        let result = create_candidate_approval(&fixture.options, &fixture.payload);
        assert!(result.is_ok(), "{}", result.error);
        let activation = serde_json::json!({
            "approval_path": "../escape.json",
            "host_abi_profile_path": format!(
                "host_abi_profiles/{}-{}.json",
                fixture.payload.payload_id, result.generation
            ),
            "compatibility_manifest_path": format!(
                "compatibility_profiles/{}-{}.json",
                fixture.payload.payload_id, result.generation
            ),
        })
        .to_string()
        .into_bytes();
        assert!(
            validate_candidate_approval(&fixture.store_root, &activation, &fixture.payload)
                .is_err()
        );
    }
}
