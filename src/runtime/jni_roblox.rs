// SPDX-License-Identifier: Apache-2.0

//! Non-sensitive Nightcap-compatible JNI results for the pseudo-Java runtime.
//!
//! Identity, attestation, audio and graphics methods are deliberately not
//! implemented here. They keep the existing zero/null fallback until their
//! host services have an explicit implementation.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::display_size;
use super::jni_ffi::JValue;
use super::jnivm::{FieldValue, JObjectHandle, ResolvedHandle, Vm};

pub const APP_BRIDGE_LISTENER_CLASS: &str = "com/roblox/engine/jni/OnAppBridgeNotificationListener";
pub const ENGINE_CALLBACK_CLASS: &str = "com/roblox/engine/jni/EngineJavaCallback2";

fn result_type(signature: &str) -> Option<&str> {
    let end = signature.find(')')?;
    Some(&signature[end + 1..])
}

pub(super) fn string_argument(vm: &Vm, args: *const JValue) -> Option<String> {
    if args.is_null() {
        return None;
    }
    let raw = unsafe { (*args).l as u64 };
    let ResolvedHandle::String(string) = vm.resolve_handle(raw)? else {
        return None;
    };
    Some(vm.string(string)?.utf8())
}

fn object_argument(args: *const JValue) -> Option<u64> {
    if args.is_null() {
        return None;
    }
    Some(unsafe { (*args).l as u64 })
}

pub(super) fn receiver_class(vm: &Vm, receiver: u64) -> Option<String> {
    let class = vm.object_class(receiver)?;
    Some(vm.class_name(class)?.to_string())
}

fn string_result(vm: &mut Vm, value: &str) -> Option<FieldValue> {
    Some(FieldValue::Object(
        vm.new_string_utf(value.as_bytes()).get(),
    ))
}

fn set_field(
    vm: &mut Vm,
    class_name: &str,
    object: JObjectHandle,
    name: &str,
    signature: &str,
    value: FieldValue,
) {
    if let Ok(field) = vm.field_id(class_name, name, signature, false) {
        let _ = vm.set_instance_field(object.get(), field, value);
    }
}

fn singleton_result(vm: &mut Vm, class_name: &str) -> Option<FieldValue> {
    let object = vm.singleton_object(class_name)?;
    match class_name {
        "android/view/Surface" => {
            set_field(
                vm,
                class_name,
                object,
                "valid",
                "Z",
                FieldValue::Boolean(true),
            );
            set_field(
                vm,
                class_name,
                object,
                "isValid",
                "Z",
                FieldValue::Boolean(true),
            );
        }
        "android/view/Display" => {
            let size = display_size::display_size();
            set_field(
                vm,
                class_name,
                object,
                "width",
                "I",
                FieldValue::Int(size.width),
            );
            set_field(
                vm,
                class_name,
                object,
                "height",
                "I",
                FieldValue::Int(size.height),
            );
        }
        _ => {}
    }
    Some(FieldValue::Object(object.get()))
}

fn object_class(name: &str, is_static: bool) -> Option<&'static str> {
    match name {
        "currentActivity" | "getActivity" => Some("com/roblox/client/startup/MainGameActivity"),
        "getApplicationContext" if is_static => Some("android/content/Context"),
        "getApplicationContext" => Some("android/app/Application"),
        "getBaseContext" | "getContext" => Some("android/content/Context"),
        "getAssets" | "getAssetManager" => Some("android/content/res/AssetManager"),
        "getResources" => Some("android/content/res/Resources"),
        "getClassLoader" => Some("java/lang/ClassLoader"),
        "getSharedPreferences" => Some("android/content/SharedPreferences"),
        "edit" => Some("android/content/SharedPreferences$Editor"),
        "getPackageManager" => Some("android/content/pm/PackageManager"),
        "getApplicationInfo" => Some("android/content/pm/ApplicationInfo"),
        "getPackageInfo" => Some("android/content/pm/PackageInfo"),
        "getWindow" => Some("android/view/Window"),
        "getWindowManager" => Some("android/view/WindowManager"),
        "getDefaultDisplay" | "getDisplay" => Some("android/view/Display"),
        "getDecorView" | "getRootView" => Some("android/view/View"),
        "getHolder" => Some("android/view/SurfaceHolder"),
        "getSurface" => Some("android/view/Surface"),
        "getMessageBus"
        | "getMessageBusConnection"
        | "connect"
        | "subscribe"
        | "setRequestHandler"
        | "setRequestHandlerRaw"
        | "doSubscribeProtocolMethodResponseRaw"
        | "subscribeProtocolMethodResponseRaw" => {
            Some("com/roblox/universalapp/messagebus/Connection")
        }
        "getTextBoxInfo"
        | "getNativeTextBoxInfo"
        | "getCurrentTextBoxInfo"
        | "nativeGetTextBoxInfo" => Some("com/roblox/engine/jni/model/NativeTextBoxInfo"),
        _ => None,
    }
}

