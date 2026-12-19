// SPDX-License-Identifier: Apache-2.0

//! APKPure metadata parsing and download provider.
//!
//! Port of Nightcap's src/update/apkpure_provider.cc. The metadata endpoint
//! returns a binary protobuf-flavoured blob; the parsing functions here are
//! pure and operate on raw bytes, exactly like the C++ originals.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::http::Http;

const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_EXACT_CANDIDATES: usize = 4;
const API_URL: &str =
    "https://api.pureapk.com/m/v3/cms/app_version?hl=en-US&package_name=com.roblox.client";
const METADATA_HOSTS: [&str; 1] = ["api.pureapk.com"];
const DOWNLOAD_HOSTS: [&str; 3] = ["pureapk.com", "apkpure.com", "winudf.com"];

/// Android ABI name of the host, as used in APK lib/ directories and the
/// metadata request headers (Nightcap's compat::kGuestAbi).
#[cfg(target_arch = "aarch64")]
pub const GUEST_ABI: &str = "arm64-v8a";
#[cfg(target_arch = "x86_64")]
pub const GUEST_ABI: &str = "x86_64";

/// ABI list requested when the host ABI metadata came back without candidates.
const FALLBACK_ABIS: &str = "arm64-v8a,armeabi-v7a,armeabi,x86,x86_64";

fn version_character(character: u8) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, b'.' | b'+' | b'_' | b'-')
}

fn url_character(character: u8) -> bool {
    character.is_ascii_alphanumeric() || b"-@:%._+~#=?&/()".contains(&character)
}

/// Nightcap's HostMatches: exact match or a dot-delimited subdomain match, so
/// "evilpureapk.com" and "pureapk.com.evil.example" are both rejected.
fn host_matches(host: &str, allowed: &str) -> bool {
    host == allowed
        || (host.len() > allowed.len()
            && host.as_bytes()[host.len() - allowed.len() - 1] == b'.'
            && host.ends_with(allowed))
}

/// Nightcap's IsTrustedHttpsUrl: credential-free HTTPS on the default port,
/// with the host equal to or a subdomain of an allowed entry.
pub fn is_trusted_https_url(url: &str, allowed_hosts: &[&str]) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|_| "URL is malformed".to_string())?;
    // The url crate strips the default port, so any port() here is non-443.
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("URL must be credential-free HTTPS on port 443".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "URL is malformed".to_string())?
        .trim_end_matches('.');
    if allowed_hosts
        .iter()
        .any(|allowed| host_matches(host, allowed))
    {
        return Ok(());
    }
    Err("URL host is not trusted".to_string())
}

struct VersionMarker {
    begin: usize,
    colon: usize,
    value: String,
}

/// Scans the metadata for "version:" markers. A marker starts at a digit not
/// preceded by a version character and must contain a dot.
fn version_markers(metadata: &[u8]) -> Vec<VersionMarker> {
    let mut markers = Vec::new();
    let mut index = 0;
    while index < metadata.len() {
        if !metadata[index].is_ascii_digit()
            || (index > 0 && version_character(metadata[index - 1]))
        {
            index += 1;
            continue;
        }
        let mut end = index;
        let mut dot = false;
        while end < metadata.len() && version_character(metadata[end]) {
            dot |= metadata[end] == b'.';
            end += 1;
        }
        if dot && end < metadata.len() && metadata[end] == b':' {
            markers.push(VersionMarker {
                begin: index,
                colon: end,
                value: String::from_utf8_lossy(&metadata[index..end]).into_owned(),
            });
            index = end + 1;
        } else {
            index += 1;
        }
    }
    markers
}

/// Extracts APKKJ/XAPKJ artifact URLs from one metadata record, keeping only
/// trusted HTTPS download hosts. The bool reports an XAPK (split) artifact.
fn downloads_in_record(record: &[u8]) -> Vec<(String, bool)> {
    let mut downloads = Vec::new();
    let mut index = 0;
    while index < record.len() {
        let mut xapk = false;
        let url_begin = if record[index..].starts_with(b"XAPKJ") && index + 7 < record.len() {
            xapk = true;
            Some(index + 7)
        } else if record[index..].starts_with(b"APKJ") && index + 6 < record.len() {
            Some(index + 6)
        } else {
            None
        };
        let Some(begin) = url_begin else {
            index += 1;
            continue;
        };
        if !record[begin..].starts_with(b"https://") {
            index += 1;
            continue;
        }
        let mut end = begin;
        while end < record.len() && url_character(record[end]) {
            end += 1;
        }
        // url_character is ASCII-only, so the slice is valid UTF-8.
        let url = std::str::from_utf8(&record[begin..end]).unwrap_or("");
        if is_trusted_https_url(url, &DOWNLOAD_HOSTS).is_ok() {
            downloads.push((url.to_string(), xapk));
        }
        index = end + 1;
    }
    downloads
}

