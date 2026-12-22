// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! Roblox deployment info: release channels and client versions (adapted
//! from Ruststrap's deployment.rs).
//!
//! The Android binary type's client-version endpoint is not publicly
//! readable (it answers 500 unauthenticated), so version and channel
//! resolution uses the WindowsPlayer binary type, whose deployment info is
//! public. The version string tracks the same release train; the per-binary
//! version guid does not identify the Android payload (Nightcap derives that
//! from the APK itself).

use serde::Deserialize;

use crate::http::Http;
use crate::logger;
use crate::paths::{DEFAULT_CHANNEL, ROBLOX_DOMAIN};

#[derive(Clone, Debug, Deserialize)]
pub struct ClientVersion {
    #[serde(rename = "version")]
    pub version: String,
    #[serde(rename = "clientVersionUpload")]
    pub version_guid: String,
}

#[derive(Debug)]
pub enum ChannelError {
    /// Channel exists but is private/internal or has no build for this binary type.
    Invalid(u16),
    /// Connectivity or server failure; retryable.
    Network(String),
}

impl std::fmt::Display for ChannelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChannelError::Invalid(code) => write!(f, "channel is not usable (HTTP {code})"),
            ChannelError::Network(e) => write!(f, "{e}"),
        }
    }
}

pub fn is_default_channel(channel: &str) -> bool {
    channel.eq_ignore_ascii_case(DEFAULT_CHANNEL) || channel.eq_ignore_ascii_case("live")
}

/// Deployment probes use a binary type whose deployment info is public: the
/// mobile endpoints reject unauthenticated requests.
pub const CHANNEL_PROBE_BINARY: &str = "WindowsPlayer";

fn clientsettings_url(domain: &str, binary_type: &str, channel: &str, cdn: bool) -> String {
    let service = if cdn {
        "clientsettingscdn"
    } else {
        "clientsettings"
    };
    let path = if is_default_channel(channel) {
        format!("v2/client-version/{binary_type}")
    } else {
        format!("v2/client-version/{binary_type}/channel/{channel}")
    };
    format!("https://{service}.{domain}/{path}")
}

/// Fetches deployment info for a channel. `Err(Invalid)` means the caller
/// should revert to the default channel; other errors are connectivity
/// failures. Tries the CDN endpoint first, then the origin.
pub fn get_client_version(
    http: &Http,
    domain: &str,
    channel: &str,
    binary_type: &str,
) -> Result<ClientVersion, ChannelError> {
    let is_default = is_default_channel(channel);
    logger::info(&format!(
        "Getting deploy info for channel {channel} ({binary_type})"
    ));

    for cdn in [true, false] {
        let url = clientsettings_url(domain, binary_type, channel, cdn);
        match http.get_json_checked::<ClientVersion>(&url) {
            Ok(info) => return Ok(info),
            Err((status, e)) => {
                if let Some(code) = status {
                    if !is_default && matches!(code, 401 | 403 | 404) {
                        return Err(ChannelError::Invalid(code));
                    }
                }
                if cdn {
                    logger::warn(&format!(
                        "Failed to contact clientsettingscdn ({e}), falling back to clientsettings"
                    ));
                } else {
                    return Err(ChannelError::Network(e));
                }
            }
        }
    }
    unreachable!()
}

/// Resolves the version for a channel with the public probe binary type and
/// the default Roblox domain.
pub fn resolve_version(http: &Http, channel: &str) -> Result<ClientVersion, ChannelError> {
    let domain = if ROBLOX_DOMAIN.is_empty() {
        "roblox.com"
    } else {
        ROBLOX_DOMAIN
    };
    get_client_version(http, domain, channel, CHANNEL_PROBE_BINARY)
}

/// A `roblox-player:` URI can carry `channel:xxx`, which selects that channel
/// for the launch.
pub fn channel_from_launch_args(launch_args: &str) -> Option<String> {
    if launch_args.is_empty() {
        return None;
    }
    if let Some(pos) = launch_args.to_ascii_lowercase().find("channel:") {
        let rest = &launch_args[pos + "channel:".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !name.is_empty() {
            return Some(name.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_parsing() {
        assert_eq!(
            channel_from_launch_args("roblox-player:1+launchmode:play+channel:zcontrol"),
            Some("zcontrol".to_string())
        );
        assert_eq!(
            channel_from_launch_args("roblox-player:1+launchmode:play"),
            None
        );
        assert_eq!(channel_from_launch_args(""), None);
    }

    #[test]
    fn client_version_parses_plain_response() {
        let body = "{\"version\":\"0.748.0.7481526\",\"clientVersionUpload\":\"version-2c6fd5e09aaf4cfa\",\"bootstrapperVersion\":\"\"}";
        let info: ClientVersion = serde_json::from_str(body).unwrap();
        assert_eq!(info.version, "0.748.0.7481526");
        assert_eq!(info.version_guid, "version-2c6fd5e09aaf4cfa");
    }

    #[test]
    fn default_channels() {
        assert!(is_default_channel("production"));
        assert!(is_default_channel("LIVE"));
        assert!(!is_default_channel("zcanary"));
    }

    #[test]
    fn clientsettings_urls() {
        assert_eq!(
            clientsettings_url("roblox.com", "WindowsPlayer", "production", true),
            "https://clientsettingscdn.roblox.com/v2/client-version/WindowsPlayer"
        );
        assert_eq!(
            clientsettings_url("roblox.com", "WindowsPlayer", "zcanary", false),
            "https://clientsettings.roblox.com/v2/client-version/WindowsPlayer/channel/zcanary"
        );
    }
}
