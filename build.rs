// SPDX-License-Identifier: Apache-2.0

//! Remembers the commit Tophat is built from, for its update check, and gives
//! Windows' main thread the stack that Linux gives it.

fn main() {
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .unwrap_or_default();
    println!("cargo::rustc-env=TOPHAT_COMMIT={}", commit.trim());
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
    // Changes with every commit, pull and checkout.
    if std::path::Path::new(".git/logs/HEAD").exists() {
        println!("cargo::rerun-if-changed=.git/logs/HEAD");
    }
}
