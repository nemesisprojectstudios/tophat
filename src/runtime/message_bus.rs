// SPDX-License-Identifier: Apache-2.0

//! Answers what Roblox's scripts ask the Android app over its message bus,
//! ported from Nightcap's roblox_message_bus_request_bridge.cc and the bridges
//! built on it. A script waits for as long as nobody answers.
//!
//! Requests can hold account data, so only the names of protocols are logged.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use serde_json::{json, Value};

use super::guest::GuestLibrary;
use super::jni_ffi::{JValue, JniEnv};
use super::jni_runtime::JniRuntime;
use super::jnivm::FieldValue;
use super::{games, session, web_pages, web_protocol};
use crate::elfid::ElfFile;
use crate::logger::{info, warn};

type Env = *mut JniEnv;
type Object = *mut c_void;

const PREFIX: &str = "Java_com_roblox_universalapp_messagebus_MessageBus_";
const BUS_CLASS: &str = "com/roblox/universalapp/messagebus/MessageBus";
const RAW_CALLBACK: &str = "com/roblox/universalapp/messagebus/RawCallback";
const HANDLER: &str = "com/roblox/universalapp/messagebus/RequestHandlerRaw";
const ASYNC_HANDLER: &str = "com/roblox/universalapp/messagebus/RequestHandlerAsyncRaw";
const WEB_PROTOCOL: &str = "com/roblox/protocols/webview/WebViewProtocol";
const COOKIE_HANDLER: &str = "com/roblox/universalapp/cookie/JNICookieProtocol$OnSetCookieHandler";
const ENDPOINT: &str = "tophatEndpoint";
const MAXIMUM_REQUEST: usize = 64 * 1024;
const INVALID_REQUEST: i32 = 13;

const PERMISSION_METHODS: [&str; 5] = [
    "SupportsPermissions",
    "HasPermissions",
    "PermissionsRequest",
    "ShouldShowPermissionUpsell",
    "ShouldShowRequestPermissionRationale",
];

#[derive(Clone, Debug, PartialEq)]
enum Question {
    /// An index into `PERMISSION_METHODS`.
    Permissions(usize),
    CallState,
    /// Answers that never depend on the request.
    Fixed(String),
    OpenWebPage,
    ChangeWebPage,
    CloseWebPage,
    JoinGame,
}

struct Endpoint {
    question: Question,
    protocol: String,
    method: String,
    logged: AtomicBool,
}

type Subscribe = unsafe extern "sysv64" fn(Env, Object, Object, Object, Object, u8) -> Object;
type SubscribeRaw = unsafe extern "sysv64" fn(Env, Object, Object, Object, u8) -> Object;
type SetHandler = unsafe extern "sysv64" fn(Env, Object, Object, Object, Object);
type Publish = unsafe extern "sysv64" fn(Env, Object, Object, Object, Object, i32, Object);
type Respond = unsafe extern "sysv64" fn(Env, Object, Object, Object);
type GetString = unsafe extern "sysv64" fn(Env, Object) -> Object;
type GetLast = unsafe extern "sysv64" fn(Env, Object, Object) -> Object;
type GetMessageId = unsafe extern "sysv64" fn(Env, Object, Object, Object) -> Object;

struct Bus {
    jni: JniRuntime,
    object: usize,
    publish: Publish,
    respond: Respond,
    last: Option<GetLast>,
    endpoints: Vec<Endpoint>,
}

// The Java objects are never freed, and Roblox's bus takes calls from any thread.
unsafe impl Send for Bus {}
unsafe impl Sync for Bus {}

static BUS: OnceLock<Bus> = OnceLock::new();

/// The answer to a permission question, and its error code. Android shows a
/// dialog for these; here only the network and the microphone are open to it.
fn permissions(method: usize, request: Option<&str>, has_microphone: bool) -> (Value, i32) {
    const MICROPHONE: &str = "MICROPHONE_ACCESS";
    const LOCAL_NETWORK: &str = "LOCAL_NETWORK";
    let hidden =
        |features: Value| json!({"upsellStatus": "HIDE", "hiddenUpsellPermissions": features});
    let request = request
        .and_then(|request| serde_json::from_str::<Value>(request).ok())
        .filter(Value::is_object);
    if method == 0 {
        return match request {
            Some(_) => (json!({"permissions": [MICROPHONE, LOCAL_NETWORK]}), 0),
            None => (json!({"permissions": []}), INVALID_REQUEST),
        };
    }
    let features: Option<Vec<String>> = request
        .as_ref()
        .and_then(|request| request.get("permissions"))
        .and_then(|features| serde_json::from_value(features.clone()).ok());
    let is_upsell = method >= 3;
    match features {
        Some(features) if is_upsell => (hidden(json!(features)), 0),
        Some(mut features) => {
            features.retain(|feature| {
                feature != LOCAL_NETWORK && (feature != MICROPHONE || !has_microphone)
            });
            let status = if features.is_empty() {
                "AUTHORIZED"
            } else {
                "DENIED"
            };
            (json!({"status": status, "missingPermissions": features}), 0)
        }
        None if is_upsell => (hidden(json!([MICROPHONE])), INVALID_REQUEST),
        None => (
            json!({"status": "DENIED", "missingPermissions": [MICROPHONE]}),
            INVALID_REQUEST,
        ),
    }
}

