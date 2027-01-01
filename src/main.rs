// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

// release builds are pure GUI/CLI apps: launching from a file manager or a
// protocol handler must not allocate a console window (logs only go to the
// log file)
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tophat: a Rust port of the Nightcap Roblox launcher for Linux.
//!
//! It runs Roblox's Android client on Linux and Windows without an external
//! launcher. See docs/roadmap.md for the current state.

// mimalloc keeps allocation churn from inflating resident memory on Windows;
// on glibc it measured worse, so Linux keeps the system allocator (see
// src/memory.rs and docs/memory.md).
#[cfg(windows)]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[allow(dead_code)]
mod android_reloc;
#[allow(dead_code)]
mod androidmanifest;

mod apksig;

mod approval;
#[allow(dead_code)]
mod bundle;

mod canary;
mod catalog;

mod config;
#[allow(dead_code)]
mod deployment;

mod elfid;

mod desktop;
mod flag_catalog;
mod flags;
#[allow(dead_code)]
mod gamejoin;
#[allow(dead_code)]
mod http;

mod history;
mod install;
mod integrity;
#[allow(dead_code)]
mod lock;
#[allow(dead_code)]
mod logger;
#[allow(dead_code)]
mod memory;
#[allow(dead_code)]
mod paths;
#[allow(dead_code)]
mod payload;

mod profiles;
#[allow(dead_code)]
mod progress;
mod provider;
#[allow(dead_code)]
mod roblox_settings;
mod settings;

mod runtime;
#[allow(dead_code)]
mod state;

mod startup;
mod status;
mod ui;
mod updates;
#[allow(dead_code)]
mod yamlcfg;

mod ziparchive;

use logger::info;
use logger::warn;

const USAGE_EXIT_CODE: i32 = 2;

fn help_text() -> String {
    format!(
        "\
Tophat v{} - a Rust port of the Nightcap Roblox launcher

Usage:
  tophat                          Open the UI (default with no arguments)
  tophat --ui                     Open the UI
  tophat init                     Create config.yaml and state (idempotent)
  tophat config get <path>        Print a config value (dot-separated path)
  tophat config set <path> <val>  Set a config value
  tophat config remove <path>     Remove a config key (backend default)
  tophat launch [uri]             Launch the active payload with an optional
                                  Roblox launch URI
  tophat payload status           Print the payload store state as JSON
  tophat payload garbage          Delete unreferenced payload trees
  tophat payload verify <dir>     Verify a prepared payload tree against its
                                  roblox_payload.json hashes
  tophat payload canary <dir>     Start a payload once in a throwaway profile
                                  and check that it draws and stops
  tophat payload prepare <apk> <workspace> <version> <code> [trust.json]
                                  Prepare a payload tree from APK archives
  tophat payload stage <prepared-dir> [store-root]
                                  Stage a prepared payload into the store
  tophat payload promote <id> <compat.json> [store-root]
                                  Promote a staged payload (exact-supported)
  tophat payload import <prepared-dir> <compat.json> [store-root]
                                  Stage and promote in one step
  tophat provider latest          Print the latest APKPure client version
  tophat provider urls <ver> [code]
                                  List download URLs for an exact version
  tophat provider fetch <ver> <dir> [code]
                                  Download an APK and verify its signature
  tophat approval create <store> <payload-dir> <profile> <compat> <runtime> [log1] [log2]
                                  Create an immutable approval generation
  tophat approval validate <store> <activation.json> <payload-dir>
                                  Validate an activation manifest
  tophat zip list <archive>       List ZIP entries (APK contents)
  tophat zip read <arc> <entry> [max]
                                  Write an entry's bytes to stdout
  tophat zip extract <arc> <entry> <dest> [max]
                                  Extract one entry (no clobbering)
  tophat zip extract-prefix <arc> <prefix> <dest> [max]
                                  Extract all entries under a prefix
  tophat apk identity <archive.apk>
                                  Print the APK's manifest identity
  tophat elf validate <library.so> Validate ELF program headers and unwind metadata
  tophat elf relocations <library.so>
                                  Inspect dynamic and packed relocation tables
  tophat elf load <library.so> [load-bias]
                                  Load a sparse, non-executable ELF image
  tophat catalog list <catalog.json>
                                  List default-supported payload profiles
  tophat catalog find <catalog.json> <version> [code]
                                  Find a supported profile
  tophat catalog references <catalog.json> [sidecar-dir]
                                  List host-ABI sidecar references, optionally writing them
  tophat runtime paths            Print resolved runtime paths and active payload
  tophat runtime activate         Publish the active payload for the guest
  tophat runtime load <library.so>
                                  Map and relocate without calling guest code
  tophat runtime initialize <library.so>
                                  Live probe: replay constructors, run the
                                  headless JNI startup, and exit
  tophat runtime launch-uri <uri> Parse a Roblox launch URI
  tophat runtime launch-game <json>
                                  Parse a WebView launchGame command
  tophat version [channel]        Print the latest client version for a
                                  channel (default: production)
  tophat --help                   Show this help
  tophat --version                Show version

Status: playable on Linux and, with less testing, on Windows.
See docs/roadmap.md.
Config: <config dir>/Tophat/config.yaml (Nightcap-based schema).",
        env!("CARGO_PKG_VERSION")
    )
}

fn cmd_init() -> Result<(), String> {
    config::init()?;
    let paths = paths::get();
    let state_path = paths.config_root.join("State.json");
    if !state_path.exists() {
        let state = state::State {
            is_first_launch: false,
        };
        state::save(&state_path, &state)
            .map_err(|e| format!("write {}: {e}", state_path.display()))?;
        info(&format!("Created state: {}", state_path.display()));
    }
    Ok(())
}

