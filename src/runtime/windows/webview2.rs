// SPDX-License-Identifier: Apache-2.0

//! The web window in WebView2, the browser engine that Windows includes.
//!
//! Everything runs on one thread with a message loop. Commands from the game
//! arrive on another and are posted over.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, ProcessFailedEventHandler,
    ServerCertificateErrorDetectedEventHandler, WebMessageReceivedEventHandler,
    WindowCloseRequestedEventHandler,
};
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{
    allowed_host, challenge_callback, is_roblox_host, Command, Event, Page, BRIDGE, MAXIMUM_MESSAGE,
};
use crate::runtime::paths::RuntimePaths;
use crate::runtime::ProcessEnvironment;

/// Gives pages the names that they look for on other systems. Only the page
/// itself may talk to Roblox, not what it embeds.
const HANDLERS: &str = r#"(() => {
  "use strict";
  if (window !== window.top || !window.chrome || !window.chrome.webview) { return; }
  const host = window.chrome.webview;
  const send = host.postMessage.bind(host);
  const messageHandlers = Object.freeze({
    executeRoblox: Object.freeze({ postMessage: (value) => send(JSON.stringify(value)) }),
    RobloxWKHybrid: Object.freeze({
      postMessage: (value) => { if (typeof value.command === "string") { send(value.command); } }
    })
  });
  Object.defineProperty(window, "webkit", { value: Object.freeze({ messageHandlers }) });
})();"#;

/// A command in `lparam`, or none to quit.
const DELIVER: u32 = WM_APP + 1;

type Result<T> = windows::core::Result<T>;

struct App {
    environment: ICoreWebView2Environment,
    page: RefCell<Page>,
    main: RefCell<Option<Rc<Surface>>>,
}

/// One web view and its window.
struct Surface {
    window: HWND,
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}

fn send(event: &Event) {
    if let Ok(mut line) = serde_json::to_vec(event) {
        line.push(b'\n');
        let mut output = std::io::stdout().lock();
        let _ = output.write_all(&line).and_then(|()| output.flush());
    }
}

fn tell(message: String) {
    send(&Event::Info(message));
}

/// Takes over a text that WebView2 allocated.
fn take(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut value = PWSTR::null();
    if get(&mut value).is_err() || value.is_null() {
        return String::new();
    }
    unsafe {
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0.cast()));
        text
    }
}

fn address(view: &ICoreWebView2) -> String {
    take(|value| unsafe { view.Source(value) })
}

/// `page` names WebKitGTK's engine, and checks for people distrust a false name.
fn user_agent(own: &str, page: &str) -> String {
    match page.find("ROBLOX ") {
        Some(app) if !own.is_empty() => format!("{own} {}", &page[app..]),
        _ => page.to_string(),
    }
}

impl Surface {
    fn fill_window(&self) {
        let mut area = RECT::default();
        unsafe {
            let _ = GetClientRect(self.window, &mut area);
            let _ = self.controller.SetBounds(area);
        }
    }

