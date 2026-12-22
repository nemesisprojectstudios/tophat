// SPDX-License-Identifier: Apache-2.0

//! Web windows games and Roblox's menus open through its BrowserService, ported
//! from Nightcap's roblox_browser_service_bridge.cc. Roblox announces them by
//! setting items in a memory store the app listens to.

use std::ffi::c_void;

use serde_json::Value;

use super::guest::GuestLibrary;
use super::jni_ffi::{JValue, JniEnv};
use super::jni_runtime::JniRuntime;
use super::jnivm::FieldValue;
use super::web_pages::{self, Request, Source};
use crate::elfid::ElfFile;
use crate::logger::warn;

const STORE: &str = "com/roblox/engine/jni/memstorage/MemStorage";
const CALLBACK: &str = "com/roblox/engine/jni/memstorage/Callback";
const ITEM: &str = "tophatItem";
const MAXIMUM_PAYLOAD: usize = 64 * 1024;
const ITEMS: [&str; 4] = [
    "BrowserService.OpenBrowserWindow",
    "BrowserService.CloseBrowserWindow",
    "BrowserService.SendCommand",
    "BrowserService.ExecuteJavaScript",
];

type Env = *mut JniEnv;
type Object = *mut c_void;

static JNI: std::sync::OnceLock<JniRuntime> = std::sync::OnceLock::new();

fn open(address: &str, options: &Value) {
    let flag = |name: &str, default| options[name].as_bool().unwrap_or(default);
    let request = Request {
        address: address.to_string(),
        title: options["title"].as_str().unwrap_or_default().to_string(),
        visible: flag("visible", true),
        domain_as_title: flag("showDomainAsTitle", false),
    };
    web_pages::open(request, Source::BrowserService);
}

fn command(payload: &str) {
    let Ok(command) = serde_json::from_str::<Value>(payload) else {
        return warn("Roblox sent a browser command Tophat cannot read");
    };
    match (command["command"].as_str(), command["url"].as_str()) {
        (Some("open"), Some(address)) => open(address, &command),
        (Some("config"), _) => web_pages::change(
            command["title"].as_str(),
            command["visible"].as_bool(),
            None,
        ),
        _ => warn("Roblox sent an unknown browser command"),
    }
}

unsafe extern "sysv64" fn on_item_set(_: Env, callback: Object, args: *const JValue) -> JValue {
    let (Some(jni), false) = (JNI.get(), args.is_null()) else {
        return JValue::zero();
    };
    let payload = jni.string((*args).l).unwrap_or_default();
    if payload.len() <= MAXIMUM_PAYLOAD {
        match jni.int_field(callback, ITEM) {
            Some(0) => open(&payload, &Value::Null),
            Some(1) => web_pages::close(),
            Some(2) => command(&payload),
            Some(3) => web_pages::run_script(&payload),
            _ => {}
        }
    }
    JValue::zero()
}

/// Must run before Roblox's app starts.
pub fn install(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    type Bind = unsafe extern "sysv64" fn(Env, Object, Object, Object) -> Object;
    let entry = |name: &str| {
        let symbol = format!("Java_{}_{name}", STORE.replace('/', "_"));
        guest.entry_point(elf, &symbol)
    };
    let (Some(bind), Some(fire)) = (entry("bind")?, entry("fire")?) else {
        warn("Roblox does not export its memory store; games cannot open web windows");
        return Ok(());
    };
    let bind = unsafe { std::mem::transmute::<u64, Bind>(bind) };
    let jni = guest.jni();
    let _ = JNI.set(jni.clone());
    let signature = "(Ljava/lang/String;)V";
    jni.register_method_handler(CALLBACK, "onItemSet", signature, false, on_item_set)?;
    let env = jni.attach_current_thread()?;
    let store = guest.class(STORE)?;
    for (index, item) in ITEMS.iter().enumerate() {
        let callback = jni.allocate_object(CALLBACK)?;
        jni.set_field(callback, CALLBACK, ITEM, FieldValue::Int(index as i32))?;
        let name = jni.new_string(item)?;
        unsafe { bind(env, store, name, callback) };
        if jni.take_exception() {
            warn(&format!("Roblox refused to announce {item}"));
        }
    }
    web_pages::connect_store(web_pages::Store {
        jni: jni.clone(),
        class: store,
        fire: unsafe { std::mem::transmute::<u64, web_pages::Fire>(fire) },
    });
    Ok(())
}
