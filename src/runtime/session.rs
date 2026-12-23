// SPDX-License-Identifier: Apache-2.0

//! Keeps the user signed in between launches, ported from Nightcap's
//! auth_service.cc and auth_runtime_composition.cc.
//!
//! The session is Roblox's `.ROBLOSECURITY` cookie. It gives full access to the
//! account, so it is only stored in a file private to the user, only sent to
//! Roblox, and never logged.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::client_settings::replace_file;
use super::jni_ffi::JniEnv;
use super::jni_runtime::JniRuntime;
use super::paths::RuntimePaths;
use super::ProcessEnvironment;
use crate::http::Http;
use crate::logger::{info, warn};

const NAME: &str = ".ROBLOSECURITY=";
/// Starts the lines after the session's own.
const OTHERS: &str = "cookies: ";
const ACCOUNT_LINE: &str = "account: ";
const USER_URL: &str = "https://users.roblox.com/v1/users/authenticated";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAXIMUM_LENGTH: usize = 16 * 1024;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Account {
    pub id: i64,
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
}

static CURRENT: Mutex<Option<Saved>> = Mutex::new(None);

fn current_mut() -> std::sync::MutexGuard<'static, Option<Saved>> {
    CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The current session's value, without its name.
pub fn current() -> Option<String> {
    current_mut().as_ref().map(|saved| saved.value.clone())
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

/// Roblox's other cookies, such as the ones its account switcher needs. The
/// browser ID has a file of its own.
fn others_in(cookies: &str) -> String {
    let is_kept = |cookie: &&str| {
        let is_own = cookie.starts_with(NAME) || cookie.starts_with("RBXEventTrackerV2=");
        let is_pair = cookie.find('=').is_some_and(|at| at > 0);
        !is_own && is_pair && cookie.bytes().all(|byte| matches!(byte, b' '..=b'~'))
    };
    let cookies = cookies.split(';').map(str::trim).filter(is_kept);
    let others = cookies.collect::<Vec<_>>().join("; ");
    if others.len() <= MAXIMUM_LENGTH {
        others
    } else {
        String::new()
    }
}

/// What stays on disk for the next launch.
#[derive(Clone, Debug, Default, PartialEq)]
struct Saved {
    value: String,
    others: String,
    /// For a launch without a connection.
    account: Option<Account>,
}

impl Saved {
    fn parse(text: &str) -> Option<Saved> {
        let line = |name| text.lines().find_map(|line| line.strip_prefix(name));
        Some(Saved {
            value: value_in(text)
                .filter(|value| !value.is_empty())?
                .to_string(),
            others: line(OTHERS).map(others_in).unwrap_or_default(),
            account: line(ACCOUNT_LINE)
                .and_then(|json| serde_json::from_str::<Account>(json).ok())
                .filter(|account| account.id > 0),
        })
    }

    fn text(&self) -> String {
        let mut text = format!("{NAME}{}\n", self.value);
        if !self.others.is_empty() {
            text += &format!("{OTHERS}{}\n", self.others);
        }
        if let Some(json) = (self.account.as_ref()).and_then(|one| serde_json::to_string(one).ok())
        {
            text += &format!("{ACCOUNT_LINE}{json}\n");
        }
        text
    }

    fn write(&self) -> bool {
        replace_file(&file(), &self.text())
            .inspect_err(|error| warn(&format!("Cannot save the sign-in: {error}")))
            .is_ok()
    }
}

/// Takes over all the cookies Roblox has.
fn store(cookies: &str) {
    store_session(cookies, Some(others_in(cookies)));
}

/// Takes over a single cookie Roblox set, if it is the session.
pub fn store_cookie(cookie: &str) {
    store_session(cookie, None);
}

fn store_session(cookies: &str, others: Option<String>) {
    let Some(value) = value_in(cookies).filter(|value| !value.is_empty()) else {
        return;
    };
    let mut current = current_mut();
    let known = || current.as_ref().map(|saved| saved.others.clone());
    let others = others.or_else(known).unwrap_or_default();
    let is_same_session = current.as_ref().is_some_and(|saved| saved.value == value);
    if is_same_session && current.as_ref().is_some_and(|saved| saved.others == others) {
        return;
    }
    let saved = Saved {
        value: value.to_string(),
        others,
        account: current
            .take()
            .filter(|_| is_same_session)
            .and_then(|saved| saved.account),
    };
    if saved.write() && !is_same_session {
        info("Saved the sign-in for the next launch");
    }
    *current = Some(saved);
    UNCHECKED.store(false, Ordering::Relaxed);
}

/// Remembers whose session it is, unless it has changed meanwhile.
fn store_account(value: &str, account: &Account) -> bool {
    let mut current = current_mut();
    let Some(saved) = current.as_mut().filter(|saved| saved.value == value) else {
        return false;
    };
    if saved.account.as_ref() != Some(account) {
        saved.account = Some(account.clone());
        saved.write();
    }
    true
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
    let saved = Saved::parse(&std::fs::read_to_string(file()).ok()?)?;
    let value = saved.value.clone();
    match owner(&value) {
        Ok(Some(account)) => {
            info("Signed in with the saved session");
            *current_mut() = Some(saved);
            store_account(&value, &account);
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
        // Roblox checks the session itself once it has a connection.
        Err(_) if saved.account.is_some() => {
            warn("Cannot check the saved sign-in; using it anyway");
            UNCHECKED.store(true, Ordering::Relaxed);
            let account = saved.account.clone();
            *current_mut() = Some(saved);
            account
        }
        // The file stays for the next launch.
        Err(_) => {
            warn("Cannot check the saved sign-in; starting signed out");
            None
        }
    }
}

/// Set while Roblox has not confirmed the saved session.
static UNCHECKED: AtomicBool = AtomicBool::new(false);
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
        if let Some(account) = account.filter(|account| store_account(&value, account)) {
            set_account(Some(account));
        }
    });
}