impl Endpoint {
    fn answer(&self, request: Option<&str>) -> (String, i32) {
        let request = request.filter(|request| request.len() <= MAXIMUM_REQUEST);
        match &self.question {
            Question::Permissions(method) => {
                let (answer, code) =
                    permissions(*method, request, super::voice_chat::microphone_enabled());
                (answer.to_string(), code)
            }
            Question::CallState => (
                json!({"status": "Idle", "muted": true, "camEnabled": false}).to_string(),
                0,
            ),
            Question::Fixed(answer) => (answer.clone(), 0),
            // Events, which `reply` handles.
            Question::OpenWebPage
            | Question::ChangeWebPage
            | Question::CloseWebPage
            | Question::JoinGame => (String::new(), 0),
        }
    }

    fn log_once(&self) {
        if !self.logged.swap(true, Ordering::Relaxed) {
            info(&format!(
                "Roblox asked for {}.{}",
                self.protocol, self.method
            ));
        }
    }
}

impl Bus {
    fn endpoint(&self, handler: Object) -> Option<&Endpoint> {
        self.endpoints
            .get(self.jni.int_field(handler, ENDPOINT)? as usize)
    }

    unsafe fn argument(&self, args: *const JValue, index: usize) -> Object {
        if args.is_null() {
            std::ptr::null_mut()
        } else {
            (*args.add(index)).l
        }
    }

    /// Publishes an answer. Newer requests carry an ID and also get it directly.
    unsafe fn reply(&self, env: Env, handler: Object, request: Object, id: Object) -> Option<()> {
        let endpoint = self.endpoint(handler)?;
        endpoint.log_once();
        let request = self.jni.string(request);
        let event = request.as_deref().unwrap_or_default();
        match endpoint.question {
            Question::OpenWebPage => web_pages::open_from_bus(event),
            Question::ChangeWebPage => web_pages::change_from_bus(event),
            Question::CloseWebPage => web_pages::close(),
            Question::JoinGame => games::request_from_bus(event),
            _ => {}
        }
        let (answer, code) = endpoint.answer(request.as_deref());
        if answer.is_empty() {
            return Some(());
        }
        let string = |text: &str| self.jni.new_string(text).ok();
        let bus = self.object as Object;
        let answer = string(&answer)?;
        (self.publish)(
            env,
            bus,
            string(&endpoint.protocol)?,
            string(&endpoint.method)?,
            answer,
            code,
            string("{}")?,
        );
        if !id.is_null() {
            (self.respond)(env, bus, id, answer);
        }
        if self.jni.take_exception() {
            warn(&format!(
                "Roblox raised an exception over {}.{}",
                endpoint.protocol, endpoint.method
            ));
        }
        Some(())
    }
}

/// The last request to join a game. Roblox does not repeat one it sent while
/// it was still leaving another game.
pub fn last_launch() -> Option<String> {
    let bus = BUS.get()?;
    let launch = bus
        .endpoints
        .iter()
        .find(|endpoint| endpoint.question == Question::JoinGame)?;
    let env = bus.jni.attach_current_thread().ok()?;
    let id = bus.jni.new_string(&launch.method).ok()?;
    let last = unsafe { (bus.last?)(env, std::ptr::null_mut(), id) };
    (!bus.jni.take_exception())
        .then(|| bus.jni.string(last))
        .flatten()
        .filter(|last| !last.is_empty())
}

unsafe extern "sysv64" fn run_callback(
    env: *mut JniEnv,
    handler: Object,
    args: *const JValue,
) -> JValue {
    if let Some(bus) = BUS.get() {
        bus.reply(env, handler, bus.argument(args, 0), std::ptr::null_mut());
    }
    JValue::zero()
}