/// Recovers the numeric version code stored next to a version marker in the
/// protobuf-flavoured metadata (Nightcap's VersionCode).
fn version_code(metadata: &[u8], marker: &VersionMarker) -> u64 {
    let begin = marker.begin.saturating_sub(128);
    let mut position = marker.begin;
    while position > begin {
        position -= 1;
        if metadata[position] != 0x2a || position + 3 >= marker.begin {
            continue;
        }
        let length = metadata[position + 1] as usize;
        let code_begin = position + 2;
        let name_tag = code_begin + length;
        if length == 0
            || length > 20
            || name_tag + 2 != marker.begin
            || metadata[name_tag] != 0x32
            || metadata[name_tag + 1] as usize != marker.value.len()
        {
            continue;
        }
        let digits = &metadata[code_begin..name_tag];
        if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut code: u64 = 0;
        let mut overflow = false;
        for &digit in digits {
            match code
                .checked_mul(10)
                .and_then(|c| c.checked_add((digit - b'0') as u64))
            {
                Some(next) => code = next,
                None => {
                    overflow = true;
                    break;
                }
            }
        }
        if !overflow {
            return code;
        }
    }
    0
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct ProviderVersion {
    pub version_name: String,
    pub version_code: u64,
    pub error: String,
}

impl ProviderVersion {
    pub fn is_valid(&self) -> bool {
        self.error.is_empty() && !self.version_name.is_empty() && self.version_code > 0
    }
}

#[derive(Default, Debug)]
pub struct ProviderDownloadResult {
    pub archives: Vec<PathBuf>,
    /// Provider that produced the archives, so a stored payload can be traced
    /// back to where it came from.
    pub source: String,
    pub error: String,
}

impl ProviderDownloadResult {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty() && !self.archives.is_empty()
    }
}

/// Nightcap's ParseApkPureLatestMetadata: picks the highest version code that
/// still has at least one trusted download URL in its record.
pub fn parse_apkpure_latest_metadata(metadata: &[u8]) -> ProviderVersion {
    let mut result = ProviderVersion::default();
    let markers = version_markers(metadata);
    for (index, marker) in markers.iter().enumerate() {
        let code = version_code(metadata, marker);
        let end = markers
            .get(index + 1)
            .map(|next| next.begin)
            .unwrap_or(metadata.len());
        if code > result.version_code
            && !downloads_in_record(&metadata[marker.colon + 1..end]).is_empty()
        {
            result.version_name = marker.value.clone();
            result.version_code = code;
        }
    }
    if !result.is_valid() {
        result.error = "APKPure metadata contains no downloadable version identity".to_string();
    }
    result
}

/// Nightcap's ParseApkPureExactDownloadUrls: the first trusted download URL of
/// every record matching the requested version name (and code, when nonzero).
pub fn parse_apkpure_exact_download_urls(
    metadata: &[u8],
    version: &str,
    version_code: u64,
) -> Result<Vec<String>, String> {
    let mut result: Vec<String> = Vec::new();
    let markers = version_markers(metadata);
    for (index, marker) in markers.iter().enumerate() {
        if marker.value != version
            || (version_code != 0 && self::version_code(metadata, marker) != version_code)
        {
            continue;
        }
        let record_end = markers
            .get(index + 1)
            .map(|next| next.begin)
            .unwrap_or(metadata.len());
        let downloads = downloads_in_record(&metadata[marker.colon + 1..record_end]);
        if !downloads.is_empty() && !result.contains(&downloads[0].0) {
            result.push(downloads[0].0.clone());
        }
    }
    if result.is_empty() {
        Err("APKPure does not offer the requested exact version".to_string())
    } else if result.len() > MAX_EXACT_CANDIDATES {
        Err("APKPure returned too many candidates".to_string())
    } else {
        Ok(result)
    }
}

fn fetch_metadata(architecture: &str) -> Result<Vec<u8>, String> {
    if is_trusted_https_url(API_URL, &METADATA_HOSTS).is_err() {
        return Err("metadata URL is not trusted".to_string());
    }
    let headers = [
        ("x-cv", "3172501"),
        ("x-sv", "29"),
        ("x-gp", "1"),
        ("x-abis", architecture),
    ];
    Http::shared().get_bytes(API_URL, &headers, MAX_METADATA_BYTES)
}

fn zip_magic(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    magic[0] == b'P'
        && magic[1] == b'K'
        && matches!(magic[2], 3 | 5 | 7)
        && matches!(magic[3], 4 | 6 | 8)
}