fn current_time_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn nano_time() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as i64
}

fn native_helper_result(vm: &mut Vm, receiver: u64) -> Option<FieldValue> {
    if receiver == 0 {
        return None;
    }
    let class_name = receiver_class(vm, receiver)?;
    for field in ["nativeHelper", "H"] {
        if let Some(FieldValue::Object(existing)) = vm.instance_field_named(receiver, field) {
            if existing != 0 {
                return Some(FieldValue::Object(existing));
            }
        }
    }
    let helper = vm.singleton_object("com/roblox/client/startup/NativeHelper")?;
    for field in ["activity", "a"] {
        vm.set_instance_field_named(
            helper.get(),
            "com/roblox/client/startup/NativeHelper",
            field,
            FieldValue::Object(receiver),
        )
        .ok()?;
    }
    for field in ["nativeHelper", "H"] {
        vm.set_instance_field_named(
            receiver,
            &class_name,
            field,
            FieldValue::Object(helper.get()),
        )
        .ok()?;
    }
    Some(FieldValue::Object(helper.get()))
}

fn dialog_open_result(vm: &mut Vm, receiver: u64) -> Option<FieldValue> {
    if receiver_class(vm, receiver)?
        != "com/roblox/protocols/systemdialog/PlatformSystemDialogHandler"
    {
        return None;
    }
    let current = match vm.instance_field_named(receiver, "nextDialogId") {
        Some(FieldValue::Int(value)) if value > 0 => value,
        _ => 1,
    };
    let next = current.checked_add(1)?;
    vm.set_instance_field_named(
        receiver,
        "com/roblox/protocols/systemdialog/PlatformSystemDialogHandler",
        "nextDialogId",
        FieldValue::Int(next),
    )
    .ok()?;
    Some(FieldValue::Long(current as i64))
}

fn system_service_result(
    vm: &mut Vm,
    name: &str,
    signature: &str,
    args: *const JValue,
) -> Option<FieldValue> {
    if name != "getSystemService" || !signature.starts_with("(Ljava/lang/String;)") {
        return None;
    }
    let service = string_argument(vm, args)?;
    let class_name = match service.as_str() {
        "window" => "android/view/WindowManager",
        "display" => "android/hardware/display/DisplayManager",
        "input_method" => "android/view/inputmethod/InputMethodManager",
        "sensor" => "android/hardware/SensorManager",
        "connectivity" => "android/net/ConnectivityManager",
        "power" => "android/os/PowerManager",
        "audio" => "android/media/AudioManager",
        _ => "java/lang/Object",
    };
    singleton_result(vm, class_name)
}

fn resolved_dark_theme() -> bool {
    std::env::var("MOCKTAIL_RESOLVED_THEME_INTERNAL")
        .ok()
        .as_deref()
        != Some("Light")
}

/// The signed-in user's ID, name and display name, or a guest's.
pub(super) fn account() -> (i64, String, String) {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    if let Some(account) = super::session::known_account() {
        return (account.id, account.name, account.display_name);
    }
    Default::default()
}

/// Names a Roblox app-bridge or data-model notification. The payload can hold
/// account data, so callers must only log its size.
pub fn notification(
    vm: &Vm,
    name: &str,
    signature: &str,
    receiver: u64,
    args: *const JValue,
) -> Option<(String, String)> {
    if signature != "(Ljava/lang/String;Ljava/lang/String;)V" || args.is_null() {
        return None;
    }
    let listener = match name {
        "onAppBridgeNotification" | "onDataModelNotificationCallback" => None,
        "a" => Some(APP_BRIDGE_LISTENER_CLASS),
        "f" => Some(ENGINE_CALLBACK_CLASS),
        _ => return None,
    };
    if listener.is_some_and(|class| receiver_class(vm, receiver).as_deref() != Some(class)) {
        return None;
    }
    let kind = string_argument(vm, args)?;
    let data = string_argument(vm, unsafe { args.add(1) }).unwrap_or_default();
    Some((kind, data))
}