unsafe extern "sysv64" fn run_async(
    env: *mut JniEnv,
    handler: Object,
    args: *const JValue,
) -> JValue {
    if let Some(bus) = BUS.get() {
        bus.reply(env, handler, bus.argument(args, 0), bus.argument(args, 1));
    }
    JValue::zero()
}

unsafe extern "sysv64" fn run_direct(
    _: *mut JniEnv,
    handler: Object,
    args: *const JValue,
) -> JValue {
    let answer = BUS.get().and_then(|bus| {
        let endpoint = bus.endpoint(handler)?;
        endpoint.log_once();
        let request = bus.jni.string(bus.argument(args, 0));
        bus.jni
            .new_string(&endpoint.answer(request.as_deref()).0)
            .ok()
    });
    JValue {
        l: answer.unwrap_or(std::ptr::null_mut()),
    }
}

enum Kind {
    /// Both the older broadcast request and the newer one with an ID.
    Request,
    Direct,
    Event,
    /// An event whose method is already its full message ID.
    NamedEvent,
}

struct Entries {
    subscribe: Subscribe,
    subscribe_raw: SubscribeRaw,
    set_async: SetHandler,
    set_direct: SetHandler,
    message_id: GetMessageId,
    publish: Publish,
    respond: Respond,
}

fn entries(guest: &GuestLibrary, elf: &ElfFile) -> Result<Option<Entries>, String> {
    macro_rules! entry {
        ($name:literal, $type:ty) => {{
            let symbol = format!("{PREFIX}{}", $name);
            match guest.entry_point(elf, &symbol)? {
                Some(address) => unsafe { std::mem::transmute::<u64, $type>(address) },
                None => {
                    warn(&format!(
                        "Roblox does not export {symbol}; requests stay unanswered"
                    ));
                    return Ok(None);
                }
            }
        }};
    }
    Ok(Some(Entries {
        subscribe: entry!("doSubscribeProtocolMethodRequestRaw", Subscribe),
        subscribe_raw: entry!("doSubscribeRaw", SubscribeRaw),
        set_async: entry!("setRequestHandlerAsyncRaw", SetHandler),
        set_direct: entry!("setRequestHandlerRaw", SetHandler),
        message_id: entry!("getMessageId", GetMessageId),
        publish: entry!("publishProtocolMethodResponseRaw", Publish),
        respond: entry!("callResponseHandlerRaw", Respond),
    }))
}

/// Names Roblox chose for a protocol, or none if it lacks one of them.
fn names<const N: usize>(
    guest: &GuestLibrary,
    elf: &ElfFile,
    class: &str,
    getters: [&str; N],
) -> Result<Option<[String; N]>, String> {
    let env = guest.jni().attach_current_thread()?;
    let receiver = guest.class(class)?;
    let mut names = [const { String::new() }; N];
    for (name, getter) in names.iter_mut().zip(getters) {
        let symbol = format!("Java_{}_{getter}", class.replace('/', "_"));
        let Some(address) = guest.entry_point(elf, &symbol)? else {
            warn(&format!("Roblox does not export {symbol}; skipped"));
            return Ok(None);
        };
        let get: GetString = unsafe { std::mem::transmute(address) };
        match guest.jni().string(unsafe { get(env, receiver) }) {
            Some(value) if !value.is_empty() => *name = value,
            _ => return Ok(None),
        }
    }
    Ok(Some(names))
}

unsafe extern "sysv64" fn on_set_cookie(_: Env, _: Object, args: *const JValue) -> JValue {
    if let (Some(bus), false) = (BUS.get(), args.is_null()) {
        for cookie in bus.jni.string_array((*args).l) {
            session::store_cookie(&cookie);
        }
    }
    JValue::zero()
}

