// SPDX-License-Identifier: Apache-2.0

//! The window Roblox's web pages open in, ported from Nightcap's
//! mocktail_webview_helper.cc.
//!
//! It runs in a process of its own, `tophat web-window`, so a web crash cannot
//! take the game down and the game never maps a web engine. WebKitGTK is opened
//! at run time: nothing links to it, and only web pages need it installed. The
//! game sends `Command`s over standard input, a socket, and reads `Event`s back.
//! Addresses never appear in the process list or the log.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::ptr::null_mut;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::paths::RuntimePaths;
use super::ProcessEnvironment;

pub const ARGUMENT: &str = "web-window";
const LIBRARY: &CStr = c"libwebkitgtk-6.0.so.4";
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

type Pointer = *mut c_void;
type Text = *const c_char;
type Callback = unsafe extern "C" fn(Pointer, Pointer, Pointer);

macro_rules! library {
    ($(fn $name:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Library {
            $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
        }

        impl Library {
            fn open() -> Result<Library, String> {
                let handle = unsafe { libc::dlopen(LIBRARY.as_ptr(), libc::RTLD_NOW) };
                if handle.is_null() {
                    return Err(
                        "web pages need WebKitGTK; on Arch Linux install webkitgtk-6.0".to_string(),
                    );
                }
                // Also finds the functions of the libraries WebKitGTK itself uses.
                Ok(Library {
                    $($name: {
                        let name = concat!(stringify!($name), "\0");
                        let address = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
                        if address.is_null() {
                            return Err(format!("WebKitGTK lacks {}", stringify!($name)));
                        }
                        unsafe { std::mem::transmute::<
                            Pointer,
                            unsafe extern "C" fn($($argument),*) $(-> $result)?,
                        >(address) }
                    },)*
                })
            }
        }
    };
}

library! {
    fn g_free(Pointer);
    fn g_idle_add(unsafe extern "C" fn(Pointer) -> c_int, Pointer) -> c_uint;
    fn g_main_loop_new(Pointer, c_int) -> Pointer;
    fn g_main_loop_quit(Pointer);
    fn g_main_loop_run(Pointer);
    fn g_object_new(usize, Text) -> Pointer;
    fn g_object_unref(Pointer);
    fn g_set_prgname(Text);
    fn g_signal_connect_data(Pointer, Text, usize, Pointer, Pointer, c_int) -> u64;
    fn gtk_button_new_from_icon_name(Text) -> Pointer;
    fn gtk_header_bar_new() -> Pointer;
    fn gtk_header_bar_pack_start(Pointer, Pointer);
    fn gtk_init_check() -> c_int;
    fn gtk_widget_set_tooltip_text(Pointer, Text);
    fn gtk_widget_set_visible(Pointer, c_int);
    fn gtk_window_destroy(Pointer);
    fn gtk_window_new() -> Pointer;
    fn gtk_window_present(Pointer);
    fn gtk_window_set_child(Pointer, Pointer);
    fn gtk_window_set_default_size(Pointer, c_int, c_int);
    fn gtk_window_set_title(Pointer, Text);
    fn gtk_window_set_titlebar(Pointer, Pointer);
    fn gtk_window_set_transient_for(Pointer, Pointer);
    fn jsc_value_is_string(Pointer) -> c_int;
    fn jsc_value_object_get_property(Pointer, Text) -> Pointer;
    fn jsc_value_to_json(Pointer, c_uint) -> *mut c_char;
    fn jsc_value_to_string(Pointer) -> *mut c_char;
    fn soup_cookie_free(Pointer);
    fn soup_cookie_new(Text, Text, Text, Text, c_int) -> Pointer;
    fn soup_cookie_set_http_only(Pointer, c_int);
    fn soup_cookie_set_same_site_policy(Pointer, c_int);
    fn soup_cookie_set_secure(Pointer, c_int);
    fn webkit_cookie_manager_add_cookie(Pointer, Pointer, Pointer, Callback, Pointer);
    fn webkit_cookie_manager_set_accept_policy(Pointer, c_int);
    fn webkit_navigation_action_get_request(Pointer) -> Pointer;
    fn webkit_navigation_policy_decision_get_navigation_action(Pointer) -> Pointer;
    fn webkit_network_session_get_cookie_manager(Pointer) -> Pointer;
    fn webkit_network_proxy_settings_free(Pointer);
    fn webkit_network_proxy_settings_new(Text, Pointer) -> Pointer;
    fn webkit_network_session_new(Text, Text) -> Pointer;
    fn webkit_network_session_set_proxy_settings(Pointer, c_int, Pointer);
    fn webkit_network_session_set_itp_enabled(Pointer, c_int);
    fn webkit_network_session_set_persistent_credential_storage_enabled(Pointer, c_int);
    fn webkit_network_session_set_tls_errors_policy(Pointer, c_int);
    fn webkit_policy_decision_ignore(Pointer);
    fn webkit_settings_set_hardware_acceleration_policy(Pointer, c_int);
    fn webkit_settings_set_javascript_can_open_windows_automatically(Pointer, c_int);
    fn webkit_settings_set_user_agent(Pointer, Text);
    fn webkit_uri_request_get_uri(Pointer) -> Text;
    fn webkit_user_content_manager_add_script(Pointer, Pointer);
    fn webkit_user_content_manager_new() -> Pointer;
    fn webkit_user_content_manager_register_script_message_handler(Pointer, Text, Text) -> c_int;
    fn webkit_user_script_new(Text, c_int, c_int, Pointer, Pointer) -> Pointer;
    fn webkit_user_script_unref(Pointer);
    fn webkit_web_view_evaluate_javascript(Pointer, Text, isize, Text, Text, Pointer, Pointer, Pointer);
    fn webkit_web_view_get_settings(Pointer) -> Pointer;
    fn webkit_web_view_get_type() -> usize;
    fn webkit_web_view_get_uri(Pointer) -> Text;
    fn webkit_web_view_load_uri(Pointer, Text);
    fn webkit_web_view_reload_bypass_cache(Pointer);
    fn webkit_web_view_load_alternate_html(Pointer, Text, Text, Text);
}

struct App {
    library: Library,
    events: UnixStream,
    main_loop: Pointer,
    session: Pointer,
    page: RefCell<Page>,
    view: Pointer,
    window: Pointer,
}

/// One web view and its window. Lives as long as the process.
struct Surface {
    app: *mut App,
    view: Pointer,
    window: Pointer,
    is_popup: bool,
}

fn text(value: &str) -> CString {
    CString::new(value.replace('\0', "")).unwrap_or_default()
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

impl App {
    fn send(&self, event: &Event) {
        if let Ok(mut line) = serde_json::to_vec(event) {
            line.push(b'\n');
            let _ = (&self.events).write_all(&line);
        }
    }

    fn info(&self, message: String) {
        self.send(&Event::Info(message));
    }

    unsafe fn address(&self, view: Pointer) -> String {
        let address = (self.library.webkit_web_view_get_uri)(view);
        if address.is_null() {
            return String::new();
        }
        CStr::from_ptr(address).to_string_lossy().into_owned()
    }

    unsafe fn connect(&self, object: Pointer, signal: &CStr, handler: usize, data: Pointer) {
        let connect = self.library.g_signal_connect_data;
        connect(object, signal.as_ptr(), handler, data, null_mut(), 0);
    }

    unsafe fn apply(&mut self, command: Command) {
        let library = &self.library;
        match command {
            Command::Open(_) => {}
            Command::Title(title) => {
                (library.gtk_window_set_title)(self.window, text(&title).as_ptr())
            }
            Command::Run(script) => {
                let host = allowed_host(&self.address(self.view));
                if host.is_some_and(|host| is_roblox_host(&host)) {
                    let script = text(&script);
                    (library.webkit_web_view_evaluate_javascript)(
                        self.view,
                        script.as_ptr(),
                        -1,
                        std::ptr::null(),
                        std::ptr::null(),
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    );
                }
            }
            Command::Visible(true) => (library.gtk_window_present)(self.window),
            Command::Visible(false) => (library.gtk_widget_set_visible)(self.window, 0),
            Command::DomainAsTitle(shown) => {
                self.page.borrow_mut().domain_as_title = shown;
                self.show_domain();
            }
        }
    }

    unsafe fn show_domain(&self) {
        if !self.page.borrow().domain_as_title {
            return;
        }
        let host = allowed_host(&self.address(self.view)).filter(|host| !host.is_empty());
        if let Some(host) = host {
            (self.library.gtk_window_set_title)(self.window, text(&host).as_ptr());
        }
    }

    unsafe fn take_text(&self, value: *mut c_char) -> Option<String> {
        if value.is_null() {
            return None;
        }
        let owned = CStr::from_ptr(value).to_str().ok().map(str::to_string);
        (self.library.g_free)(value.cast());
        owned.filter(|text| !text.is_empty() && text.len() <= MAXIMUM_MESSAGE)
    }

    /// `parent` shares its page's session and process with a popup.
    unsafe fn create_surface(&mut self, parent: Option<&Surface>) -> *mut Surface {
        let app: *mut App = self;
        let library = &self.library;
        let manager = (library.webkit_user_content_manager_new)();
        let (property, value) = match parent {
            Some(parent) => (c"related-view", parent.view),
            None => (c"network-session", self.session),
        };
        type NewObject = unsafe extern "C" fn(usize, Text, ...) -> Pointer;
        let new_object: NewObject = std::mem::transmute(library.g_object_new as *const ());
        let view = new_object(
            (library.webkit_web_view_get_type)(),
            property.as_ptr(),
            value,
            c"user-content-manager".as_ptr(),
            manager,
            std::ptr::null::<c_char>(),
        );
        let window = (library.gtk_window_new)();
        let page = self.page.borrow();
        let title = text(if page.title.is_empty() {
            "Roblox"
        } else {
            &page.title
        });
        (library.gtk_window_set_title)(window, title.as_ptr());
        let header = (library.gtk_header_bar_new)();
        let reload = (library.gtk_button_new_from_icon_name)(c"view-refresh-symbolic".as_ptr());
        (library.gtk_widget_set_tooltip_text)(reload, c"Reload page".as_ptr());
        (library.gtk_header_bar_pack_start)(header, reload);
        (library.gtk_window_set_titlebar)(window, header);
        let (width, height) = if parent.is_some() {
            (900, 720)
        } else {
            (1100, 760)
        };
        (library.gtk_window_set_default_size)(window, width, height);
        if let Some(parent) = parent {
            (library.gtk_window_set_transient_for)(window, parent.window);
        }
        (library.gtk_window_set_child)(window, view);

        let settings = (library.webkit_web_view_get_settings)(view);
        // Small windows do not need the GPU, and NVIDIA's driver is where web
        // engines crash most.
        (library.webkit_settings_set_hardware_acceleration_policy)(settings, 1);
        (library.webkit_settings_set_javascript_can_open_windows_automatically)(settings, 1);
        (library.webkit_settings_set_user_agent)(settings, text(&page.user_agent).as_ptr());

        let surface = Box::into_raw(Box::new(Surface {
            app,
            view,
            window,
            is_popup: parent.is_some(),
        }));
        let data: Pointer = surface.cast();
        for (name, signal, handler) in [
            (
                c"executeRoblox",
                c"script-message-received::executeRoblox",
                on_execute_roblox as *const () as usize,
            ),
            (
                c"RobloxWKHybrid",
                c"script-message-received::RobloxWKHybrid",
                on_hybrid as *const () as usize,
            ),
        ] {
            self.connect(manager, signal, handler, data);
            (library.webkit_user_content_manager_register_script_message_handler)(
                manager,
                name.as_ptr(),
                std::ptr::null(),
            );
        }
        // In the top frame, before the page's own scripts.
        let source = text(BRIDGE);
        let script =
            (library.webkit_user_script_new)(source.as_ptr(), 1, 0, null_mut(), null_mut());
        (library.webkit_user_content_manager_add_script)(manager, script);
        (library.webkit_user_script_unref)(script);
        (library.g_object_unref)(manager);

        for (object, signal, handler) in [
            (
                view,
                c"decide-policy",
                on_decide_policy as *const () as usize,
            ),
            (view, c"load-changed", on_load_changed as *const () as usize),
            (view, c"load-failed", on_load_failed as *const () as usize),
            (view, c"create", on_create as *const () as usize),
            (
                view,
                c"ready-to-show",
                on_ready_to_show as *const () as usize,
            ),
            (view, c"close", on_close as *const () as usize),
            (
                view,
                c"web-process-terminated",
                on_web_process_ended as *const () as usize,
            ),
            (window, c"close-request", on_close as *const () as usize),
            (reload, c"clicked", on_reload as *const () as usize),
        ] {
            self.connect(object, signal, handler, data);
        }
        surface
    }
}

unsafe fn surface<'a>(data: Pointer) -> (&'a Surface, &'a mut App) {
    let surface = &*data.cast::<Surface>();
    (surface, &mut *surface.app)
}

unsafe fn receive(data: Pointer, message: Option<String>) {
    let (surface, app) = surface(data);
    let host = allowed_host(&app.address(surface.view)).unwrap_or_default();
    let Some(message) = message.filter(|_| is_roblox_host(&host)) else {
        app.info("ignored a message from a web page".to_string());
        return;
    };
    let answer = challenge_callback(&message);
    app.send(&Event::Message(message));
    if let Some(script) = answer {
        let script = text(&script);
        let (none, length) = (std::ptr::null(), script.as_bytes().len() as isize);
        let (view, nothing) = (surface.view, null_mut());
        let run = app.library.webkit_web_view_evaluate_javascript;
        run(
            view,
            script.as_ptr(),
            length,
            none,
            none,
            nothing,
            nothing,
            nothing,
        );
    }
}

unsafe extern "C" fn on_execute_roblox(_: Pointer, value: Pointer, data: Pointer) {
    let (_, app) = surface(data);
    let message = app.take_text((app.library.jsc_value_to_json)(value, 0));
    receive(data, message.filter(|message| message.starts_with('{')));
}

unsafe extern "C" fn on_hybrid(_: Pointer, value: Pointer, data: Pointer) {
    let (_, app) = surface(data);
    let command = (app.library.jsc_value_object_get_property)(value, c"command".as_ptr());
    let mut message = None;
    if !command.is_null() {
        if (app.library.jsc_value_is_string)(command) != 0 {
            message = app.take_text((app.library.jsc_value_to_string)(command));
        }
        (app.library.g_object_unref)(command);
    }
    receive(data, message);
}

unsafe extern "C" fn on_decide_policy(
    _: Pointer,
    decision: Pointer,
    kind: c_int,
    data: Pointer,
) -> c_int {
    // Only navigations and new windows, not the resources inside a page.
    if !matches!(kind, 0 | 1) {
        return 0;
    }
    let (_, app) = surface(data);
    let library = &app.library;
    let action = (library.webkit_navigation_policy_decision_get_navigation_action)(decision);
    let request = (library.webkit_navigation_action_get_request)(action);
    let address = (library.webkit_uri_request_get_uri)(request);
    let is_allowed = !address.is_null()
        && CStr::from_ptr(address)
            .to_str()
            .is_ok_and(|address| allowed_host(address).is_some());
    if is_allowed {
        return 0;
    }
    app.info("blocked a link that is not a secure web page".to_string());
    (library.webkit_policy_decision_ignore)(decision);
    1
}

unsafe extern "C" fn on_load_changed(view: Pointer, stage: c_int, data: Pointer) {
    let (surface, app) = surface(data);
    const COMMITTED: c_int = 2;
    const FINISHED: c_int = 3;
    if stage == FINISHED {
        let host = allowed_host(&app.address(view)).unwrap_or_default();
        if !host.is_empty() {
            app.info(format!("loaded a page from {host}"));
        }
    }
    if stage >= COMMITTED && !surface.is_popup {
        app.show_domain();
    }
}

#[repr(C)]
struct GlibError {
    domain: u32,
    code: c_int,
    message: Text,
}

/// Follows the desktop's colors and names no address.
const FAILED_PAGE: &CStr = c"<!doctype html><meta charset=utf-8>\
<meta name=color-scheme content='light dark'><title>Page not loaded</title>\
<body style='font:16px sans-serif;max-width:28em;margin:20vh auto;padding:0 1em'>\
<h1 style='font-size:1.4em'>This page could not be loaded</h1>\
<p>Check your internet connection, then use the reload button at the top.</p>";

unsafe extern "C" fn on_load_failed(
    view: Pointer,
    _: c_int,
    address: Text,
    error: *const GlibError,
    data: Pointer,
) -> c_int {
    let (_, app) = surface(data);
    let host = CStr::from_ptr(address)
        .to_str()
        .ok()
        .and_then(allowed_host)
        .unwrap_or_default();
    let code = error.as_ref().map_or(0, |error| error.code);
    app.info(format!("could not load a page from {host} (code {code})"));
    // Stopped by the player, by another page or for a download.
    const CANCELLED: c_int = 302;
    const POLICY_INTERRUPTED: c_int = 102;
    if matches!(code, CANCELLED | POLICY_INTERRUPTED) {
        return 0;
    }
    (app.library.webkit_web_view_load_alternate_html)(
        view,
        FAILED_PAGE.as_ptr(),
        address,
        std::ptr::null(),
    );
    1
}

unsafe extern "C" fn on_create(_: Pointer, _: Pointer, data: Pointer) -> Pointer {
    let (parent, app) = surface(data);
    (*app.create_surface(Some(parent))).view
}

unsafe extern "C" fn on_ready_to_show(_: Pointer, data: Pointer) {
    let (surface, app) = surface(data);
    (app.library.gtk_window_present)(surface.window);
}

unsafe extern "C" fn on_close(_: Pointer, data: Pointer) -> c_int {
    let (surface, app) = surface(data);
    if surface.is_popup {
        (app.library.gtk_window_destroy)(surface.window);
    } else {
        (app.library.g_main_loop_quit)(app.main_loop);
    }
    1
}

unsafe extern "C" fn on_reload(_: Pointer, data: Pointer) {
    let (surface, app) = surface(data);
    (app.library.webkit_web_view_reload_bypass_cache)(surface.view);
}

unsafe extern "C" fn on_web_process_ended(_: Pointer, _: c_int, data: Pointer) {
    let (_, app) = surface(data);
    app.info("the web engine stopped; use the reload button".to_string());
}

/// A cookie must be in place before the page is requested.
unsafe extern "C" fn load(_: Pointer, _: Pointer, data: Pointer) {
    let app = &mut *data.cast::<App>();
    let address = text(&app.page.borrow().url);
    (app.library.webkit_web_view_load_uri)(app.view, address.as_ptr());
}

struct Delivery {
    app: usize,
    /// None once the game closed the page or ended.
    command: Option<Command>,
}

unsafe extern "C" fn deliver(data: Pointer) -> c_int {
    let delivery = Box::from_raw(data.cast::<Delivery>());
    let app = &mut *(delivery.app as *mut App);
    match delivery.command {
        Some(command) => app.apply(command),
        None => (app.library.g_main_loop_quit)(app.main_loop),
    }
    0
}

fn private_directory(path: &Path) -> Result<CString, String> {
    let describe = |error| format!("cannot create {}: {error}", path.display());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .and_then(|()| std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)))
        .map_err(describe)?;
    Ok(text(&path.to_string_lossy()))
}

