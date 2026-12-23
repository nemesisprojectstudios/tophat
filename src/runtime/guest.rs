// SPDX-License-Identifier: Apache-2.0

//! Guest library composition and Nightcap-compatible startup policy.
//!
//! Mapping and relocation are kept separate from calling guest code. The
//! default policy skips Roblox's native constructors; an explicit policy can
//! replay them for Nightcap-compatible interactive startup. Initialization
//! resolves and calls `JNI_OnLoad`, and finalization requires an explicit call.

#![cfg(all(unix, target_pointer_width = "64"))]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::elfid::{DynamicSymbol, ElfFile, GUEST_ELF_MACHINE, PT_LOAD, SHN_ABS, SHN_UNDEF};

use super::dependency::DependencySet;
use super::elf_mapper::{ExecutableElf, RuntimeMetadata};
use super::guest_lifecycle::{GuestDestructor, GuestLifecycle};
use super::jni_ffi::{JavaVm, JniEnv};
use super::jni_runtime::JniRuntime;
use super::jnivm::JNI_VERSION_1_6;
use super::linker::{HostSymbolResolver, LinkerRegistry};

const PF_X: u32 = 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConstructorPolicy {
    #[default]
    Skip,
    RunAll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitializationReport {
    pub constructors_run: usize,
    pub jni_version: i32,
}

pub struct HeadlessStartupReport {
    pub initialization: InitializationReport,
    pub dependency_count: usize,
    pub client_settings_result: i32,
}

const NATIVE_GL_CLASS: &str = "com/roblox/engine/jni/NativeGLInterface";
const NATIVE_GL_PREFIX: &str = "Java_com_roblox_engine_jni_NativeGLInterface_";

type NoArgument = unsafe extern "C" fn(*mut JniEnv, *mut c_void);
type StartApp = unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void);
type UpdateSurface = unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, *mut c_void);
type SetBackground = unsafe extern "C" fn(*mut JniEnv, *mut c_void, u8, *mut c_void);

pub struct NativeCalls {
    jni: JniRuntime,
    class: *mut c_void,
    call_messages: Option<u64>,
    set_background: u64,
    pause: Option<u64>,
    destroy: Option<u64>,
    update_surface: Option<u64>,
    start: Option<u64>,
}

impl NativeCalls {
    fn call(&self, address: Option<u64>) -> Result<(), String> {
        if let Some(address) = address {
            let env = self.jni.attach_current_thread()?;
            let function: NoArgument = unsafe { std::mem::transmute(address) };
            unsafe { function(env, self.class) };
        }
        Ok(())
    }

    /// Runs the work Roblox queued for Android's main thread, on the calling
    /// thread. `env` comes from `attach`, because this runs thousands of times
    /// a second.
    pub fn call_messages(&self, env: *mut JniEnv) {
        if let Some(address) = self.call_messages {
            let function: NoArgument = unsafe { std::mem::transmute(address) };
            unsafe { function(env, self.class) };
        }
    }

    pub fn attach(&self) -> Result<*mut JniEnv, String> {
        if self.call_messages.is_none() {
            crate::logger::warn("Roblox does not export its main-thread message pump");
        }
        self.jni.attach_current_thread()
    }

    pub fn set_background(&self, background: bool, reason: &str) -> Result<(), String> {
        let env = self.jni.attach_current_thread()?;
        let reason = self.jni.new_string_utf(reason)?;
        let function: SetBackground = unsafe { std::mem::transmute(self.set_background) };
        unsafe { function(env, self.class, background.into(), reason) };
        if self.jni.has_exception()? {
            return Err("setTaskSchedulerBackgroundMode left a pending JNI exception".to_string());
        }
        Ok(())
    }

    /// Tells Roblox the window's current size, so it rebuilds its swapchain.
    pub fn update_surface(&self, asset_path: &str) -> Result<(), String> {
        let Some(address) = self.update_surface else {
            return Ok(());
        };
        let env = self.jni.attach_current_thread()?;
        let surface = self.jni.singleton_object("android/view/Surface")?;
        let platform = self.jni.platform_params(asset_path, false)?;
        let function: UpdateSurface = unsafe { std::mem::transmute(address) };
        unsafe { function(env, self.class, surface, platform) };
        if self.jni.has_exception()? {
            return Err("the surface update left a pending JNI exception".to_string());
        }
        Ok(())
    }

    /// Wakes Roblox's app after a game. It draws again by itself, but ignores
    /// all input until it was paused and started once more.
    pub fn restart_app(&self, asset_path: &str, app_params: &str) -> Result<(), String> {
        let Some(address) = self.start.filter(|_| self.pause.is_some()) else {
            return Ok(());
        };
        self.call(self.pause)?;
        self.set_background(true, "ASMA.stop")?;
        self.set_background(false, "ASMA.start")?;
        let env = self.jni.attach_current_thread()?;
        let params = self.jni.start_app_params(app_params, asset_path, false)?;
        let function: StartApp = unsafe { std::mem::transmute(address) };
        unsafe { function(env, self.class, params) };
        if self.jni.has_exception()? {
            return Err("restarting the app left a pending JNI exception".to_string());
        }
        Ok(())
    }

    /// Android's stop sequence for the activity that hosts Roblox.
    pub fn stop_app(&self) -> Result<(), String> {
        self.call(self.pause)?;
        self.set_background(true, "ASMA.stop")?;
        self.call(self.destroy)
    }
}

#[derive(Default)]
enum Foreground {
    #[default]
    Idle,
    Requested,
    Running,
    Done,
}

/// Work the startup thread hands to the main thread.
#[derive(Default)]
pub struct MainThread {
    refresh_rate: Option<f32>,
    messages_allowed: AtomicBool,
    foreground: Mutex<Foreground>,
    changed: Condvar,
}