/// The address and title of a web page a Java call asks for, and whether it is
/// an overlay.
#[cfg(target_os = "linux")]
pub fn web_page(
    vm: &Vm,
    name: &str,
    signature: &str,
    receiver: u64,
    args: *const JValue,
) -> Option<(String, String, bool)> {
    if signature != "(Ljava/lang/String;Ljava/lang/String;)V" || args.is_null() {
        return None;
    }
    let first = string_argument(vm, args)?;
    let second = string_argument(vm, unsafe { args.add(1) })?;
    match name {
        "openNativeOverlay" => Some((second, first, true)),
        "openWebActivity"
            if receiver_class(vm, receiver).as_deref()
                == Some("com/roblox/client/startup/MainGameActivity") =>
        {
            Some((first, second, false))
        }
        _ => None,
    }
}

pub fn method_result(
    vm: &mut Vm,
    name: &str,
    signature: &str,
    is_static: bool,
) -> Option<FieldValue> {
    method_result_with_args(vm, name, signature, is_static, 0, std::ptr::null())
}

pub fn method_result_with_args(
    vm: &mut Vm,
    name: &str,
    signature: &str,
    is_static: bool,
    receiver: u64,
    args: *const JValue,
) -> Option<FieldValue> {
    let result = result_type(signature)?;
    if result.starts_with('L') || result.starts_with('[') {
        if name == "getSystemService" && signature.starts_with("(Ljava/lang/String;)") {
            return system_service_result(vm, name, signature, args);
        }
        if name == "getProperty" && signature == "(Ljava/lang/String;)Ljava/lang/String;" {
            let value: &[u8] = match string_argument(vm, args).as_deref() {
                Some("android.media.property.OUTPUT_SAMPLE_RATE") => b"48000",
                Some("android.media.property.OUTPUT_FRAMES_PER_BUFFER") => b"512",
                _ => b"",
            };
            return Some(FieldValue::Object(vm.new_string_utf(value).get()));
        }
        if name == "getNativeHelper" && !is_static {
            return native_helper_result(vm, receiver);
        }
        if result == "Ljava/lang/String;" {
            let account = account();
            match name {
                "getUsername" | "getLastLoggedInUser" => return string_result(vm, &account.1),
                "getDisplayName" | "getAlternateName" => return string_result(vm, &account.2),
                "getLastLoggedInUserId" => return string_result(vm, &account.0.to_string()),
                _ => {}
            }
            if name == "getAppVersion" {
                let value = std::env::var("MOCKTAIL_ROBLOX_VERSION")
                    .unwrap_or_else(|_| "unknown".to_string());
                return string_result(vm, &value);
            }
            if name == "getTheme" {
                return string_result(
                    vm,
                    if resolved_dark_theme() {
                        "Dark"
                    } else {
                        "Light"
                    },
                );
            }
            let value = match name {
                "getPackageName" => "com.roblox.client",
                "getInstallerPackageName" => "com.android.vending",
                "getBaseUrl" | "getBaseURL" | "getWwwBaseUrl" | "getWWWBaseUrl" => {
                    "https://www.roblox.com"
                }
                "getApiBaseUrl" | "getApiGatewayUrl" => "https://apis.roblox.com",
                "getSettingsUrl" | "getClientSettingsUrl" => {
                    "https://clientsettingscdn.roblox.com/v2/settings-compressed/application/AndroidApp.zst"
                }
                "getLocale" | "getRobloxLocale" | "getGameLocale" => "en_us",
                "getAbsolutePath" | "getCanonicalPath" | "getPath" => {
                    "/data/user/0/com.roblox.client/files"
                }
                "getString" | "optString" | "getProperty" | "getText" | "getCurrentText"
                | "getPlaceholder" | "getHint" | "getLastRaw" => "",
                "getPlatformName" => "Android",
                "getFilesDir" => "/data/user/0/com.roblox.client/files",
                "getPublicIPv4Addresseses" => "127.0.0.1",
                _ => return object_result(vm, name, is_static),
            };
            return string_result(vm, value);
        }
        return object_result(vm, name, is_static);
    }
    if name == "identityHashCode" && signature == "(Ljava/lang/Object;)I" {
        let mut value = object_argument(args).unwrap_or(0);
        value ^= value >> 32;
        value &= 0x7fff_ffff;
        return Some(FieldValue::Int(if value == 0 { 1 } else { value as i32 }));
    }
    if name == "hasSystemFeature" && signature == "(Ljava/lang/String;)Z" {
        return Some(FieldValue::Boolean(false));
    }
    if name == "open" && result == "J" {
        return dialog_open_result(vm, receiver);
    }
    if name == "getSystemTheme" && result == "I" {
        return Some(FieldValue::Int(if resolved_dark_theme() { 4 } else { 3 }));
    }
    match (name, result) {
        ("getScreenWidth", "I") => Some(FieldValue::Int(display_size::display_size().width)),
        ("getScreenHeight", "I") => Some(FieldValue::Int(display_size::display_size().height)),
        ("getWidth", "I") => Some(FieldValue::Int(display_size::window_size().width)),
        ("getHeight", "I") => Some(FieldValue::Int(display_size::window_size().height)),
        ("getDensityDpi", "I") => Some(FieldValue::Int(160)),
        (
            "getApiVersion" | "getAndroidApiVersion" | "getTargetSdkVersion" | "getSdkVersion",
            "I",
        ) => Some(FieldValue::Int(33)),
        ("getRefreshRate", "I") => Some(FieldValue::Int(60)),
        ("checkInit", "Z") => Some(FieldValue::Boolean(true)),
        ("getOutputSampleRate", "I") => Some(FieldValue::Int(48000)),
        ("getOutputBlockSize", "I") => Some(FieldValue::Int(512)),
        ("getRotation" | "getInt" | "getMode", "I") => Some(FieldValue::Int(0)),
        ("getUserId", "J") => Some(FieldValue::Long(account().0)),
        ("currentTimeMillis", "J") => Some(FieldValue::Long(current_time_millis())),
        ("nanoTime", "J") => Some(FieldValue::Long(nano_time())),
        (
            "commit"
            | "apply"
            | "contains"
            | "attachObserver"
            | "detachObserver"
            | "isAvailable"
            | "isConnected"
            | "isEmpty"
            | "isSystemThemeAvailable",
            "Z",
        ) => Some(FieldValue::Boolean(true)),
        _ => None,
    }
}

