// SPDX-License-Identifier: Apache-2.0

//! Nightcap-compatible pseudo-Java Android object graph.
//!
//! Only non-sensitive constants and host display state are initialized.
//! Identity, attestation, audio and graphics services remain fail-closed.

#![cfg(target_pointer_width = "64")]

#[cfg(windows)]
use super::winlibc as libc;
use std::collections::HashMap;

use super::display_size;
use super::jni_roblox::{APP_BRIDGE_LISTENER_CLASS, ENGINE_CALLBACK_CLASS};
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
    ensure_notification_listeners(vm)
}

fn ensure_notification_listeners(vm: &mut Vm) -> Result<(), String> {
    const INTERFACE: &str = "com/roblox/engine/jni/NativeGLJavaInterface";
    let interface = vm.class_handle(INTERFACE);
    for (field, class_name) in [
        ("sImplementation", ENGINE_CALLBACK_CLASS),
        ("sAppBridgeNotificationListener", APP_BRIDGE_LISTENER_CLASS),
    ] {
        let listener = vm
            .singleton_object(class_name)
            .ok_or_else(|| format!("cannot allocate {class_name}"))?;
        vm.set_static_field_named(
            interface.get(),
            INTERFACE,
            field,
            FieldValue::Object(listener.get()),
        )
        .map_err(|_| format!("cannot initialize NativeGLJavaInterface.{field}"))?;
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
struct MemoryProfile {
    total_mb: i32,
    class_mb: i32,
    large_class_mb: i32,
    killer_background: i64,
    killer_foreground: i64,
    low_ram: bool,
}

/// Roblox picks its render budgets from these. Hosts below 4 GiB, or with an
/// unreadable total, get Nightcap's 2 GiB low-RAM profile.
fn memory_profile(host_bytes: u64) -> MemoryProfile {
    const MIB: u64 = 1024 * 1024;
    if host_bytes < 4096 * MIB {
        return MemoryProfile {
            total_mb: 2048,
            class_mb: 256,
            large_class_mb: 512,
            killer_background: 256,
            killer_foreground: 512,
            low_ram: true,
        };
    }
    MemoryProfile {
        total_mb: i32::try_from(host_bytes / MIB).unwrap_or(i32::MAX),
        class_mb: 512,
        large_class_mb: 1024,
        killer_background: 0,
        killer_foreground: 0,
        low_ram: false,
    }
}

fn host_memory_bytes() -> u64 {
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    u64::try_from(pages).unwrap_or(0) * u64::try_from(size).unwrap_or(0)
}

pub fn ensure_device_params(vm: &mut Vm) -> Result<JObjectHandle, String> {
    const CLASS: &str = "com/roblox/engine/jni/model/DeviceParams";
    let params = vm
        .singleton_object(CLASS)
        .ok_or_else(|| "cannot allocate DeviceParams".to_string())?;
    let setting =
        |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_string());
    let arch = std::env::consts::ARCH;
    let device = setting("MOCKTAIL_DEVICE_NAME", "Mocktail Linux");
    let display = display_size::display_size();
    let memory = memory_profile(host_memory_bytes());
    let strings = [
        ("osVersion", "33".to_string()),
        ("deviceName", device.clone()),
        ("testDeviceName", device),
        ("appVersion", setting("MOCKTAIL_ROBLOX_VERSION", "unknown")),
        ("country", "US".to_string()),
        (
            "manufacturer",
            setting("MOCKTAIL_DEVICE_MANUFACTURER", "Mocktail"),
        ),
        (
            "displayResolution",
            format!("{}x{}", display.width, display.height),
        ),
        ("networkType", "wifi".to_string()),
        (
            "deviceSku",
            setting("MOCKTAIL_DEVICE_SKU", &format!("mocktail-{arch}")),
        ),
        ("socModel", setting("MOCKTAIL_DEVICE_SOC_MODEL", arch)),
        ("appBuildVariant", "googleProdRelease".to_string()),
    ];
    let mut values = vec![
        ("deviceTotalMemoryMB", FieldValue::Int(memory.total_mb)),
        ("displayPhysicalWidthPixels", FieldValue::Int(display.width)),
        (
            "displayPhysicalHeightPixels",
            FieldValue::Int(display.height),
        ),
        ("memoryClass", FieldValue::Int(memory.class_mb)),
        ("largeMemoryClass", FieldValue::Int(memory.large_class_mb)),
        (
            "lowMemoryKillerBackgroundAppThreshold",
            FieldValue::Long(memory.killer_background),
        ),
        (
            "lowMemoryKillerForegroundAppThreshold",
            FieldValue::Long(memory.killer_foreground),
        ),
        ("cpu64Bit", FieldValue::Boolean(true)),
        ("isChrome", FieldValue::Boolean(false)),
        ("isLowRamDevice", FieldValue::Boolean(memory.low_ram)),
    ];
    for (field, value) in strings {
        let value = vm.new_string_utf(value.as_bytes());
        values.push((field, FieldValue::Object(value.get())));
    }
    for (field, value) in values {
        vm.set_instance_field_named(params.get(), CLASS, field, value)
            .map_err(|_| format!("cannot initialize DeviceParams.{field}"))?;
    }
    Ok(params)
}

pub fn ensure_platform_params(
    vm: &mut Vm,
    asset_path: &str,
    headless: bool,
) -> Result<JObjectHandle, String> {
    const PLATFORM_CLASS: &str = "com/roblox/engine/jni/model/PlatformParams";
    let platform = vm
        .singleton_object(PLATFORM_CLASS)
        .ok_or_else(|| "cannot allocate PlatformParams".to_string())?;
    macro_rules! set_platform {
        ($field:expr, $value:expr) => {
            vm.set_instance_field_named(platform.get(), PLATFORM_CLASS, $field, $value)
                .map_err(|_| format!("cannot initialize PlatformParams.{}", $field))?
        };
    }

    let surface = vm
        .singleton_object("android/view/Surface")
        .ok_or_else(|| "cannot allocate Surface".to_string())?;
    let display = display_size::display_size();
    let device_name =
        std::env::var("MOCKTAIL_DEVICE_NAME").unwrap_or_else(|_| "Mocktail Headless".to_string());
    set_platform!("surface", FieldValue::Object(surface.get()));
    let window = display_size::window_size();
    set_platform!("width", FieldValue::Int(window.width));
    set_platform!("height", FieldValue::Int(window.height));
    set_platform!("screenWidth", FieldValue::Int(display.width));
    set_platform!("screenHeight", FieldValue::Int(display.height));
    set_platform!("densityDpi", FieldValue::Int(160));
    set_platform!("dpiScale", FieldValue::Float(1.0));
    set_platform!("headless", FieldValue::Boolean(headless));
    set_platform!("isHeadless", FieldValue::Boolean(headless));
    set_platform!("isKeyboardDevice", FieldValue::Boolean(!headless));
    set_platform!("isMouseDevice", FieldValue::Boolean(!headless));
    set_platform!("isTouchDevice", FieldValue::Boolean(false));
    set_platform!("isLuaHomePageEnabled", FieldValue::Boolean(true));
    set_platform!("isLuaGamesPageEnabled", FieldValue::Boolean(true));
    set_platform!("isLuaChatEnabled", FieldValue::Boolean(true));
    for (field, value) in [
        ("platform", "Android"),
        ("deviceName", device_name.as_str()),
        ("locale", "en_us"),
        ("assetFolderPath", &super::guest_path(asset_path.as_ref())),
    ] {
        let value = vm.new_string_utf(value.as_bytes());
        set_platform!(field, FieldValue::Object(value.get()));
    }
    Ok(platform)
}

pub fn ensure_app_bridge_init_params(
    vm: &mut Vm,
    client_settings: &str,
    fast_flags: &str,
    app_params: &str,
    asset_path: &str,
    headless: bool,
) -> Result<JObjectHandle, String> {
    const CLASS: &str = "com/roblox/engine/jni/autovalue/InitParams";
    let class = vm.class_handle(CLASS);
    let params = vm
        .allocate_object(class)
        .map_err(|_| "cannot allocate InitParams".to_string())?;

    macro_rules! set {
        ($field:expr, $value:expr) => {
            vm.set_instance_field_named(params.get(), CLASS, $field, $value)
                .map_err(|_| format!("cannot initialize InitParams.{}", $field))?
        };
    }
    let platform = ensure_platform_params(vm, asset_path, headless)?;
    let display = display_size::display_size();
    let device_name =
        std::env::var("MOCKTAIL_DEVICE_NAME").unwrap_or_else(|_| "Mocktail Headless".to_string());
    set!("platformParams", FieldValue::Object(platform.get()));
    set!("deviceParams", FieldValue::Object(0));

    let objects = [
        ("activity", "com/roblox/client/RobloxActivity"),
        ("robloxActivity", "com/roblox/client/RobloxActivity"),
        ("mainActivity", "com/roblox/client/RobloxActivity"),
        ("vrContext", "com/roblox/client/RobloxActivity"),
        ("context", "android/content/Context"),
        ("applicationContext", "android/content/Context"),
        ("assetManager", "android/content/res/AssetManager"),
        ("assets", "android/content/res/AssetManager"),
        ("resources", "android/content/res/Resources"),
        ("classLoader", "java/lang/ClassLoader"),
        ("packageManager", "android/content/pm/PackageManager"),
        ("window", "android/view/Window"),
        ("display", "android/view/Display"),
        ("surface", "android/view/Surface"),
        ("surfaceHolder", "android/view/SurfaceHolder"),
        ("view", "android/view/View"),
        ("decorView", "android/view/View"),
        ("rootView", "android/view/View"),
    ];
    for (field, class_name) in objects {
        let target = vm
            .singleton_object(class_name)
            .ok_or_else(|| format!("cannot allocate {class_name}"))?;
        set!(field, FieldValue::Object(target.get()));
    }

    let app_version =
        std::env::var("MOCKTAIL_ROBLOX_VERSION").unwrap_or_else(|_| "unknown".to_string());
    let strings = [
        ("baseURL", "https://www.roblox.com"),
        ("userAgent", "Roblox/unknown (Linux; Android 33; Mocktail)"),
        ("buildVariant", "googleProdRelease"),
        ("packageName", "com.roblox.client"),
        ("platformName", "Android"),
        ("appVersion", app_version.as_str()),
        ("deviceName", device_name.as_str()),
        ("locale", "en_us"),
        ("clientSettingsJson", client_settings),
        ("clientSettings", client_settings),
        ("fastFlagsJson", fast_flags),
        ("fastFlags", fast_flags),
        ("appParamsJson", app_params),
        ("appParams", app_params),
        ("launchParams", app_params),
        ("assetPath", &super::guest_path(asset_path.as_ref())),
    ];
    for (field, value) in strings {
        let value = vm.new_string_utf(value.as_bytes());
        set!(field, FieldValue::Object(value.get()));
    }

    for (field, value) in [
        ("isTablet", FieldValue::Boolean(false)),
        ("isPotato", FieldValue::Boolean(false)),
        ("isVrDevice", FieldValue::Boolean(false)),
        ("screenWidth", FieldValue::Int(display.width)),
        ("screenHeight", FieldValue::Int(display.height)),
        ("densityDpi", FieldValue::Int(160)),
        ("sdkVersion", FieldValue::Int(33)),
        ("headless", FieldValue::Boolean(headless)),
        ("isHeadless", FieldValue::Boolean(headless)),
        ("isFirstInstall", FieldValue::Boolean(false)),
        ("isLowMemoryDevice", FieldValue::Boolean(false)),
    ] {
        set!(field, value);
    }
    Ok(params)
}

pub fn ensure_start_app_params(
    vm: &mut Vm,
    app_params: &str,
    asset_path: &str,
    headless: bool,
) -> Result<JObjectHandle, String> {
    const CLASS: &str = "com/roblox/engine/jni/autovalue/StartAppParams";
    let class = vm.class_handle(CLASS);
    let params = vm
        .allocate_object(class)
        .map_err(|_| "cannot allocate StartAppParams".to_string())?;
    macro_rules! set {
        ($field:expr, $value:expr) => {
            vm.set_instance_field_named(params.get(), CLASS, $field, $value)
                .map_err(|_| format!("cannot initialize StartAppParams.{}", $field))?
        };
    }

    let platform = ensure_platform_params(vm, asset_path, headless)?;
    let surface = vm
        .singleton_object("android/view/Surface")
        .ok_or_else(|| "cannot allocate Surface".to_string())?;
    set!("surface", FieldValue::Object(surface.get()));
    set!("platformParams", FieldValue::Object(platform.get()));

    let objects = [
        ("vrContext", "com/roblox/client/RobloxActivity"),
        ("activity", "com/roblox/client/RobloxActivity"),
        ("robloxActivity", "com/roblox/client/RobloxActivity"),
        ("mainActivity", "com/roblox/client/RobloxActivity"),
        ("context", "android/content/Context"),
        ("applicationContext", "android/content/Context"),
        ("assetManager", "android/content/res/AssetManager"),
        ("assets", "android/content/res/AssetManager"),
        ("resources", "android/content/res/Resources"),
        ("classLoader", "java/lang/ClassLoader"),
        ("packageManager", "android/content/pm/PackageManager"),
        ("window", "android/view/Window"),
        ("display", "android/view/Display"),
        ("surfaceHolder", "android/view/SurfaceHolder"),
        ("view", "android/view/View"),
        ("decorView", "android/view/View"),
        ("rootView", "android/view/View"),
    ];
    for (field, class_name) in objects {
        let target = vm
            .singleton_object(class_name)
            .ok_or_else(|| format!("cannot allocate {class_name}"))?;
        set!(field, FieldValue::Object(target.get()));
    }

    let display = display_size::display_size();
    let window = display_size::window_size();
    let app_version =
        std::env::var("MOCKTAIL_ROBLOX_VERSION").unwrap_or_else(|_| "unknown".to_string());
    let device_name =
        std::env::var("MOCKTAIL_DEVICE_NAME").unwrap_or_else(|_| "Mocktail Linux".to_string());
    let launch_mode = std::env::var("MOCKTAIL_LAUNCH_MODE")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| if headless { "headless" } else { "normal" }.to_string());
    let theme =
        std::env::var("MOCKTAIL_RESOLVED_THEME_INTERNAL").unwrap_or_else(|_| "Dark".to_string());
    let membership_type = std::env::var("MOCKTAIL_ROBLOX_MEMBERSHIP_TYPE")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0);
    let account = super::jni_roblox::account();
    let strings = [
        ("appStarterPlace", "rbxasset://places/Mobile.rbxl"),
        ("appStarterScript", "LuaAppStarterScript"),
        ("username", account.1.as_str()),
        ("selectedTheme", theme.as_str()),
        ("appParams", app_params),
        ("appParamsJson", app_params),
        ("launchParams", app_params),
        ("launchMode", launch_mode.as_str()),
        ("joinData", "{}"),
        ("packageName", "com.roblox.client"),
        ("platformName", "Android"),
        ("appVersion", app_version.as_str()),
        ("deviceName", device_name.as_str()),
        ("locale", "en_us"),
        ("baseUrl", "https://www.roblox.com"),
        ("baseURL", "https://www.roblox.com"),
        ("wwwBaseUrl", "https://www.roblox.com"),
        ("apiBaseUrl", "https://apis.roblox.com"),
        ("apiGatewayUrl", "https://apis.roblox.com"),
        (
            "clientSettingsUrl",
            "https://clientsettingscdn.roblox.com/v2/settings-compressed/application/AndroidApp.zst",
        ),
        (
            "settingsUrl",
            "https://clientsettingscdn.roblox.com/v2/settings-compressed/application/AndroidApp.zst",
        ),
        ("clientSettingsBaseUrl", "https://clientsettingscdn.roblox.com"),
        ("clientSettingsHost", "https://clientsettingscdn.roblox.com"),
        ("ecsv2Url", "https://ecsv2.roblox.com/client/pbe"),
        ("ecsUrl", "https://ecsv2.roblox.com/client/pbe"),
        ("eventStreamUrl", "https://ecsv2.roblox.com/client/pbe"),
        (
            "telemetryUrl",
            "https://apis.roblox.com/experience-signals-ingest/public/v1/events/single",
        ),
        (
            "telemetryEndpoint",
            "https://apis.roblox.com/experience-signals-ingest/public/v1/events/single",
        ),
        ("timeSpentUrl", "https://ecsv2.roblox.com/timespent/pbe"),
    ];
    for (field, value) in strings {
        let value = vm.new_string_utf(value.as_bytes());
        set!(field, FieldValue::Object(value.get()));
    }

    for (field, value) in [
        ("appUserId", FieldValue::Long(account.0)),
        ("isUnder13", FieldValue::Boolean(false)),
        ("membershipType", FieldValue::Int(membership_type)),
        ("width", FieldValue::Int(window.width)),
        ("height", FieldValue::Int(window.height)),
        ("screenWidth", FieldValue::Int(display.width)),
        ("screenHeight", FieldValue::Int(display.height)),
        ("densityDpi", FieldValue::Int(160)),
        ("sdkVersion", FieldValue::Int(33)),
        ("placeId", FieldValue::Int(0)),
        ("headless", FieldValue::Boolean(headless)),
        ("isHeadless", FieldValue::Boolean(headless)),
        ("isFirstInstall", FieldValue::Boolean(false)),
        ("isLowMemoryDevice", FieldValue::Boolean(false)),
    ] {
        set!(field, value);
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_app_params_include_launch_and_platform_state() {
        let mut vm = Vm::new();
        ensure_android_object_graph(&mut vm).unwrap();
        let params = ensure_start_app_params(
            &mut vm,
            "{\"launchMode\":\"headless\"}",
            "/tmp/assets/content",
            true,
        )
        .unwrap();
        assert!(matches!(
            vm.instance_field_named(params.get(), "platformParams"),
            Some(FieldValue::Object(value)) if value != 0
        ));
        assert!(matches!(
            vm.instance_field_named(params.get(), "surface"),
            Some(FieldValue::Object(value)) if value != 0
        ));
        assert_eq!(
            vm.instance_field_named(params.get(), "appUserId"),
            Some(FieldValue::Long(0))
        );
        assert_eq!(
            vm.instance_field_named(params.get(), "headless"),
            Some(FieldValue::Boolean(true))
        );
    }

    #[test]
    fn app_bridge_params_include_platform_and_settings_state() {
        let mut vm = Vm::new();
        ensure_android_object_graph(&mut vm).unwrap();
        let params = ensure_app_bridge_init_params(
            &mut vm,
            "{\"settings\":true}",
            "{}",
            "{\"launchMode\":\"headless\"}",
            "/tmp/assets/content",
            true,
        )
        .unwrap();
        assert!(matches!(
            vm.instance_field_named(params.get(), "platformParams"),
            Some(FieldValue::Object(value)) if value != 0
        ));
        assert_eq!(
            vm.instance_field_named(params.get(), "headless"),
            Some(FieldValue::Boolean(true))
        );
        assert!(matches!(
            vm.instance_field_named(params.get(), "assetPath"),
            Some(FieldValue::Object(value)) if value != 0
        ));
    }

    #[test]
    fn device_memory_follows_the_host_above_four_gib() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert!(memory_profile(0).low_ram);
        assert_eq!(memory_profile(4 * GIB - 1).total_mb, 2048);
        let normal = memory_profile(16 * GIB);
        assert_eq!((normal.total_mb, normal.low_ram), (16384, false));
        assert_eq!(memory_profile(u64::MAX).total_mb, i32::MAX);

        let mut vm = Vm::new();
        let params = ensure_device_params(&mut vm).unwrap();
        assert_eq!(
            vm.instance_field_named(params.get(), "cpu64Bit"),
            Some(FieldValue::Boolean(true))
        );
    }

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
