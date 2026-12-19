// SPDX-License-Identifier: Apache-2.0

//! Linker symbol policy ported from Nightcap's src/linker/linker.cc.
//!
//! Addresses stay opaque integers until the Android ELF loader lands. This
//! module owns only the pure export policy, symbol registry and tests; it does
//! not dlopen host libraries or register process-global symbols.

use std::collections::HashMap;

#[cfg(unix)]
use super::android_stub;
#[cfg(unix)]
use super::bionic_atfork::bionic_register_atfork_ffi;
#[cfg(target_os = "linux")]
use super::bionic_large_file::{bionic_lseek64_ffi, bionic_pread64_ffi, bionic_pwrite64_ffi};
#[cfg(target_os = "linux")]
use super::bionic_stdio;
#[cfg(unix)]
use super::bionic_sysconf::bionic_sysconf_ffi;
#[cfg(target_os = "linux")]
use super::errno::bionic_errno_ffi;

pub type SymbolMap = HashMap<String, usize>;

#[cfg(unix)]
pub struct HostSymbolResolver;

#[cfg(unix)]
impl HostSymbolResolver {
    pub fn resolve(&self, name: &str) -> Option<usize> {
        let name = std::ffi::CString::new(name).ok()?;
        let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        if address.is_null() {
            None
        } else {
            Some(address as usize)
        }
    }
}

#[cfg(unix)]
macro_rules! register_android_symbol {
    ($registry:expr, $name:ident) => {
        $registry.register_synthetic_symbol(
            "libandroid.so",
            stringify!($name),
            android_stub::$name as *const () as usize,
        )
    };
}

const CRASH_REPORT_PREFIX: &str = "Java_com_roblox_engine_jni_NativeSettingsInterface_";
const BLOCKED_CRASH_REPORT_METHODS: [&str; 3] = [
    "nativeInitCrashpad",
    "nativeInitAppCrashpadReporter",
    "nativeRunCrashpadHandler",
];

pub fn is_blocked_roblox_crash_report_native_symbol(symbol_name: &str) -> bool {
    let Some(method) = symbol_name.strip_prefix(CRASH_REPORT_PREFIX) else {
        return false;
    };
    BLOCKED_CRASH_REPORT_METHODS.iter().any(|blocked| {
        method == *blocked
            || method
                .strip_prefix(blocked)
                .is_some_and(|suffix| suffix.starts_with("__"))
    })
}

fn is_bionic_c_locale_symbol(symbol_name: &str) -> bool {
    matches!(
        symbol_name,
        "__vsnprintf_chk"
            | "__vsprintf_chk"
            | "atof"
            | "localeconv"
            | "newlocale"
            | "printf"
            | "snprintf"
            | "sscanf"
            | "strftime"
            | "strtod"
            | "strtof"
            | "vasprintf"
            | "strftime_l"
            | "vsnprintf"
            | "vsscanf"
    )
}

fn is_bionic_stdio_symbol(symbol_name: &str) -> bool {
    matches!(
        symbol_name,
        "__fread_chk"
            | "__fwrite_chk"
            | "__sF"
            | "clearerr"
            | "fclose"
            | "feof"
            | "ferror"
            | "fflush"
            | "fgetc"
            | "fgets"
            | "fileno"
            | "fprintf"
            | "fputc"
            | "fputs"
            | "fputwc"
            | "fread"
            | "fscanf"
            | "fseek"
            | "fseeko"
            | "ftell"
            | "ftello"
            | "fwrite"
            | "getc"
            | "setvbuf"
            | "stderr"
            | "stdin"
            | "stdout"
            | "ungetc"
            | "vfprintf"
            | "vfscanf"
    )
}

