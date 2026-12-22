// SPDX-License-Identifier: Apache-2.0

//! The window Roblox's web pages open in, ported from Nightcap's
//! mocktail_webview_helper.cc.
//!
//! It runs in a process of its own, `tophat web-window`, so a web crash cannot
//! take the game down and the game never maps a web engine. WebKitGTK is opened
//! at run time: nothing links to it, and only web pages need it installed. The
//! game sends `Command`s over standard input, a socket, and reads `Event`s back.
//! Addresses never appear in the process list or the log.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ARGUMENT: &str = "web-window";
const BRIDGE: &str = include_str!("web_bridge.js");
const MAXIMUM_MESSAGE: usize = 64 * 1024;

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub visible: bool,
    pub domain_as_title: bool,
    pub user_agent: String,
    /// The account's session, if signed in.
    pub cookie: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub enum Command {
    Open(Page),
    Title(String),
    Visible(bool),
    DomainAsTitle(bool),
    /// A script for the page, if it is one of Roblox's.
    Run(String),
}

#[derive(Deserialize, Serialize)]
pub enum Event {
    /// A message from the page to the Roblox app.
    Message(String),
    Info(String),
    Failed(String),
}

/// What a page address may do: whether it may open at all, and its host.
fn allowed_host(address: &str) -> Option<String> {
    if matches!(address, "about:blank" | "about:srcdoc")
        || address.starts_with("about:blank#")
        || address.starts_with("about:blank?")
    {
        return Some(String::new());
    }
    let address = url::Url::parse(address).ok()?;
    let is_plain =
        address.username().is_empty() && address.password().is_none() && address.port().is_none();
    let host = address.host_str()?;
    (address.scheme() == "https" && is_plain).then(|| host.to_ascii_lowercase())
}

pub fn is_roblox_host(host: &str) -> bool {
    host == "roblox.com" || host.ends_with(".roblox.com")
}

/// The page's callback for a verification step, which waits for an answer.
fn challenge_callback(message: &str) -> Option<String> {
    let message: Value = serde_json::from_str(message).ok()?;
    let is_navigation =
        message["moduleID"] == "Navigation" && message["functionName"] == "navigateToFeature";
    let feature = message["params"]["params"]["feature"].as_str()?;
    if !is_navigation || !(feature == "CaptchaShown" || is_solved_feature(feature)) {
        return None;
    }
    let id = message["callbackID"].as_str().filter(|id| !id.is_empty())?;
    let id = Value::from(id);
    Some(format!(
        "(() => {{ try {{ const bridge = window.Roblox.Hybrid.Bridge; \
         if (typeof bridge.nativeCallback === \"function\") \
         bridge.nativeCallback({id}, true, {{}}); }} catch (_) {{}} }})();"
    ))
}

pub fn is_solved_feature(feature: &str) -> bool {
    matches!(
        feature,
        "CaptchaSuccess" | "challengeCompleted" | "ChallengeCompleted"
    )
}

#[cfg(unix)]
#[path = "web_window/webkit.rs"]
mod engine;
#[cfg(windows)]
#[path = "web_window/webview2.rs"]
mod engine;
pub use engine::run;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_secure_pages_open_and_only_roblox_gets_the_bridge() {
        assert_eq!(allowed_host("about:blank").as_deref(), Some(""));
        let host = allowed_host("https://Apis.Roblox.com/x?y=1").unwrap();
        assert!(is_roblox_host(&host));
        for other in ["https://roblox.com.evil.test/", "https://notroblox.com/"] {
            assert!(!is_roblox_host(&allowed_host(other).unwrap()), "{other}");
        }
        for bad in [
            "http://www.roblox.com/",
            "https://user@www.roblox.com/",
            "https://www.roblox.com:8443/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "roblox://placeId=1",
        ] {
            assert_eq!(allowed_host(bad), None, "{bad}");
        }
    }

    #[test]
    fn verification_steps_are_confirmed_to_the_page() {
        let message = |feature: &str, id: &str| {
            serde_json::json!({
                "moduleID": "Navigation",
                "functionName": "navigateToFeature",
                "params": {"params": {"feature": feature}},
                "callbackID": id,
            })
            .to_string()
        };
        let script = challenge_callback(&message("CaptchaShown", "a\"b")).unwrap();
        assert!(script.contains(r#"nativeCallback("a\"b", true, {})"#));
        assert!(challenge_callback(&message("challengeCompleted", "1")).is_some());
        assert!(challenge_callback(&message("Home", "1")).is_none());
        assert!(challenge_callback(&message("CaptchaShown", "")).is_none());
        assert!(challenge_callback("not json").is_none());
    }
}