fn cmd_config(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("get") => {
            let path = args.get(1).ok_or("config get requires a path")?;
            match config::get(path)? {
                Some(value) => println!("{value}"),
                None => println!("(unset)"),
            }
            Ok(())
        }
        Some("set") => {
            let path = args.get(1).ok_or("config set requires a path")?;
            let value = args.get(2).ok_or("config set requires a value")?;
            config::set(path, value)?;
            info(&format!("Set {path} = {value}"));
            Ok(())
        }
        Some("remove") => {
            let path = args.get(1).ok_or("config remove requires a path")?;
            config::remove(path)?;
            info(&format!("Removed {path}"));
            Ok(())
        }
        _ => Err("usage: tophat config get|set|remove …".to_string()),
    }
}

/// Parameters that open Roblox's home screen.
fn home_app_params() -> &'static str {
    if is_headless(&config::load_text()) {
        runtime::DEFAULT_HEADLESS_APP_PARAMS
    } else {
        runtime::DEFAULT_WINDOWED_APP_PARAMS
    }
}

fn is_headless(config: &str) -> bool {
    yamlcfg::get(config, "runtime.headless").as_deref() == Some("true")
}

fn cmd_open(link: &str) -> Result<(), String> {
    cmd_launch(&[link.to_string()])
}

fn cmd_launch(args: &[String]) -> Result<(), String> {
    let mut uri = args.first().cloned().unwrap_or_default();
    if uri.starts_with("recent:") {
        let server = history::find(&history::file(), &uri);
        uri = server.ok_or("That server is no longer in the list")?.link();
    }
    let uri = uri.as_str();
    if !is_headless(&config::load_text()) && !canary::is_under_test() {
        if runtime::instance::hand_over(uri) {
            info("Roblox is running already; it opens the link, if there is one");
            return Ok(());
        }
        runtime::instance::listen(runtime::instance::open);
    }
    if uri.is_empty() {
        info("Launch requested: home screen (no URI)");
        return launch_active_payload(home_app_params());
    }
    if !is_headless(&config::load_text()) {
        match runtime::links::check(uri) {
            Ok(()) => {
                info("The game opens once you are signed in");
                runtime::games::open_when_signed_in(uri.to_string());
            }
            Err(error) => warn(&format!("This link opens no game: {error}; opening home")),
        }
        return launch_active_payload(home_app_params());
    }
    let mut request = runtime::launch::RobloxExperienceLaunchRequest::default();
    let status = runtime::launch_uri::parse_roblox_launch_uri(uri, None, &mut request);
    if !status.is_ok() {
        return Err(format!("{} [{:?}]", status.message(), status.code()));
    }
    launch_active_payload(&request.canonical_json)
}

#[cfg(unix)]
static LAUNCH_STOP_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
#[cfg(unix)]
static LAUNCH_STOP_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// Any guest thread can receive the signal, at any time, so it is handed over
// through a pipe. A second signal quits a launch that is stuck.
#[cfg(unix)]
extern "C" fn request_launch_stop(signal: libc::c_int) {
    use std::sync::atomic::Ordering;
    if LAUNCH_STOP_REQUESTED.swap(true, Ordering::SeqCst) {
        unsafe { libc::_exit(128 + signal) };
    }
    let saved = runtime::errno::last();
    unsafe {
        libc::write(
            LAUNCH_STOP_PIPE.load(Ordering::SeqCst),
            [1_u8].as_ptr().cast(),
            1,
        );
    }
    runtime::errno::set(saved);
}

#[cfg(unix)]
struct LaunchStop {
    reader: std::io::PipeReader,
    _writer: std::io::PipeWriter,
}

#[cfg(unix)]
impl LaunchStop {
    fn install() -> Result<LaunchStop, String> {
        use std::os::fd::AsRawFd;
        use std::sync::atomic::Ordering;
        let (reader, writer) =
            std::io::pipe().map_err(|error| format!("cannot create launch stop pipe: {error}"))?;
        LAUNCH_STOP_REQUESTED.store(false, Ordering::SeqCst);
        LAUNCH_STOP_PIPE.store(writer.as_raw_fd(), Ordering::SeqCst);
        for signal in [libc::SIGINT, libc::SIGTERM] {
            let handler = request_launch_stop as *const () as libc::sighandler_t;
            if unsafe { libc::signal(signal, handler) } == libc::SIG_ERR {
                return Err(format!("cannot install launch handler for signal {signal}"));
            }
        }
        Ok(LaunchStop {
            reader,
            _writer: writer,
        })
    }

    fn wait(&mut self) -> Result<(), String> {
        std::io::Read::read_exact(&mut self.reader, &mut [0])
            .map_err(|error| format!("cannot wait for a launch stop signal: {error}"))
    }
}

#[cfg(windows)]
static LAUNCH_STOP_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Runs on a thread of Windows' own. A second request quits a stuck launch.
#[cfg(windows)]
unsafe extern "system" fn request_launch_stop(_: u32) -> i32 {
    if LAUNCH_STOP_REQUESTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        std::process::exit(130);
    }
    1
}

#[cfg(windows)]
struct LaunchStop;

#[cfg(windows)]
impl LaunchStop {
    fn install() -> Result<LaunchStop, String> {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe { SetConsoleCtrlHandler(Some(request_launch_stop), 1) };
        Ok(LaunchStop)
    }

    fn wait(&mut self) -> Result<(), String> {
        while !LAUNCH_STOP_REQUESTED.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(())
    }
}

/// Ends a process whose guest has started. Its worker threads cannot be joined,
/// so running destructors or unmapping its code under them would crash.
fn exit_after_guest(result: Result<(), String>) -> ! {
    let status = match result {
        Ok(()) => 0,
        Err(message) => {
            logger::error(&format!("Error: {message}"));
            eprintln!("Error: {message}");
            1
        }
    };
    let _ = std::io::Write::flush(&mut std::io::stdout());
    #[cfg(windows)]
    unsafe {
        runtime::winlibc::_exit(status)
    }
    #[cfg(unix)]
    unsafe {
        libc::_exit(status)
    }
}

