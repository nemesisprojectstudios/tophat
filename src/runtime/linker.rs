// SPDX-License-Identifier: Apache-2.0

//! Linker symbol policy ported from Nightcap's src/linker/linker.cc.
//!
//! Addresses stay opaque integers until the Android ELF loader lands. This
//! module owns only the pure export policy, symbol registry and tests; it does
//! not dlopen host libraries or register process-global symbols.

use std::collections::HashMap;

#[cfg(unix)]
use super::android_assets;
#[cfg(unix)]
use super::android_media;
#[cfg(unix)]
use super::android_stub;
#[cfg(unix)]
use super::android_system;
#[cfg(unix)]
use super::bionic_atfork::bionic_register_atfork_ffi;
#[cfg(target_os = "linux")]
use super::bionic_dns;
#[cfg(target_os = "linux")]
use super::bionic_fortify;
#[cfg(target_os = "linux")]
use super::bionic_host;
#[cfg(target_os = "linux")]
use super::bionic_large_file::{bionic_lseek64_ffi, bionic_pread64_ffi, bionic_pwrite64_ffi};
#[cfg(target_os = "linux")]
use super::bionic_locale;
#[cfg(target_os = "linux")]
use super::bionic_path;
#[cfg(target_os = "linux")]
use super::bionic_pthread;
#[cfg(target_os = "linux")]
use super::bionic_pthread_primitives;
#[cfg(target_os = "linux")]
use super::bionic_pthread_sync;
#[cfg(target_os = "linux")]
use super::bionic_signal;
#[cfg(target_os = "linux")]
use super::bionic_stdio;
#[cfg(unix)]
use super::bionic_sysconf::bionic_sysconf_ffi;
#[cfg(target_os = "linux")]
use super::errno::bionic_errno_ffi;
#[cfg(unix)]
use super::graphics_stub;
#[cfg(target_os = "linux")]
use super::guest_dl;
#[cfg(unix)]
use super::guest_images;
#[cfg(unix)]
use super::guest_lifecycle;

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

pub fn is_bionic_fortify_symbol(symbol_name: &str) -> bool {
    matches!(
        symbol_name,
        "__FD_CLR_chk"
            | "__FD_ISSET_chk"
            | "__FD_SET_chk"
            | "__memcpy_chk"
            | "__memmove_chk"
            | "__memset_chk"
            | "__poll_chk"
            | "__pread_chk"
            | "__read_chk"
            | "__sendto_chk"
            | "__strcat_chk"
            | "__strchr_chk"
            | "__strcpy_chk"
            | "__strlen_chk"
            | "__strncpy_chk"
            | "__strncpy_chk2"
            | "__write_chk"
    )
}

fn is_bionic_pthread_symbol(symbol_name: &str) -> bool {
    matches!(
        symbol_name,
        "pthread_attr_destroy"
            | "pthread_attr_getstack"
            | "pthread_attr_init"
            | "pthread_attr_setdetachstate"
            | "pthread_attr_setschedparam"
            | "pthread_attr_setstacksize"
            | "pthread_cond_broadcast"
            | "pthread_cond_destroy"
            | "pthread_cond_init"
            | "pthread_cond_signal"
            | "pthread_cond_timedwait"
            | "pthread_cond_wait"
            | "pthread_condattr_destroy"
            | "pthread_condattr_init"
            | "pthread_condattr_setclock"
            | "pthread_create"
            | "pthread_getattr_np"
            | "pthread_getspecific"
            | "pthread_key_create"
            | "pthread_key_delete"
            | "pthread_mutex_destroy"
            | "pthread_mutex_init"
            | "pthread_mutex_lock"
            | "pthread_mutex_trylock"
            | "pthread_mutex_unlock"
            | "pthread_mutexattr_destroy"
            | "pthread_mutexattr_init"
            | "pthread_mutexattr_settype"
            | "pthread_once"
            | "pthread_rwlock_destroy"
            | "pthread_rwlock_init"
            | "pthread_rwlock_rdlock"
            | "pthread_rwlock_unlock"
            | "pthread_rwlock_wrlock"
            | "pthread_setschedparam"
            | "pthread_setspecific"
    ) || symbol_name.starts_with("sem_")
}

