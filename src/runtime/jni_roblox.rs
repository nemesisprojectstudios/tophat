// SPDX-License-Identifier: Apache-2.0

//! Non-sensitive Nightcap-compatible JNI results for the pseudo-Java runtime.
//!
//! Identity, attestation, audio and graphics methods are deliberately not
//! implemented here. They keep the existing zero/null fallback until their
//! host services have an explicit implementation.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::display_size;
use super::jnivm::{FieldValue, JObjectHandle, Vm};

fn result_type(signature: &str) -> Option<&str> {
    let end = signature.find(')')?;
    Some(&signature[end + 1..])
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
        "getWindowManager" | "getSystemService" => Some("android/view/WindowManager"),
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

pub fn method_result(
    vm: &mut Vm,
    name: &str,
    signature: &str,
    is_static: bool,
) -> Option<FieldValue> {
    let result = result_type(signature)?;
    if result.starts_with('L') || result.starts_with('[') {
        if result == "Ljava/lang/String;" {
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
                _ => return object_result(vm, name, is_static),
            };
            return string_result(vm, value);
        }
        return object_result(vm, name, is_static);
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
        ("getOutputSampleRate", "I") => Some(FieldValue::Int(48000)),
        ("getOutputBlockSize", "I") => Some(FieldValue::Int(512)),
        ("getRotation" | "getInt" | "getMode", "I") => Some(FieldValue::Int(0)),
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
    use crate::runtime::jnivm::ResolvedHandle;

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
        assert!(method_result(&mut vm, "getUsername", "()Ljava/lang/String;", false).is_none());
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
}