impl MainThread {
    /// `refresh_rate` is the display's, in Hz.
    pub fn new(refresh_rate: Option<f32>) -> Self {
        MainThread {
            refresh_rate,
            ..Default::default()
        }
    }

    fn foreground(&self) -> MutexGuard<'_, Foreground> {
        self.foreground
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn allow_messages(&self) {
        self.messages_allowed.store(true, Ordering::Release);
    }

    /// Asks the main thread to bring the task scheduler to the foreground.
    /// Returns false if it did not start in time and the caller must do it.
    fn request_foreground(&self) -> bool {
        *self.foreground() = Foreground::Requested;
        let (mut state, timeout) = self
            .changed
            .wait_timeout_while(self.foreground(), Duration::from_secs(3), |state| {
                !matches!(state, Foreground::Done)
            })
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Once the main thread has begun, a second call would only race it.
        if timeout.timed_out() && matches!(*state, Foreground::Requested) {
            crate::logger::warn("The main thread did not take over the task scheduler in time");
            *state = Foreground::Idle;
            return false;
        }
        true
    }

    /// Serves pending requests and Roblox's messages once, on the main thread.
    pub fn serve(&self, calls: &NativeCalls, env: *mut JniEnv) -> Result<(), String> {
        let requested = {
            let mut state = self.foreground();
            let requested = matches!(*state, Foreground::Requested);
            if requested {
                *state = Foreground::Running;
            }
            requested
        };
        if requested {
            let result = calls.set_background(false, "ASMA.start");
            *self.foreground() = Foreground::Done;
            self.changed.notify_all();
            result?;
        }
        if self.messages_allowed.load(Ordering::Acquire) {
            calls.call_messages(env);
        }
        Ok(())
    }
}

pub struct GuestLibrary {
    lifecycle: GuestLifecycle,
    executable: ExecutableElf,
    dependencies: DependencySet,
    jni: JniRuntime,
    machine: u16,
    executable_ranges: Vec<(u64, u64)>,
    callable_ranges: Vec<(u64, u64)>,
    jni_on_load: Option<u64>,
    jni_on_unload: Option<u64>,
    policy: ConstructorPolicy,
    constructors_called: bool,
    initialized: bool,
    finalized: bool,
}