/// Symbols for relocation; on Linux `dlsym` answers from the same registry.
fn runtime_registry() -> &'static runtime::linker::LinkerRegistry {
    runtime::guest_dl::registry()
}

fn game_settings() -> runtime::windowed::Settings {
    let text = config::load_text();
    let deadzone = yamlcfg::get(&text, "input.controller_deadzone")
        .and_then(|percent| percent.parse::<u8>().ok())
        .filter(|percent| *percent <= 50);
    let enabled = |path: &str| yamlcfg::get(&text, path).as_deref() == Some("true");
    runtime::games::remember_servers(
        yamlcfg::get(&text, "games.history").as_deref() != Some("false"),
    );
    runtime::windowed::Settings {
        close_on_leave: enabled("window.close_on_leave"),
        rejoins: enabled("games.auto_rejoin"),
        system_cursor: enabled("input.system_cursor"),
        stick_deadzone: deadzone.map_or(runtime::gamepads::DEFAULT_STICK_DEADZONE, |percent| {
            f32::from(percent) / 100.0
        }),
    }
}

/// Opens the window from config.yaml, or none when `runtime.headless` is set.
fn open_game_window() -> Result<Option<runtime::window::GameWindow>, String> {
    let text = config::load_text();
    let enabled = |path: &str| yamlcfg::get(&text, path).as_deref() == Some("true");
    let size = |path: &str, default: u32| {
        yamlcfg::get(&text, path)
            .and_then(|value| value.parse().ok())
            .filter(|value| (1..=16384).contains(value))
            .unwrap_or(default)
    };
    if is_headless(&text) {
        return Ok(None);
    }
    let used = [
        "graphics.backend",
        "graphics.vsync",
        "graphics.frame_rate_limit",
        "performance.main_thread",
        "performance.multithreaded_rendering",
    ];
    let used = used.map(|path| {
        let value = yamlcfg::get(&text, path);
        format!("{path} {}", value.as_deref().unwrap_or("unset"))
    });
    logger::info(&format!("Settings: {}", used.join(", ")));
    let roblox = roblox_settings::load(&settings::Files::roblox_file()).unwrap_or_default();
    let quality = roblox_settings::Property {
        kind: "token",
        name: "SavedQualityLevel",
        axis: None,
    };
    let quality = quality.get(&roblox).filter(|level| *level != "0");
    logger::info(&format!(
        "Graphics quality in Roblox's menu: {}",
        quality.unwrap_or("automatic")
    ));
    let options = runtime::window::Options {
        width: size("window.width", 1280),
        height: size("window.height", 720),
        high_dpi: enabled("window.high_dpi"),
        raw_mouse: enabled("input.raw_mouse"),
        opengl: cfg!(unix)
            && matches!(
                yamlcfg::get(&text, "graphics.backend").as_deref(),
                Some("opengl" | "gles" | "system")
            ),
        pacing: runtime::vulkan::Pacing::from_config(
            yamlcfg::get(&text, "graphics.vsync").as_deref(),
            yamlcfg::get(&text, "graphics.frame_rate_limit").as_deref(),
        ),
    };
    runtime::window::GameWindow::open(options)
        .map(Some)
        .map_err(|error| format!("{error}. Set runtime.headless to true to run without one"))
}

fn launch_active_payload(app_params: &str) -> Result<(), String> {
    let environment = runtime::ProcessEnvironment;
    let paths = runtime::paths::RuntimePaths::from_environment(&environment, None);
    let active = paths.resolve_active_payload();
    if !active.is_ok() {
        return Err(active.error);
    }
    if !active.active {
        return Err("no active payload to launch".to_string());
    }
    let mut stop = LaunchStop::install()?;
    // NVIDIA's driver throws compiled shaders away once its cache is full, and
    // building them again holds up frames.
    #[cfg(unix)]
    if std::env::var_os("__GL_SHADER_DISK_CACHE_SIZE").is_none() {
        std::env::set_var("__GL_SHADER_DISK_CACHE_SIZE", "2147483648");
    }
    // Roblox needs both later; its library takes longer to load than they do.
    std::thread::spawn(|| {
        runtime::client_settings::current();
        runtime::session::startup_cookies();
    });
    let mut window = open_game_window()?;
    std::env::set_var("MOCKTAIL_ROBLOX_VERSION", &active.version_name);
    std::env::set_var(
        "MOCKTAIL_ROBLOX_VERSION_CODE",
        active.version_code.to_string(),
    );
    runtime::paths::export_runtime_path_environment(&paths)?;
    runtime::paths::prepare_managed_payload_working_directory(&paths, &active)?;
    let library = active.roblox_library.clone();
    let asset_path = active.assets_content.to_string_lossy().into_owned();
    {
        runtime::session::startup_cookies();
        runtime::app_policy::prepare(&asset_path);
    }
    let elf = crate::elfid::ElfFile::open(&library)?;
    let directory = library
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let registry = runtime_registry();
    let mut guest = runtime::guest::GuestLibrary::load_with_dependencies_and_policy(
        &elf,
        directory,
        registry,
        true,
        |name| runtime::linker::HostSymbolResolver.resolve(name),
        runtime::guest::ConstructorPolicy::RunAll,
    )?;
    if let Some(window) = &mut window {
        let policy = yamlcfg::get(&config::load_text(), "performance.gamemode");
        runtime::discord::start();
        let game_mode = runtime::game_mode::start(policy.as_deref());
        runtime::performance::limit_memory();
        let session = runtime::windowed::Session {
            elf: &elf,
            asset_path: &asset_path,
            app_params,
            settings: game_settings(),
            stop_requested: &|| {
                LAUNCH_STOP_REQUESTED.load(std::sync::atomic::Ordering::SeqCst)
                    || canary::is_finished(runtime::vulkan::frame_count())
            },
            exit: exit_after_guest,
        };
        let result = runtime::windowed::run(&mut guest, window, session);
        drop(game_mode);
        exit_after_guest(result)
    }
    let result = guest
        .start_headless(&elf, &asset_path, app_params)
        .and_then(|report| {
            info(&format!(
                "Launched {} with {} constructor(s)",
                library.display(),
                report.initialization.constructors_run
            ));
            stop.wait()?;
            info("Launch stopped");
            Ok(())
        });
    exit_after_guest(result)
}

