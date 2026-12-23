// SPDX-License-Identifier: Apache-2.0

//! Names under which Roblox finds this libc.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::*;

macro_rules! table {
    ($($name:literal => $function:path;)*) => { [$(($name, $function as *const () as usize)),*] };
}
macro_rules! same_names {
    ($($module:ident: $($name:ident)*;)*) => { [$($((stringify!($name), $module::$name as *const () as usize)),*),*] };
}

static ZERO_ADDRESS: [u8; 16] = [0; 16];
static LOOPBACK_ADDRESS: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
static OPTION_INDEX: i32 = 1;

fn functions() -> HashMap<&'static str, usize> {
    let mut all = HashMap::new();
    all.extend(same_names! {
        convert: atoi atoll atof strtoll strtoull strtod strtof;
        files: open close dup dup2 read write readv writev pread pwrite lseek ftruncate posix_fallocate
            fsync fcntl lstat fstat access mkdir rmdir unlink remove rename chmod fchmod fchown utime
            utimes realpath getcwd readlink opendir readdir closedir;
        format: vsnprintf snprintf;
        scan: vsscanf sscanf;
        locale: localeconv newlocale uselocale freelocale setlocale tolower toupper wcslen wmemchr wmemcmp
            wcscoll_l wcsxfrm_l strcoll_l strxfrm_l mbrtowc mbrlen mbtowc wcrtomb mbsnrtowcs mbsrtowcs
            wcsnrtombs btowc wctob iswalpha_l iswblank_l iswcntrl_l iswdigit_l iswlower_l iswprint_l
            iswpunct_l iswspace_l iswupper_l iswxdigit_l isalpha isblank iscntrl isdigit islower isprint
            ispunct isspace isupper isxdigit isalnum isgraph;
        math: acos acosf asin asinf atan atanf cbrt cbrtf ceil ceilf cos cosf cosh coshf exp expf exp2 exp2f
            expm1 expm1f floor floorf log logf log10 log10f log2 log2f round roundf sin sinf sinh sinhf tan
            tanf tanh tanhf trunc truncf sqrt sqrtf log1p log1pf fabs fabsf asinh asinhf acosh acoshf atanh
            atanhf rint rintf nearbyint nearbyintf atan2 atan2f hypot hypotf pow powf fmax fmaxf fmin fminf
            copysign copysignf fmod fmodf erff erfcf lgamma tgamma finitef fma fmaf fmal powl roundl llroundl
            strtold frexp frexpf ldexp ldexpf ilogb logb modf modff lround lroundf lrint lrintf nan nextafter
            nextafterf remainderf remquof sincos sincosf ldiv;
        memory: mmap munmap mprotect madvise mremap msync mlock;
        net: poll select epoll_create epoll_create1 epoll_ctl epoll_wait timerfd_create timerfd_settime
            socket connect bind listen accept accept4 shutdown getsockname getpeername recvfrom recv sendto
            recvmsg sendmsg recvmmsg sendmmsg setsockopt getsockopt ioctl socketpair pipe pipe2 gethostbyname
            gethostname inet_pton inet_ntop if_nametoindex if_indextoname;
        process: getpid getppid getuid getpagesize getauxval getenv _exit abort sigaction signal raise
            sigaltstack sigemptyset sigfillset pthread_sigmask prctl getentropy srand rand setjmp longjmp
            strerror getopt_long;
        stdio: fopen fdopen fclose fflush fread fwrite fgetc fgets ungetc fputc fputs puts fputwc getwc ungetwc
            fseek ftell rewind feof ferror clearerr fileno setvbuf vfprintf fprintf printf vfscanf fscanf;
        strings: memcpy memmove memset memcmp memchr memrchr strlen strnlen strcmp strncmp strchr strrchr
            strstr strcpy strcat strncpy strncat strcasecmp strncasecmp strspn strcspn strpbrk bsearch qsort;
        sync: syscall getrandom;
        threads: pthread_join pthread_detach pthread_exit pthread_self pthread_equal pthread_setname_np
            pthread_getschedparam sched_getscheduler sched_getparam sched_yield sched_getcpu gettid setpriority
            getpriority;
        time: clock_gettime gettimeofday time clock difftime nanosleep gmtime_r localtime_r gmtime localtime
            mktime tzset strftime;
    });
    all.extend(table! {
        "atol" => convert::atoll;
        "strtol" => convert::strtoll;
        "strtoul" => convert::strtoull;
        "strtoll_l" => convert::strtoll;
        "strtoull_l" => convert::strtoull;
        "strtold_l" => math::strtold;
        "strftime_l" => time::strftime;
        "pread64" => files::pread;
        "pwrite64" => files::pwrite;
        "lseek64" => files::lseek;
        "stat" => files::guest_stat;
        "statvfs" => files::guest_statvfs;
        "statfs" => files::guest_statfs;
        "fseeko" => stdio::fseek;
        "ftello" => stdio::ftell;
        "getc" => stdio::fgetc;
        "__fread_chk" => stdio::fread_chk;
        "__fwrite_chk" => stdio::fwrite_chk;
        "erf" => math::guest_erf;
        "erfc" => math::guest_erfc;
        "remainder" => math::guest_remainder;
        "llround" => math::lround;
        "llroundf" => math::lroundf;
        "scalbn" => math::ldexp;
        "send" => net::guest_send;
        "eventfd" => net::guest_eventfd;
        "geteuid" => process::getuid;
        "getgid" => process::getuid;
        "vasprintf" => format::vasprintf;
        "exit" => process::_exit;
        "_Exit" => process::_exit;
        "__ctype_get_mb_cur_max" => locale::mb_cur_max;
        "towlower_l" => locale::towlower;
        "towupper_l" => locale::towupper;
        "sched_get_priority_max" => threads::sched_priority_limit;
        "sched_get_priority_min" => threads::sched_priority_limit;
        "openlog" => process::ignored;
        "closelog" => process::ignored;
        "syslog" => process::ignored;
        // Roblox is never unloaded, and nobody knows its symbols, as on Linux.
        "__cxa_finalize" => process::ignored;
        "dladdr" => process::ignored;
        "__gcov_dump" => process::ignored;
        "__gcov_flush" => process::ignored;
        "fork" => process::unsupported;
        "execv" => process::unsupported;
        "execve" => process::unsupported;
        "system" => process::unsupported;
        "waitpid" => process::unsupported;
        "ptrace" => process::unsupported;
        "tcgetattr" => process::unsupported;
        "tcsetattr" => process::unsupported;
    });
    let zone = zone_variables();
    all.extend([
        ("in6addr_any", ZERO_ADDRESS.as_ptr() as usize),
        ("in6addr_loopback", LOOPBACK_ADDRESS.as_ptr() as usize),
        ("optind", &raw const OPTION_INDEX as usize),
        ("optarg", ZERO_ADDRESS.as_ptr() as usize),
        ("environ", process::environment()),
        ("tzname", zone.names.as_ptr() as usize),
        ("timezone", &raw const zone.west as usize),
        ("daylight", &raw const zone.daylight as usize),
        ("__sF", stdio::guest_streams()),
        ("stdin", stdio::stream_variable(0)),
        ("stdout", stdio::stream_variable(1)),
        ("stderr", stdio::stream_variable(2)),
    ]);
    all
}

/// All functions and variables with their addresses.
pub fn exports() -> &'static HashMap<&'static str, usize> {
    static FUNCTIONS: OnceLock<HashMap<&str, usize>> = OnceLock::new();
    FUNCTIONS.get_or_init(functions)
}
