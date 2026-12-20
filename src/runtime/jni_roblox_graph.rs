// SPDX-License-Identifier: Apache-2.0

//! Nightcap-compatible pseudo-Java Android object graph.
//!
//! Only non-sensitive constants and host display state are initialized.
//! Identity, attestation, audio and graphics services remain fail-closed.

#![cfg(target_pointer_width = "64")]

use std::collections::HashMap;

use super::display_size;
use super::jnivm::{FieldValue, JObjectHandle, Vm};

type Objects = HashMap<&'static str, (JObjectHandle, &'static str)>;

fn set_value(
    vm: &mut Vm,
    objects: &Objects,
    from: &str,
    field: &str,
    value: FieldValue,
) -> Result<(), String> {
    let Some((object, class_name)) = objects.get(from).copied() else {
        return Err(format!("unknown Android graph object {from}"));
    };
    vm.set_instance_field_named(object.get(), class_name, field, value)
        .map_err(|_| format!("cannot initialize {from}.{field}"))
}

fn link(vm: &mut Vm, objects: &Objects, from: &str, field: &str, to: &str) -> Result<(), String> {
    let Some((target, _)) = objects.get(to).copied() else {
        return Err(format!("unknown Android graph object {to}"));
    };
    set_value(vm, objects, from, field, FieldValue::Object(target.get()))
}

fn string(
    vm: &mut Vm,
    objects: &Objects,
    from: &str,
    field: &str,
    value: &str,
) -> Result<(), String> {
    let string = vm.new_string_utf(value.as_bytes());
    set_value(vm, objects, from, field, FieldValue::Object(string.get()))
}