fn cmd_payload(args: &[String]) -> Result<(), String> {
    let store = payload::PayloadStore::new(payload::default_root());
    match args.first().map(String::as_str) {
        Some("status") => {
            println!("{}", store.status_json()?);
            Ok(())
        }
        Some("garbage") => {
            let (removed, freed) = store.collect_garbage(&[])?;
            info(&format!(
                "Payload garbage: removed {} tree(s), freed {} bytes",
                removed.len(),
                freed
            ));
            Ok(())
        }
        Some("promote") => {
            const USAGE: &str =
                "usage: tophat payload promote <payload-id> <compatibility.json> [store-root]";
            let payload_id = args.get(1).ok_or(USAGE)?;
            let compatibility = args.get(2).ok_or(USAGE)?;
            let store = match args.get(3) {
                Some(root) => payload::PayloadStore::new(std::path::PathBuf::from(root)),
                None => payload::PayloadStore::new(payload::default_root()),
            };
            let result = store.promote(payload_id, std::path::Path::new(compatibility));
            if !result.is_ok() {
                return Err(result.error);
            }
            println!("promoted payload {}", result.payload_id);
            Ok(())
        }
        Some("import") => {
            const USAGE: &str =
                "usage: tophat payload import <prepared-dir> <compatibility.json> [store-root]";
            let prepared = args.get(1).ok_or(USAGE)?;
            let compatibility = args.get(2).ok_or(USAGE)?;
            let store = match args.get(3) {
                Some(root) => payload::PayloadStore::new(std::path::PathBuf::from(root)),
                None => payload::PayloadStore::new(payload::default_root()),
            };
            let result = store.import(
                std::path::Path::new(prepared),
                std::path::Path::new(compatibility),
            );
            if !result.is_ok() {
                return Err(result.error);
            }
            println!(
                "imported payload {} at {}",
                result.payload_id,
                result.payload_directory.display()
            );
            Ok(())
        }
        Some("stage") => {
            let prepared = args
                .get(1)
                .ok_or("usage: tophat payload stage <prepared-dir> [store-root]")?;
            let store = match args.get(2) {
                Some(root) => payload::PayloadStore::new(std::path::PathBuf::from(root)),
                None => payload::PayloadStore::new(payload::default_root()),
            };
            let result = store.stage(std::path::Path::new(prepared));
            if !result.is_ok() {
                return Err(result.error);
            }
            println!(
                "staged payload {} at {}",
                result.payload_id,
                result.payload_directory.display()
            );
            Ok(())
        }
        Some("prepare") => {
            const USAGE: &str = "usage: tophat payload prepare <archive.apk> <workspace> <version_name> <version_code> [trust-manifest.json]";
            let archive = args.get(1).ok_or(USAGE)?;
            let workspace = args.get(2).ok_or(USAGE)?;
            let version_name = args.get(3).ok_or(USAGE)?;
            let version_code = args
                .get(4)
                .ok_or(USAGE)?
                .parse::<u64>()
                .map_err(|_| "invalid version code".to_string())?;
            let trust_manifest = args.get(5).map(std::path::PathBuf::from);
            let expected = bundle::ExpectedPayloadIdentity {
                version_name: version_name.clone(),
                version_code,
                exact_build_id: None,
            };
            let result = bundle::prepare_payload_from_archives(
                &[std::path::PathBuf::from(archive)],
                &expected,
                trust_manifest.as_deref(),
                std::path::Path::new(workspace),
                "cli",
            );
            if !result.is_ok() {
                return Err(result.error);
            }
            println!(
                "prepared payload {} ({}) at {}",
                result.payload_id,
                result.version_name,
                result.directory.display()
            );
            Ok(())
        }
        Some("canary") => {
            let dir = args
                .get(1)
                .ok_or("usage: tophat payload canary <directory>")?;
            let log = canary::run(std::path::Path::new(dir))?;
            println!("payload passed its test launch; log: {}", log.display());
            Ok(())
        }
        Some("verify") => {
            let dir = args
                .get(1)
                .ok_or("usage: tophat payload verify <directory>")?;
            let result = integrity::verify_prepared_payload(std::path::Path::new(dir));
            if !result.is_ok() {
                return Err(result.error);
            }
            println!(
                "payload {} verified ({} asset files)",
                result.payload_id, result.metadata.asset_file_count
            );
            Ok(())
        }
        _ => Err(
            "usage: tophat payload status|garbage|verify|canary|prepare|stage|promote|import"
                .to_string(),
        ),
    }
}

fn cmd_version(args: &[String]) -> Result<(), String> {
    let channel = args
        .first()
        .map(String::as_str)
        .unwrap_or(paths::DEFAULT_CHANNEL);
    let http = http::Http::shared();
    match deployment::resolve_version(http, channel) {
        Ok(info) => {
            println!("{} ({})", info.version, info.version_guid);
            Ok(())
        }
        Err(deployment::ChannelError::Invalid(code)) => Err(format!(
            "channel '{channel}' is not usable (HTTP {code}); reverting to {DEFAULT}",
            DEFAULT = paths::DEFAULT_CHANNEL
        )),
        Err(deployment::ChannelError::Network(e)) => {
            Err(format!("Failed to get deployment info: {e}"))
        }
    }
}