fn object_result(vm: &mut Vm, name: &str, is_static: bool) -> Option<FieldValue> {
    singleton_result(vm, object_class(name, is_static)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::jni_roblox_graph::ensure_android_object_graph;
    use crate::runtime::jnivm::ResolvedHandle;
    use std::ffi::c_void;

    #[test]
    fn constants_and_singletons_use_the_vm_handle_model() {
        let mut vm = Vm::new();
        let package = method_result(&mut vm, "getPackageName", "()Ljava/lang/String;", false)
            .expect("package name");
        let FieldValue::Object(package) = package else {
            panic!("package name must be an object");
        };
        let ResolvedHandle::String(package) = vm.resolve_handle(package).expect("package handle")
        else {
            panic!("package name must be a string");
        };
        assert_eq!(
            vm.string(package).expect("package string").utf8(),
            "com.roblox.client"
        );

        let surface = method_result(&mut vm, "getSurface", "()Landroid/view/Surface;", false)
            .expect("surface");
        let repeated = method_result(&mut vm, "getSurface", "()Landroid/view/Surface;", false)
            .expect("repeated surface");
        assert_eq!(surface, repeated);
        let username = method_result(&mut vm, "getUsername", "()Ljava/lang/String;", false)
            .expect("guest username");
        let FieldValue::Object(username) = username else {
            panic!("guest username must be an object");
        };
        let ResolvedHandle::String(username) =
            vm.resolve_handle(username).expect("username handle")
        else {
            panic!("guest username must be a string");
        };
        assert_eq!(vm.string(username).expect("username").utf8(), "");
    }

    #[test]
    fn notifications_need_the_right_listener() {
        const SIGNATURE: &str = "(Ljava/lang/String;Ljava/lang/String;)V";
        let mut vm = Vm::new();
        let kind = vm.new_string_utf(b"APP_READY").get() as *mut c_void;
        let data = vm.new_string_utf(b"{\"a\":1}").get() as *mut c_void;
        let args = [JValue { l: kind }, JValue { l: data }];
        let listener = vm.singleton_object(APP_BRIDGE_LISTENER_CLASS).unwrap();
        let other = vm.singleton_object("java/lang/Object").unwrap();
        let find =
            |name: &str, receiver: u64| notification(&vm, name, SIGNATURE, receiver, args.as_ptr());
        let ready = Some(("APP_READY".to_string(), "{\"a\":1}".to_string()));
        assert_eq!(find("onAppBridgeNotification", 0), ready);
        assert_eq!(find("a", listener.get()), ready);
        assert_eq!(find("a", other.get()), None);
        assert_eq!(find("f", listener.get()), None);
        assert!(notification(&vm, "a", "()V", listener.get(), args.as_ptr()).is_none());
    }

    #[test]
    fn display_results_use_the_host_handoff() {
        let mut vm = Vm::new();
        assert_eq!(
            method_result(&mut vm, "getScreenWidth", "()I", false),
            Some(FieldValue::Int(display_size::display_size().width))
        );
        assert_eq!(
            method_result(&mut vm, "getHeight", "()I", false),
            Some(FieldValue::Int(display_size::window_size().height))
        );
        assert_eq!(
            method_result(&mut vm, "getDensityDpi", "()I", false),
            Some(FieldValue::Int(160))
        );
    }

    #[test]
    fn argument_aware_results_are_bounded_and_stateful() {
        let mut vm = Vm::new();
        ensure_android_object_graph(&mut vm).unwrap();
        let service = vm.new_string_utf(b"window");
        let service_arg = JValue {
            l: service.get() as *mut c_void,
        };
        let window = method_result_with_args(
            &mut vm,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            false,
            0,
            &service_arg,
        );
        let expected = vm.singleton_object("android/view/WindowManager").unwrap();
        assert_eq!(window, Some(FieldValue::Object(expected.get())));

        let audio = vm.new_string_utf(b"audio");
        let audio_arg = JValue {
            l: audio.get() as *mut c_void,
        };
        let manager = method_result_with_args(
            &mut vm,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            false,
            0,
            &audio_arg,
        );
        let expected = vm.singleton_object("android/media/AudioManager").unwrap();
        assert_eq!(manager, Some(FieldValue::Object(expected.get())));
        assert_eq!(
            method_result_with_args(
                &mut vm,
                "hasSystemFeature",
                "(Ljava/lang/String;)Z",
                false,
                0,
                &service_arg,
            ),
            Some(FieldValue::Boolean(false))
        );

        let activity = vm
            .singleton_object("com/roblox/client/startup/MainGameActivity")
            .unwrap();
        let identity_arg = JValue {
            l: activity.get() as *mut c_void,
        };
        let first_hash = method_result_with_args(
            &mut vm,
            "identityHashCode",
            "(Ljava/lang/Object;)I",
            true,
            0,
            &identity_arg,
        );
        let second_hash = method_result_with_args(
            &mut vm,
            "identityHashCode",
            "(Ljava/lang/Object;)I",
            true,
            0,
            &identity_arg,
        );
        assert_eq!(first_hash, second_hash);
        assert!(matches!(first_hash, Some(FieldValue::Int(value)) if value != 0));

        let helper = method_result_with_args(
            &mut vm,
            "getNativeHelper",
            "()Lcom/roblox/client/startup/NativeHelper;",
            false,
            activity.get(),
            std::ptr::null(),
        );
        let repeated = method_result_with_args(
            &mut vm,
            "getNativeHelper",
            "()Lcom/roblox/client/startup/NativeHelper;",
            false,
            activity.get(),
            std::ptr::null(),
        );
        assert_eq!(helper, repeated);
        assert!(matches!(helper, Some(FieldValue::Object(value)) if value != 0));

        let dialog = vm
            .singleton_object("com/roblox/protocols/systemdialog/PlatformSystemDialogHandler")
            .unwrap();
        assert_eq!(
            method_result_with_args(
                &mut vm,
                "open",
                "()J",
                false,
                dialog.get(),
                std::ptr::null()
            ),
            Some(FieldValue::Long(1))
        );
        assert_eq!(
            method_result_with_args(
                &mut vm,
                "open",
                "()J",
                false,
                dialog.get(),
                std::ptr::null()
            ),
            Some(FieldValue::Long(2))
        );
        assert_eq!(
            vm.instance_field_named(dialog.get(), "nextDialogId"),
            Some(FieldValue::Int(3))
        );
    }
}