    /// A view made in a hidden window stays hidden when the window is shown.
    fn show_view(&self, visible: bool) {
        unsafe {
            let _ = self.controller.SetIsVisible(visible);
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wide: WPARAM,
    long: LPARAM,
) -> LRESULT {
    let surface = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Surface;
    match message {
        WM_SIZE => {
            if let Some(surface) = surface.as_ref() {
                surface.fill_window();
            }
        }
        WM_MOVE => {
            if let Some(surface) = surface.as_ref() {
                let _ = surface.controller.NotifyParentWindowPositionChanged();
            }
        }
        WM_DESTROY => {
            SetWindowLongPtrW(window, GWLP_USERDATA, 0);
            if !surface.is_null() {
                drop(Rc::from_raw(surface));
            }
            // Popups have an owner; the page's own window has none.
            if GetWindow(window, GW_OWNER).is_err() {
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(window, message, wide, long)
}

unsafe fn create_window(title: &str, owner: Option<HWND>) -> Result<HWND> {
    let module = GetModuleHandleW(None)?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_procedure),
        hInstance: module.into(),
        lpszClassName: w!("TophatWebPage"),
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    };
    // Fails for the second window, whose class exists already.
    RegisterClassW(&class);
    let (width, height) = if owner.is_some() {
        (900, 720)
    } else {
        (1100, 760)
    };
    CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        w!("TophatWebPage"),
        &HSTRING::from(title),
        WS_OVERLAPPEDWINDOW,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        width,
        height,
        owner,
        None,
        Some(module.into()),
        None,
    )
}

impl App {
    fn show_domain(&self, surface: &Surface) {
        if self.page.borrow().domain_as_title {
            if let Some(host) =
                allowed_host(&address(&surface.view)).filter(|host| !host.is_empty())
            {
                let _ = unsafe { SetWindowTextW(surface.window, &HSTRING::from(host)) };
            }
        }
    }

    fn apply(&self, command: Command) {
        let Some(surface) = self.main.borrow().clone() else {
            return;
        };
        unsafe {
            match command {
                Command::Open(_) => {}
                Command::Title(title) => {
                    let _ = SetWindowTextW(surface.window, &HSTRING::from(title));
                }
                Command::Run(script) => {
                    let host = allowed_host(&address(&surface.view));
                    if host.is_some_and(|host| is_roblox_host(&host)) {
                        let _ = surface.view.ExecuteScript(&HSTRING::from(script), None);
                    }
                }
                Command::Visible(visible) => {
                    let _ = ShowWindow(surface.window, if visible { SW_SHOW } else { SW_HIDE });
                    surface.show_view(visible);
                    if visible {
                        let _ = SetForegroundWindow(surface.window);
                    }
                }
                Command::DomainAsTitle(shown) => {
                    self.page.borrow_mut().domain_as_title = shown;
                    self.show_domain(&surface);
                }
            }
        }
    }

    unsafe fn configure(self: &Rc<App>, surface: &Rc<Surface>, is_popup: bool) -> Result<()> {
        let view = &surface.view;
        let settings = view.Settings()?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        let agent: ICoreWebView2Settings2 = settings.cast()?;
        let edge = take(|value| agent.UserAgent(value));
        let name = user_agent(&edge, &self.page.borrow().user_agent);
        agent.SetUserAgent(&HSTRING::from(name))?;
        let own: ICoreWebView2Settings4 = settings.cast()?;
        own.SetIsPasswordAutosaveEnabled(false)?;
        own.SetIsGeneralAutofillEnabled(false)?;
        for script in [HANDLERS, BRIDGE] {
            view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), None)?;
        }

        let mut token = 0;
        view.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else {
                    return Ok(());
                };
                if allowed_host(&take(|value| arguments.Uri(value))).is_none() {
                    tell("blocked a link that is not a secure web page".to_string());
                    arguments.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let (app, target) = (self.clone(), Rc::downgrade(surface));
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |view, arguments| {
                let (Some(view), Some(arguments)) = (view, arguments) else {
                    return Ok(());
                };
                let host = allowed_host(&address(&view)).unwrap_or_default();
                let mut worked = windows::core::BOOL(0);
                arguments.IsSuccess(&mut worked)?;
                if worked.as_bool() {
                    if !host.is_empty() {
                        tell(format!("loaded a page from {host}"));
                    }
                } else {
                    let mut error = COREWEBVIEW2_WEB_ERROR_STATUS(0);
                    arguments.WebErrorStatus(&mut error)?;
                    tell(format!(
                        "could not load a page from {host} (code {})",
                        error.0
                    ));
                }
                if let (false, Some(surface)) = (is_popup, target.upgrade()) {
                    app.show_domain(&surface);
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|view, arguments| {
                let (Some(view), Some(arguments)) = (view, arguments) else {
                    return Ok(());
                };
                // Who wrote it, which may be another page than the current one.
                let host = allowed_host(&take(|value| arguments.Source(value))).unwrap_or_default();
                let message = take(|value| arguments.TryGetWebMessageAsString(value));
                if !is_roblox_host(&host) || message.is_empty() || message.len() > MAXIMUM_MESSAGE {
                    tell("ignored a message from a web page".to_string());
                    return Ok(());
                }
                let answer = challenge_callback(&message);
                send(&Event::Message(message));
                if let Some(script) = answer {
                    view.ExecuteScript(&HSTRING::from(script), None)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let (app, owner) = (self.clone(), surface.window);
        view.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, arguments| {
                let Some(arguments) = arguments else {
                    return Ok(());
                };
                arguments.SetHandled(true)?;
                if allowed_host(&take(|value| arguments.Uri(value))).is_none() {
                    tell("blocked a link that is not a secure web page".to_string());
                    return Ok(());
                }
                let deferral = arguments.GetDeferral()?;
                app.open(
                    Some(owner),
                    Box::new(move |surface| {
                        if let Ok(surface) = &surface {
                            arguments.SetNewWindow(&surface.view)?;
                            let _ = ShowWindow(surface.window, SW_SHOW);
                            surface.show_view(true);
                        }
                        deferral.Complete()
                    }),
                )
            })),
            &mut token,
        )?;
        let window = surface.window;
        view.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))
            })),
            &mut token,
        )?;
        view.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(|_, _| {
                tell("the web engine stopped; press F5 in the window to reload".to_string());
                Ok(())
            })),
            &mut token,
        )?;
        // Otherwise a visitor could go on in spite of a wrong certificate.
        if let Ok(view) = view.cast::<ICoreWebView2_14>() {
            view.add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(|_, arguments| {
                    match arguments {
                        Some(arguments) => {
                            arguments.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)
                        }
                        None => Ok(()),
                    }
                })),
                &mut token,
            )?;
        }
        Ok(())
    }

    /// Creates a window and its web view, which takes a while.
    unsafe fn open(
        self: &Rc<App>,
        owner: Option<HWND>,
        done: Box<dyn FnOnce(Result<Rc<Surface>>) -> Result<()>>,
    ) -> Result<()> {
        let title = match self.page.borrow().title.as_str() {
            "" => "Roblox".to_string(),
            title => title.to_string(),
        };
        let window = create_window(&title, owner)?;
        let app = self.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                let surface = result.and_then(|()| {
                    let controller = controller.ok_or_else(windows::core::Error::empty)?;
                    let surface = Rc::new(Surface {
                        window,
                        view: controller.CoreWebView2()?,
                        controller,
                    });
                    app.configure(&surface, owner.is_some())?;
                    // The window's share, given back when it is destroyed.
                    SetWindowLongPtrW(
                        window,
                        GWLP_USERDATA,
                        Rc::into_raw(surface.clone()) as isize,
                    );
                    surface.fill_window();
                    Ok(surface)
                });
                if surface.is_err() {
                    let _ = DestroyWindow(window);
                }
                done(surface)
            },
        ));
        // All cookies stay in memory.
        let environment: ICoreWebView2Environment10 = self.environment.cast()?;
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        options.SetIsInPrivateModeEnabled(true)?;
        environment.CreateCoreWebView2ControllerWithOptions(window, &options, &handler)
    }

    unsafe fn show(self: &Rc<App>) -> Result<()> {
        let app = self.clone();
        self.open(
            None,
            Box::new(move |surface| {
                let surface = surface
                    .inspect_err(|error| fail(&format!("WebView2 opened no page: {error}")))?;
                *app.main.borrow_mut() = Some(surface.clone());
                let page = app.page.borrow().clone();
                if let Some(value) = &page.cookie {
                    let cookies = surface.view.cast::<ICoreWebView2_2>()?.CookieManager()?;
                    let cookie = cookies.CreateCookie(
                        w!(".ROBLOSECURITY"),
                        &HSTRING::from(value),
                        w!(".roblox.com"),
                        w!("/"),
                    )?;
                    cookie.SetIsSecure(true)?;
                    cookie.SetIsHttpOnly(true)?;
                    cookie.SetSameSite(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX)?;
                    cookies.AddOrUpdateCookie(&cookie)?;
                }
                if page.visible {
                    app.apply(Command::Visible(true));
                }
                surface.view.Navigate(&HSTRING::from(&page.url))
            }),
        )
    }
}

