// SPDX-License-Identifier: Apache-2.0

//! Keeps the user signed in between launches, ported from Nightcap's
//! auth_service.cc and auth_runtime_composition.cc.
//!
//! The session is Roblox's `.ROBLOSECURITY` cookie. It gives full access to the
//! account, so it is only stored in a file private to the user, only sent to
//! Roblox, and never logged.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, Once, OnceLock, RwLock};
use std::time::Duration;

use serde::Deserialize;

use super::client_settings::replace_file;
use super::jni_ffi::JniEnv;
use super::jni_runtime::JniRuntime;
use super::paths::RuntimePaths;
use super::ProcessEnvironment;
use crate::http::Http;
use crate::logger::{info, warn};

const NAME: &str = ".ROBLOSECURITY=";
const USER_URL: &str = "https://users.roblox.com/v1/users/authenticated";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAXIMUM_LENGTH: usize = 16 * 1024;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
}

/// The current session's value, without its name.
static CURRENT: Mutex<Option<String>> = Mutex::new(None);

fn current_mut() -> std::sync::MutexGuard<'static, Option<String>> {
    CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn current() -> Option<String> {
    current_mut().clone()
}

fn file() -> PathBuf {
    RuntimePaths::from_environment(&ProcessEnvironment, None).cookie_file
}

/// The session inside one or more cookies: empty if they delete it, none if
/// they do not mention it.
fn value_in(cookies: &str) -> Option<&str> {
    let start = cookies.find(NAME)? + NAME.len();
    let value = cookies[start..].split([';', '\n']).next()?.trim();
    let is_safe = value.len() <= MAXIMUM_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b',' | b'\\'));
    is_safe.then_some(value)
}

/// Takes over a session Roblox stored itself.
pub fn store(cookies: &str) {
    let Some(value) = value_in(cookies) else {
        return;
    };
    let mut current = current_mut();
    if value.is_empty() || current.as_deref() == Some(value) {
        return;
    }
    if let Err(error) = replace_file(&file(), &format!("{NAME}{value}\n")) {
        warn(&format!("Cannot save the sign-in: {error}"));
    } else {
        info("Saved the sign-in for the next launch");
    }
    *current = Some(value.to_string());
}

fn clear() {
    let mut current = current_mut();
    *current = None;
    match std::fs::remove_file(file()) {
        Ok(()) => info("Removed the saved sign-in"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn(&format!("Cannot remove the saved sign-in: {error}")),
    }
}

/// Asks Roblox whose session this is.
fn owner(value: &str) -> Result<Option<Account>, Option<u16>> {
    let cookie = format!("{NAME}{value}");
    let answer = Http::shared().get_with_cookie(USER_URL, &cookie, TIMEOUT)?;
    Ok(serde_json::from_str::<Account>(&answer)
        .ok()
        .filter(|account| account.id > 0))
}

fn load() -> Option<Account> {
    let saved = std::fs::read_to_string(file()).ok()?;
    let value = value_in(&saved).filter(|value| !value.is_empty())?;
    match owner(value) {
        Ok(Some(account)) => {
            info("Signed in with the saved session");
            *current_mut() = Some(value.to_string());
            Some(account)
        }
        Ok(None) => {
            warn("Roblox's answer about the saved sign-in is unreadable");
            None
        }
        Err(Some(401 | 403)) => {
            warn("The saved sign-in has expired; sign in again");
            clear();
            None
        }
        // The file stays for the next launch.
        Err(_) => {
            warn("Cannot check the saved sign-in; starting signed out");
            None
        }
    }
}

static LOADED: Once = Once::new();
static ACCOUNT: RwLock<Option<Account>> = RwLock::new(None);

fn set_account(account: Option<Account>) {
    *ACCOUNT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = account;
}

/// The signed-in account. The first call asks Roblox.
pub fn account() -> Option<Account> {
    LOADED.call_once(|| set_account(load()));
    known_account()
}

/// The same, for callers that must not wait.
pub fn known_account() -> Option<Account> {
    ACCOUNT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Learns whose session it is after a sign-in, without holding Roblox up.
fn refresh_account() {
    let Some(value) = current() else { return };
    std::thread::spawn(move || {
        let account = owner(&value).ok().flatten();
        // Another sign-in or a sign-out may have come first.
        if account.is_some() && current().as_deref() == Some(value.as_str()) {
            set_account(account);
        }
    });
}

/// The cookies to start Roblox with.
pub fn startup_cookies() -> Option<String> {
    account();
    let session = current().map(|value| format!("{NAME}{value}"));
    let tracker = super::browser_tracker::cookie().map(str::to_string);
    let cookies: Vec<String> = session.into_iter().chain(tracker).collect();
    (!cookies.is_empty()).then(|| cookies.join("; "))
}

pub type CookieGetter =
    unsafe extern "sysv64" fn(*mut JniEnv, *mut c_void, *mut c_void) -> *mut c_void;

/// Roblox's own cookie store.
pub struct EngineCookies {
    pub jni: JniRuntime,
    pub get: CookieGetter,
}

// The runtime behind it is shared by all threads; each call attaches its own.
unsafe impl Send for EngineCookies {}
unsafe impl Sync for EngineCookies {}

static ENGINE: OnceLock<EngineCookies> = OnceLock::new();

pub fn connect(engine: EngineCookies) {
    let _ = ENGINE.set(engine);
}

fn engine_cookies() -> Option<String> {
    let engine = ENGINE.get()?;
    let env = engine.jni.attach_current_thread().ok()?;
    let site = engine.jni.new_string("https://www.roblox.com/").ok()?;
    let cookies = unsafe { (engine.get)(env, std::ptr::null_mut(), site) };
    engine.jni.string(cookies)
}

/// Follows the account through Roblox's own notifications.
pub fn notified(kind: &str) {
    match kind {
        "DID_LOG_IN" | "DID_SWITCH_ACCOUNT" => {
            if let Some(cookies) = engine_cookies() {
                store(&cookies);
            }
            refresh_account();
        }
        "DID_LOG_OUT" => {
            let cookies = engine_cookies().unwrap_or_default();
            // Leaving one of several accounts continues with another.
            match value_in(&cookies).filter(|value| !value.is_empty()) {
                Some(value) if current().as_deref() != Some(value) => {
                    store(&cookies);
                    refresh_account();
                }
                _ => {
                    clear();
                    set_account(None);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_found_among_other_cookies() {
        assert_eq!(
            value_in("a=1; .ROBLOSECURITY=_|x|_AB; b=2"),
            Some("_|x|_AB")
        );
        assert_eq!(value_in(".ROBLOSECURITY=AB\n"), Some("AB"));
        assert_eq!(value_in(".ROBLOSECURITY=; Max-Age=0"), Some(""));
        assert_eq!(value_in("GuestData=1"), None);
        assert_eq!(value_in(".ROBLOSECURITY=a b"), None);
        assert_eq!(value_in(".ROBLOSECURITY=a\"b"), None);
    }

    #[test]
    fn an_account_is_read_from_robloxs_answer() {
        let answer = r#"{"id":5,"name":"user","displayName":"User","extra":true}"#;
        let account: Account = serde_json::from_str(answer).unwrap();
        assert_eq!((account.id, account.display_name.as_str()), (5, "User"));
        assert!(serde_json::from_str::<Account>("{}").is_err());
    }
}
