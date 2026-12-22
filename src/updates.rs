// SPDX-License-Identifier: Apache-2.0

//! Looks for newer versions of Roblox and Tophat when the user asks.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::http::Http;
use crate::install;

const COMMIT: &str = env!("TOPHAT_COMMIT");
/// Where this copy was built. Only there can Git ask for newer code.
const SOURCE: &str = env!("CARGO_MANIFEST_DIR");
const RELEASES: &str = "https://api.github.com/repos/nemesisprojectstudios/tophat/releases/latest";

/// The commit of `main` in what `git ls-remote` prints.
fn listed_commit(output: &str) -> Option<&str> {
    let (commit, name) = output.lines().next()?.split_once('\t')?;
    // SHA-1 and SHA-256 repositories.
    let is_commit =
        matches!(commit.len(), 40 | 64) && commit.chars().all(|c| c.is_ascii_hexdigit());
    (is_commit && name == "refs/heads/main").then_some(commit)
}

/// Whether version `offered`, like `v1.2.0`, comes after `own`.
fn is_newer(offered: &str, own: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        let version = version.trim_start_matches('v');
        let version = version.split('-').next().unwrap_or_default();
        version
            .split('.')
            .map_while(|part| part.parse().ok())
            .collect()
    };
    numbers(offered) > numbers(own)
}

fn newest_code() -> Option<String> {
    if COMMIT.is_empty() || !Path::new(SOURCE).join(".git").exists() {
        return None;
    }
    let mut command = Command::new("git");
    command
        .args(["-C", SOURCE, "ls-remote", "origin", "refs/heads/main"])
        // Nobody could answer a question from Git or SSH here.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=10",
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = command.output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    listed_commit(&text).map(str::to_string)
}

fn tophat() -> String {
    if let Some(commit) = newest_code() {
        return if commit == COMMIT {
            "Tophat is up to date.".to_string()
        } else {
            "A newer Tophat is available. Run git pull and build it again.".to_string()
        };
    }
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
    }
    match Http::shared().get_json_checked::<Release>(RELEASES) {
        Ok(release) if is_newer(&release.tag_name, env!("CARGO_PKG_VERSION")) => {
            format!("Tophat {} is available on GitHub.", release.tag_name)
        }
        Ok(_) => "Tophat is up to date.".to_string(),
        // Private projects answer like missing ones.
        Err((Some(404), _)) => {
            "Tophat has no public releases yet, so it cannot look for its own updates.".to_string()
        }
        Err(_) => "Cannot look for Tophat updates: GitHub does not answer.".to_string(),
    }
}

fn roblox() -> String {
    let newest = install::newest_version();
    match (install::installed_version(), newest) {
        (_, Err(error)) => format!("Cannot look for Roblox updates: {error}."),
        (Some(installed), Ok(newest)) if installed == newest => {
            format!("Roblox {installed} is up to date.")
        }
        (Some(_), Ok(newest)) if cfg!(windows) => {
            format!("Roblox {newest} is available. It installs when you press Play.")
        }
        (_, Ok(newest)) => format!("Roblox {newest} is available."),
    }
}

/// One line for Roblox and one for Tophat.
pub fn check() -> [String; 2] {
    std::thread::scope(|scope| {
        let roblox = scope.spawn(roblox);
        let tophat = tophat();
        let failed = || "Cannot look for Roblox updates.".to_string();
        [roblox.join().unwrap_or_else(|_| failed()), tophat]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_branch_counts() {
        let commit = "4b58c80aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let line = format!("{commit}\trefs/heads/main\n");
        assert_eq!(listed_commit(&line), Some(commit));
        let long = "ab".repeat(32);
        let line_with_long = format!("{long}\trefs/heads/main\n");
        assert_eq!(listed_commit(&line_with_long), Some(long.as_str()));
        assert_eq!(listed_commit(&line.replace("main", "other")), None);
        assert_eq!(listed_commit("error"), None);
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(!is_newer("v0.0.1-beta-experimental", "0.0.1"));
        assert!(!is_newer("nonsense", "0.0.1"));
    }
}