impl GuestLibrary {
    pub fn load<F>(elf: &ElfFile, resolver: F) -> Result<GuestLibrary, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        Self::load_with_policy(elf, resolver, ConstructorPolicy::Skip)
    }

    pub fn load_with_policy<F>(
        elf: &ElfFile,
        resolver: F,
        policy: ConstructorPolicy,
    ) -> Result<GuestLibrary, String>
    where
        F: FnMut(&str, &DynamicSymbol) -> Result<Option<u64>, String>,
    {
        let executable = ExecutableElf::map(elf, resolver)?;
        let executable_ranges = executable_ranges(elf, executable.load_bias())?;
        let lifecycle = GuestLifecycle::new(mapped_ranges(elf, executable.load_bias())?)?;
        let jni_on_load = symbol_address(
            elf,
            executable.load_bias(),
            "JNI_OnLoad",
            &executable_ranges,
        )?;
        let jni_on_unload = symbol_address(
            elf,
            executable.load_bias(),
            "JNI_OnUnload",
            &executable_ranges,
        )?;
        Ok(GuestLibrary {
            lifecycle,
            executable,
            dependencies: DependencySet::empty(),
            jni: JniRuntime::new()?,
            machine: elf.machine,
            callable_ranges: executable_ranges.clone(),
            executable_ranges,
            jni_on_load,
            jni_on_unload,
            policy,
            constructors_called: false,
            initialized: false,
            finalized: false,
        })
    }

    pub fn load_with_registry<F>(
        elf: &ElfFile,
        registry: &LinkerRegistry,
        host_atoi_matches_bionic: bool,
        mut host: F,
    ) -> Result<GuestLibrary, String>
    where
        F: FnMut(&str) -> Option<usize>,
    {
        let soname = elf.soname()?.unwrap_or_else(|| "libroblox.so".to_string());
        Self::load_with_policy(
            elf,
            |name, _| {
                Ok(registry
                    .resolve_symbol_with(&soname, name, host_atoi_matches_bionic, &mut host)
                    .map(|address| address as u64))
            },
            ConstructorPolicy::Skip,
        )
    }

    pub fn load_with_host_resolver(
        elf: &ElfFile,
        registry: &LinkerRegistry,
        host_atoi_matches_bionic: bool,
    ) -> Result<GuestLibrary, String> {
        Self::load_with_registry(elf, registry, host_atoi_matches_bionic, |name| {
            HostSymbolResolver.resolve(name)
        })
    }

    pub fn load_with_dependencies<F>(
        elf: &ElfFile,
        directory: &std::path::Path,
        registry: &LinkerRegistry,
        host_atoi_matches_bionic: bool,
        host: F,
    ) -> Result<GuestLibrary, String>
    where
        F: FnMut(&str) -> Option<usize>,
    {
        Self::load_with_dependencies_and_policy(
            elf,
            directory,
            registry,
            host_atoi_matches_bionic,
            host,
            ConstructorPolicy::Skip,
        )
    }

    pub fn load_with_dependencies_and_policy<F>(
        elf: &ElfFile,
        directory: &std::path::Path,
        registry: &LinkerRegistry,
        host_atoi_matches_bionic: bool,
        mut host: F,
        policy: ConstructorPolicy,
    ) -> Result<GuestLibrary, String>
    where
        F: FnMut(&str) -> Option<usize>,
    {
        let dependencies = DependencySet::load(
            elf,
            directory,
            registry,
            host_atoi_matches_bionic,
            &mut host,
        )?;
        let soname = elf.soname()?.unwrap_or_else(|| "libroblox.so".to_string());
        let mut guest = Self::load_with_policy(
            elf,
            |name, _| {
                if let Some(address) = dependencies.resolve_symbol(name) {
                    return Ok(Some(address));
                }
                Ok(registry
                    .resolve_symbol_with(&soname, name, host_atoi_matches_bionic, &mut host)
                    .map(|address| address as u64))
            },
            policy,
        )?;
        let mut lifecycle_ranges = Vec::new();
        for library in dependencies.libraries() {
            lifecycle_ranges.extend(mapped_ranges(&library.elf, library.executable.load_bias())?);
            guest.callable_ranges.extend(executable_ranges(
                &library.elf,
                library.executable.load_bias(),
            )?);
        }
        guest.lifecycle.add_ranges(lifecycle_ranges)?;
        guest.dependencies = dependencies;
        Ok(guest)
    }

    pub fn dependencies(&self) -> &DependencySet {
        &self.dependencies
    }

    pub fn jni(&self) -> &JniRuntime {
        &self.jni
    }

    pub fn metadata(&self) -> Option<&RuntimeMetadata> {
        self.executable.metadata()
    }

    pub fn executable(&self) -> &ExecutableElf {
        &self.executable
    }

    /// The library's memory: address, size and whether it is writable.
    pub fn data_segments(&self, elf: &ElfFile) -> Vec<(usize, usize, bool)> {
        const WRITABLE: u32 = 2;
        let bias = self.executable.load_bias();
        elf.program_headers()
            .unwrap_or_default()
            .into_iter()
            .filter(|header| header.segment_type == PT_LOAD && header.memory_size > 0)
            .map(|header| {
                let start = (bias + header.virtual_address) as usize;
                let is_writable = header.flags & WRITABLE != 0;
                (start, header.memory_size as usize, is_writable)
            })
            .collect()
    }

    pub fn resolve_symbol(&self, elf: &ElfFile, name: &str) -> Result<Option<u64>, String> {
        symbol_address(
            elf,
            self.executable.load_bias(),
            name,
            &self.executable_ranges,
        )
    }

    pub fn initialize(&mut self) -> Result<InitializationReport, String> {
        if self.initialized {
            return Err("guest library is already initialized".to_string());
        }
        self.finalized = false;
        let mut constructors_run = 0;
        if self.policy == ConstructorPolicy::RunAll {
            let metadata = self
                .executable
                .metadata()
                .ok_or_else(|| "guest metadata is unavailable".to_string())?;
            if let Some(initializer) = metadata.legacy_initializer {
                self.call_void(initializer)?;
                constructors_run += 1;
            }
            for initializer in metadata.initializers.clone() {
                self.call_void(initializer)?;
                constructors_run += 1;
            }
            self.constructors_called = true;
            self.ensure_no_exception("guest constructors")?;
        }
        let jni_on_load = self
            .jni_on_load
            .ok_or_else(|| "JNI_OnLoad symbol not found".to_string())?;
        self.ensure_callable(jni_on_load)?;
        let function: unsafe extern "C" fn(*mut JavaVm, *mut c_void) -> i32 =
            unsafe { std::mem::transmute(jni_on_load) };
        self.jni.attach_current_thread()?;
        let jni_version = unsafe { function(self.jni.java_vm_ptr(), std::ptr::null_mut()) };
        self.jni.restore_functions()?;
        self.ensure_no_exception("JNI_OnLoad")?;
        if jni_version != JNI_VERSION_1_6 {
            return Err(format!(
                "JNI_OnLoad returned unsupported JNI version {jni_version:#x}"
            ));
        }
        self.initialized = true;
        Ok(InitializationReport {
            constructors_run,
            jni_version,
        })
    }

    pub fn start_headless(
        &mut self,
        elf: &ElfFile,
        asset_path: &str,
        app_params: &str,
    ) -> Result<HeadlessStartupReport, String> {
        let initialization = self.initialize()?;
        self.start_app(elf, asset_path, app_params, None)
            .map(|client_settings_result| HeadlessStartupReport {
                initialization,
                dependency_count: self.dependencies.len(),
                client_settings_result,
            })
    }

    /// Runs Roblox's startup sequence after `initialize`. With `main_thread`
    /// this must run on another thread while the main thread serves requests.
    pub fn start_app(
        &mut self,
        elf: &ElfFile,
        asset_path: &str,
        app_params: &str,
        main_thread: Option<&MainThread>,
    ) -> Result<i32, String> {
        super::android_assets::configure(
            std::path::Path::new(asset_path),
            std::env::var_os("TOPHAT_ASSET_OVERLAY_DIR")
                .filter(|_| {
                    let config = crate::config::load_text();
                    crate::yamlcfg::get(&config, "assets.overlay").as_deref() != Some("false")
                })
                .map(Into::into),
        );
        let mut steps = StepTimer::new();
        self.call_set_asset_path(elf, asset_path)?;
        #[cfg(target_os = "linux")]
        super::startup_bridges::before_global_init(self, elf)?;
        steps.done("asset path");
        self.call_game_global_init(elf)?;
        steps.done("global init");
        self.call_update_adapter_init(elf)?;
        steps.done("adapter init");
        let client_settings_result = self.call_init_client_settings(elf)?;
        steps.done("client settings");
        #[cfg(target_os = "linux")]
        super::startup_bridges::apply_native_settings(self, elf)?;
        steps.done("native settings");
        self.call_post_client_settings(elf)?;
        steps.done("after client settings");
        #[cfg(target_os = "linux")]
        super::startup_bridges::before_app_start(self, elf)?;
        steps.done("bridges");
        self.call_app_bridge_app_start(elf)?;
        steps.done("app bridge start");
        let headless = main_thread.is_none();
        self.call_app_bridge_init(elf, asset_path, app_params, headless)?;
        steps.done("app bridge init");
        #[cfg(target_os = "linux")]
        if let Some(main_thread) = main_thread {
            super::startup_bridges::enter_window(self, elf, main_thread.refresh_rate)?;
        }
        let moved = main_thread.is_some_and(|main_thread| {
            main_thread.allow_messages();
            main_thread.request_foreground()
        });
        if !moved {
            self.native_calls(elf)?
                .set_background(false, "ASMA.start")?;
        }
        self.call_start_app(elf, asset_path, app_params, headless)?;
        steps.done("app start");
        self.call_start_lua_app(elf)?;
        self.call_send_app_ready(elf)?;
        steps.done("app ready");
        Ok(client_settings_result)
    }

    /// Entry points the main thread calls while another thread owns the guest.
    pub fn native_calls(&self, elf: &ElfFile) -> Result<NativeCalls, String> {
        let find = |name: &str| self.entry_point(elf, &format!("{NATIVE_GL_PREFIX}{name}"));
        Ok(NativeCalls {
            jni: self.jni.clone(),
            class: self.class(NATIVE_GL_CLASS)?,
            call_messages: find("nativeCallMessagesFromMainThread")?,
            set_background: find("setTaskSchedulerBackgroundMode")?
                .ok_or_else(|| "setTaskSchedulerBackgroundMode symbol not found".to_string())?,
            pause: find("nativeAppBridgeV2PauseApp")?,
            destroy: find("nativeAppBridgeV2DestroyApp")?,
            update_surface: find("nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams")?,
            start: find("nativeAppBridgeV2StartAppWithParams")?,
        })
    }

    /// The checked address of an exported function, or none if Roblox lacks it.
    pub fn entry_point(&self, elf: &ElfFile, symbol: &str) -> Result<Option<u64>, String> {
        let address = self.resolve_symbol(elf, symbol)?;
        if let Some(address) = address {
            self.ensure_callable(address)?;
        }
        Ok(address)
    }

    pub fn class(&self, name: &str) -> Result<*mut c_void, String> {
        Ok(self.jni.class_handle(name)?.get() as *mut c_void)
    }

    /// Calls a JNI entry point whose arguments are all handles or integers that
    /// fit a pointer. Roblox drops entry points between versions, so a missing
    /// one is logged and skipped, as Nightcap does.
    pub fn call_if_present(
        &self,
        elf: &ElfFile,
        symbol: &str,
        receiver: *mut c_void,
        arguments: &[*mut c_void],
    ) -> Result<(), String> {
        let Some(address) = self.resolve_symbol(elf, symbol)? else {
            crate::logger::warn(&format!("Roblox does not export {symbol}; skipped"));
            return Ok(());
        };
        self.ensure_callable(address)?;
        let env = self.jni.attach_current_thread()?;
        type P = *mut c_void;
        type E = *mut JniEnv;
        unsafe {
            use std::mem::transmute;
            match *arguments {
                [] => transmute::<u64, unsafe extern "C" fn(E, P)>(address)(env, receiver),
                [a] => transmute::<u64, unsafe extern "C" fn(E, P, P)>(address)(env, receiver, a),
                [a, b] => {
                    transmute::<u64, unsafe extern "C" fn(E, P, P, P)>(address)(env, receiver, a, b)
                }
                [a, b, c] => transmute::<u64, unsafe extern "C" fn(E, P, P, P, P)>(address)(
                    env, receiver, a, b, c,
                ),
                _ => return Err(format!("{symbol} has too many arguments")),
            }
        }
        self.ensure_no_exception(symbol)
    }

    pub fn call_with_float(
        &self,
        elf: &ElfFile,
        symbol: &str,
        receiver: *mut c_void,
        value: f32,
    ) -> Result<(), String> {
        let Some(address) = self.resolve_symbol(elf, symbol)? else {
            crate::logger::warn(&format!("Roblox does not export {symbol}; skipped"));
            return Ok(());
        };
        self.ensure_callable(address)?;
        let env = self.jni.attach_current_thread()?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void, f32) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, receiver, value) };
        self.ensure_no_exception(symbol)
    }

    fn call_native_no_arg(
        &mut self,
        elf: &ElfFile,
        symbol: &str,
        class_name: &str,
    ) -> Result<(), String> {
        let address = self
            .resolve_symbol(elf, symbol)?
            .ok_or_else(|| format!("{symbol} symbol not found"))?;
        self.ensure_callable(address)?;
        let class = self.jni.class_handle(class_name)?;
        let env = self.jni.attach_current_thread()?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void) };
        self.ensure_no_exception(symbol)?;
        Ok(())
    }

    pub fn call_set_asset_path(&mut self, elf: &ElfFile, path: &str) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_client_startup_MainGameActivity_nativeSetAssetPath",
            )?
            .ok_or_else(|| "nativeSetAssetPath symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/client/startup/MainGameActivity")?;
        let env = self.jni.attach_current_thread()?;
        let path = self.jni.new_string_utf(path)?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void, path) };
        self.ensure_no_exception("nativeSetAssetPath")?;
        Ok(())
    }

    pub fn call_game_global_init(&mut self, elf: &ElfFile) -> Result<(), String> {
        self.call_native_no_arg(
            elf,
            "Java_com_roblox_engine_jni_NativeGLInterface_nativeGameGlobalInit",
            "com/roblox/engine/jni/NativeGLInterface",
        )
    }

    pub fn call_update_adapter_init(&mut self, elf: &ElfFile) -> Result<(), String> {
        self.call_native_no_arg(
            elf,
            "Java_com_roblox_engine_jni_NativeGLInterface_nativeUpdateAdapterInit",
            "com/roblox/engine/jni/NativeGLInterface",
        )
    }

    pub fn call_init_client_settings(&mut self, elf: &ElfFile) -> Result<i32, String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings",
            )?
            .ok_or_else(|| "nativeInitClientSettings symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeGLInterface")?;
        let env = self.jni.attach_current_thread()?;
        let settings_json = super::client_settings::current();
        let settings = self.jni.new_string_utf(settings_json)?;
        let overrides = self
            .jni
            .new_string_utf(&super::client_settings::overrides())?;
        let group = self.jni.new_string_utf(
            &std::env::var("MOCKTAIL_CLIENT_SETTINGS_GROUP")
                .unwrap_or_else(|_| "GoogleAndroidApp".to_string()),
        )?;
        let function: unsafe extern "C" fn(
            *mut JniEnv,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> i32 = unsafe { std::mem::transmute(address) };
        let result =
            unsafe { function(env, class.get() as *mut c_void, settings, overrides, group) };
        // The settings are several megabytes.
        self.jni.release_arguments(&[settings, overrides, group]);
        self.ensure_no_exception("nativeInitClientSettings")?;
        Ok(result)
    }

    pub fn call_post_client_settings(&mut self, elf: &ElfFile) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3",
            )?
            .ok_or_else(|| "nativePostClientSettingsLoadedInitialization3 symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeGLInterface")?;
        let env = self.jni.attach_current_thread()?;
        let exit_info_list = self.jni.allocate_object("java/util/ArrayList")?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void, exit_info_list) };
        self.ensure_no_exception("nativePostClientSettingsLoadedInitialization3")?;
        Ok(())
    }

    pub fn call_app_bridge_init(
        &mut self,
        elf: &ElfFile,
        asset_path: &str,
        app_params: &str,
        headless: bool,
    ) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams",
            )?
            .ok_or_else(|| "nativeAppBridgeV2InitWithParams symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeGLInterface")?;
        let env = self.jni.attach_current_thread()?;
        let settings_json = super::client_settings::current();
        let fast_flags =
            std::env::var("MOCKTAIL_FAST_FLAGS_JSON").unwrap_or_else(|_| "{}".to_string());
        let params = self.jni.app_bridge_init_params(
            settings_json,
            &fast_flags,
            app_params,
            asset_path,
            headless,
        )?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void, params) };
        self.jni.release_arguments(&[params]);
        self.ensure_no_exception("nativeAppBridgeV2InitWithParams")?;
        Ok(())
    }

    pub fn call_app_bridge_app_start(&mut self, elf: &ElfFile) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeAppBridgeInterface_nativeAppBridgeAppStart__Ljava_lang_String_2Ljava_lang_String_2ZLjava_lang_String_2Ljava_lang_String_2Ljava_lang_String_2",
            )?
            .ok_or_else(|| "nativeAppBridgeAppStart symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeAppBridgeInterface")?;
        let env = self.jni.attach_current_thread()?;
        let base_url = self.jni.new_string_utf("https://www.roblox.com/")?;
        let user_agent =
            self.jni
                .new_string_utf(&std::env::var("MOCKTAIL_USER_AGENT").unwrap_or_else(|_| {
                    "Roblox/unknown (Linux; Android 33; Mocktail)".to_string()
                }))?;
        let android_id = self.jni.new_string_utf(
            &std::env::var("MOCKTAIL_ANDROID_ID")
                .unwrap_or_else(|_| "0000000000000000".to_string()),
        )?;
        let launch_source = self.jni.new_string_utf(
            &std::env::var("MOCKTAIL_LAUNCH_SOURCE").unwrap_or_else(|_| "AppAndroidV".to_string()),
        )?;
        let empty = self.jni.new_string_utf("")?;
        let function: unsafe extern "C" fn(
            *mut JniEnv,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            u8,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) = unsafe { std::mem::transmute(address) };
        unsafe {
            function(
                env,
                class.get() as *mut c_void,
                base_url,
                user_agent,
                0,
                android_id,
                launch_source,
                empty,
            )
        };
        self.ensure_no_exception("nativeAppBridgeAppStart")?;
        Ok(())
    }

    pub fn call_start_app(
        &mut self,
        elf: &ElfFile,
        asset_path: &str,
        app_params: &str,
        headless: bool,
    ) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2StartAppWithParams",
            )?
            .ok_or_else(|| "nativeAppBridgeV2StartAppWithParams symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeGLInterface")?;
        let env = self.jni.attach_current_thread()?;
        let params = self
            .jni
            .start_app_params(app_params, asset_path, headless)?;
        let function: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void, params) };
        self.ensure_no_exception("nativeAppBridgeV2StartAppWithParams")?;
        Ok(())
    }

    pub fn call_start_lua_app(&mut self, elf: &ElfFile) -> Result<(), String> {
        self.call_native_no_arg(
            elf,
            "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeStartLuaAppDM",
            "com/roblox/engine/jni/NativeGLInterface",
        )
    }

    pub fn call_send_app_ready(&mut self, elf: &ElfFile) -> Result<(), String> {
        let address = self
            .resolve_symbol(
                elf,
                "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2SendAppEventOnAppReady",
            )?
            .ok_or_else(|| "nativeAppBridgeV2SendAppEventOnAppReady symbol not found".to_string())?;
        self.ensure_callable(address)?;
        let class = self
            .jni
            .class_handle("com/roblox/engine/jni/NativeGLInterface")?;
        let env = self.jni.attach_current_thread()?;
        let empty = self.jni.new_string_utf("")?;
        let home = self.jni.new_string_utf("Home")?;
        let function: unsafe extern "C" fn(
            *mut JniEnv,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) = unsafe { std::mem::transmute(address) };
        unsafe { function(env, class.get() as *mut c_void, empty, empty, empty, home) };
        self.ensure_no_exception("nativeAppBridgeV2SendAppEventOnAppReady")?;
        Ok(())
    }

    pub fn finalize(&mut self) -> Result<usize, String> {
        if self.finalized {
            return Ok(0);
        }
        let mut errors = Vec::new();
        let mut finalizers_run = 0;
        if self.initialized {
            if let Some(unload) = self.jni_on_unload {
                if let Err(error) = self.call_jni_unload(unload) {
                    errors.push(error);
                }
            }
        }
        // C++ destroys the finalizing thread's thread_locals before statics.
        #[cfg(target_os = "linux")]
        super::bionic_pthread::run_thread_destructors();
        while let Some(destructor) = self.lifecycle.next_destructor() {
            if let Err(error) = self.call_destructor(destructor) {
                errors.push(error);
            }
        }
        if self.constructors_called {
            let finalizers = self
                .executable
                .metadata()
                .map(|metadata| (metadata.finalizers.clone(), metadata.legacy_finalizer));
            match finalizers {
                Some((finalizers, legacy_finalizer)) => {
                    for finalizer in finalizers.into_iter().rev() {
                        match self.call_void(finalizer) {
                            Ok(()) => finalizers_run += 1,
                            Err(error) => errors.push(error),
                        }
                        if let Err(error) = self.ensure_no_exception("guest finalizer") {
                            errors.push(error);
                        }
                    }
                    if let Some(finalizer) = legacy_finalizer {
                        match self.call_void(finalizer) {
                            Ok(()) => finalizers_run += 1,
                            Err(error) => errors.push(error),
                        }
                        if let Err(error) = self.ensure_no_exception("guest finalizer") {
                            errors.push(error);
                        }
                    }
                }
                None => errors.push("guest metadata is unavailable".to_string()),
            }
            self.constructors_called = false;
        }
        if self.initialized {
            if let Err(error) = self.jni.restore_functions() {
                errors.push(error);
            }
            if self.jni.current_environment().is_some() {
                if let Err(error) = self.jni.detach_current_thread() {
                    errors.push(error);
                }
            }
            self.initialized = false;
        }
        self.finalized = true;
        if errors.is_empty() {
            Ok(finalizers_run)
        } else {
            Err(errors.remove(0))
        }
    }

    fn call_destructor(&self, destructor: GuestDestructor) -> Result<(), String> {
        self.ensure_callable(destructor.function as u64)?;
        if destructor.with_argument {
            let function: unsafe extern "C" fn(*mut c_void) =
                unsafe { std::mem::transmute(destructor.function) };
            unsafe { function(destructor.argument as *mut c_void) };
        } else {
            let function: unsafe extern "C" fn() =
                unsafe { std::mem::transmute(destructor.function) };
            unsafe { function() };
        }
        self.ensure_no_exception("guest destructor")
    }

    fn call_jni_unload(&self, address: u64) -> Result<(), String> {
        self.ensure_callable(address)?;
        self.jni.attach_current_thread()?;
        let function: unsafe extern "C" fn(*mut JavaVm, *mut c_void) =
            unsafe { std::mem::transmute(address) };
        unsafe { function(self.jni.java_vm_ptr(), std::ptr::null_mut()) };
        self.jni.restore_functions()?;
        self.ensure_no_exception("JNI_OnUnload")
    }

    fn ensure_no_exception(&self, step: &str) -> Result<(), String> {
        if self.jni.has_exception()? {
            return Err(format!("{step} left a pending JNI exception"));
        }
        Ok(())
    }

    fn ensure_callable(&self, address: u64) -> Result<(), String> {
        if self.machine != GUEST_ELF_MACHINE {
            return Err(format!(
                "guest ELF machine {} does not match host machine {}",
                self.machine, GUEST_ELF_MACHINE
            ));
        }
        if address == 0
            || !self
                .callable_ranges
                .iter()
                .any(|(start, end)| address >= *start && address < *end)
        {
            return Err(format!(
                "guest function address {address:#x} is not executable"
            ));
        }
        Ok(())
    }

    /// Whether `length` bytes at `address` belong to Roblox's code.
    pub fn is_code(&self, address: u64, length: usize) -> bool {
        self.callable_ranges.iter().any(|(start, end)| {
            address >= *start
                && address
                    .checked_add(length as u64)
                    .is_some_and(|last| last <= *end)
        })
    }

    fn call_void(&self, address: u64) -> Result<(), String> {
        self.ensure_callable(address)?;
        let function: unsafe extern "C" fn() = unsafe { std::mem::transmute(address) };
        unsafe { function() };
        Ok(())
    }
}