fn is_bionic_path_symbol(symbol_name: &str) -> bool {
    matches!(
        symbol_name,
        "__open_2"
            | "__readlink_chk"
            | "access"
            | "fopen"
            | "lstat"
            | "mkdir"
            | "opendir"
            | "open"
            | "realpath"
            | "readlink"
            | "rename"
            | "rmdir"
            | "stat"
            | "statfs"
            | "statvfs"
            | "unlink"
    )
}

fn is_bionic_libc_only_symbol(symbol_name: &str, host_atoi_matches_bionic: bool) -> bool {
    if is_bionic_stdio_symbol(symbol_name)
        || is_bionic_c_locale_symbol(symbol_name)
        || is_bionic_fortify_symbol(symbol_name)
        || is_bionic_pthread_symbol(symbol_name)
        || is_bionic_path_symbol(symbol_name)
    {
        return true;
    }
    if matches!(
        symbol_name,
        "__cmsg_nxthdr"
            | "__cxa_atexit"
            | "__cxa_thread_atexit_impl"
            | "atexit"
            | "__errno"
            | "__gnu_strerror_r"
            | "__readlink_chk"
            | "__register_atfork"
            | "__assert"
            | "__assert2"
            | "__stack_chk_fail"
            | "__stack_chk_guard"
            | "__system_property_get"
            | "android_set_abort_message"
            | "arc4random_buf"
            | "geteuid"
            | "getuid"
            | "lseek64"
            | "mallinfo"
            | "pread64"
            | "pwrite64"
            | "sched_setscheduler"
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
    (!host_atoi_matches_bionic && symbol_name == "atoi") || symbol_name.starts_with("__pthread_")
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
        self.register_symbol(
            "dl_iterate_phdr",
            guest_images::dl_iterate_phdr_ffi as *const () as usize,
        );
        #[cfg(target_os = "linux")]
        for (name, address) in [
            ("dlopen", guest_dl::dlopen_ffi as *const () as usize),
            ("dlsym", guest_dl::dlsym_ffi as *const () as usize),
            ("dlclose", guest_dl::dlclose_ffi as *const () as usize),
            ("dlerror", guest_dl::dlerror_ffi as *const () as usize),
        ] {
            self.register_symbol(name, address);
        }
        #[cfg(unix)]
        {
            self.register_synthetic_symbol(
                "libc.so",
                "atexit",
                guest_lifecycle::atexit_ffi as *const () as usize,
            );
            self.register_synthetic_symbol(
                "libc.so",
                "__cxa_atexit",
                guest_lifecycle::cxa_atexit_ffi as *const () as usize,
            );
        }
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
        #[cfg(target_os = "linux")]
        self.register_bionic_fortify_shims();
        #[cfg(target_os = "linux")]
        self.register_bionic_pthread_shims();
        #[cfg(target_os = "linux")]
        self.register_bionic_locale_shims();
        #[cfg(target_os = "linux")]
        self.register_bionic_path_shims();
        #[cfg(target_os = "linux")]
        self.register_bionic_host_shims();
        #[cfg(unix)]
        self.register_android_system_shims();
        #[cfg(unix)]
        self.register_graphics_shims();
        #[cfg(unix)]
        self.register_android_shims();
        #[cfg(unix)]
        self.register_android_media_shims();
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

    #[cfg(target_os = "linux")]
    fn register_bionic_fortify_shims(&mut self) {
        macro_rules! register_fortify {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        register_fortify!("__FD_CLR_chk", bionic_fortify::bionic_fd_clr_chk_ffi);
        register_fortify!("__FD_ISSET_chk", bionic_fortify::bionic_fd_isset_chk_ffi);
        register_fortify!("__FD_SET_chk", bionic_fortify::bionic_fd_set_chk_ffi);
        register_fortify!("__memcpy_chk", bionic_fortify::bionic_memcpy_chk_ffi);
        register_fortify!("__memmove_chk", bionic_fortify::bionic_memmove_chk_ffi);
        register_fortify!("__memset_chk", bionic_fortify::bionic_memset_chk_ffi);
        register_fortify!("__poll_chk", bionic_fortify::bionic_poll_chk_ffi);
        register_fortify!("__pread_chk", bionic_fortify::bionic_pread_chk_ffi);
        register_fortify!("__read_chk", bionic_fortify::bionic_read_chk_ffi);
        register_fortify!("__sendto_chk", bionic_fortify::bionic_sendto_chk_ffi);
        register_fortify!("__strcat_chk", bionic_fortify::bionic_strcat_chk_ffi);
        register_fortify!("__strchr_chk", bionic_fortify::bionic_strchr_chk_ffi);
        register_fortify!("__strcpy_chk", bionic_fortify::bionic_strcpy_chk_ffi);
        register_fortify!("__strlen_chk", bionic_fortify::bionic_strlen_chk_ffi);
        register_fortify!("__strncpy_chk", bionic_fortify::bionic_strncpy_chk_ffi);
        register_fortify!("__strncpy_chk2", bionic_fortify::bionic_strncpy_chk2_ffi);
        register_fortify!("__write_chk", bionic_fortify::bionic_write_chk_ffi);
        register_fortify!("__vsprintf_chk", bionic_fortify::bionic_vsprintf_chk_ffi);
        register_fortify!("__vsnprintf_chk", bionic_fortify::bionic_vsnprintf_chk_ffi);
    }

    #[cfg(target_os = "linux")]
    fn register_bionic_pthread_shims(&mut self) {
        macro_rules! register_pthread {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        register_pthread!(
            "pthread_attr_destroy",
            bionic_pthread::bionic_pthread_attr_destroy_ffi
        );
        register_pthread!(
            "pthread_attr_getstack",
            bionic_pthread::bionic_pthread_attr_getstack_ffi
        );
        register_pthread!(
            "pthread_attr_init",
            bionic_pthread::bionic_pthread_attr_init_ffi
        );
        register_pthread!(
            "pthread_attr_setdetachstate",
            bionic_pthread::bionic_pthread_attr_setdetachstate_ffi
        );
        register_pthread!(
            "pthread_attr_setschedparam",
            bionic_pthread::bionic_pthread_attr_setschedparam_ffi
        );
        register_pthread!(
            "pthread_attr_setstacksize",
            bionic_pthread::bionic_pthread_attr_setstacksize_ffi
        );
        register_pthread!("pthread_create", bionic_pthread::bionic_pthread_create_ffi);
        register_pthread!(
            "pthread_getattr_np",
            bionic_pthread::bionic_pthread_getattr_np_ffi
        );
        register_pthread!(
            "pthread_getspecific",
            bionic_pthread::bionic_pthread_getspecific_ffi
        );
        register_pthread!(
            "pthread_key_create",
            bionic_pthread::bionic_pthread_key_create_ffi
        );
        register_pthread!(
            "pthread_key_delete",
            bionic_pthread::bionic_pthread_key_delete_ffi
        );
        register_pthread!(
            "pthread_setschedparam",
            bionic_pthread::bionic_pthread_setschedparam_ffi
        );
        register_pthread!(
            "pthread_setspecific",
            bionic_pthread::bionic_pthread_setspecific_ffi
        );
        register_pthread!(
            "sched_setscheduler",
            bionic_pthread::bionic_sched_setscheduler_ffi
        );
        register_pthread!(
            "pthread_cond_broadcast",
            bionic_pthread_sync::bionic_pthread_cond_broadcast_ffi
        );
        register_pthread!(
            "pthread_cond_destroy",
            bionic_pthread_sync::bionic_pthread_cond_destroy_ffi
        );
        register_pthread!(
            "pthread_cond_init",
            bionic_pthread_sync::bionic_pthread_cond_init_ffi
        );
        register_pthread!(
            "pthread_cond_signal",
            bionic_pthread_sync::bionic_pthread_cond_signal_ffi
        );
        register_pthread!(
            "pthread_cond_timedwait",
            bionic_pthread_sync::bionic_pthread_cond_timedwait_ffi
        );
        register_pthread!(
            "pthread_cond_wait",
            bionic_pthread_sync::bionic_pthread_cond_wait_ffi
        );
        register_pthread!(
            "pthread_condattr_destroy",
            bionic_pthread_sync::bionic_pthread_condattr_destroy_ffi
        );
        register_pthread!(
            "pthread_condattr_init",
            bionic_pthread_sync::bionic_pthread_condattr_init_ffi
        );
        register_pthread!(
            "pthread_condattr_setclock",
            bionic_pthread_sync::bionic_pthread_condattr_setclock_ffi
        );
        register_pthread!(
            "pthread_mutex_destroy",
            bionic_pthread_sync::bionic_pthread_mutex_destroy_ffi
        );
        register_pthread!(
            "pthread_mutex_init",
            bionic_pthread_sync::bionic_pthread_mutex_init_ffi
        );
        register_pthread!(
            "pthread_mutex_lock",
            bionic_pthread_sync::bionic_pthread_mutex_lock_ffi
        );
        register_pthread!(
            "pthread_mutex_trylock",
            bionic_pthread_sync::bionic_pthread_mutex_trylock_ffi
        );
        register_pthread!(
            "pthread_mutex_unlock",
            bionic_pthread_sync::bionic_pthread_mutex_unlock_ffi
        );
        register_pthread!(
            "pthread_mutexattr_destroy",
            bionic_pthread_sync::bionic_pthread_mutexattr_destroy_ffi
        );
        register_pthread!(
            "pthread_mutexattr_init",
            bionic_pthread_sync::bionic_pthread_mutexattr_init_ffi
        );
        register_pthread!(
            "pthread_mutexattr_settype",
            bionic_pthread_sync::bionic_pthread_mutexattr_settype_ffi
        );
        register_pthread!(
            "pthread_once",
            bionic_pthread_primitives::bionic_pthread_once_ffi
        );
        register_pthread!(
            "pthread_rwlock_destroy",
            bionic_pthread_primitives::bionic_pthread_rwlock_destroy_ffi
        );
        register_pthread!(
            "pthread_rwlock_init",
            bionic_pthread_primitives::bionic_pthread_rwlock_init_ffi
        );
        register_pthread!(
            "pthread_rwlock_rdlock",
            bionic_pthread_primitives::bionic_pthread_rwlock_rdlock_ffi
        );
        register_pthread!(
            "pthread_rwlock_unlock",
            bionic_pthread_primitives::bionic_pthread_rwlock_unlock_ffi
        );
        register_pthread!(
            "pthread_rwlock_wrlock",
            bionic_pthread_primitives::bionic_pthread_rwlock_wrlock_ffi
        );
        register_pthread!(
            "sem_destroy",
            bionic_pthread_primitives::bionic_sem_destroy_ffi
        );
        register_pthread!("sem_init", bionic_pthread_primitives::bionic_sem_init_ffi);
        register_pthread!("sem_post", bionic_pthread_primitives::bionic_sem_post_ffi);
        register_pthread!("sem_wait", bionic_pthread_primitives::bionic_sem_wait_ffi);
        register_pthread!("syscall", bionic_pthread_primitives::bionic_syscall_ffi);
        register_pthread!("nanosleep", bionic_pthread_primitives::bionic_nanosleep_ffi);
    }

    #[cfg(target_os = "linux")]
    fn register_bionic_locale_shims(&mut self) {
        macro_rules! register_locale {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        register_locale!("atof", bionic_locale::bionic_atof_ffi);
        register_locale!("localeconv", bionic_locale::bionic_localeconv_ffi);
        register_locale!("newlocale", bionic_locale::bionic_newlocale_ffi);
        register_locale!("printf", bionic_locale::bionic_printf_ffi);
        register_locale!("snprintf", bionic_locale::bionic_snprintf_ffi);
        register_locale!("sscanf", bionic_locale::bionic_sscanf_ffi);
        register_locale!("strtod", bionic_locale::bionic_strtod_ffi);
        register_locale!("strtof", bionic_locale::bionic_strtof_ffi);
        register_locale!("vasprintf", bionic_locale::bionic_vasprintf_ffi);
        register_locale!("vsnprintf", bionic_locale::bionic_vsnprintf_ffi);
        register_locale!("vsscanf", bionic_locale::bionic_vsscanf_ffi);
        register_locale!("strftime", bionic_locale::bionic_strftime_ffi);
        register_locale!("strftime_l", bionic_locale::bionic_strftime_l_ffi);
    }

    #[cfg(unix)]
    fn register_graphics_shims(&mut self) {
        macro_rules! register_gl {
            ($name:ident) => {
                self.register_synthetic_symbol(
                    "libGLESv2.so",
                    stringify!($name),
                    graphics_stub::$name as *const () as usize,
                )
            };
        }
        macro_rules! register_egl {
            ($name:ident) => {
                self.register_synthetic_symbol(
                    "libEGL.so",
                    stringify!($name),
                    graphics_stub::$name as *const () as usize,
                )
            };
        }
        macro_rules! register_zstd {
            ($name:ident) => {
                self.register_synthetic_symbol(
                    "libzstd.so",
                    stringify!($name),
                    graphics_stub::$name as *const () as usize,
                )
            };
        }

        register_gl!(glActiveTexture);
        register_gl!(glAttachShader);
        register_gl!(glBindAttribLocation);
        register_gl!(glBindBuffer);
        register_gl!(glBindFramebuffer);
        register_gl!(glBindRenderbuffer);
        register_gl!(glBindTexture);
        register_gl!(glBlendFunc);
        register_gl!(glBlendFuncSeparate);
        register_gl!(glBufferData);
        register_gl!(glBufferSubData);
        register_gl!(glCheckFramebufferStatus);
        register_gl!(glClear);
        register_gl!(glClearColor);
        register_gl!(glClearDepthf);
        register_gl!(glClearStencil);
        register_gl!(glColorMask);
        register_gl!(glCompileShader);
        register_gl!(glCompressedTexImage2D);
        register_gl!(glCompressedTexSubImage2D);
        register_gl!(glCopyTexSubImage2D);
        register_gl!(glCreateProgram);
        register_gl!(glCreateShader);
        register_gl!(glCullFace);
        register_gl!(glDeleteBuffers);
        register_gl!(glDeleteFramebuffers);
        register_gl!(glDeleteProgram);
        register_gl!(glDeleteRenderbuffers);
        register_gl!(glDeleteShader);
        register_gl!(glDeleteTextures);
        register_gl!(glDepthFunc);
        register_gl!(glDepthMask);
        register_gl!(glDisable);
        register_gl!(glDisableVertexAttribArray);
        register_gl!(glDrawArrays);
        register_gl!(glDrawElements);
        register_gl!(glEnable);
        register_gl!(glEnableVertexAttribArray);
        register_gl!(glFramebufferRenderbuffer);
        register_gl!(glFramebufferTexture2D);
        register_gl!(glGenBuffers);
        register_gl!(glGenerateMipmap);
        register_gl!(glGenFramebuffers);
        register_gl!(glGenRenderbuffers);
        register_gl!(glGenTextures);
        register_gl!(glGetActiveUniform);
        register_gl!(glGetError);
        register_gl!(glGetIntegerv);
        register_gl!(glGetProgramInfoLog);
        register_gl!(glGetProgramiv);
        register_gl!(glGetShaderInfoLog);
        register_gl!(glGetShaderiv);
        register_gl!(glGetString);
        register_gl!(glGetUniformLocation);
        register_gl!(glLinkProgram);
        register_gl!(glPixelStorei);
        register_gl!(glPolygonOffset);
        register_gl!(glReadPixels);
        register_gl!(glReleaseShaderCompiler);
        register_gl!(glRenderbufferStorage);
        register_gl!(glScissor);
        register_gl!(glShaderSource);
        register_gl!(glStencilFunc);
        register_gl!(glStencilMask);
        register_gl!(glStencilOp);
        register_gl!(glTexImage2D);
        register_gl!(glTexParameterf);
        register_gl!(glTexParameterfv);
        register_gl!(glTexParameteri);
        register_gl!(glTexSubImage2D);
        register_gl!(glUniform1i);
        register_gl!(glUseProgram);
        register_gl!(glVertexAttribPointer);
        register_gl!(glViewport);

        register_egl!(eglChooseConfig);
        register_egl!(eglCreateContext);
        register_egl!(eglCreatePbufferSurface);
        register_egl!(eglCreateWindowSurface);
        register_egl!(eglDestroyContext);
        register_egl!(eglDestroySurface);
        register_egl!(eglGetConfigAttrib);
        register_egl!(eglGetCurrentContext);
        register_egl!(eglGetDisplay);
        register_egl!(eglGetError);
        register_egl!(eglGetProcAddress);
        register_egl!(eglInitialize);
        register_egl!(eglMakeCurrent);
        register_egl!(eglQuerySurface);
        register_egl!(eglSwapBuffers);
        register_egl!(eglSwapInterval);
        register_egl!(eglTerminate);

        #[cfg(target_os = "linux")]
        super::opengl::register(self);

        register_zstd!(ZSTD_trace_compress_begin);
        register_zstd!(ZSTD_trace_compress_end);
        register_zstd!(ZSTD_trace_decompress_begin);
        register_zstd!(ZSTD_trace_decompress_end);
    }

    #[cfg(unix)]
    fn register_android_system_shims(&mut self) {
        self.register_synthetic_symbol(
            "libc.so",
            "__system_property_get",
            android_system::__system_property_get as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libc.so",
            "__assert",
            android_system::__assert as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libc.so",
            "__assert2",
            android_system::__assert2 as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libc.so",
            "__stack_chk_fail",
            android_system::__stack_chk_fail_ffi as *const () as usize,
        );
        self.register_synthetic_symbol(
            "libc.so",
            "__stack_chk_guard",
            std::ptr::addr_of_mut!(android_system::__stack_chk_guard) as usize,
        );
        self.register_synthetic_symbol(
            "liblog.so",
            "android_set_abort_message",
            android_system::android_set_abort_message as *const () as usize,
        );
    }

    #[cfg(target_os = "linux")]
    fn register_bionic_host_shims(&mut self) {
        macro_rules! register_host {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        register_host!("getaddrinfo", bionic_dns::bionic_getaddrinfo_ffi);
        register_host!("freeaddrinfo", bionic_dns::bionic_freeaddrinfo_ffi);
        register_host!("getnameinfo", bionic_dns::bionic_getnameinfo_ffi);
        register_host!("gai_strerror", bionic_dns::bionic_gai_strerror_ffi);
        register_host!("__cmsg_nxthdr", bionic_host::bionic_cmsg_nxthdr_ffi);
        register_host!(
            "__cxa_thread_atexit_impl",
            bionic_pthread::bionic_cxa_thread_atexit_impl_ffi
        );
        register_host!("__gnu_strerror_r", bionic_host::bionic_gnu_strerror_r_ffi);
        register_host!("arc4random_buf", bionic_host::bionic_arc4random_buf_ffi);
        register_host!("geteuid", bionic_host::bionic_geteuid_ffi);
        register_host!("getuid", bionic_host::bionic_getuid_ffi);
        register_host!("mallinfo", bionic_host::bionic_mallinfo_ffi);
        register_host!("strerror_r", bionic_host::bionic_strerror_r_ffi);
        register_host!("strtoll_l", bionic_host::bionic_strtoll_l_ffi);
        register_host!("strtoull_l", bionic_host::bionic_strtoull_l_ffi);
        register_host!("sigaction", bionic_signal::bionic_sigaction_ffi);
        register_host!("sysinfo", bionic_host::bionic_sysinfo_ffi);
        register_host!("uname", bionic_host::bionic_uname_ffi);
    }

    #[cfg(target_os = "linux")]
    fn register_bionic_path_shims(&mut self) {
        macro_rules! register_path {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol("libc.so", $name, $function as *const () as usize)
            };
        }

        register_path!("open", bionic_path::bionic_open_ffi);
        register_path!("__open_2", bionic_path::bionic_open_2_ffi);
        register_path!("fopen", bionic_path::bionic_fopen_ffi);
        register_path!("access", bionic_path::bionic_access_ffi);
        register_path!("stat", bionic_path::bionic_stat_ffi);
        register_path!("lstat", bionic_path::bionic_lstat_ffi);
        register_path!("statvfs", bionic_path::bionic_statvfs_ffi);
        register_path!("statfs", bionic_path::bionic_statfs_ffi);
        register_path!("mkdir", bionic_path::bionic_mkdir_ffi);
        register_path!("opendir", bionic_path::bionic_opendir_ffi);
        register_path!("rename", bionic_path::bionic_rename_ffi);
        register_path!("unlink", bionic_path::bionic_unlink_ffi);
        register_path!("rmdir", bionic_path::bionic_rmdir_ffi);
        register_path!("realpath", bionic_path::bionic_realpath_ffi);
        register_path!("readlink", bionic_path::bionic_readlink_ffi);
        register_path!("__readlink_chk", bionic_path::bionic_readlink_chk_ffi);
    }

    #[cfg(unix)]
    fn register_android_media_shims(&mut self) {
        macro_rules! register_media {
            ($name:literal, $function:path) => {
                self.register_synthetic_symbol(
                    "libmediandk.so",
                    $name,
                    $function as *const () as usize,
                )
            };
        }
        macro_rules! register_media_data {
            ($name:ident) => {
                self.register_synthetic_symbol(
                    "libmediandk.so",
                    stringify!($name),
                    std::ptr::addr_of_mut!(android_media::$name) as usize,
                )
            };
        }

        register_media!("AMediaFormat_new", android_media::AMediaFormat_new);
        register_media!("AMediaFormat_delete", android_media::AMediaFormat_delete);
        register_media!(
            "AMediaFormat_getInt32",
            android_media::AMediaFormat_getInt32
        );
        register_media!(
            "AMediaFormat_getBuffer",
            android_media::AMediaFormat_getBuffer
        );
        register_media!(
            "AMediaFormat_setInt32",
            android_media::AMediaFormat_setInt32
        );
        register_media!(
            "AMediaFormat_setFloat",
            android_media::AMediaFormat_setFloat
        );
        register_media!(
            "AMediaFormat_setString",
            android_media::AMediaFormat_setString
        );
        register_media!(
            "AMediaFormat_setBuffer",
            android_media::AMediaFormat_setBuffer
        );
        register_media!(
            "AMediaFormat_toString",
            android_media::AMediaFormat_toString
        );
        register_media!(
            "AMediaCodec_createDecoderByType",
            android_media::AMediaCodec_createDecoderByType
        );
        register_media!(
            "AMediaCodec_createEncoderByType",
            android_media::AMediaCodec_createEncoderByType
        );
        register_media!(
            "AMediaCodec_createCodecByName",
            android_media::AMediaCodec_createCodecByName
        );
        register_media!(
            "AMediaCodec_configure",
            android_media::AMediaCodec_configure
        );
        register_media!("AMediaCodec_start", android_media::AMediaCodec_start);
        register_media!("AMediaCodec_stop", android_media::AMediaCodec_stop);
        register_media!("AMediaCodec_flush", android_media::AMediaCodec_flush);
        register_media!("AMediaCodec_delete", android_media::AMediaCodec_delete);
        register_media!(
            "AMediaCodec_getInputBuffer",
            android_media::AMediaCodec_getInputBuffer
        );
        register_media!(
            "AMediaCodec_getOutputBuffer",
            android_media::AMediaCodec_getOutputBuffer
        );
        register_media!(
            "AMediaCodec_dequeueInputBuffer",
            android_media::AMediaCodec_dequeueInputBuffer
        );
        register_media!(
            "AMediaCodec_dequeueOutputBuffer",
            android_media::AMediaCodec_dequeueOutputBuffer
        );
        register_media!(
            "AMediaCodec_queueInputBuffer",
            android_media::AMediaCodec_queueInputBuffer
        );
        register_media!(
            "AMediaCodec_releaseOutputBuffer",
            android_media::AMediaCodec_releaseOutputBuffer
        );
        register_media!(
            "AMediaCodec_getOutputFormat",
            android_media::AMediaCodec_getOutputFormat
        );
        register_media_data!(AMEDIAFORMAT_KEY_MIME);
        register_media_data!(AMEDIAFORMAT_KEY_WIDTH);
        register_media_data!(AMEDIAFORMAT_KEY_HEIGHT);
        register_media_data!(AMEDIAFORMAT_KEY_BIT_RATE);
        register_media_data!(AMEDIAFORMAT_KEY_FRAME_RATE);
        register_media_data!(AMEDIAFORMAT_KEY_COLOR_FORMAT);
        register_media_data!(AMEDIAFORMAT_KEY_CHANNEL_COUNT);
        register_media_data!(AMEDIAFORMAT_KEY_SAMPLE_RATE);
        register_media_data!(AMEDIAFORMAT_KEY_I_FRAME_INTERVAL);
        register_media_data!(AMEDIAFORMAT_KEY_STRIDE);
        register_media!(
            "AImageReader_newWithUsage",
            android_media::AImageReader_newWithUsage
        );
        register_media!("AImageReader_delete", android_media::AImageReader_delete);
        register_media!(
            "AImageReader_getWindow",
            android_media::AImageReader_getWindow
        );
        register_media!(
            "AImageReader_acquireNextImage",
            android_media::AImageReader_acquireNextImage
        );
        register_media!("AImage_delete", android_media::AImage_delete);
        register_media!(
            "AImage_getHardwareBuffer",
            android_media::AImage_getHardwareBuffer
        );
        register_media!("AImage_getTimestamp", android_media::AImage_getTimestamp);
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
        macro_rules! register_asset {
            ($($name:literal => $function:ident),+ $(,)?) => {
                $(self.register_synthetic_symbol(
                    "libandroid.so",
                    $name,
                    android_assets::$function as *const () as usize,
                );)+
            };
        }
        register_asset! {
            "AAssetManager_fromJava" => AAssetManager_fromJava,
            "AAssetManager_open" => AAssetManager_open,
            "AAsset_close" => AAsset_close,
            "AAsset_read" => AAsset_read,
            "AAsset_seek" => AAsset_seek,
            "AAsset_seek64" => AAsset_seek,
            "AAsset_getBuffer" => AAsset_getBuffer,
            "AAsset_getLength" => AAsset_getLength,
            "AAsset_getLength64" => AAsset_getLength,
            "AAsset_getRemainingLength" => AAsset_getRemainingLength,
            "AAsset_getRemainingLength64" => AAsset_getRemainingLength,
            "AAsset_openFileDescriptor" => AAsset_openFileDescriptor,
            "AAsset_openFileDescriptor64" => AAsset_openFileDescriptor,
        }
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

    /// The registry's own name for a library it provides.
    pub fn library_name(&self, soname: &str) -> Option<&str> {
        self.synthetic_symbols
            .get_key_value(soname)
            .map(|(name, _)| name.as_str())
    }

    /// A symbol only if this library itself exports it.
    pub fn library_symbol(&self, soname: &str, name: &str) -> Option<usize> {
        self.synthetic_symbols.get(soname)?.get(name).copied()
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
        #[cfg(unix)]
        assert!(registry
            .resolve_symbol("libc.so", "sysconf", true)
            .is_some());
        #[cfg(unix)]
        assert!(registry
            .resolve_symbol("libc.so", "__register_atfork", true)
            .is_some());
        #[cfg(unix)]
        assert!(registry
            .resolve_symbol_with("libroblox.so", "sysconf", true, |_| {
                panic!("Bionic sysconf must not use the host fallback")
            })
            .is_some());
        #[cfg(unix)]
        for name in ["atexit", "__cxa_atexit"] {
            assert!(registry
                .resolve_symbol_with("libroblox.so", name, true, |_| {
                    panic!("guest destructor registration must not use the host fallback")
                })
                .is_some());
        }
        #[cfg(target_os = "linux")]
        assert!(registry
            .resolve_symbol("libc.so", "pthread_key_create", true)
            .is_some());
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
        let blocked = registry.resolve_symbol_with("libandroid.so", "sem_timedwait", true, |_| {
            blocked_host_called = true;
            Some(0x5678)
        });
        assert_eq!(blocked, None);
        assert!(!blocked_host_called);
        blocked_host_called = false;
        let blocked_libc = registry.resolve_symbol_with("libc.so", "sem_timedwait", true, |_| {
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
