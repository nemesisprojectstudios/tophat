// SPDX-License-Identifier: Apache-2.0

//! Opens web pages for Roblox and tells it what happens in them, ported from
//! Nightcap's roblox_web_view_bridge.cc and roblox_experience_composition.cc.
//!
//! Requests arrive on engine threads and open a page at once. What the page
//! sends back waits here for the main thread. Addresses, messages and cookies
//! can hold account data, so none of them is ever logged.

use std::ffi::c_void;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::jni_ffi::JniEnv;
use super::jni_runtime::JniRuntime;
use super::links;
use super::web_window::{self, Command, Event, Page};
use crate::logger::{info, warn};

const ORIGIN: &str = "https://www.roblox.com/";
const MAXIMUM_ADDRESS: usize = 16 * 1024;
// Roblox closes a solved verification itself. This only catches it not doing so.
const SOLVED_GRACE: Duration = Duration::from_secs(3);
const LOGIN_CHALLENGES: [&str; 11] = [
    "captcha",
    "view-generic-challenge",
    "generic-challenge",
    "login/challenge",
    "challenge",
    "arkose",
    "login/twostepverification",
    "twostepverification",
    "login/two-step-verification",
    "two-step-verification",
    "reauthenticate",
];

/// Who asked for a page decides what Roblox hears when it closes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    MessageBus,
    /// Roblox's interface loses focus while the page is open.
    App,
    Captcha,
    Overlay,
    BrowserService,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub address: String,
    pub title: String,
    pub visible: bool,
    pub domain_as_title: bool,
}

/// The way to the window's process, and back.
#[cfg(unix)]
type Commands = UnixStream;
#[cfg(unix)]
type Events = UnixStream;
#[cfg(windows)]
type Commands = std::process::ChildStdin;
#[cfg(windows)]
type Events = std::process::ChildStdout;

struct OpenPage {
    id: u64,
    source: Source,
    commands: Commands,
}

// On Windows, dropping the pipe already ends the process.
#[cfg(unix)]
impl Drop for OpenPage {
    /// Ends the window's process. `listen` still holds the socket, so dropping
    /// this end alone would not.
    fn drop(&mut self) {
        let _ = self.commands.shutdown(std::net::Shutdown::Both);
    }
}

enum Outcome {
    Opened(Source),
    Message { id: u64, message: String },
    Closed(Source),
}

struct State {
    page: Option<OpenPage>,
    last_id: u64,
    outcomes: Vec<Outcome>,
    /// The page to close, and when, unless Roblox does it first.
    solved: Option<(u64, Instant)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    page: None,
    last_id: 0,
    outcomes: Vec::new(),
    solved: None,
});
static WAITING: AtomicBool = AtomicBool::new(false);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl State {
    fn tell(&mut self, outcome: Outcome) {
        self.outcomes.push(outcome);
        WAITING.store(true, Ordering::Release);
    }

    fn close(&mut self) {
        if let Some(page) = self.page.take() {
            self.tell(Outcome::Closed(page.source));
        }
    }
}

/// The full address of a page Roblox names, if it is one of Roblox's own.
fn normalized(address: &str) -> Option<url::Url> {
    if address.is_empty() || address.len() > MAXIMUM_ADDRESS {
        return None;
    }
    if address.contains(char::is_control) {
        return None;
    }
    let address = match address.strip_prefix("www:") {
        Some(route) if route.is_empty() || route.starts_with('/') => return None,
        Some(route) => format!("{ORIGIN}{route}"),
        None => address.to_string(),
    };
    let address = url::Url::parse(&address).ok()?;
    let is_plain =
        address.username().is_empty() && address.password().is_none() && address.port().is_none();
    let host = address.host_str()?.to_ascii_lowercase();
    (address.scheme() == "https" && is_plain && web_window::is_roblox_host(&host))
        .then_some(address)
}