fn fail(error: &str) {
    send(&Event::Failed(error.to_string()));
    unsafe { PostQuitMessage(1) };
}

unsafe fn start(page: Page, app: Rc<RefCell<Option<Rc<App>>>>) -> Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let folder = RuntimePaths::from_environment(&ProcessEnvironment, None)
        .cache_root
        .join("web");
    let options = CoreWebView2EnvironmentOptions::default();
    // Edge's lists name verification providers; the Linux window allows them too.
    options.set_enable_tracking_prevention(false);
    if let Some((host, port)) = crate::http::proxy() {
        options.set_additional_browser_arguments(format!("--proxy-server=http://{host}:{port}"));
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |result, environment| {
            let environment =
                result.and_then(|()| environment.ok_or_else(windows::core::Error::empty));
            let environment = environment
                .inspect_err(|error| fail(&format!("WebView2 did not start: {error}")))?;
            let created = Rc::new(App {
                environment,
                page: RefCell::new(page),
                main: RefCell::new(None),
            });
            *app.borrow_mut() = Some(created.clone());
            created
                .show()
                .inspect_err(|error| fail(&format!("WebView2 is too old: {error}")))
        },
    ));
    CreateCoreWebView2EnvironmentWithOptions(
        PCWSTR::null(),
        &HSTRING::from(folder.as_os_str()),
        &options,
        &handler,
    )
}