pub fn ensure_android_object_graph(vm: &mut Vm) -> Result<(), String> {
    let definitions = [
        ("activity", "com/roblox/client/RobloxActivity"),
        (
            "main_activity",
            "com/roblox/client/startup/MainGameActivity",
        ),
        ("context", "android/content/Context"),
        ("app_context", "android/app/Application"),
        ("resources", "android/content/res/Resources"),
        ("asset_manager", "android/content/res/AssetManager"),
        ("package_manager", "android/content/pm/PackageManager"),
        ("class_loader", "java/lang/ClassLoader"),
        ("shared_preferences", "android/content/SharedPreferences"),
        (
            "preferences_editor",
            "android/content/SharedPreferences$Editor",
        ),
        ("window", "android/view/Window"),
        ("window_manager", "android/view/WindowManager"),
        ("display_manager", "android/hardware/display/DisplayManager"),
        ("display", "android/view/Display"),
        ("decor_view", "android/view/View"),
        ("root_view", "android/view/ViewRootImpl"),
        ("surface_view", "android/view/SurfaceView"),
        ("surface_holder", "android/view/SurfaceHolder"),
        ("surface", "android/view/Surface"),
        ("configuration", "android/content/res/Configuration"),
        ("display_metrics", "android/util/DisplayMetrics"),
        ("app_info", "android/content/pm/ApplicationInfo"),
        ("package_info", "android/content/pm/PackageInfo"),
        (
            "system_dialog_handler",
            "com/roblox/protocols/systemdialog/PlatformSystemDialogHandler",
        ),
        (
            "text_box_info",
            "com/roblox/engine/jni/model/NativeTextBoxInfo",
        ),
        (
            "message_bus_connection",
            "com/roblox/universalapp/messagebus/Connection",
        ),
        ("native_helper", "com/roblox/client/startup/NativeHelper"),
        ("rect", "android/graphics/Rect"),
    ];
    let mut objects = Objects::new();
    for (alias, class_name) in definitions {
        let object = vm
            .singleton_object(class_name)
            .ok_or_else(|| format!("cannot allocate Android graph object {alias}"))?;
        objects.insert(alias, (object, class_name));
    }

    let links = [
        ("activity", "context", "context"),
        ("activity", "baseContext", "context"),
        ("activity", "applicationContext", "app_context"),
        ("activity", "resources", "resources"),
        ("activity", "assetManager", "asset_manager"),
        ("activity", "packageManager", "package_manager"),
        ("activity", "classLoader", "class_loader"),
        ("activity", "window", "window"),
        ("activity", "windowManager", "window_manager"),
        ("activity", "display", "display"),
        ("activity", "surface", "surface"),
        ("activity", "surfaceHolder", "surface_holder"),
        ("main_activity", "context", "context"),
        ("main_activity", "baseContext", "context"),
        ("main_activity", "applicationContext", "app_context"),
        ("main_activity", "resources", "resources"),
        ("main_activity", "assetManager", "asset_manager"),
        ("main_activity", "packageManager", "package_manager"),
        ("main_activity", "classLoader", "class_loader"),
        ("main_activity", "window", "window"),
        ("main_activity", "windowManager", "window_manager"),
        ("main_activity", "display", "display"),
        ("main_activity", "surface", "surface"),
        ("main_activity", "surfaceHolder", "surface_holder"),
        ("main_activity", "nativeHelper", "native_helper"),
        ("main_activity", "H", "native_helper"),
        ("context", "applicationContext", "app_context"),
        ("context", "resources", "resources"),
        ("context", "assetManager", "asset_manager"),
        ("context", "assets", "asset_manager"),
        ("context", "packageManager", "package_manager"),
        ("context", "classLoader", "class_loader"),
        ("context", "sharedPreferences", "shared_preferences"),
        ("context", "applicationInfo", "app_info"),
        ("context", "packageInfo", "package_info"),
        ("context", "window", "window"),
        ("context", "windowManager", "window_manager"),
        ("context", "display", "display"),
        ("app_context", "applicationContext", "app_context"),
        ("app_context", "resources", "resources"),
        ("app_context", "assetManager", "asset_manager"),
        ("app_context", "packageManager", "package_manager"),
        ("app_context", "classLoader", "class_loader"),
        ("app_context", "applicationInfo", "app_info"),
        (
            "app_context",
            "systemDialogHandler",
            "system_dialog_handler",
        ),
        ("app_context", "nativeTextBoxInfo", "text_box_info"),
        (
            "app_context",
            "messageBusConnection",
            "message_bus_connection",
        ),
        ("resources", "assets", "asset_manager"),
        ("resources", "assetManager", "asset_manager"),
        ("resources", "configuration", "configuration"),
        ("resources", "displayMetrics", "display_metrics"),
        ("package_manager", "applicationInfo", "app_info"),
        ("package_manager", "packageInfo", "package_info"),
        ("package_info", "applicationInfo", "app_info"),
        ("shared_preferences", "editor", "preferences_editor"),
        ("window", "decorView", "decor_view"),
        ("window", "rootView", "decor_view"),
        ("window", "surfaceView", "surface_view"),
        ("window", "windowManager", "window_manager"),
        ("window_manager", "defaultDisplay", "display"),
        ("display_manager", "display", "display"),
        ("decor_view", "rootView", "decor_view"),
        ("decor_view", "holder", "surface_holder"),
        ("decor_view", "surface", "surface"),
        ("decor_view", "display", "display"),
        ("surface_view", "holder", "surface_holder"),
        ("surface_view", "surface", "surface"),
        ("surface_view", "rootView", "root_view"),
        ("surface_holder", "surface", "surface"),
        ("surface_holder", "surfaceFrame", "rect"),
        ("native_helper", "activity", "main_activity"),
        ("native_helper", "a", "main_activity"),
    ];
    for (from, field, to) in links {
        link(vm, &objects, from, field, to)?;
    }

    let display = display_size::display_size();
    let window = display_size::window_size();
    let version_code = std::env::var("MOCKTAIL_ROBLOX_VERSION_CODE")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0);
    let values = [
        (
            "main_activity",
            "bootstrapStarted",
            FieldValue::Boolean(false),
        ),
        ("preferences_editor", "committed", FieldValue::Boolean(true)),
        ("surface", "valid", FieldValue::Boolean(true)),
        ("surface", "isValid", FieldValue::Boolean(true)),
        ("display", "width", FieldValue::Int(display.width)),
        ("display", "height", FieldValue::Int(display.height)),
        ("display", "rotation", FieldValue::Int(0)),
        ("decor_view", "width", FieldValue::Int(window.width)),
        ("decor_view", "height", FieldValue::Int(window.height)),
        ("surface_view", "width", FieldValue::Int(window.width)),
        ("surface_view", "height", FieldValue::Int(window.height)),
        (
            "display_metrics",
            "widthPixels",
            FieldValue::Int(display.width),
        ),
        (
            "display_metrics",
            "heightPixels",
            FieldValue::Int(display.height),
        ),
        ("display_metrics", "densityDpi", FieldValue::Int(160)),
        ("display_metrics", "density", FieldValue::Float(1.0)),
        ("display_metrics", "scaledDensity", FieldValue::Float(1.0)),
        ("display_metrics", "xdpi", FieldValue::Float(160.0)),
        ("display_metrics", "ydpi", FieldValue::Float(160.0)),
        ("configuration", "orientation", FieldValue::Int(2)),
        ("configuration", "densityDpi", FieldValue::Int(160)),
        (
            "configuration",
            "screenWidthDp",
            FieldValue::Int(window.width),
        ),
        (
            "configuration",
            "screenHeightDp",
            FieldValue::Int(window.height),
        ),
        (
            "configuration",
            "smallestScreenWidthDp",
            FieldValue::Int(window.width.min(window.height)),
        ),
        ("app_info", "flags", FieldValue::Int(0)),
        ("package_info", "versionCode", FieldValue::Int(version_code)),
        (
            "system_dialog_handler",
            "available",
            FieldValue::Boolean(true),
        ),
        ("system_dialog_handler", "nextDialogId", FieldValue::Int(1)),
        (
            "message_bus_connection",
            "connected",
            FieldValue::Boolean(true),
        ),
        (
            "message_bus_connection",
            "isConnected",
            FieldValue::Boolean(true),
        ),
        ("message_bus_connection", "id", FieldValue::Int(1)),
        ("message_bus_connection", "nativePtr", FieldValue::Long(1)),
        ("native_helper", "isVisible", FieldValue::Boolean(true)),
        ("native_helper", "g", FieldValue::Boolean(true)),
        ("native_helper", "isForeground", FieldValue::Boolean(true)),
        ("native_helper", "h", FieldValue::Boolean(true)),
        (
            "native_helper",
            "isEngineInitialized",
            FieldValue::Boolean(false),
        ),
        ("native_helper", "i", FieldValue::Boolean(false)),
        (
            "native_helper",
            "isInExperience",
            FieldValue::Boolean(false),
        ),
        ("native_helper", "j", FieldValue::Boolean(false)),
        ("native_helper", "contentViewId", FieldValue::Int(0)),
        ("native_helper", "m", FieldValue::Int(0)),
    ];
    for (from, field, value) in values {
        set_value(vm, &objects, from, field, value)?;
    }

    let strings = [
        ("activity", "packageName", "com.roblox.client"),
        ("main_activity", "packageName", "com.roblox.client"),
        ("context", "packageName", "com.roblox.client"),
        ("app_context", "packageName", "com.roblox.client"),
        ("app_info", "packageName", "com.roblox.client"),
        ("app_info", "sourceDir", "rbx_bin/sober_apk/base.apk"),
        ("app_info", "publicSourceDir", "rbx_bin/sober_apk/base.apk"),
        ("app_info", "nativeLibraryDir", "rbx_bin"),
        ("app_info", "dataDir", "/data/user/0/com.roblox.client"),
        ("app_info", "processName", "com.roblox.client"),
        (
            "app_info",
            "className",
            "com.roblox.client.RobloxApplication",
        ),
        ("package_info", "packageName", "com.roblox.client"),
        ("text_box_info", "text", ""),
        ("text_box_info", "currentText", ""),
        ("text_box_info", "hint", ""),
        ("text_box_info", "placeholder", ""),
        ("text_box_info", "keyboardType", "text"),
        ("text_box_info", "imeOptions", "none"),
    ];
    for (from, field, value) in strings {
        string(vm, &objects, from, field, value)?;
    }
    let version_name =
        std::env::var("MOCKTAIL_ROBLOX_VERSION").unwrap_or_else(|_| "unknown".to_string());
    string(vm, &objects, "package_info", "versionName", &version_name)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_links_and_display_fields_are_available_by_name() {
        let mut vm = Vm::new();
        ensure_android_object_graph(&mut vm).unwrap();
        let activity = vm
            .singleton_object("com/roblox/client/RobloxActivity")
            .unwrap();
        let context = vm.singleton_object("android/content/Context").unwrap();
        assert_eq!(
            vm.instance_field_named(activity.get(), "context"),
            Some(FieldValue::Object(context.get()))
        );
        let field = vm
            .field_id(
                "com/roblox/client/RobloxActivity",
                "context",
                "Landroid/content/Context;",
                false,
            )
            .unwrap();
        assert_eq!(
            vm.instance_field(activity.get(), field),
            Some(FieldValue::Object(context.get()))
        );
        let surface = vm.singleton_object("android/view/Surface").unwrap();
        assert_eq!(
            vm.instance_field_named(surface.get(), "isValid"),
            Some(FieldValue::Boolean(true))
        );
        let display = vm.singleton_object("android/view/Display").unwrap();
        assert_eq!(
            vm.instance_field_named(display.get(), "width"),
            Some(FieldValue::Int(display_size::display_size().width))
        );
        assert!(vm
            .instance_field_named(activity.get(), "deviceStaticParams")
            .is_none());
    }
}