fn is_login_challenge(address: &url::Url) -> bool {
    let path = address.path()[1..].to_ascii_lowercase();
    LOGIN_CHALLENGES.iter().any(|challenge| {
        path.strip_prefix(challenge)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn parse_request(json: &str) -> Option<Request> {
    let request: Value = serde_json::from_str(json).ok()?;
    let flag = |name: &str, default| request[name].as_bool().unwrap_or(default);
    Some(Request {
        address: request["url"].as_str()?.to_string(),
        title: request["title"].as_str().unwrap_or_default().to_string(),
        visible: flag("isVisible", true),
        domain_as_title: flag("showDomainAsTitle", false),
    })
}

fn parse_captcha(json: &str) -> Option<Request> {
    let request: Value = serde_json::from_str(json).ok()?;
    let mut address = url::Url::parse(ORIGIN).ok()?;
    if request["captchaType"].as_str()? == "login" {
        let kind = match request["cvalueType"].as_str()? {
            "phone_number" => "phonenumber",
            kind @ ("username" | "email") => kind,
            _ => return None,
        };
        address.set_path("captcha/app/login");
        address
            .query_pairs_mut()
            .append_pair("credentialsType", kind)
            .append_pair("credentialsValue", request["cvalue"].as_str()?);
    } else {
        address.set_path("captcha/app/signup");
    }
    address
        .query_pairs_mut()
        .append_pair("hybrid-return-token", "1");
    Some(Request {
        address: address.into(),
        title: "Roblox verification".to_string(),
        visible: true,
        domain_as_title: false,
    })
}

/// Roblox's pages only talk to an app that names itself as theirs.
fn user_agent(version: &str) -> String {
    let is_version = |version: &str| {
        !version.is_empty()
            && version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
    };
    let version = if is_version(version) {
        version
    } else {
        "2.749.1427"
    };
    format!(
        "Mozilla/5.0 AppleWebKit/605.1.15 (KHTML, like Gecko)  ROBLOX Android App {version} \
         Tablet Hybrid()  GooglePlayStore RobloxApp/{version} (GlobalDist; GooglePlayStore)"
    )
}

fn write(stream: &mut Commands, command: &Command) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(command)?;
    line.push(b'\n');
    stream.write_all(&line)
}

#[cfg(windows)]
fn start_window(page: Page) -> std::io::Result<(Commands, Events, std::process::Child)> {
    use std::process::Stdio;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .arg(web_window::ARGUMENT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let missing = || std::io::Error::other("the web window has no pipes");
    let mut commands = child.stdin.take().ok_or_else(missing)?;
    let events = child.stdout.take().ok_or_else(missing)?;
    write(&mut commands, &Command::Open(page))?;
    Ok((commands, events, child))
}

#[cfg(unix)]
fn start_window(page: Page) -> std::io::Result<(Commands, Events, std::process::Child)> {
    let (mut ours, theirs) = UnixStream::pair()?;
    let child = std::process::Command::new("/proc/self/exe")
        .arg(web_window::ARGUMENT)
        .stdin(OwnedFd::from(theirs))
        .stdout(std::process::Stdio::null())
        .spawn()?;
    write(&mut ours, &Command::Open(page))?;
    let events = ours.try_clone()?;
    Ok((ours, events, child))
}

fn listen(id: u64, events: Events, mut child: std::process::Child) {
    for line in BufReader::new(events).lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str(&line) {
            Ok(Event::Message(message)) => state().tell(Outcome::Message { id, message }),
            Ok(Event::Info(message)) => info(&format!("Web page: {message}")),
            Ok(Event::Failed(error)) => warn(&format!("Cannot show a web page: {error}")),
            Err(_) => {}
        }
    }
    match child.wait() {
        Ok(status) if !status.success() => warn(&format!("The web window ended with {status}")),
        _ => {}
    }
    let mut state = state();
    if state.page.as_ref().is_some_and(|page| page.id == id) {
        info("Web page closed");
        state.close();
    }
}

pub fn open(request: Request, source: Source) {
    let Some(address) = normalized(&request.address) else {
        warn("Roblox asked for a web page outside roblox.com; ignored");
        // Roblox must not wait for a page that never opens.
        state().tell(Outcome::Closed(source));
        return;
    };
    // Roblox may load a verification hidden and reveal it once it is ready. If
    // loading fails, signing in would wait behind a window nobody can see.
    let is_challenge = is_login_challenge(&address);
    let title = if is_challenge && request.title.is_empty() {
        "Roblox verification".to_string()
    } else {
        request.title
    };
    let path = address.path().split('/').nth(1).unwrap_or_default();
    info(&format!(
        "Opening a web page: {}/{path}",
        address.host_str().unwrap_or_default()
    ));
    let version = std::env::var("MOCKTAIL_ROBLOX_VERSION").unwrap_or_default();
    let mut state = state();
    let page = Page {
        url: address.into(),
        title,
        visible: request.visible || is_challenge,
        domain_as_title: request.domain_as_title,
        user_agent: user_agent(&version),
        cookie: super::session::current(),
    };
    match start_window(page) {
        Ok((commands, events, child)) => {
            state.last_id += 1;
            let id = state.last_id;
            // A page this replaces ends without a word, as in Nightcap.
            state.page = Some(OpenPage {
                id,
                source,
                commands,
            });
            state.tell(Outcome::Opened(source));
            std::thread::spawn(move || listen(id, events, child));
        }
        Err(error) => {
            warn(&format!("Cannot start the web window: {error}"));
            state.tell(Outcome::Closed(source));
        }
    }
}

pub fn open_from_bus(json: &str) {
    match parse_request(json) {
        Some(request) => open(request, Source::MessageBus),
        None => warn("Roblox sent a web page request Tophat cannot read"),
    }
}

/// Roblox's Android app applies only the look of a change, never a new address.
/// Loading one would restart a verification that is still starting.
pub fn change_from_bus(json: &str) {
    let Ok(change) = serde_json::from_str::<Value>(json) else {
        return;
    };
    self::change(
        change["title"].as_str(),
        change["isVisible"].as_bool(),
        change["showDomainAsTitle"].as_bool(),
    );
}

pub fn change(title: Option<&str>, visible: Option<bool>, domain_as_title: Option<bool>) {
    let mut state = state();
    let Some(page) = &mut state.page else {
        return;
    };
    let commands = [
        title.map(|title| Command::Title(title.to_string())),
        visible.map(Command::Visible),
        domain_as_title.map(Command::DomainAsTitle),
    ];
    for command in commands.into_iter().flatten() {
        let _ = write(&mut page.commands, &command);
    }
}

/// Runs a script Roblox wrote for its own page.
pub fn run_script(script: &str) {
    if let Some(page) = &mut state().page {
        let _ = write(&mut page.commands, &Command::Run(script.to_string()));
    }
}

pub fn close() {
    state().close();
}

/// Opens a page if a notification from Roblox asks for one.
pub fn notified(kind: &str, data: &str) {
    let (request, source) = match kind {
        "OPEN_CUSTOM_WEBVIEW" => (parse_request(data), Source::App),
        "OPEN_CAPTCHA_VIEW" => (parse_captcha(data), Source::Captcha),
        "PURCHASE_ROBUX" => (Some(titled(super::store::PAGE, "Robux")), Source::App),
        "VIEW_PROFILE" => (Some(titled(data, "Profile")), Source::App),
        _ => return,
    };
    match request {
        Some(request) => open(request, source),
        None => warn(&format!("Tophat cannot read a {kind} request")),
    }
}

pub fn titled(address: &str, title: &str) -> Request {
    Request {
        address: address.to_string(),
        title: title.to_string(),
        visible: true,
        domain_as_title: false,
    }
}

fn is_solved(message: &str) -> bool {
    let Ok(message) = serde_json::from_str::<Value>(message) else {
        return false;
    };
    message["moduleID"] == "Navigation"
        && message["functionName"] == "navigateToFeature"
        && message["params"]["params"]["feature"]
            .as_str()
            .is_some_and(web_window::is_solved_feature)
}

type Env = *mut JniEnv;
type Object = *mut c_void;

/// How to reach Roblox's side.
pub struct Entries {
    pub jni: JniRuntime,
    pub bus: Object,
    pub publish: unsafe extern "sysv64" fn(Env, Object, Object, Object),
    /// The message that tells Roblox its window is gone.
    pub closed_message: String,
    pub engine_class: Object,
    pub focus: unsafe extern "sysv64" fn(Env, Object, Object, Object, Object),
    pub protocol_class: Object,
    pub page_message: unsafe extern "sysv64" fn(Env, Object, Object),
}

// The Java objects are never freed, and only the main thread makes calls.
unsafe impl Send for Entries {}
unsafe impl Sync for Entries {}

pub type Fire = unsafe extern "sysv64" fn(Env, Object, Object, Object);

/// How to answer BrowserService.
pub struct Store {
    pub jni: JniRuntime,
    pub class: Object,
    pub fire: Fire,
}

// As for `Entries`.
unsafe impl Send for Store {}
unsafe impl Sync for Store {}

static STORE: OnceLock<Store> = OnceLock::new();

pub fn connect_store(store: Store) {
    let _ = STORE.set(store);
}

impl Store {
    fn set(&self, item: &str, value: &str) {
        let result = self.jni.attach_current_thread().and_then(|env| {
            let item = self.jni.new_string(item)?;
            let value = self.jni.new_string(value)?;
            unsafe { (self.fire)(env, self.class, item, value) };
            Ok(())
        });
        if result.is_err() || self.jni.take_exception() {
            warn("Cannot answer Roblox's browser service");
        }
    }
}

static ENTRIES: OnceLock<Entries> = OnceLock::new();

pub fn connect(entries: Entries) {
    let _ = ENTRIES.set(entries);
}

impl Entries {
    fn call(&self, action: &str, call: impl FnOnce(Env) -> Result<(), String>) {
        let result = self.jni.attach_current_thread().and_then(call);
        if let Err(error) = result {
            warn(&format!("Cannot tell Roblox about {action}: {error}"));
        }
        if self.jni.take_exception() {
            warn(&format!("Roblox raised an exception over {action}"));
        }
    }

    fn set_focus(&self, focused: bool) {
        self.call("a web page's focus", |env| {
            let namespace = self.jni.new_string("AppInput")?;
            let detail = self.jni.new_string("")?;
            let state = if focused { "Focused" } else { "Unfocused" };
            let state = self.jni.new_string(state)?;
            unsafe { (self.focus)(env, self.engine_class, namespace, detail, state) };
            Ok(())
        });
    }

    fn publish_closed(&self) {
        self.call("a closed web page", |env| {
            let message = self.jni.new_string(&self.closed_message)?;
            let payload = self.jni.new_string("{}")?;
            unsafe { (self.publish)(env, self.bus, message, payload) };
            Ok(())
        });
    }

    fn deliver(&self, message: &str) {
        self.call("a web page's message", |env| {
            let message = self.jni.new_string(message)?;
            unsafe { (self.page_message)(env, self.protocol_class, message) };
            Ok(())
        });
    }
}

/// Tells Roblox what its pages did. Runs on the main thread, thousands of times
/// a second, so it must cost nothing while there is no news.
pub fn serve(now: Instant) {
    if !WAITING.load(Ordering::Acquire) {
        return;
    }
    let outcomes = {
        let mut state = state();
        if let Some((id, deadline)) = state.solved {
            let is_open = state.page.as_ref().is_some_and(|page| page.id == id);
            if is_open && now >= deadline {
                state.close();
            }
            if !is_open || now >= deadline {
                state.solved = None;
            }
        }
        WAITING.store(state.solved.is_some(), Ordering::Release);
        std::mem::take(&mut state.outcomes)
    };
    let Some(entries) = ENTRIES.get() else { return };
    for outcome in outcomes {
        match outcome {
            Outcome::Opened(Source::App | Source::Captcha) => entries.set_focus(false),
            Outcome::Closed(Source::App | Source::Captcha) => entries.set_focus(true),
            Outcome::Closed(Source::MessageBus) => entries.publish_closed(),
            Outcome::Closed(Source::BrowserService) => {
                if let Some(store) = STORE.get() {
                    store.set("BrowserService.BrowserWindowClosed", "");
                }
            }
            Outcome::Opened(_) | Outcome::Closed(Source::Overlay) => {}
            Outcome::Message { id, message } => {
                let source = {
                    let state = state();
                    state
                        .page
                        .as_ref()
                        .filter(|page| page.id == id)
                        .map(|page| page.source)
                };
                // A page that was replaced has nothing more to say.
                let Some(source) = source else { continue };
                if links::open_from_page(&message) {
                    close();
                    continue;
                }
                match STORE.get() {
                    Some(store) if source == Source::BrowserService => {
                        store.set("BrowserService.JavaScriptCallback", &message);
                    }
                    _ => entries.deliver(&message),
                }
                if is_solved(&message) {
                    info("Web page: verification solved");
                    let mut state = state();
                    if source == Source::Captcha {
                        state.close();
                    } else {
                        state.solved = Some((id, now + SOLVED_GRACE));
                        WAITING.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_roblox_pages_are_opened() {
        let full = |address: &str| normalized(address).map(String::from);
        assert_eq!(
            full("www:login/challenge?x=1").as_deref(),
            Some("https://www.roblox.com/login/challenge?x=1")
        );
        assert!(full("https://apis.roblox.com/a").is_some());
        for bad in [
            "",
            "www:",
            "www:/evil.test",
            "http://www.roblox.com/",
            "https://roblox.com.evil.test/",
            "https://me@www.roblox.com/",
            "https://www.roblox.com/\n",
            "file:///etc/passwd",
        ] {
            assert_eq!(full(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn verification_pages_are_recognised() {
        let is_challenge = |address: &str| is_login_challenge(&normalized(address).expect(address));
        assert!(is_challenge(
            "https://www.roblox.com/Challenge/cdn/hybrid?a"
        ));
        assert!(is_challenge("www:captcha?x"));
        assert!(!is_challenge("https://www.roblox.com/challenges-info"));
        assert!(!is_challenge("https://www.roblox.com/"));
    }

    #[test]
    fn a_captcha_request_becomes_its_page() {
        let login = r#"{"captchaType":"login","cvalueType":"username","cvalue":"a&b=c"}"#;
        assert_eq!(
            parse_captcha(login).unwrap().address,
            "https://www.roblox.com/captcha/app/login?credentialsType=username\
             &credentialsValue=a%26b%3Dc&hybrid-return-token=1"
        );
        assert_eq!(
            parse_captcha(r#"{"captchaType":"signup"}"#)
                .unwrap()
                .address,
            "https://www.roblox.com/captcha/app/signup?hybrid-return-token=1"
        );
        let unknown = r#"{"captchaType":"login","cvalueType":"other","cvalue":"x"}"#;
        assert_eq!(parse_captcha(unknown), None);
    }

    #[test]
    fn a_request_is_visible_unless_it_says_otherwise() {
        let request = parse_request(r#"{"url":"www:x","title":"T"}"#).unwrap();
        assert!(request.visible && !request.domain_as_title);
        assert_eq!(
            (request.address.as_str(), request.title.as_str()),
            ("www:x", "T")
        );
        assert!(
            !parse_request(r#"{"url":"x","isVisible":false}"#)
                .unwrap()
                .visible
        );
        assert_eq!(parse_request(r#"{"title":"T"}"#), None);
    }
}