/// The cookies to start Roblox with.
pub fn startup_cookies() -> Option<String> {
    account();
    let mut cookies = Vec::new();
    if let Some(saved) = current_mut().as_ref() {
        cookies.push(format!("{NAME}{}", saved.value));
        cookies.extend(Some(saved.others.clone()).filter(|others| !others.is_empty()));
    }
    cookies.extend(super::browser_tracker::cookie().map(str::to_string));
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
                // Without a connection Roblox signs out by itself. The next
                // launch finds out whether the session is still good.
                _ if UNCHECKED.load(Ordering::Relaxed) => {
                    *current_mut() = None;
                    set_account(None);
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
    fn a_saved_session_is_read_back_with_its_cookies_and_account() {
        let text = "x=1; .ROBLOSECURITY=AB; RBXEventTrackerV2=c&d; =bad; y=a b";
        let saved = Saved {
            value: "AB".to_string(),
            others: others_in(text),
            account: Some(Account {
                id: 5,
                name: "user".to_string(),
                display_name: "Üser".to_string(),
            }),
        };
        assert_eq!(saved.others, "x=1; y=a b");
        assert_eq!(Saved::parse(&saved.text()), Some(saved));
        let old = Saved::parse(".ROBLOSECURITY=AB\n").unwrap();
        assert!(old.others.is_empty() && old.account.is_none());
        assert_eq!(Saved::parse("cookies: x=1\n"), None);
    }

    #[test]
    fn an_account_is_read_from_robloxs_answer() {
        let answer = r#"{"id":5,"name":"user","displayName":"User","extra":true}"#;
        let account: Account = serde_json::from_str(answer).unwrap();
        assert_eq!((account.id, account.display_name.as_str()), (5, "User"));
        assert!(serde_json::from_str::<Account>("{}").is_err());
    }
}