/// APKPure provider commands: version discovery and verified downloads.
/// `fetch` validates every archive with the APK signature scheme verifier
/// and the pinned Roblox certificate manifest before accepting it.
fn cmd_provider(args: &[String]) -> Result<(), String> {
    fn parse_code(value: Option<&String>) -> Result<u64, String> {
        value
            .map(|code| {
                code.parse::<u64>()
                    .map_err(|_| format!("invalid version code: {code}"))
            })
            .transpose()
            .map(|code| code.unwrap_or(0))
    }

    match args.first().map(String::as_str) {
        Some("latest") => {
            let version = provider::ApkPureProvider::check_latest();
            if !version.is_valid() {
                return Err(version.error);
            }
            println!("{} (code {})", version.version_name, version.version_code);
            Ok(())
        }
        Some("urls") => {
            let name = args
                .get(1)
                .ok_or("usage: tophat provider urls <version> [code]")?;
            let urls = provider::resolve_exact_download_urls(name, parse_code(args.get(2))?)?;
            for url in urls {
                println!("{url}");
            }
            Ok(())
        }
        Some("fetch") => {
            let name = args
                .get(1)
                .ok_or("usage: tophat provider fetch <version> <dir> [code]")?;
            let dir = args
                .get(2)
                .ok_or("usage: tophat provider fetch <version> <dir> [code]")?;
            let version = provider::ProviderVersion {
                version_name: name.clone(),
                version_code: parse_code(args.get(3))?,
                error: String::new(),
            };
            let result = provider::ApkPureProvider::download_verified(
                &version,
                std::path::Path::new(dir),
                Some(&install::reject_archive),
            );
            if !result.is_ok() {
                return Err(result.error);
            }
            println!("source: {}", result.source);
            for archive in &result.archives {
                println!("{}", archive.display());
            }
            Ok(())
        }
        _ => Err("usage: tophat provider latest|urls|fetch …".to_string()),
    }
}

/// Candidate approval commands: create an immutable approval generation for
/// a verified payload, or validate an activation manifest against it.
fn cmd_approval(args: &[String]) -> Result<(), String> {
    fn path_arg(args: &[String], index: usize, usage: &str) -> Result<std::path::PathBuf, String> {
        args.get(index)
            .map(std::path::PathBuf::from)
            .ok_or_else(|| usage.to_string())
    }

    match args.first().map(String::as_str) {
        Some("create") => {
            const USAGE: &str = "usage: tophat approval create <store-root> <payload-dir> <profile.json> <compat.json> <runtime-binary> [log1] [log2]";
            let payload_dir = path_arg(args, 2, USAGE)?;
            let verified = integrity::verify_prepared_payload(&payload_dir);
            if !verified.is_ok() {
                return Err(verified.error);
            }
            let options = approval::CandidateApprovalOptions {
                store_root: path_arg(args, 1, USAGE)?,
                payload_directory: payload_dir,
                profile: path_arg(args, 3, USAGE)?,
                compatibility_manifest: path_arg(args, 4, USAGE)?,
                runtime_binary: path_arg(args, 5, USAGE)?,
                canary_logs: [
                    args.get(6)
                        .map(std::path::PathBuf::from)
                        .unwrap_or_default(),
                    args.get(7)
                        .map(std::path::PathBuf::from)
                        .unwrap_or_default(),
                ],
            };
            let result = approval::create_candidate_approval(&options, &verified);
            if !result.is_ok() {
                return Err(result.error);
            }
            println!(
                "generation: {}\nreceipt: {}",
                result.generation,
                result.receipt.display()
            );
            Ok(())
        }
        Some("validate") => {
            const USAGE: &str =
                "usage: tophat approval validate <store-root> <activation.json> <payload-dir>";
            let store_root = path_arg(args, 1, USAGE)?;
            let activation_path = path_arg(args, 2, USAGE)?;
            let payload_dir = path_arg(args, 3, USAGE)?;
            let activation = std::fs::read(&activation_path)
                .map_err(|e| format!("read {}: {e}", activation_path.display()))?;
            let verified = integrity::verify_prepared_payload(&payload_dir);
            if !verified.is_ok() {
                return Err(verified.error);
            }
            let result =
                approval::validate_candidate_approval(&store_root, &activation, &verified)?;
            println!("approved generation: {}", result.generation);
            Ok(())
        }
        _ => Err("usage: tophat approval create|validate …".to_string()),
    }
}

/// ZIP archive inspection and safe extraction (APK contents).
fn cmd_zip(args: &[String]) -> Result<(), String> {
    fn max_bytes(args: &[String], index: usize, default: usize) -> Result<usize, String> {
        args.get(index)
            .map(|value| {
                value
                    .parse::<usize>()
                    .map_err(|_| format!("invalid byte limit: {value}"))
            })
            .transpose()
            .map(|value| value.unwrap_or(default))
    }

    match args.first().map(String::as_str) {
        Some("list") => {
            let archive = args.get(1).ok_or("usage: tophat zip list <archive>")?;
            for entry in ziparchive::list_zip_entries(std::path::Path::new(archive), 100_000)? {
                println!(
                    "{}{} ({} bytes)",
                    entry.name,
                    if entry.directory { "/" } else { "" },
                    entry.uncompressed_size
                );
            }
            Ok(())
        }
        Some("read") => {
            let archive = args
                .get(1)
                .ok_or("usage: tophat zip read <archive> <entry> [max-bytes]")?;
            let entry = args
                .get(2)
                .ok_or("usage: tophat zip read <archive> <entry> [max-bytes]")?;
            let bytes = ziparchive::read_zip_entry(
                std::path::Path::new(archive),
                entry,
                max_bytes(args, 3, 64 * 1024 * 1024)?,
            )?;
            std::io::Write::write_all(&mut std::io::stdout(), &bytes).map_err(|e| e.to_string())?;
            Ok(())
        }
        Some("extract") => {
            let archive = args
                .get(1)
                .ok_or("usage: tophat zip extract <archive> <entry> <dest> [max-bytes]")?;
            let entry = args
                .get(2)
                .ok_or("usage: tophat zip extract <archive> <entry> <dest> [max-bytes]")?;
            let destination = args
                .get(3)
                .ok_or("usage: tophat zip extract <archive> <entry> <dest> [max-bytes]")?;
            ziparchive::extract_zip_entry(
                std::path::Path::new(archive),
                entry,
                std::path::Path::new(destination),
                max_bytes(args, 4, 1024 * 1024 * 1024)?,
            )?;
            println!("extracted {entry} to {destination}");
            Ok(())
        }
        Some("extract-prefix") => {
            let archive = args.get(1).ok_or(
                "usage: tophat zip extract-prefix <archive> <prefix> <dest> [max-total-bytes]",
            )?;
            let prefix = args.get(2).ok_or(
                "usage: tophat zip extract-prefix <archive> <prefix> <dest> [max-total-bytes]",
            )?;
            let destination = args.get(3).ok_or(
                "usage: tophat zip extract-prefix <archive> <prefix> <dest> [max-total-bytes]",
            )?;
            let files = ziparchive::extract_zip_prefix(
                std::path::Path::new(archive),
                prefix,
                std::path::Path::new(destination),
                max_bytes(args, 4, 1024 * 1024 * 1024)?,
            )?;
            println!("extracted {files} file(s) from {prefix} to {destination}");
            Ok(())
        }
        _ => Err("usage: tophat zip list|read|extract|extract-prefix …".to_string()),
    }
}