impl Drop for GuestLibrary {
    fn drop(&mut self) {
        let _ = self.finalize();
    }
}

/// Logs which startup steps are slow.
struct StepTimer(std::time::Instant);

impl StepTimer {
    fn new() -> StepTimer {
        StepTimer(std::time::Instant::now())
    }

    fn done(&mut self, step: &str) {
        let took = std::mem::replace(&mut self.0, std::time::Instant::now()).elapsed();
        if took.as_millis() >= 100 {
            crate::logger::info(&format!("Startup: {step} took {} ms", took.as_millis()));
        }
    }
}

fn mapped_ranges(elf: &ElfFile, load_bias: u64) -> Result<Vec<(u64, u64)>, String> {
    let mut ranges = Vec::new();
    for header in elf.program_headers()? {
        if header.segment_type != PT_LOAD || header.memory_size == 0 {
            continue;
        }
        let start = load_bias
            .checked_add(header.virtual_address)
            .ok_or_else(|| "guest mapping address is invalid".to_string())?;
        let end = start
            .checked_add(header.memory_size)
            .ok_or_else(|| "guest mapping range is invalid".to_string())?;
        ranges.push((start, end));
    }
    if ranges.is_empty() {
        return Err("guest ELF has no mapped PT_LOAD segment".to_string());
    }
    Ok(ranges)
}

