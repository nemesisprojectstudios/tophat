// SPDX-License-Identifier: Apache-2.0

//! Remembers the commit and tag Tophat is built from, for its update check and
//! its log, and gives Windows' main thread the stack that Linux gives it.

fn git(arguments: &[&str]) -> String {
    let output = std::process::Command::new("git").args(arguments).output();
    let output = output.ok().filter(|output| output.status.success());
    let text = output.and_then(|output| String::from_utf8(output.stdout).ok());
    text.unwrap_or_default().trim().to_string()
}

fn main() {
    let commit = git(&["rev-parse", "HEAD"]);
    println!("cargo::rustc-env=TOPHAT_COMMIT={commit}");
    // The tag, or the last one with the number of commits since.
    let tag = git(&["describe", "--tags", "--always"]);
    println!("cargo::rustc-env=TOPHAT_TAG={tag}");
    println!("cargo::rerun-if-changed=build.rs");
    let target = |name: &str| std::env::var(format!("CARGO_CFG_TARGET_{name}")).unwrap_or_default();
    if target("OS") == "windows" {
        // Roblox's code runs on the main thread, which otherwise gets 1 MB.
        const STACK: u32 = 8 * 1024 * 1024;
        if target("ENV") == "msvc" {
            println!("cargo::rustc-link-arg=/STACK:{STACK}");
        } else {
            println!("cargo::rustc-link-arg=-Wl,--stack,{STACK}");
        }
    }
    // Change with every commit, pull, checkout and tag.
    for path in [".git/logs/HEAD", ".git/refs/tags"] {
        if std::path::Path::new(path).exists() {
            println!("cargo::rerun-if-changed={path}");
        }
    }
}