fn cmd_elf(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("validate") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat elf validate <library.so>")?;
            let elf = elfid::ElfFile::open(std::path::Path::new(path))?;
            let headers = elf.program_headers()?;
            elf.validate_program_headers()?;
            println!("program headers: {}", headers.len());
            Ok(())
        }
        Some("relocations") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat elf relocations <library.so>")?;
            let elf = elfid::ElfFile::open(std::path::Path::new(path))?;
            println!("dynamic entries: {}", elf.dynamic_entries()?.len());
            for table in elf.relocation_tables()? {
                println!(
                    "{:?} file offset={} entries={}",
                    table.kind, table.file_offset, table.count
                );
                if table.count > 0 {
                    let relocation = elf.read_relocation(&table, 0)?;
                    let symbol = elf.dynamic_symbol(relocation.symbol_index(elf.is_64()))?;
                    println!(
                        "  first: offset={} info={} addend={} symbol={} ({})",
                        relocation.offset,
                        relocation.info,
                        relocation.addend,
                        relocation.symbol_index(elf.is_64()),
                        symbol.name
                    );
                }
            }
            let mut packed_count = 0u64;
            let mut first_packed = None;
            elf.decode_android_relocations(|relocation| {
                packed_count += 1;
                if first_packed.is_none() {
                    first_packed = Some(relocation);
                }
                Ok(())
            })?;
            println!("packed Android relocations: {packed_count}");
            if let Some(relocation) = first_packed {
                println!(
                    "  first packed: offset={} symbol={} type={} addend={}",
                    relocation.offset,
                    relocation.symbol_index(elf.is_64()),
                    relocation.relocation_type(elf.is_64()),
                    relocation.addend
                );
            }
            Ok(())
        }
        Some("load") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat elf load <library.so> [load-bias]")?;
            let load_bias = args
                .get(2)
                .map(|value| {
                    if let Some(hex) = value.strip_prefix("0x") {
                        u64::from_str_radix(hex, 16)
                    } else {
                        value.parse()
                    }
                })
                .transpose()
                .map_err(|_| "load bias must be an integer or 0x-prefixed hex".to_string())?
                .unwrap_or(0);
            let elf = elfid::ElfFile::open(std::path::Path::new(path))?;
            let image = runtime::elf_loader::LoadedElf::load(&elf, load_bias)?;
            println!(
                "load bias: {:#x}; segments: {}; memory: {} bytes",
                image.load_bias(),
                image.segment_count(),
                image.memory_size()
            );
            for (index, segment) in image.segments().iter().enumerate() {
                println!(
                    "  segment {index}: address={:#x} memory={} flags={:#x}",
                    segment.virtual_address,
                    segment.memory_size(),
                    segment.flags
                );
            }
            Ok(())
        }
        _ => Err("usage: tophat elf validate|relocations|load <library.so>".to_string()),
    }
}

/// APK inspection commands built on the ZIP reader and AXML parser.
fn cmd_apk(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("identity") => {
            let archive = args
                .get(1)
                .ok_or("usage: tophat apk identity <archive.apk>")?;
            let xml = ziparchive::read_zip_entry(
                std::path::Path::new(archive),
                "AndroidManifest.xml",
                16 * 1024 * 1024,
            )?;
            let identity = androidmanifest::parse_android_manifest(&xml);
            if !identity.is_ok() {
                return Err(identity.error);
            }
            println!("package: {}", identity.package_name);
            println!("versionName: {}", identity.version_name);
            println!("versionCode: {}", identity.version_code);
            if !identity.split_name.is_empty() {
                println!("split: {}", identity.split_name);
            }
            Ok(())
        }
        _ => Err("usage: tophat apk identity <archive.apk>".to_string()),
    }
}