pub fn is_bionic_libc_only_symbol(symbol_name: &str, host_atoi_matches_bionic: bool) -> bool {
    if is_bionic_stdio_symbol(symbol_name) || is_bionic_c_locale_symbol(symbol_name) {
        return true;
    }
    if matches!(
        symbol_name,
        "__cmsg_nxthdr"
            | "__cxa_thread_atexit_impl"
            | "__errno"
            | "__readlink_chk"
            | "__register_atfork"
            | "arc4random_buf"
            | "geteuid"
            | "getuid"
            | "lseek64"
            | "mallinfo"
            | "pread64"
            | "pwrite64"
            | "sigaction"
            | "strerror_r"
            | "strtoll_l"
            | "strtoull_l"
            | "sysconf"
            | "sysinfo"
            | "uname"
    ) {
        return true;
    }
    (!host_atoi_matches_bionic && symbol_name == "atoi")
        || symbol_name.starts_with("pthread_")
        || symbol_name.starts_with("__pthread_")
        || symbol_name.starts_with("sem_")
}

pub fn may_expose_legacy_symbol(
    soname: &str,
    symbol_name: &str,
    host_atoi_matches_bionic: bool,
) -> bool {
    soname == "libc.so" || !is_bionic_libc_only_symbol(symbol_name, host_atoi_matches_bionic)
}

pub fn legacy_exports_for_synthetic_library(
    soname: &str,
    legacy_exports: &SymbolMap,
    host_atoi_matches_bionic: bool,
) -> SymbolMap {
    legacy_exports
        .iter()
        .filter(|(name, _)| may_expose_legacy_symbol(soname, name, host_atoi_matches_bionic))
        .map(|(name, address)| (name.clone(), *address))
        .collect()
}

pub struct LinkerRegistry {
    legacy_symbols: SymbolMap,
    synthetic_symbols: HashMap<String, SymbolMap>,
}

impl Default for LinkerRegistry {
    fn default() -> Self {
        let mut registry = LinkerRegistry {
            legacy_symbols: HashMap::new(),
            synthetic_symbols: HashMap::new(),
        };
        registry.register_startup_shims();
        registry
    }
}