/// Connects web pages and names their methods: available, open, change, close.
fn web_entries(
    guest: &GuestLibrary,
    elf: &ElfFile,
    entries: &Entries,
) -> Result<Option<(String, [String; 4])>, String> {
    let getters = [
        "getProtocolName",
        "getIsAvailableId",
        "getOpenWindowId",
        "getMutateWindowId",
        "getCloseWindowId",
        "getHandleWindowCloseId",
    ];
    let Some([protocol, available, open, change, close, closed]) =
        names(guest, elf, WEB_PROTOCOL, getters)?
    else {
        return Ok(None);
    };
    macro_rules! entry {
        ($symbol:expr, $type:ty) => {
            match guest.entry_point(elf, &$symbol)? {
                Some(address) => unsafe { std::mem::transmute::<u64, $type>(address) },
                None => {
                    warn(&format!("Roblox does not export {}; no web pages", $symbol));
                    return Ok(None);
                }
            }
        };
    }
    const ENGINE: &str = "com/roblox/engine/jni/NativeGLInterface";
    type Three = unsafe extern "sysv64" fn(Env, Object, Object);
    type Four = unsafe extern "sysv64" fn(Env, Object, Object, Object);
    type Five = unsafe extern "sysv64" fn(Env, Object, Object, Object, Object);
    let publish = entry!(format!("{PREFIX}publishRaw"), Four);
    let focus = entry!(
        format!(
            "Java_{}_nativeBroadcastEventWithNamespace",
            ENGINE.replace('/', "_")
        ),
        Five
    );
    let page_message = entry!(
        format!(
            "Java_{}_signalJavascriptCallback",
            WEB_PROTOCOL.replace('/', "_")
        ),
        Three
    );
    let jni = guest.jni();
    let env = jni.attach_current_thread()?;
    let id = unsafe {
        (entries.message_id)(
            env,
            guest.class(BUS_CLASS)?,
            jni.new_string(&protocol)?,
            jni.new_string(&closed)?,
        )
    };
    web_pages::connect(web_pages::Entries {
        jni: jni.clone(),
        bus: jni.singleton_object(BUS_CLASS)?,
        publish,
        closed_message: jni
            .string(id)
            .ok_or("WebViewProtocol has no close message")?,
        engine_class: guest.class(ENGINE)?,
        focus,
        protocol_class: guest.class(WEB_PROTOCOL)?,
        page_message,
    });
    Ok(Some((protocol, [available, open, change, close])))
}