/// The whole life of the web window process.
pub fn run() -> std::result::Result<(), String> {
    // A windowed program has no other place to say it.
    std::panic::set_hook(Box::new(|panic| {
        send(&Event::Failed(format!("the web window crashed: {panic}")));
    }));
    let mut lines = BufReader::new(std::io::stdin()).lines();
    let first = lines
        .next()
        .and_then(std::result::Result::ok)
        .and_then(|line| serde_json::from_str(&line).ok());
    let Some(Command::Open(page)) = first else {
        return Err("web-window is only started by Tophat itself".to_string());
    };
    let app = Rc::new(RefCell::new(None));
    if let Err(error) = unsafe { start(page, app.clone()) } {
        send(&Event::Failed(format!(
            "web pages need Microsoft Edge WebView2, which is missing or broken ({error})"
        )));
        return Ok(());
    }
    let mut message = MSG::default();
    // Creates this thread's queue before anything is posted to it.
    let _ = unsafe { PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE) };
    let thread = unsafe { GetCurrentThreadId() };
    std::thread::spawn(move || loop {
        let line = lines.next().and_then(std::result::Result::ok);
        let command = line
            .as_ref()
            .and_then(|line| serde_json::from_str::<Command>(line).ok());
        let long = match (&line, command) {
            // The game closed the page or ended.
            (None, _) => 0,
            (_, Some(command)) => Box::into_raw(Box::new(command)) as isize,
            _ => continue,
        };
        let _ = unsafe { PostThreadMessageW(thread, DELIVER, WPARAM(0), LPARAM(long)) };
        if long == 0 {
            return;
        }
    });
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if message.hwnd.is_invalid() && message.message == DELIVER {
            if message.lParam.0 == 0 {
                break;
            }
            let command = unsafe { Box::from_raw(message.lParam.0 as *mut Command) };
            let current = app.borrow().clone();
            if let Some(current) = current {
                current.apply(*command);
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_hear_of_the_real_engine_and_of_the_app() {
        let edge = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                    (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
        let app = "ROBLOX Android App 2.749.1427 Tablet Hybrid()";
        let page = format!("Mozilla/5.0 AppleWebKit/605.1.15 (KHTML, like Gecko)  {app}");
        assert_eq!(user_agent(edge, &page), format!("{edge} {app}"));
        assert_eq!(user_agent("", &page), page);
    }
}