impl LinkerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_startup_shims(&mut self) {
        #[cfg(unix)]
        self.register_synthetic_symbol(
            "libc.so",
            "sysconf",
            bionic_sysconf_ffi as *const () as usize,
        );
        #[cfg(unix)]
        self.register_synthetic_symbol(
            "libc.so",
            "__register_atfork",
            bionic_register_atfork_ffi as *const () as usize,
        );
        #[cfg(target_os = "linux")]
        self.register_synthetic_symbol(
            "libc.so",
            "__errno",
            bionic_errno_ffi as *const () as usize,
        );
        #[cfg(target_os = "linux")]
        {
            self.register_synthetic_symbol(
                "libc.so",
                "pread64",
                bionic_pread64_ffi as *const () as usize,
            );
            self.register_synthetic_symbol(
                "libc.so",
                "pwrite64",
                bionic_pwrite64_ffi as *const () as usize,
            );
            self.register_synthetic_symbol(
                "libc.so",
                "lseek64",
                bionic_lseek64_ffi as *const () as usize,
            );
        }
        #[cfg(target_os = "linux")]
        self.register_bionic_stdio_shims();
        #[cfg(unix)]
        self.register_android_shims();
    }

    #[cfg(target_os = "linux")]
    fn register_bionic_stdio_shims(&mut self) {
        macro_rules! register_stdio {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        self.register_synthetic_symbol(
            "libc.so",
            "__sF",
            bionic_stdio::bionic_file_array_address(),
        );
        self.register_synthetic_symbol("libc.so", "stdin", bionic_stdio::bionic_stdin_address());
        self.register_synthetic_symbol("libc.so", "stdout", bionic_stdio::bionic_stdout_address());
        self.register_synthetic_symbol("libc.so", "stderr", bionic_stdio::bionic_stderr_address());
        register_stdio!("__fread_chk", bionic_stdio::bionic_fread_chk_ffi);
        register_stdio!("__fwrite_chk", bionic_stdio::bionic_fwrite_chk_ffi);
        register_stdio!("clearerr", bionic_stdio::bionic_clearerr_ffi);
        register_stdio!("fclose", bionic_stdio::bionic_fclose_ffi);
        register_stdio!("feof", bionic_stdio::bionic_feof_ffi);
        register_stdio!("ferror", bionic_stdio::bionic_ferror_ffi);
        register_stdio!("fflush", bionic_stdio::bionic_fflush_ffi);
        register_stdio!("fgetc", bionic_stdio::bionic_getc_ffi);
        register_stdio!("fgets", bionic_stdio::bionic_fgets_ffi);
        register_stdio!("fileno", bionic_stdio::bionic_fileno_ffi);
        register_stdio!("fprintf", bionic_stdio::bionic_fprintf_ffi);
        register_stdio!("fputc", bionic_stdio::bionic_fputc_ffi);
        register_stdio!("fputs", bionic_stdio::bionic_fputs_ffi);
        register_stdio!("fputwc", bionic_stdio::bionic_fputwc_ffi);
        register_stdio!("fread", bionic_stdio::bionic_fread_ffi);
        register_stdio!("fscanf", bionic_stdio::bionic_fscanf_ffi);
        register_stdio!("fseek", bionic_stdio::bionic_fseek_ffi);
        register_stdio!("fseeko", bionic_stdio::bionic_fseeko_ffi);
        register_stdio!("ftell", bionic_stdio::bionic_ftell_ffi);
        register_stdio!("ftello", bionic_stdio::bionic_ftello_ffi);
        register_stdio!("fwrite", bionic_stdio::bionic_fwrite_ffi);
        register_stdio!("getc", bionic_stdio::bionic_getc_ffi);
        register_stdio!("setvbuf", bionic_stdio::bionic_setvbuf_ffi);
        register_stdio!("ungetc", bionic_stdio::bionic_ungetc_ffi);
        register_stdio!("vfprintf", bionic_stdio::bionic_vfprintf_ffi);
        register_stdio!("vfscanf", bionic_stdio::bionic_vfscanf_ffi);
    }

    #[cfg(unix)]
    fn register_android_shims(&mut self) {
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_forThread",
            android_stub::ALooper_forThread as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_prepare",
            android_stub::ALooper_prepare as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_acquire",
            android_stub::ALooper_acquire as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_release",
            android_stub::ALooper_release as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_addFd",
            android_stub::ALooper_addFd as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_removeFd",
            android_stub::ALooper_removeFd as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_pollOnce",
            android_stub::ALooper_pollOnce as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_pollAll",
            android_stub::ALooper_pollAll as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_wake",
            android_stub::ALooper_wake as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ALooper_isPolling",
            android_stub::ALooper_isPolling as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ANativeWindow_acquire",
            android_stub::ANativeWindow_acquire as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ANativeWindow_release",
            android_stub::ANativeWindow_release as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ANativeWindow_fromSurface",
            android_stub::ANativeWindow_fromSurface as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ANativeWindow_getWidth",
            android_stub::ANativeWindow_getWidth as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "ANativeWindow_getHeight",
            android_stub::ANativeWindow_getHeight as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "AHardwareBuffer_acquire",
            android_stub::AHardwareBuffer_acquire as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libandroid.so",
            "AHardwareBuffer_release",
            android_stub::AHardwareBuffer_release as *const () as usize,
        );
        register_android_symbol!(self, AConfiguration_new);
        register_android_symbol!(self, AConfiguration_delete);
        register_android_symbol!(self, AConfiguration_fromAssetManager);
        register_android_symbol!(self, AConfiguration_getCountry);
        register_android_symbol!(self, AConfiguration_getLanguage);
        register_android_symbol!(self, AConfiguration_getNavHidden);
        register_android_symbol!(self, AConfiguration_getScreenHeightDp);
        register_android_symbol!(self, AConfiguration_getScreenWidthDp);
        register_android_symbol!(self, AConfiguration_getScreenSize);
        register_android_symbol!(self, AAssetManager_fromJava);
        register_android_symbol!(self, AAssetManager_open);
        register_android_symbol!(self, AAsset_close);
        register_android_symbol!(self, AAsset_getBuffer);
        register_android_symbol!(self, AAsset_getLength);
        register_android_symbol!(self, AAsset_openFileDescriptor);
        self.register_synthetic_symbol(
            "liblog.so",
            "__android_log_assert",
            android_stub::__android_log_assert as *const () as usize,
        );
        self.register_synthetic_symbol(
            "liblog.so",
            "__android_log_print",
            android_stub::__android_log_print as *const () as usize,
        );
        self.register_synthetic_symbol(
            "liblog.so",
            "__android_log_write",
            android_stub::__android_log_write as *const () as usize,
        );
        self.register_synthetic_symbol(
            "liblog.so",
            "__android_log_buf_write",
            android_stub::__android_log_buf_write as *const () as usize,
        );
    }

    fn synthetic_fallback(&self, name: &str) -> Option<usize> {
        let mut addresses = self
            .synthetic_symbols
            .values()
            .filter_map(|symbols| symbols.get(name).copied());
        let address = addresses.next()?;
        if addresses.next().is_some() {
            None
        } else {
            Some(address)
        }
    }

    pub fn resolve_symbol(
        &self,
        soname: &str,
        name: &str,
        host_atoi_matches_bionic: bool,
    ) -> Option<usize> {
        if is_blocked_roblox_crash_report_native_symbol(name) {
            return None;
        }
        if is_bionic_libc_only_symbol(name, host_atoi_matches_bionic) {
            if let Some(address) = self
                .synthetic_symbols
                .get(soname)
                .and_then(|symbols| symbols.get(name))
            {
                return Some(*address);
            }
            if let Some(address) = self
                .synthetic_symbols
                .get("libc.so")
                .and_then(|symbols| symbols.get(name))
            {
                return Some(*address);
            }
            return self.synthetic_fallback(name);
        }
        let exports = self.exports_for_synthetic_library(soname, host_atoi_matches_bionic);
        if let Some(address) = exports.get(name) {
            return Some(*address);
        }
        self.synthetic_fallback(name)
    }

    pub fn resolve_symbol_with<F>(
        &self,
        soname: &str,
        name: &str,
        host_atoi_matches_bionic: bool,
        mut host: F,
    ) -> Option<usize>
    where
        F: FnMut(&str) -> Option<usize>,
    {
        if let Some(address) = self.resolve_symbol(soname, name, host_atoi_matches_bionic) {
            return Some(address);
        }
        if is_blocked_roblox_crash_report_native_symbol(name) {
            return None;
        }
        if is_bionic_libc_only_symbol(name, host_atoi_matches_bionic) {
            return self.resolve_symbol("libc.so", name, host_atoi_matches_bionic);
        }
        if !may_expose_legacy_symbol(soname, name, host_atoi_matches_bionic) {
            return None;
        }
        host(name)
    }

    pub fn register_symbol(&mut self, name: &str, address: usize) {
        self.legacy_symbols.insert(name.to_string(), address);
    }

    pub fn register_synthetic_symbol(&mut self, soname: &str, name: &str, address: usize) {
        self.synthetic_symbols
            .entry(soname.to_string())
            .or_default()
            .insert(name.to_string(), address);
    }

    pub fn legacy_symbols(&self) -> &SymbolMap {
        &self.legacy_symbols
    }

    pub fn synthetic_symbols(&self, soname: &str) -> SymbolMap {
        self.synthetic_symbols
            .get(soname)
            .cloned()
            .unwrap_or_default()
    }

    pub fn exports_for_synthetic_library(
        &self,
        soname: &str,
        host_atoi_matches_bionic: bool,
    ) -> SymbolMap {
        let mut exports = legacy_exports_for_synthetic_library(
            soname,
            &self.legacy_symbols,
            host_atoi_matches_bionic,
        );
        if let Some(specific) = self.synthetic_symbols.get(soname) {
            exports.extend(specific.clone());
        }
        exports
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIX: &str = CRASH_REPORT_PREFIX;

    #[test]
    fn blocks_crashpad_entry_points_and_jni_signatures() {
        for method in BLOCKED_CRASH_REPORT_METHODS {
            assert!(is_blocked_roblox_crash_report_native_symbol(&format!(
                "{PREFIX}{method}"
            )));
            assert!(is_blocked_roblox_crash_report_native_symbol(&format!(
                "{PREFIX}{method}__Lcom_roblox_engine_jni_model_Params_2"
            )));
        }
    }

    #[test]
    fn allows_other_settings_and_graphics_symbols() {
        for symbol in [
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeInitClientSettings",
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeInitCrashpadExtra",
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeInitCrashpad_",
            "Java_com_roblox_engine_jni_NativeSettingsInterface_",
            "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams",
        ] {
            assert!(!is_blocked_roblox_crash_report_native_symbol(symbol));
        }
    }

    #[test]
    fn filters_host_incompatible_symbols_by_soname() {
        assert!(is_bionic_libc_only_symbol("pthread_key_create", true));
        assert!(is_bionic_libc_only_symbol("__pthread_once", true));
        assert!(is_bionic_libc_only_symbol("sem_init", true));
        assert!(is_bionic_libc_only_symbol("sysconf", true));
        assert!(is_bionic_libc_only_symbol("snprintf", true));
        assert!(is_bionic_libc_only_symbol("pread64", true));
        assert!(is_bionic_libc_only_symbol("atoi", false));
        assert!(!is_bionic_libc_only_symbol("atoi", true));
        assert!(!is_bionic_libc_only_symbol("malloc", true));
        assert!(may_expose_legacy_symbol(
            "libc.so",
            "pthread_key_create",
            true
        ));
        assert!(!may_expose_legacy_symbol(
            "libandroid.so",
            "pthread_key_create",
            true
        ));
        assert!(may_expose_legacy_symbol("libandroid.so", "malloc", true));
    }

    #[test]
    fn legacy_export_filter_preserves_allowed_addresses() {
        let exports = SymbolMap::from([
            ("malloc".to_string(), 0x1),
            ("pthread_mutex_lock".to_string(), 0x2),
            ("snprintf".to_string(), 0x3),
            ("atoi".to_string(), 0x4),
        ]);

        let filtered = legacy_exports_for_synthetic_library("libandroid.so", &exports, false);
        assert_eq!(filtered, SymbolMap::from([("malloc".to_string(), 0x1)]));

        let libc = legacy_exports_for_synthetic_library("libc.so", &exports, false);
        assert_eq!(libc, exports);

        let matching_atoi = legacy_exports_for_synthetic_library("libandroid.so", &exports, true);
        assert_eq!(
            matching_atoi,
            SymbolMap::from([("malloc".to_string(), 0x1), ("atoi".to_string(), 0x4),])
        );
    }

    #[test]
    fn keeps_synthetic_exports_owned_by_soname() {
        let mut registry = LinkerRegistry::new();
        registry.register_synthetic_symbol("libandroid.so", "sharedName", 0x1);
        registry.register_synthetic_symbol("liblog.so", "sharedName", 0x2);

        let android = registry.synthetic_symbols("libandroid.so");
        let log = registry.synthetic_symbols("liblog.so");
        assert_eq!(android.get("sharedName"), Some(&0x1));
        assert_eq!(log.get("sharedName"), Some(&0x2));

        registry.register_synthetic_symbol("libandroid.so", "sharedName", 0x3);
        assert_eq!(android.get("sharedName"), Some(&0x1));
        assert_eq!(
            registry
                .synthetic_symbols("libandroid.so")
                .get("sharedName"),
            Some(&0x3)
        );
        assert_eq!(
            registry.synthetic_symbols("liblog.so").get("sharedName"),
            Some(&0x2)
        );
    }

    #[test]
    fn overlays_specific_exports_after_legacy_filtering() {
        let mut registry = LinkerRegistry::new();
        registry.register_symbol("malloc", 0x1);
        registry.register_symbol("pthread_mutex_lock", 0x2);
        registry.register_symbol("sharedName", 0x3);
        registry.register_synthetic_symbol("libandroid.so", "sharedName", 0x4);
        registry.register_synthetic_symbol("libandroid.so", "pthread_key_create", 0x5);

        let exports = registry.exports_for_synthetic_library("libandroid.so", true);
        assert_eq!(exports.get("malloc"), Some(&0x1));
        assert_eq!(exports.get("pthread_mutex_lock"), None);
        assert_eq!(exports.get("sharedName"), Some(&0x4));
        assert_eq!(exports.get("pthread_key_create"), Some(&0x5));
        assert_eq!(registry.legacy_symbols().get("sharedName"), Some(&0x3));
    }

    #[cfg(unix)]
    #[test]
    fn host_resolver_is_local_and_bounded() {
        let resolver = HostSymbolResolver;
        assert!(resolver.resolve("malloc").is_some());
        assert!(resolver
            .resolve("tophat_symbol_that_does_not_exist")
            .is_none());
        assert!(resolver.resolve("bad\0name").is_none());
    }

    #[test]
    fn startup_shims_and_filtered_host_fallback_resolve() {
        let mut registry = LinkerRegistry::new();
        registry.register_symbol("pthread_key_create", 0x999);
        assert!(registry
            .resolve_symbol("libc.so", "sysconf", true)
            .is_some());
        #[cfg(unix)]
        assert!(registry
            .resolve_symbol("libc.so", "__register_atfork", true)
            .is_some());
        assert!(registry
            .resolve_symbol_with("libroblox.so", "sysconf", true, |_| {
                panic!("Bionic sysconf must not use the host fallback")
            })
            .is_some());
        assert_eq!(
            registry.resolve_symbol("libc.so", "pthread_key_create", true),
            None
        );
        #[cfg(unix)]
        assert!(registry
            .resolve_symbol("libroblox.so", "ALooper_acquire", true)
            .is_some());
        #[cfg(target_os = "linux")]
        {
            assert!(registry
                .resolve_symbol("libc.so", "pread64", true)
                .is_some());
            assert!(registry
                .resolve_symbol("libc.so", "fprintf", true)
                .is_some());
            assert!(registry.resolve_symbol("libc.so", "__sF", true).is_some());
        }

        let mut host_called = false;
        let address = registry.resolve_symbol_with("libandroid.so", "malloc", true, |name| {
            host_called = true;
            assert_eq!(name, "malloc");
            Some(0x1234)
        });
        assert_eq!(address, Some(0x1234));
        assert!(host_called);

        let mut blocked_host_called = false;
        let blocked =
            registry.resolve_symbol_with("libandroid.so", "pthread_key_create", true, |_| {
                blocked_host_called = true;
                Some(0x5678)
            });
        assert_eq!(blocked, None);
        assert!(!blocked_host_called);
        blocked_host_called = false;
        let blocked_libc =
            registry.resolve_symbol_with("libc.so", "pthread_key_create", true, |_| {
                blocked_host_called = true;
                Some(0x5678)
            });
        assert_eq!(blocked_libc, None);
        assert!(!blocked_host_called);
        assert_eq!(
            registry.resolve_symbol(
                "libc.so",
                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeInitCrashpad",
                true
            ),
            None
        );
    }
}
