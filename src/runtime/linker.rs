// SPDX-License-Identifier: Apache-2.0

//! Linker symbol policy ported from Nightcap's src/linker/linker.cc.
//!
//! Addresses stay opaque integers until the Android ELF loader lands. This
//! module owns only the pure export policy, symbol registry and tests; it does
//! not dlopen host libraries or register process-global symbols.

use std::collections::HashMap;

#[cfg(target_os = "linux")]
use super::bionic_large_file::{bionic_lseek64_ffi, bionic_pread64_ffi, bionic_pwrite64_ffi};
#[cfg(unix)]
use super::bionic_sysconf::bionic_sysconf_ffi;

pub type SymbolMap = HashMap<String, usize>;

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
            return self
                .synthetic_symbols
                .get("libc.so")
                .and_then(|symbols| symbols.get(name))
                .copied();
        }
        self.exports_for_synthetic_library(soname, host_atoi_matches_bionic)
            .get(name)
            .copied()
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

    #[test]
    fn startup_shims_and_filtered_host_fallback_resolve() {
        let mut registry = LinkerRegistry::new();
        registry.register_symbol("pthread_key_create", 0x999);
        assert!(registry
            .resolve_symbol("libc.so", "sysconf", true)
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
        #[cfg(target_os = "linux")]
        assert!(registry
            .resolve_symbol("libc.so", "pread64", true)
            .is_some());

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