fn executable_ranges(elf: &ElfFile, load_bias: u64) -> Result<Vec<(u64, u64)>, String> {
    let mut ranges = Vec::new();
    for header in elf.program_headers()? {
        if header.segment_type != PT_LOAD || header.flags & PF_X == 0 || header.memory_size == 0 {
            continue;
        }
        let start = load_bias
            .checked_add(header.virtual_address)
            .ok_or_else(|| "guest executable address is invalid".to_string())?;
        let end = start
            .checked_add(header.memory_size)
            .ok_or_else(|| "guest executable range is invalid".to_string())?;
        ranges.push((start, end));
    }
    if ranges.is_empty() {
        return Err("guest ELF has no executable PT_LOAD segment".to_string());
    }
    Ok(ranges)
}

fn symbol_address(
    elf: &ElfFile,
    load_bias: u64,
    name: &str,
    ranges: &[(u64, u64)],
) -> Result<Option<u64>, String> {
    let Some(symbol) = elf.dynamic_symbol_named(name)? else {
        return Ok(None);
    };
    if symbol.section_index == SHN_UNDEF || symbol.section_index == SHN_ABS || symbol.value == 0 {
        return Ok(None);
    }
    let address = load_bias
        .checked_add(symbol.value)
        .ok_or_else(|| format!("guest symbol {name} address is invalid"))?;
    if !ranges
        .iter()
        .any(|(start, end)| address >= *start && address < *end)
    {
        return Err(format!(
            "guest symbol {name} is not in an executable segment"
        ));
    }
    Ok(Some(address))
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use crate::elfid::PT_LOAD;

    const DT_NULL: u64 = 0;
    const DT_HASH: u64 = 4;
    const DT_STRTAB: u64 = 5;
    const DT_SYMTAB: u64 = 6;
    const DT_STRSZ: u64 = 10;
    const DT_SYMENT: u64 = 11;
    const DT_INIT: u64 = 12;
    const DT_FINI: u64 = 13;

    fn synthetic_guest(mutate_tables: bool) -> Vec<u8> {
        let dynamic_offset = 176u64;
        let dynamic_size = 8 * 16;
        let strings_offset = dynamic_offset + dynamic_size;
        let strings = b"\0JNI_OnLoad\0";
        let hash_offset = strings_offset + strings.len() as u64;
        let symbols_offset = hash_offset + 8;
        let constructor_offset = symbols_offset + 48;
        let jni_on_load_offset = constructor_offset + 6;
        let jni_code: &[u8] = if mutate_tables {
            &[
                85, 72, 137, 229, 72, 131, 236, 32, 72, 137, 125, 248, 186, 6, 0, 1, 0, 72, 141,
                117, 240, 72, 139, 7, 255, 80, 48, 72, 139, 69, 240, 72, 199, 0, 0, 0, 0, 0, 72,
                139, 125, 248, 72, 199, 7, 0, 0, 0, 0, 184, 6, 0, 1, 0, 201, 195,
            ]
        } else {
            &[0xb8, 0x06, 0x00, 0x01, 0x00, 0xc3]
        };
        let finalizer_offset = jni_on_load_offset + jni_code.len() as u64;
        let file_length = finalizer_offset + 1;
        let mut bytes = vec![0u8; file_length as usize];
        bytes[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[16..18].copy_from_slice(&3u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
        bytes[0x18..0x20].copy_from_slice(&constructor_offset.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
        bytes[0x34..0x36].copy_from_slice(&64u16.to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&2u16.to_le_bytes());

        let mut program_header = |index: usize, kind: u32, flags: u32, offset: u64, size: u64| {
            let base = 64 + index * 56;
            bytes[base..base + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[base + 4..base + 8].copy_from_slice(&flags.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 16..base + 24].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 24..base + 32].copy_from_slice(&offset.to_le_bytes());
            bytes[base + 32..base + 40].copy_from_slice(&size.to_le_bytes());
            bytes[base + 40..base + 48].copy_from_slice(&size.to_le_bytes());
            bytes[base + 48..base + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        };
        program_header(0, PT_LOAD, 5, 0, file_length);
        program_header(1, 2, 4, dynamic_offset, dynamic_size);

        let entries = [
            (DT_STRTAB, strings_offset),
            (DT_STRSZ, strings.len() as u64),
            (DT_SYMTAB, symbols_offset),
            (DT_SYMENT, 24),
            (DT_HASH, hash_offset),
            (DT_INIT, constructor_offset),
            (DT_FINI, finalizer_offset),
            (DT_NULL, 0),
        ];
        for (index, (tag, value)) in entries.into_iter().enumerate() {
            let base = dynamic_offset as usize + index * 16;
            bytes[base..base + 8].copy_from_slice(&tag.to_le_bytes());
            bytes[base + 8..base + 16].copy_from_slice(&value.to_le_bytes());
        }
        bytes[strings_offset as usize..hash_offset as usize].copy_from_slice(strings);
        bytes[hash_offset as usize..hash_offset as usize + 4].copy_from_slice(&1u32.to_le_bytes());
        bytes[hash_offset as usize + 4..hash_offset as usize + 8]
            .copy_from_slice(&2u32.to_le_bytes());
        let symbol = symbols_offset as usize + 24;
        bytes[symbol..symbol + 4].copy_from_slice(&1u32.to_le_bytes());
        bytes[symbol + 4] = 0x12;
        bytes[symbol + 6..symbol + 8].copy_from_slice(&1u16.to_le_bytes());
        bytes[symbol + 8..symbol + 16].copy_from_slice(&jni_on_load_offset.to_le_bytes());
        bytes[symbol + 16..symbol + 24].copy_from_slice(&(jni_code.len() as u64).to_le_bytes());
        bytes[constructor_offset as usize..jni_on_load_offset as usize]
            .copy_from_slice(&[0xb8, 0x06, 0x00, 0x01, 0x00, 0xc3]);
        bytes[jni_on_load_offset as usize..finalizer_offset as usize].copy_from_slice(jni_code);
        bytes[finalizer_offset as usize] = 0xc3;
        bytes
    }

    #[test]
    fn synthetic_guest_initializes_and_finalizes_without_roblox_code() {
        let path = std::env::temp_dir().join(format!("tophat-guest-{}.so", std::process::id()));
        std::fs::write(&path, synthetic_guest(false)).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let registry = super::super::linker::LinkerRegistry::new();
        let mut guest = GuestLibrary::load_with_registry(&elf, &registry, true, |_| {
            panic!("synthetic guest has no external imports")
        })
        .unwrap();
        let report = guest.initialize().unwrap();
        assert_eq!(report.constructors_run, 0);
        assert_eq!(report.jni_version, JNI_VERSION_1_6);
        assert_eq!(guest.finalize().unwrap(), 0);
        drop(guest);

        let elf = ElfFile::open(&path).unwrap();
        let mut guest =
            GuestLibrary::load_with_policy(&elf, |_, _| Ok(None), ConstructorPolicy::RunAll)
                .unwrap();
        let report = guest.initialize().unwrap();
        assert_eq!(report.constructors_run, 1);
        assert_eq!(report.jni_version, JNI_VERSION_1_6);
        assert_eq!(guest.finalize().unwrap(), 1);
        assert!(guest.initialize().is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn dependency_constructor_runs_synthetic_jni_startup() {
        let path = std::env::temp_dir().join(format!(
            "tophat-guest-dependencies-{}.so",
            std::process::id()
        ));
        std::fs::write(&path, synthetic_guest(false)).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let registry = super::super::linker::LinkerRegistry::new();
        let mut guest = GuestLibrary::load_with_dependencies(
            &elf,
            path.parent().unwrap(),
            &registry,
            true,
            |_| panic!("synthetic guest has no external imports"),
        )
        .unwrap();
        assert!(guest.dependencies().is_empty());
        let report = guest.initialize().unwrap();
        assert_eq!(report.constructors_run, 0);
        assert_eq!(report.jni_version, JNI_VERSION_1_6);
        assert_eq!(guest.finalize().unwrap(), 0);
        drop(guest);

        let elf = ElfFile::open(&path).unwrap();
        let mut guest = GuestLibrary::load_with_dependencies_and_policy(
            &elf,
            path.parent().unwrap(),
            &registry,
            true,
            |_| panic!("synthetic guest has no external imports"),
            ConstructorPolicy::RunAll,
        )
        .unwrap();
        let report = guest.initialize().unwrap();
        assert_eq!(report.constructors_run, 1);
        assert_eq!(guest.finalize().unwrap(), 1);
        drop(guest);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn finalization_drains_registered_destructors_once() {
        let path = std::env::temp_dir().join(format!(
            "tophat-guest-destructors-{}.so",
            std::process::id()
        ));
        std::fs::write(&path, synthetic_guest(false)).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let mut guest =
            GuestLibrary::load_with_policy(&elf, |_, _| Ok(None), ConstructorPolicy::RunAll)
                .unwrap();
        guest.initialize().unwrap();
        let finalizer = guest.metadata().unwrap().legacy_finalizer.unwrap();
        guest
            .lifecycle
            .push(GuestDestructor {
                function: finalizer as usize,
                argument: 0,
                with_argument: false,
            })
            .unwrap();
        assert_eq!(guest.lifecycle.len(), 1);
        assert_eq!(guest.finalize().unwrap(), 1);
        assert_eq!(guest.lifecycle.len(), 0);
        assert_eq!(guest.finalize().unwrap(), 0);
        drop(guest);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn initialization_restores_tables_replaced_by_the_guest() {
        let path = std::env::temp_dir().join(format!(
            "tophat-guest-table-restore-{}.so",
            std::process::id()
        ));
        std::fs::write(&path, synthetic_guest(true)).unwrap();
        let elf = ElfFile::open(&path).unwrap();
        let registry = super::super::linker::LinkerRegistry::new();
        let mut guest = GuestLibrary::load_with_registry(&elf, &registry, true, |_| {
            panic!("synthetic guest has no external imports")
        })
        .unwrap();
        let report = guest.initialize().unwrap();
        assert_eq!(report.jni_version, JNI_VERSION_1_6);
        let env = guest.jni().current_environment().unwrap();
        unsafe {
            assert_eq!((*env).functions, guest.jni().native_table_ptr());
            assert_eq!(
                (*guest.jni().java_vm_ptr()).functions,
                guest.jni().invoke_table_ptr()
            );
        }
        drop(guest);
        let _ = std::fs::remove_file(path);
    }
}
