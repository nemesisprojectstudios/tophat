// SPDX-FileCopyrightText: 2026 Tophat Contributors
//
// SPDX-License-Identifier: Apache-2.0

// release builds are pure GUI/CLI apps: launching from a file manager or a
// protocol handler must not allocate a console window (logs only go to the
// log file)
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tophat: a Rust port of the Mocktail/Nightcap Roblox launcher for Linux.
//!
//! Long-term goal: run Roblox's Android client on Linux without depending on
//! an external launcher. Current state: milestone 1 skeleton — foundations
//! reused from Ruststrap (logging, memory hygiene, state stores, HTTP,
//! launch-URI parsing, config editing). See docs/roadmap.md.

// mimalloc keeps allocation churn from inflating resident memory on Windows;
// on glibc it measured worse, so Linux keeps the system allocator (see
// src/memory.rs and docs/memory.md).
#[cfg(windows)]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Foundations are committed before their callers: milestones wire each
// module in (see docs/roadmap.md). Remove the allows as they get used.
#[allow(dead_code)]
mod gamejoin;
#[allow(dead_code)]
mod http;
#[allow(dead_code)]
mod lock;
#[allow(dead_code)]
mod logger;
#[allow(dead_code)]
mod memory;
#[allow(dead_code)]
mod paths;
#[allow(dead_code)]
mod progress;
#[allow(dead_code)]
mod state;
#[allow(dead_code)]
mod yamlcfg;

use logger::info;

const USAGE_EXIT_CODE: i32 = 2;

fn help_text() -> String {
    format!(
        "\
Tophat v{} - a Rust port of the Mocktail/Nightcap Roblox launcher

Usage:
  tophat --help     Show this help
  tophat --version  Show version

Status: milestone 1 skeleton (foundations only). See docs/roadmap.md.
Configuration and state live under the Tophat config/data directories
(see README.md and AGENTS.md).",
        env!("CARGO_PKG_VERSION")
    )
}

fn main() {
    // allocator settings must land before anything allocates much
    memory::tune_allocator();

    let paths = paths::init();
    logger::init(paths.logs.clone());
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

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => println!("{}", help_text()),
        Some("--version" | "-V") => println!("tophat {}", env!("CARGO_PKG_VERSION")),
        Some(other) => {
            eprintln!("Unrecognized argument: {other}\n");
            eprintln!("{}", help_text());
            std::process::exit(USAGE_EXIT_CODE);
        }
        None => {
            eprintln!("{}", help_text());
            std::process::exit(USAGE_EXIT_CODE);
        }
    }
}