unsafe fn show(library: Library, page: Page, events: UnixStream) -> Result<*mut App, String> {
    (library.g_set_prgname)(c"tophat".as_ptr());
    if (library.gtk_init_check)() == 0 {
        return Err("cannot open the display for a web page".to_string());
    }
    let paths = RuntimePaths::from_environment(&ProcessEnvironment, None);
    let data = private_directory(&paths.data_root.join("web"))?;
    let cache = private_directory(&paths.cache_root.join("web"))?;
    let session = (library.webkit_network_session_new)(data.as_ptr(), cache.as_ptr());
    if let Some((host, port)) = crate::http::proxy() {
        let address = text(&format!("http://{host}:{port}"));
        let proxy = (library.webkit_network_proxy_settings_new)(address.as_ptr(), null_mut());
        const CUSTOM: c_int = 2;
        (library.webkit_network_session_set_proxy_settings)(session, CUSTOM, proxy);
        (library.webkit_network_proxy_settings_free)(proxy);
    }
    let cookies = (library.webkit_network_session_get_cookie_manager)(session);
    // Verification providers need their own cookies inside Roblox's pages, as
    // Android allows. All cookies stay in memory.
    (library.webkit_cookie_manager_set_accept_policy)(cookies, 0);
    (library.webkit_network_session_set_itp_enabled)(session, 0);
    (library.webkit_network_session_set_persistent_credential_storage_enabled)(session, 0);
    (library.webkit_network_session_set_tls_errors_policy)(session, 1);

    let main_loop = (library.g_main_loop_new)(null_mut(), 0);
    let cookie = page.cookie.as_deref().map(text);
    let visible = page.visible;
    let app = Box::into_raw(Box::new(App {
        library,
        events,
        main_loop,
        session,
        page: RefCell::new(page),
        view: null_mut(),
        window: null_mut(),
    }));
    let state = &mut *app;
    let surface = &*state.create_surface(None);
    state.view = surface.view;
    state.window = surface.window;
    if visible {
        (state.library.gtk_window_present)(state.window);
    }
    match cookie {
        Some(value) => {
            let library = &state.library;
            let cookie = (library.soup_cookie_new)(
                c".ROBLOSECURITY".as_ptr(),
                value.as_ptr(),
                c".roblox.com".as_ptr(),
                c"/".as_ptr(),
                -1,
            );
            (library.soup_cookie_set_secure)(cookie, 1);
            (library.soup_cookie_set_http_only)(cookie, 1);
            (library.soup_cookie_set_same_site_policy)(cookie, 1);
            let add = library.webkit_cookie_manager_add_cookie;
            add(cookies, cookie, null_mut(), load, app.cast());
            (library.soup_cookie_free)(cookie);
        }
        None => load(null_mut(), null_mut(), app.cast()),
    }
    Ok(app)
}

