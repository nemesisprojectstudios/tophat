// SPDX-License-Identifier: Apache-2.0

//! Remembers the commit Tophat is built from, for its update check.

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
    // Changes with every commit, pull and checkout.
    if std::path::Path::new(".git/logs/HEAD").exists() {
        println!("cargo::rerun-if-changed=.git/logs/HEAD");
    }
}