/// Compatibility catalog inspection (supported payloads and sidecars).
fn cmd_catalog(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("list") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat catalog list <catalog.json>")?;
            let profiles = catalog::load_compatibility_catalog(std::path::Path::new(path))?;
            let preferred = catalog::preferred_supported_profile(&profiles);
            for profile in &profiles {
                let marker = if preferred.as_ref() == Some(profile) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{marker} {} (code {}, build {})",
                    profile.version_name, profile.version_code, profile.elf_build_id
                );
            }
            Ok(())
        }
        Some("find") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat catalog find <catalog.json> <version_name> [version_code]")?;
            let version_name = args
                .get(2)
                .ok_or("usage: tophat catalog find <catalog.json> <version_name> [version_code]")?;
            let version_code = args
                .get(3)
                .map(|code| {
                    code.parse::<u64>()
                        .map_err(|_| format!("invalid version code: {code}"))
                })
                .transpose()?
                .unwrap_or(0);
            let profiles = catalog::load_compatibility_catalog(std::path::Path::new(path))?;
            match catalog::find_supported_profile(&profiles, version_name, version_code) {
                Some(profile) => {
                    println!(
                        "{} (code {}, build {})",
                        profile.version_name, profile.version_code, profile.elf_build_id
                    );
                    Ok(())
                }
                None => Err(format!("no supported profile for {version_name}")),
            }
        }
        Some("references") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat catalog references <catalog.json> [sidecar-dir]")?;
            let sidecar_dir = args.get(2).map(std::path::PathBuf::from);
            let (references, error) = catalog::load_catalog_references(std::path::Path::new(path));
            for reference in &references {
                println!(
                    "{} -> {}",
                    reference.payload_id, reference.profile.version_name
                );
                if let Some(directory) = &sidecar_dir {
                    std::fs::create_dir_all(directory)
                        .map_err(|e| format!("create {}: {e}", directory.display()))?;
                    let sidecar_path = directory.join(format!("{}.json", reference.payload_id));
                    std::fs::write(&sidecar_path, &reference.sidecar)
                        .map_err(|e| format!("write {}: {e}", sidecar_path.display()))?;
                }
            }
            if !error.is_empty() {
                eprintln!("warning: {error}");
            }
            if references.is_empty() && error.is_empty() {
                return Err("compatibility manifest has no host-ABI references".to_string());
            }
            Ok(())
        }
        _ => Err("usage: tophat catalog list|find|references …".to_string()),
    }
}

/// Headless runtime commands: resolve paths and activate the active payload
/// for the guest (rbx_bin bindings + environment).
fn cmd_runtime(args: &[String]) -> Result<(), String> {
    let environment = runtime::ProcessEnvironment;
    let paths = runtime::paths::RuntimePaths::from_environment(&environment, None);
    match args.first().map(String::as_str) {
        Some("paths") => {
            println!("home: {}", paths.home.display());
            println!("working directory: {}", paths.working_directory.display());
            println!("config: {}", paths.config_root.display());
            println!("config file: {}", paths.config_file.display());
            println!("data: {}", paths.data_root.display());
            println!("cache: {}", paths.cache_root.display());
            println!("state: {}", paths.state_root.display());
            println!("logs: {}", paths.logs_root.display());
            println!("auth: {}", paths.auth_root.display());
            println!("cookie: {}", paths.cookie_file.display());
            println!("store: {}", paths.store_root.display());
            println!("payloads: {}", paths.payloads_root.display());
            println!("manifest: {}", paths.active_payload_manifest.display());
            println!("downloads: {}", paths.downloads_root.display());
            println!("android runtime: {}", paths.android_runtime_root.display());
            println!("android data: {}", paths.android_data_root.display());
            println!("android cache: {}", paths.android_cache_root.display());
            println!("sober data: {}", paths.sober_data_root.display());
            println!("sober cache: {}", paths.sober_cache_root.display());
            println!(
                "vulkan shader cache: {}",
                paths.vulkan_shader_cache_file.display()
            );
            println!("asset overlay: {}", paths.asset_overlay_dir.display());
            println!("texture override: {}", paths.texture_override_dir.display());
            println!("custom font: {}", paths.custom_font_dir().display());
            println!(
                "custom font overlay: {}",
                paths.custom_font_overlay_dir().display()
            );
            println!("default assets: {}", paths.default_asset_path().display());
            let active = paths.resolve_active_payload();
            if !active.is_ok() {
                return Err(active.error);
            }
            if active.active {
                println!("active payload: {}", active.root.display());
                println!(
                    "active version: {} (code {})",
                    active.version_name, active.version_code
                );
                println!("library: {}", active.roblox_library.display());
                println!("assets: {}", active.assets_content.display());
            } else {
                println!("active payload: (none)");
            }
            Ok(())
        }
        Some("activate") => {
            let active = paths.resolve_active_payload();
            if !active.is_ok() {
                return Err(active.error);
            }
            if !active.active {
                return Err("no active payload to activate".to_string());
            }
            runtime::paths::export_runtime_path_environment(&paths)?;
            runtime::paths::prepare_managed_payload_working_directory(&paths, &active)?;
            println!("activated payload at {}", active.root.display());
            println!("library: {}", active.roblox_library.display());
            println!(
                "adjacent assets: {}",
                runtime::paths::resolve_adjacent_roblox_asset_path(
                    &active.roblox_library,
                    &paths.working_directory,
                )
                .display()
            );
            Ok(())
        }
        Some("load") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat runtime load <library.so>")?;
            let elf = crate::elfid::ElfFile::open(std::path::Path::new(path))?;
            let registry = runtime_registry();
            let guest =
                runtime::guest::GuestLibrary::load_with_host_resolver(&elf, registry, true)?;
            let metadata = guest.metadata().ok_or("guest metadata is unavailable")?;
            println!("library: {path}");
            println!("load bias: {:#x}", guest.executable().load_bias());
            println!("segments: {}", guest.executable().segment_count());
            println!("memory: {} bytes", guest.executable().memory_size());
            println!(
                "JNI_OnLoad: {}",
                if guest.resolve_symbol(&elf, "JNI_OnLoad")?.is_some() {
                    "present"
                } else {
                    "missing"
                }
            );
            println!("constructors: {} (skipped)", metadata.initializers.len());
            Ok(())
        }
        Some("initialize") => {
            let path = args
                .get(1)
                .ok_or("usage: tophat runtime initialize <library.so>")?;
            let elf = crate::elfid::ElfFile::open(std::path::Path::new(path))?;
            let directory = std::path::Path::new(path)
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let registry = runtime_registry();
            let mut guest = runtime::guest::GuestLibrary::load_with_dependencies_and_policy(
                &elf,
                directory,
                registry,
                true,
                |name| runtime::linker::HostSymbolResolver.resolve(name),
                runtime::guest::ConstructorPolicy::RunAll,
            )?;
            let asset_path = std::env::var("MOCKTAIL_ASSET_PATH").unwrap_or_else(|_| {
                directory
                    .join("assets/content")
                    .to_string_lossy()
                    .into_owned()
            });
            let app_params = std::env::var("MOCKTAIL_APP_PARAMS_JSON")
                .unwrap_or_else(|_| runtime::DEFAULT_HEADLESS_APP_PARAMS.to_string());
            let report = match guest.start_headless(&elf, &asset_path, &app_params) {
                Ok(report) => report,
                Err(error) => exit_after_guest(Err(error)),
            };
            println!("library: {path}");
            println!("dependencies: {}", report.dependency_count);
            println!(
                "constructors run: {}",
                report.initialization.constructors_run
            );
            println!("JNI version: {:#x}", report.initialization.jni_version);
            println!("set asset path: ok");
            println!("game global init: ok");
            println!("update adapter init: ok");
            println!("init client settings: {}", report.client_settings_result);
            println!("post client settings: ok");
            println!("app bridge app start: ok");
            println!("app bridge init: ok");
            println!("task scheduler foreground: ok");
            println!("app bridge start app: ok");
            println!("app bridge start lua app: ok");
            println!("app bridge send app ready: ok");
            exit_after_guest(Ok(()))
        }
        Some("launch-uri") => {
            let uri = args
                .get(1)
                .ok_or("usage: tophat runtime launch-uri <uri>")?;
            let mut request = runtime::launch::RobloxExperienceLaunchRequest::default();
            let status = runtime::launch_uri::parse_roblox_launch_uri(uri, None, &mut request);
            if !status.is_ok() {
                return Err(format!("{} [{:?}]", status.message(), status.code()));
            }
            println!("placeId: {}", request.place_id);
            println!("canonical: {}", request.canonical_json);
            let join = runtime::launch::make_game_join_request(0, &request);
            println!("join placeId: {}", join.place_id);
            Ok(())
        }
        Some("launch-game") => {
            let command = args
                .get(1)
                .ok_or("usage: tophat runtime launch-game <json>")?;
            let mut request = runtime::launch::RobloxExperienceLaunchRequest::default();
            let status =
                runtime::launch_uri::parse_roblox_webview_launch_game(command, None, &mut request);
            if !status.is_ok() {
                return Err(format!("{} [{:?}]", status.message(), status.code()));
            }
            println!("placeId: {}", request.place_id);
            println!("canonical: {}", request.canonical_json);
            Ok(())
        }
        _ => Err(
            "usage: tophat runtime paths|activate|load|initialize|launch-uri|launch-game"
                .to_string(),
        ),
    }
}