/// The whole life of the web window process.
pub fn run() -> Result<(), String> {
    let mut kind: c_int = 0;
    let mut length = std::mem::size_of::<c_int>() as libc::socklen_t;
    let is_socket = unsafe {
        libc::getsockopt(
            0,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut kind as *mut c_int).cast(),
            &mut length,
        )
    } == 0;
    if !is_socket {
        return Err("web-window is only started by Tophat itself".to_string());
    }
    let commands = UnixStream::from(unsafe { OwnedFd::from_raw_fd(0) });
    let events = commands.try_clone().map_err(|error| error.to_string())?;
    let failures = commands.try_clone().map_err(|error| error.to_string())?;
    let mut lines = BufReader::new(commands).lines();
    let first = lines
        .next()
        .and_then(Result::ok)
        .and_then(|line| serde_json::from_str(&line).ok());
    let Some(Command::Open(page)) = first else {
        return Err("no web page was requested".to_string());
    };
    // Drawn by the CPU, like the page itself.
    std::env::set_var("GSK_RENDERER", "cairo");
    std::env::set_var("GDK_DISABLE", "gl,vulkan");
    let shown = Library::open().and_then(|library| unsafe { show(library, page, events) });
    let app = match shown {
        Ok(app) => app,
        Err(error) => {
            if let Ok(line) = serde_json::to_string(&Event::Failed(error)) {
                let _ = writeln!(&failures, "{line}");
            }
            return Ok(());
        }
    };
    let (add, app_address) = (unsafe { (*app).library.g_idle_add }, app as usize);
    std::thread::spawn(move || loop {
        let line = lines.next().and_then(Result::ok);
        let is_end = line.is_none();
        let command = line.and_then(|line| serde_json::from_str(&line).ok());
        if command.is_some() || is_end {
            let delivery = Delivery {
                app: app_address,
                command,
            };
            unsafe { add(deliver, Box::into_raw(Box::new(delivery)).cast()) };
        }
        if is_end {
            return;
        }
    });
    unsafe { ((*app).library.g_main_loop_run)((*app).main_loop) };
    // WebKit's own teardown is slow, and this process has nothing to save.
    std::process::exit(0);
}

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