/// Sets the result to this candidate and runs the archive validator. Returns
/// true when the candidate is usable.
fn accept_candidate(
    result: &mut ProviderDownloadResult,
    destination: &Path,
    validate: Option<&dyn Fn(&ProviderDownloadResult) -> String>,
) -> bool {
    result.archives = vec![destination.to_path_buf()];
    result.error.clear();
    if let Some(validate) = validate {
        result.error = validate(result);
    }
    result.is_ok()
}

/// Resolves an exact version to download URLs against the live metadata:
/// the host ABI first, then the full ABI list as a fallback.
pub fn resolve_exact_download_urls(
    version_name: &str,
    version_code: u64,
) -> Result<Vec<String>, String> {
    let metadata = fetch_metadata(GUEST_ABI)?;
    match parse_apkpure_exact_download_urls(&metadata, version_name, version_code) {
        Ok(urls) => Ok(urls),
        Err(_) => {
            let metadata = fetch_metadata(FALLBACK_ABIS)?;
            parse_apkpure_exact_download_urls(&metadata, version_name, version_code)
        }
    }
}

pub struct ApkPureProvider;

impl ApkPureProvider {
    pub fn name() -> &'static str {
        "apk-pure"
    }

    pub fn check_latest() -> ProviderVersion {
        match fetch_metadata(GUEST_ABI) {
            Ok(metadata) => parse_apkpure_latest_metadata(&metadata),
            Err(error) => ProviderVersion {
                error,
                ..ProviderVersion::default()
            },
        }
    }

    /// Nightcap's DownloadVerified: resolves the exact version to download
    /// URLs, tries each candidate (repairing cached archives first) and runs
    /// the validator — typically APK signature verification — on every archive.
    pub fn download_verified(
        version: &ProviderVersion,
        output_directory: &Path,
        validate: Option<&dyn Fn(&ProviderDownloadResult) -> String>,
    ) -> ProviderDownloadResult {
        let mut result = ProviderDownloadResult {
            source: Self::name().to_string(),
            ..ProviderDownloadResult::default()
        };
        if !version.is_valid()
            || version.version_name.len() > 128
            || !version.version_name.bytes().all(version_character)
        {
            result.error = "invalid APKPure version".to_string();
            return result;
        }
        let symlink = output_directory
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if std::fs::create_dir_all(output_directory).is_err() || symlink {
            result.error = "cannot create APKPure download directory".to_string();
            return result;
        }
        let urls = match resolve_exact_download_urls(&version.version_name, version.version_code) {
            Ok(urls) => urls,
            Err(error) => {
                result.error = error;
                return result;
            }
        };
        // A rejected archive explains the failure better than a later
        // transfer error, so the last validator rejection is kept.
        let mut rejection = String::new();
        for (index, url) in urls.iter().enumerate() {
            let xapk = url.contains(".xapk");
            let destination = output_directory.join(format!(
                "candidate-{}{}",
                index + 1,
                if xapk { ".xapk" } else { ".apk" }
            ));
            if zip_magic(&destination) {
                if accept_candidate(&mut result, &destination, validate) {
                    return result;
                }
                rejection = result.error.clone();
                result.archives.clear();
                let _ = std::fs::remove_file(&destination);
            }
            if let Err(error) = Http::shared().download_capped(url, &destination, MAX_ARCHIVE_BYTES)
            {
                let _ = std::fs::remove_file(&destination);
                result.error = error;
                continue;
            }
            if !zip_magic(&destination) {
                let _ = std::fs::remove_file(&destination);
                result.error = "APKPure response is not a ZIP archive".to_string();
                continue;
            }
            if accept_candidate(&mut result, &destination, validate) {
                return result;
            }
            rejection = result.error.clone();
            result.archives.clear();
            let _ = std::fs::remove_file(&destination);
        }
        if !rejection.is_empty() {
            result.error = rejection;
        }
        if result.error.is_empty() {
            result.error = "APKPure returned no usable APK".to_string();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of the MetadataRecord helper in Nightcap's native_update_test.cc.
    fn metadata_record(
        version_name: &str,
        version_code: u64,
        artifact: &str,
        url: &str,
    ) -> Vec<u8> {
        let code = version_code.to_string();
        let mut record = b"protobuf-prefix\0".to_vec();
        record.push(0x2a);
        record.push(code.len() as u8);
        record.extend_from_slice(code.as_bytes());
        record.push(0x32);
        record.push(version_name.len() as u8);
        record.extend_from_slice(version_name.as_bytes());
        record.extend_from_slice(b":metadata");
        record.push(0);
        record.extend_from_slice(artifact.as_bytes());
        record.extend_from_slice(b"\0\0");
        record.extend_from_slice(url.as_bytes());
        record.push(0);
        record
    }

    #[test]
    fn parses_exact_version_identity_and_trusted_url() {
        let metadata = metadata_record(
            "2.727.1199",
            2628,
            "XAPKJ",
            "https://download.pureapk.com/b/XAPK/roblox",
        );
        let latest = parse_apkpure_latest_metadata(&metadata);
        assert!(latest.is_valid(), "{}", latest.error);
        assert_eq!(latest.version_name, "2.727.1199");
        assert_eq!(latest.version_code, 2628);
        let urls = parse_apkpure_exact_download_urls(&metadata, "2.727.1199", 0).unwrap();
        assert_eq!(urls, vec!["https://download.pureapk.com/b/XAPK/roblox"]);
    }

    #[test]
    fn selects_newest_downloadable_version_regardless_of_order() {
        let mut metadata = metadata_record(
            "2.727.1199",
            2628,
            "XAPKJ",
            "https://download.pureapk.com/old.xapk",
        );
        metadata.extend_from_slice(&metadata_record(
            "2.736.1408",
            2998,
            "APKJ",
            "https://download.pureapk.com/new.apk",
        ));
        metadata.extend_from_slice(&metadata_record(
            "2.734.917",
            2908,
            "APKJ",
            "https://download.pureapk.com/middle.apk",
        ));
        metadata.extend_from_slice(&metadata_record(
            "2.999.9999",
            9999,
            "APKJ",
            "https://untrusted.example/bad.apk",
        ));
        let latest = parse_apkpure_latest_metadata(&metadata);
        assert!(latest.is_valid(), "{}", latest.error);
        assert_eq!(latest.version_code, 2998);
        assert_eq!(latest.version_name, "2.736.1408");
    }

    #[test]
    fn exact_download_distinguishes_version_codes() {
        let mut metadata = metadata_record(
            "2.736.1408",
            2997,
            "APKJ",
            "https://download.pureapk.com/wrong.apk",
        );
        metadata.extend_from_slice(&metadata_record(
            "2.736.1408",
            2998,
            "APKJ",
            "https://download.pureapk.com/right.apk",
        ));
        let urls = parse_apkpure_exact_download_urls(&metadata, "2.736.1408", 2998).unwrap();
        assert_eq!(urls, vec!["https://download.pureapk.com/right.apk"]);
    }

    #[test]
    fn metadata_without_downloads_is_an_error() {
        let metadata = metadata_record(
            "2.736.1408",
            2998,
            "APKJ",
            "https://untrusted.example/bad.apk",
        );
        let latest = parse_apkpure_latest_metadata(&metadata);
        assert!(!latest.is_valid());
        assert!(latest.error.contains("no downloadable version identity"));
        assert!(parse_apkpure_exact_download_urls(&metadata, "2.736.1408", 0).is_err());
    }

    #[test]
    fn trusted_url_policy() {
        assert!(is_trusted_https_url("https://pureapk.com/a.apk", &DOWNLOAD_HOSTS).is_ok());
        assert!(
            is_trusted_https_url("https://download.pureapk.com/a.apk", &DOWNLOAD_HOSTS).is_ok()
        );
        assert!(is_trusted_https_url("https://apkpure.com/a.apk", &DOWNLOAD_HOSTS).is_ok());
        assert!(is_trusted_https_url("http://pureapk.com/a.apk", &DOWNLOAD_HOSTS).is_err());
        assert!(is_trusted_https_url("https://pureapk.com:8443/a.apk", &DOWNLOAD_HOSTS).is_err());
        assert!(is_trusted_https_url("https://user@pureapk.com/a.apk", &DOWNLOAD_HOSTS).is_err());
        assert!(is_trusted_https_url("https://evilpureapk.com/a.apk", &DOWNLOAD_HOSTS).is_err());
        assert!(
            is_trusted_https_url("https://pureapk.com.evil.example/a.apk", &DOWNLOAD_HOSTS)
                .is_err()
        );
        assert!(is_trusted_https_url("not a url", &DOWNLOAD_HOSTS).is_err());
    }

    #[test]
    fn zip_magic_recognizes_zip_variants() {
        let path =
            std::env::temp_dir().join(format!("tophat-zip-magic-{}.bin", std::process::id()));
        assert!(!zip_magic(&path));
        for (bytes, expected) in [
            (&b"PK\x03\x04rest"[..], true),
            (&b"PK\x05\x06rest"[..], true),
            (&b"PK\x07\x08rest"[..], true),
            (&b"PK\x03\x09rest"[..], false),
            (&b"NOPE"[..], false),
            (&b"PK"[..], false),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(zip_magic(&path), expected, "bytes: {bytes:?}");
        }
        let _ = std::fs::remove_file(&path);
    }
}