fn real_main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => {
            println!("{}", help_text());
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("tophat {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--ui") => {
            memory::start_idle_releaser();
            ui::run();
            Ok(())
        }
        Some("init") => cmd_init(),
        Some("config") => cmd_config(&args[1..]),
        Some("launch") => cmd_launch(&args[1..]),
        // What the app menu runs, with a link or without.
        Some("open") if args.len() > 1 => cmd_open(&args[1]),
        Some("payload") => cmd_payload(&args[1..]),
        Some("provider") => cmd_provider(&args[1..]),
        Some("approval") => cmd_approval(&args[1..]),
        Some("zip") => cmd_zip(&args[1..]),
        Some("apk") => cmd_apk(&args[1..]),
        Some("elf") => cmd_elf(&args[1..]),
        Some("catalog") => cmd_catalog(&args[1..]),
        Some("runtime") => cmd_runtime(&args[1..]),
        Some("version") => cmd_version(&args[1..]),
        Some("open") | None => {
            memory::start_idle_releaser();
            ui::run();
            Ok(())
        }
        Some(other) => Err(format!("Unrecognized argument: {other}")),
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some(runtime::web_window::ARGUMENT) {
        // The proxy is in the settings.
        paths::init();
        if let Err(error) = runtime::web_window::run() {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }

    // allocator settings must land before anything allocates much
    let mut arguments = std::env::args().skip(1);
    let huge_pages_are_off = memory::tune_allocator(match arguments.next().as_deref() {
        Some("launch") => true,
        Some("open") => arguments.next().is_some(),
        _ => false,
    });

    let paths = paths::init();
    logger::init(paths.logs.clone());
    let commit = env!("TOPHAT_COMMIT").get(..10).unwrap_or("unknown");
    info(&format!("Tophat {}, commit {commit}", env!("TOPHAT_TAG")));
    if huge_pages_are_off {
        info("Memory: transparent huge pages disabled for this process");
    }
    info(&format!(
        "Log file: {}",
        logger::file_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "unavailable".to_string())
    ));

    // a GUI panic would otherwise vanish with the window; record it
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("PANIC: {info}");
        logger::error(&msg);
        eprintln!("{msg}");
    }));

    if let Err(message) = real_main() {
        if message.starts_with("Unrecognized") {
            eprintln!("{message}\n");
            eprintln!("{}", help_text());
            std::process::exit(USAGE_EXIT_CODE);
        }
        logger::error(&format!("Error: {message}"));
        eprintln!("Error: {message}");
        std::process::exit(1);
    }
}

#[cfg(all(test, unix))]
mod launch_stop_tests {
    use super::*;

    #[test]
    fn a_signal_that_arrives_before_the_wait_still_stops_the_launch() {
        let mut stop = LaunchStop::install().unwrap();
        unsafe { libc::raise(libc::SIGTERM) };
        assert_eq!(stop.wait(), Ok(()));
        for signal in [libc::SIGINT, libc::SIGTERM] {
            unsafe { libc::signal(signal, libc::SIG_DFL) };
        }
    }
}
