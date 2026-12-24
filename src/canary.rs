// SPDX-License-Identifier: Apache-2.0

//! Readiness canary: starts a Roblox build once in a throwaway profile and
//! checks that it draws and stops cleanly, before anyone relies on it.
//!
//! Port of Nightcap's src/update/readiness_canary.cc. The profile has no
//! account and its own copy of the payload, so a bad build can harm nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{config, logger, paths, payload, yamlcfg};

/// Set for the process under test.
const MARKER: &str = "TOPHAT_CANARY";
const TIMEOUT: Duration = Duration::from_secs(150);
/// How long Roblox has to keep running after its first picture.
const PROBATION: Duration = Duration::from_secs(5);
/// Roblox asks for these, but runs without them.
const OPTIONAL_LIBRARIES: [&str; 1] = ["libcamera2ndk.so"];

/// Whether this process is the one under test.
pub fn is_under_test() -> bool {
    static UNDER_TEST: OnceLock<bool> = OnceLock::new();
    *UNDER_TEST.get_or_init(|| std::env::var_os(MARKER).is_some())
}

/// Whether the process under test has run for long enough.
pub fn is_finished(frames: u64) -> bool {
    static FIRST_FRAME: OnceLock<Instant> = OnceLock::new();
    is_under_test() && frames > 0 && FIRST_FRAME.get_or_init(Instant::now).elapsed() >= PROBATION
}

fn check_log(log: &str) -> Result<(), String> {
    if let Some(line) = log
        .lines()
        .find(|line| line.contains("[ERROR]") || line.contains("Roblox did not stop in time"))
    {
        return Err(line.to_string());
    }
    let missing = log.lines().find_map(|line| {
        let (_, rest) = line.split_once("Roblox asked for ")?;
        let name = rest.strip_suffix(", which is not available")?;
        (!OPTIONAL_LIBRARIES.contains(&name)).then_some(name)
    });
    if let Some(name) = missing {
        return Err(format!("Roblox could not load {name}"));
    }
    for (marker, problem) in [
        ("Roblox drew its first frame", "Roblox drew no picture"),
        (
            "Window closed; stopping Roblox",
            "Roblox did not finish starting",
        ),
    ] {
        if !log.contains(marker) {
            return Err(problem.to_string());
        }
    }
    Ok(())
}

struct Profile(PathBuf);

impl Drop for Profile {
    fn drop(&mut self) {
        if !payload::remove_payload_tree(&self.0) {
            logger::warn(&format!("Cannot remove {}", self.0.display()));
        }
    }
}

fn create_log(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // An approval refuses logs that others can change.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// The variables that lead Tophat and Roblox to the throwaway profile.
fn profile_variables(root: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut variables = Vec::new();
    if cfg!(windows) {
        for name in ["USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            variables.push((name, root.to_path_buf()));
        }
        return variables;
    }
    // X11 looks for its key in the home folder unless told otherwise.
    if std::env::var_os("XAUTHORITY").is_none() {
        variables.push(("XAUTHORITY", paths::home_dir().join(".Xauthority")));
    }
    for name in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        variables.push((name, root.to_path_buf()));
    }
    variables
}

/// Tests a prepared or staged payload. Returns the run's log, which is kept.
pub fn run(payload_directory: &Path) -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let logs = paths::get().logs.join("canary");
    let profile = Profile(
        paths::get()
            .data_root
            .join(format!("canary-{}-{stamp}", std::process::id())),
    );
    let home = profile.0.join(paths::NAME);
    for folder in [&logs, &home] {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("{}: {error}", folder.display()))?;
    }
    payload::PayloadStore::new(home.join("payload_store")).import_for_canary(payload_directory)?;
    // The user's choice of graphics and proxy counts, but a window has to open.
    let settings = yamlcfg::set(&config::load_text(), "runtime.headless", "false");
    std::fs::write(home.join("config.yaml"), settings)
        .map_err(|error| format!("cannot write the canary's settings: {error}"))?;

    let log_path = logs.join(format!("{stamp}.log"));
    let log = create_log(&log_path).map_err(|error| format!("cannot create its log: {error}"))?;
    let second = log
        .try_clone()
        .map_err(|error| format!("cannot share its log: {error}"))?;
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = Command::new(program);
    command
        .arg("launch")
        .current_dir(&profile.0)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(second);
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("TOPHAT_") || text.starts_with("MOCKTAIL_") {
            command.env_remove(&name);
        }
    }
    command.envs(profile_variables(&profile.0)).env(MARKER, "1");
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start the canary: {error}"))?;

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => break Err("it timed out".to_string()),
            Err(error) => break Err(error.to_string()),
        }
    };
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let result = status.and_then(|status| {
        let text = std::fs::read(&log_path).map_err(|error| error.to_string())?;
        check_log(&String::from_utf8_lossy(&text))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("it ended with {status}"))
        }
    });
    match result {
        Ok(()) => Ok(log_path),
        Err(error) => Err(format!(
            "this Roblox build failed its test launch: {error}; log: {}",
            log_path.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::check_log;

    #[test]
    fn only_a_run_that_drew_and_stopped_passes() {
        let good = "[INFO] Roblox asked for libcamera2ndk.so, which is not available\n\
                    [INFO] Startup: Roblox drew its first frame after 2.18 s\n\
                    [INFO] Window closed; stopping Roblox\n";
        assert_eq!(check_log(good), Ok(()));
        let error = |log: &str| check_log(log).unwrap_err();
        assert_eq!(error(""), "Roblox drew no picture");
        assert_eq!(
            error(&good.replace("Window closed", "")),
            "Roblox did not finish starting"
        );
        assert_eq!(
            error(&good.replace("camera2ndk", "voice")),
            "Roblox could not load libvoice.so"
        );
        for line in ["[ERROR] PANIC: x", "[WARN] Roblox did not stop in time"] {
            assert_eq!(error(&format!("{good}{line}\n")), line);
        }
    }
}
