// SPDX-License-Identifier: Apache-2.0

//! Linker symbol policy ported from Nightcap's src/linker/linker.cc.
//!
//! Addresses stay opaque integers until the Android ELF loader lands. This
//! module owns only the pure export policy and its tests; it does not dlopen
//! host libraries or register process-global symbols.

use std::collections::HashMap;

pub type SymbolMap = HashMap<String, usize>;

const CRASH_REPORT_PREFIX: &str =
    "Java_com_roblox_engine_jni_NativeSettingsInterface_";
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

pub fn is_bionic_libc_only_symbol(
    symbol_name: &str,
    host_atoi_matches_bionic: bool,
) -> bool {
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
    soname == "libc.so"
        || !is_bionic_libc_only_symbol(symbol_name, host_atoi_matches_bionic)
}

pub fn legacy_exports_for_synthetic_library(
    soname: &str,
    legacy_exports: &SymbolMap,
    host_atoi_matches_bionic: bool,
) -> SymbolMap {
    legacy_exports
        .iter()
        .filter(|(name, _)| {
            may_expose_legacy_symbol(soname, name, host_atoi_matches_bionic)
        })
        .map(|(name, address)| (name.clone(), *address))
        .collect()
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
        assert!(may_expose_legacy_symbol("libc.so", "pthread_key_create", true));
        assert!(!may_expose_legacy_symbol("libandroid.so", "pthread_key_create", true));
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

        let matching_atoi =
            legacy_exports_for_synthetic_library("libandroid.so", &exports, true);
        assert_eq!(
            matching_atoi,
            SymbolMap::from([
                ("malloc".to_string(), 0x1),
                ("atoi".to_string(), 0x4),
            ])
        );
    }
}
