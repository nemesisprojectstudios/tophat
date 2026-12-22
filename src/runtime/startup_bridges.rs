// SPDX-License-Identifier: Apache-2.0

//! NativeSettings, storage and app-bridge calls that Roblox expects around its
//! global initialization, in the order of Nightcap's engine startup.
//!
//! Paths are passed as Android paths, which the libc shims translate. Advertising
//! headers are left out.

use std::ffi::c_void;

use crate::elfid::ElfFile;

use super::bionic_path;
use super::guest::GuestLibrary;

const DATA: &str = "/data/user/0/com.roblox.client";
const EXTERNAL: &str = "/sdcard/Android/data/com.roblox.client";
const SETTINGS_PREFIX: &str = "Java_com_roblox_engine_jni_NativeSettingsInterface_";
const SETTINGS_CLASS: &str = "com/roblox/engine/jni/NativeSettingsInterface";

const DIRECTORIES: [&str; 16] = [
    "",
    "/rbx-storage",
    "/shared_prefs",
    "/appData",
    "/appData/LocalStorage",
    "/appData/rbx-storage",
    "/files",
    "/files/rbx-storage",
    "/files/appData",
    "/files/appData/LocalStorage",
    "/files/appData/OTAPatchBackups",
    "/files/appData/rbx-storage",
    "/cache",
    "/cache/ContentProvider_2",
    "/cache/rbx-storage",
    "/cache/sounds",
];

fn create_directories() -> Result<(), String> {
    let external = [EXTERNAL.to_string(), format!("{EXTERNAL}/files")];
    let data = DIRECTORIES.iter().map(|suffix| format!("{DATA}{suffix}"));
    for path in data.chain(external) {
        let host = bionic_path::host_location(&path);
        std::fs::create_dir_all(&host)
            .map_err(|error| format!("cannot create {}: {error}", host.display()))?;
    }
    Ok(())
}

/// Calls every NativeSettings setter. Roblox resets some of them while it loads
/// client settings, so this runs again afterwards.
pub fn apply_native_settings(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    let version =
        std::env::var("MOCKTAIL_ROBLOX_VERSION").unwrap_or_else(|_| "unknown".to_string());
    let class = guest.class(SETTINGS_CLASS)?;
    let set = |method: &str, values: &[&str]| -> Result<(), String> {
        let strings = values
            .iter()
            .map(|value| guest.jni().new_string_utf(value))
            .collect::<Result<Vec<_>, _>>()?;
        guest.call_if_present(elf, &format!("{SETTINGS_PREFIX}{method}"), class, &strings)
    };
    set(
        "nativeSetExceptionReasonFilename",
        &["exception_reason.txt"],
    )?;
    set(
        "nativeSetBaseUrl",
        &["https://www.roblox.com/", "https://api.roblox.com/"],
    )?;
    set("nativeSetRobloxChannel", &["production"])?;
    set("nativeOverrideChannelPlatformName", &["GoogleAndroidApp"])?;
    set("nativeSetRobloxVersion", &[&version])?;
    guest.call_if_present(
        elf,
        &format!("{SETTINGS_PREFIX}nativeSetDeviceInfo"),
        class,
        &[guest.jni().device_params()?],
    )?;
    set("nativeSetBaseDataDirectories", &[DATA, EXTERNAL])?;
    set("nativeSetCacheDirectory", &[DATA])?;
    set("nativeSetFilesDirectory", &[&format!("{DATA}/files")])?;
    set(
        "nativeSetExternalDirectory",
        &[&format!("{EXTERNAL}/files")],
    )?;
    set("nativeSetPreferencesFile", &["prefs"])?;
    if let Some((host, port)) = crate::http::proxy() {
        guest.call_if_present(
            elf,
            &format!("{SETTINGS_PREFIX}nativeSetHttpClientProxy"),
            class,
            &[
                guest.jni().new_string_utf(host)?,
                usize::from(*port) as *mut c_void,
            ],
        )?;
        crate::logger::info("Roblox connects to its websites through your proxy");
    }
    set("nativeInitFastLog", &[])?;
    if let Some(cookies) = super::session::startup_cookies() {
        set(
            "nativeSetMultipleCookies",
            &["https://www.roblox.com/", &cookies],
        )?;
    }
    if let Some(account) = super::session::account() {
        set("nativeSetUserId", &[&account.id.to_string()])?;
    }
    Ok(())
}

/// Runs after the asset path is known and before Roblox's global init.
pub fn before_global_init(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    create_directories()?;
    apply_native_settings(guest, elf)?;

    let jni = guest.jni();
    let assets = jni.singleton_object("android/content/res/AssetManager")?;
    guest.call_if_present(
        elf,
        "Java_com_roblox_client_JNIAAssetManagerSetup_initNative",
        guest.class("com/roblox/client/JNIAAssetManagerSetup")?,
        &[assets],
    )?;
    guest.call_if_present(
        elf,
        "Java_com_roblox_client_LocalStorageManager_initStorageManagerNativeV3",
        jni.singleton_object("com/roblox/client/LocalStorageManager")?,
        &[
            assets,
            jni.new_string_utf(&format!("{DATA}/files"))?,
            jni.new_string_utf(&format!("{DATA}/cache"))?,
        ],
    )?;
    guest.call_if_present(
        elf,
        "Java_com_roblox_universalapp_linking_JNIBaseUrlProtocol_init",
        guest.class("com/roblox/universalapp/linking/JNIBaseUrlProtocol")?,
        &[jni.singleton_object("com/roblox/client/startup/MainGameActivity")?],
    )
}

/// Runs right before `nativeAppBridgeAppStart`.
pub fn before_app_start(guest: &GuestLibrary, elf: &ElfFile) -> Result<(), String> {
    super::audio::install(guest.jni())?;
    super::voice_chat::install(guest.jni())?;
    super::fullscreen::install(guest.jni())?;
    super::message_bus::install(guest, elf)?;
    super::browser_service::install(guest, elf)?;
    let getter = format!("{SETTINGS_PREFIX}nativeGetCookiesForDomain");
    if let Some(address) = guest.entry_point(elf, &getter)? {
        super::session::connect(super::session::EngineCookies {
            jni: guest.jni().clone(),
            get: unsafe { std::mem::transmute::<u64, super::session::CookieGetter>(address) },
        });
    }
    let not_first_install = std::ptr::null_mut::<c_void>();
    guest.call_if_present(
        elf,
        "Java_com_roblox_engine_jni_NativeAppBridgeInterface_setIsFirstInstall",
        guest.class("com/roblox/engine/jni/NativeAppBridgeInterface")?,
        &[not_first_install],
    )
}

/// Tells Roblox it is visible, between its V2 init and the app start.
pub fn enter_window(
    guest: &GuestLibrary,
    elf: &ElfFile,
    refresh_rate: Option<f32>,
) -> Result<(), String> {
    const NATIVE_GL: &str = "Java_com_roblox_engine_jni_NativeGLInterface_";
    let class = guest.class("com/roblox/engine/jni/NativeGLInterface")?;
    guest.call_if_present(
        elf,
        "Java_com_roblox_universalapp_applifecyclenativeadapter_JNIAppLifecycleNativeAdapter_setActive",
        class,
        &[],
    )?;
    guest.call_if_present(
        elf,
        &format!("{NATIVE_GL}nativeOnFragmentStart"),
        class,
        &[],
    )?;
    if let Some(rate) = refresh_rate {
        guest.call_with_float(
            elf,
            &format!("{NATIVE_GL}nativePassCurrentDisplayRefreshRate"),
            class,
            rate,
        )?;
    }
    Ok(())
}