/// Must run before Roblox's app starts asking.
pub fn install(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    let Some(entries) = entries(guest, elf)? else {
        return Ok(());
    };
    let mut requests: Vec<(Kind, String, String, Question)> = PERMISSION_METHODS
        .iter()
        .enumerate()
        .map(|(index, method)| {
            let question = Question::Permissions(index);
            (
                Kind::Request,
                "PermissionsProtocol".to_string(),
                method.to_string(),
                question,
            )
        })
        .collect();
    requests.push((
        Kind::Request,
        "Call".to_string(),
        "getCallState".to_string(),
        Question::CallState,
    ));
    // There is no Google Play here to vouch for the device, and Tophat says so.
    if let Some([protocol, available, token, support_key, token_key, result_key]) = names(
        guest,
        elf,
        "com/roblox/universalapp/account/JNIAccountProtocol",
        [
            "getProtocolName",
            "getDeviceIntegrityAvailableMethodName",
            "getGetIntegrityTokenMethodName",
            "getSupportKey",
            "getTokenKey",
            "getResultKey",
        ],
    )? {
        let unsupported = json!({support_key: false}).to_string();
        let no_token = json!({token_key: "", result_key: "TOKEN_PROVIDER_UNINITIALIZED"});
        let protocol_name = protocol.clone();
        requests.push((
            Kind::Direct,
            protocol_name,
            available,
            Question::Fixed(unsupported),
        ));
        requests.push((
            Kind::Direct,
            protocol,
            token,
            Question::Fixed(no_token.to_string()),
        ));
    }
    if let Some([launch]) = names(
        guest,
        elf,
        "com/roblox/universalapp/experience/JNIExperienceProtocol",
        ["getLaunchId"],
    )? {
        let protocol = "ExperienceProtocol".to_string();
        requests.push((Kind::NamedEvent, protocol, launch, Question::JoinGame));
    }
    let web = web_entries(guest, elf, &entries)?;
    if let Some((protocol, methods)) = &web {
        let [available, open, change, close] = methods.clone();
        let answer = json!({"available": true}).to_string();
        for (kind, method, question) in [
            (Kind::Direct, available, Question::Fixed(answer)),
            (Kind::Event, open, Question::OpenWebPage),
            (Kind::Event, change, Question::ChangeWebPage),
            (Kind::Event, close, Question::CloseWebPage),
        ] {
            requests.push((kind, protocol.clone(), method, question));
        }
    }

    let jni = guest.jni();
    let env = jni.attach_current_thread()?;
    let object = jni.singleton_object(BUS_CLASS)?;
    let one = "(Ljava/lang/String;)V";
    let two = "(Ljava/lang/String;Ljava/lang/String;)V";
    let direct = "(Ljava/lang/String;)Ljava/lang/String;";
    jni.register_method_handler(RAW_CALLBACK, "run", one, false, run_callback)?;
    jni.register_method_handler(ASYNC_HANDLER, "run", two, false, run_async)?;
    jni.register_method_handler(HANDLER, "run", direct, false, run_direct)?;
    let cookies = "([Ljava/lang/String;Ljava/lang/String;)V";
    jni.register_method_handler(COOKIE_HANDLER, "onSetCookie", cookies, false, on_set_cookie)?;

    let (kinds, endpoints): (Vec<_>, Vec<_>) = requests
        .into_iter()
        .map(|(kind, protocol, method, question)| {
            let endpoint = Endpoint {
                question,
                protocol,
                method,
                logged: AtomicBool::new(false),
            };
            (kind, endpoint)
        })
        .unzip();
    let last = guest
        .entry_point(elf, &format!("{PREFIX}getLastRaw"))?
        .map(|address| unsafe { std::mem::transmute::<u64, GetLast>(address) });
    let bus = BUS.get_or_init(|| Bus {
        jni: jni.clone(),
        object: object as usize,
        publish: entries.publish,
        respond: entries.respond,
        last,
        endpoints,
    });

    let handler = |class: &str, index: usize| -> Result<Object, String> {
        let handler = jni.allocate_object(class)?;
        jni.set_field(handler, class, ENDPOINT, FieldValue::Int(index as i32))?;
        Ok(handler)
    };
    for (index, (kind, endpoint)) in kinds.iter().zip(&bus.endpoints).enumerate() {
        let protocol = jni.new_string(&endpoint.protocol)?;
        let method = jni.new_string(&endpoint.method)?;
        unsafe {
            match kind {
                Kind::Request => {
                    let callback = handler(RAW_CALLBACK, index)?;
                    (entries.subscribe)(env, object, protocol, method, callback, 0);
                    let handler = handler(ASYNC_HANDLER, index)?;
                    (entries.set_async)(env, object, protocol, method, handler);
                }
                Kind::Direct => {
                    let handler = handler(HANDLER, index)?;
                    (entries.set_direct)(env, object, protocol, method, handler);
                }
                Kind::NamedEvent => {
                    let callback = handler(RAW_CALLBACK, index)?;
                    (entries.subscribe_raw)(env, object, method, callback, 0);
                }
                Kind::Event => {
                    let id = (entries.message_id)(env, guest.class(BUS_CLASS)?, protocol, method);
                    let callback = handler(RAW_CALLBACK, index)?;
                    (entries.subscribe_raw)(env, object, id, callback, 0);
                }
            }
        }
        if jni.take_exception() {
            warn(&format!(
                "Roblox refused the handler for {}.{}",
                endpoint.protocol, endpoint.method
            ));
        }
    }
    if web.is_some() {
        web_protocol::start(guest, elf)?;
        guest.call_if_present(
            elf,
            "Java_com_roblox_universalapp_cookie_JNICookieProtocol_updateOnSetCookieHandler",
            jni.singleton_object("com/roblox/universalapp/cookie/JNICookieProtocol")?,
            &[jni.singleton_object(COOKIE_HANDLER)?],
        )?;
    }
    info(&format!(
        "Answering {} kinds of Roblox app requests",
        kinds.len()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_network_is_permitted() {
        let ask = |method, request| permissions(method, Some(request), false);
        assert_eq!(
            ask(1, r#"{"permissions":["LOCAL_NETWORK"]}"#),
            (json!({"status": "AUTHORIZED", "missingPermissions": []}), 0)
        );
        assert_eq!(
            ask(2, r#"{"permissions":["LOCAL_NETWORK","CAMERA_ACCESS"]}"#),
            (
                json!({"status": "DENIED", "missingPermissions": ["CAMERA_ACCESS"]}),
                0
            )
        );
        assert_eq!(
            ask(3, r#"{"permissions":["CONTACTS_ACCESS"]}"#).0["upsellStatus"],
            "HIDE"
        );
        let microphone = Some(r#"{"permissions":["MICROPHONE_ACCESS"]}"#);
        for (enabled, status) in [(true, "AUTHORIZED"), (false, "DENIED")] {
            assert_eq!(permissions(1, microphone, enabled).0["status"], status);
        }
        assert_eq!(ask(0, "{}").1, 0);
        for bad in ["", "[]", r#"{"permissions":[1]}"#, "{}"] {
            let (answer, code) = ask(1, bad);
            assert_eq!(
                (answer["status"].as_str(), code),
                (Some("DENIED"), INVALID_REQUEST)
            );
        }
    }
}
