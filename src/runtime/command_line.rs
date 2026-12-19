// SPDX-License-Identifier: Apache-2.0

//! Runtime command-line parsing ported from Nightcap's command_line.cc.
//!
//! Network share-link resolution is injected. Follow-user resolution remains
//! unavailable until the presence resolver is connected. Host environment
//! overrides use Tophat's TOPHAT_* names; ROBLOX_LIB_PATH is kept for the guest.

use super::launch::{
    parse_roblox_experience_launch_json, RobloxExperienceLaunchRequest,
};
use super::launch_uri::parse_roblox_launch_uri;
use crate::provider::GUEST_ABI;
use crate::status::Status;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandMode {
    Run,
    Help,
    Version,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    Unspecified,
    Headless,
    Windowed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandLineOptions {
    pub mode: CommandMode,
    pub window_mode: WindowMode,
    pub vr_enabled: Option<bool>,
    pub program_name: String,
    pub roblox_library_path: String,
    pub graphics_backend: String,
    pub raw_launch_argument: String,
    pub launch_request_json: String,
    pub launch_argument_index: i32,
    pub allow_unverified_build: bool,
    pub force_run_latest: bool,
    pub play: bool,
    pub profile_trace_path: String,
}

impl Default for CommandLineOptions {
    fn default() -> Self {
        Self {
            mode: CommandMode::Run,
            window_mode: WindowMode::Unspecified,
            vr_enabled: None,
            program_name: "tophat".to_string(),
            roblox_library_path: String::new(),
            graphics_backend: String::new(),
            raw_launch_argument: String::new(),
            launch_request_json: String::new(),
            launch_argument_index: -1,
            allow_unverified_build: false,
            force_run_latest: false,
            play: false,
            profile_trace_path: String::new(),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct CommandLineParseResult {
    pub options: CommandLineOptions,
    pub error: String,
    pub launch_link_rejected: bool,
}

impl CommandLineParseResult {
    pub fn is_ok(&self) -> bool {
        self.error.is_empty()
    }
}

pub trait ShareLinkResolver {
    fn resolve_share_link(&self, code: &str) -> Result<String, Status>;
}

fn overwrite_bytes(value: &mut str) {
    // SAFETY: NUL is valid UTF-8, and the string is not used as text afterward.
    unsafe { value.as_bytes_mut() }.fill(0);
}

fn secure_erase(value: &mut String) {
    overwrite_bytes(value);
    value.clear();
}

fn has_roblox_scheme(argument: &str) -> bool {
    let Some((scheme, _)) = argument.split_once(':') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("roblox") || scheme.eq_ignore_ascii_case("roblox-player")
}

fn link_safe(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 128
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
    None
}

fn server_share_link_code(uri: &str) -> Option<String> {
    const PREFIX: &str = "roblox://navigation/share_links?";
    if uri.len() <= PREFIX.len() {
        return None;
    }
    let prefix = uri.get(..PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let query = uri.get(PREFIX.len()..)?;
    let code = parameter(query, "code").unwrap_or("");
    let kind = parameter(query, "type").unwrap_or("");
    if kind.eq_ignore_ascii_case("server") && link_safe(code) {
        Some(code.to_string())
    } else {
        None
    }
}

fn parse_launch_link(
    argument: &str,
    resolver: Option<&dyn ShareLinkResolver>,
    request: &mut RobloxExperienceLaunchRequest,
) -> Result<(), String> {
    let mut resolved = String::new();
    let link = if let Some(code) = server_share_link_code(argument) {
        let Some(resolver) = resolver else {
            return Err(
                "cannot open Roblox share link: share link resolution is unavailable"
                    .to_string(),
            );
        };
        match resolver.resolve_share_link(&code) {
            Ok(link) => {
                resolved = link;
                resolved.as_str()
            }
            Err(status) => {
                return Err(format!(
                    "cannot open Roblox share link: {}",
                    status.message()
                ));
            }
        }
    } else {
        argument
    };
    let status = parse_roblox_launch_uri(link, None, request);
    secure_erase(&mut resolved);
    if !status.is_ok() {
        return Err(format!(
            "invalid Roblox launch URI: {}",
            status.message()
        ));
    }
    Ok(())
}

fn read_option_value(
    args: &[String],
    index: &mut usize,
    option: &str,
    value: &mut String,
    error: &mut String,
) -> bool {
    if *index + 1 >= args.len()
        || args[*index + 1].is_empty()
        || args[*index + 1].starts_with("--")
    {
        *error = format!("missing value for {option}");
        return false;
    }
    *index += 1;
    *value = args[*index].clone();
    true
}

pub fn parse_command_line(
    args: &[String],
    share_link_resolver: Option<&dyn ShareLinkResolver>,
) -> CommandLineParseResult {
    let mut result = CommandLineParseResult::default();
    if let Some(program) = args.first().filter(|program| !program.is_empty()) {
        result.options.program_name = program.clone();
    }
    let mut index = 1;
    while index < args.len() {
        let argument = args[index].clone();
        match argument.as_str() {
            "--help" | "-h" => {
                result.options.mode = CommandMode::Help;
                return result;
            }
            "--version" => {
                result.options.mode = CommandMode::Version;
                return result;
            }
            "--roblox-lib" => {
                if !read_option_value(
                    args,
                    &mut index,
                    &argument,
                    &mut result.options.roblox_library_path,
                    &mut result.error,
                ) {
                    return result;
                }
            }
            "--settings" => result.options.mode = CommandMode::Settings,
            "--play" => result.options.play = true,
            "--headless" => result.options.window_mode = WindowMode::Headless,
            "--windowed" => result.options.window_mode = WindowMode::Windowed,
            "--graphics" => {
                if !read_option_value(
                    args,
                    &mut index,
                    &argument,
                    &mut result.options.graphics_backend,
                    &mut result.error,
                ) {
                    return result;
                }
            }
            "--vr" | "-vr" | "--no-vr" => {
                result.options.vr_enabled = Some(argument != "--no-vr");
            }
            "--allow-unverified-build" => result.options.allow_unverified_build = true,
            "--force-run-latest" => result.options.force_run_latest = true,
            "--profile" => {
                if !read_option_value(
                    args,
                    &mut index,
                    &argument,
                    &mut result.options.profile_trace_path,
                    &mut result.error,
                ) {
                    return result;
                }
            }
            "--launch-uri" => {
                if !result.options.launch_request_json.is_empty() {
                    result.error = "duplicate option: --launch-uri".to_string();
                    return result;
                }
                if !read_option_value(
                    args,
                    &mut index,
                    &argument,
                    &mut result.options.raw_launch_argument,
                    &mut result.error,
                ) {
                    return result;
                }
                let mut request = RobloxExperienceLaunchRequest::default();
                if let Err(error) = parse_launch_link(
                    &result.options.raw_launch_argument,
                    share_link_resolver,
                    &mut request,
                ) {
                    result.options.raw_launch_argument.clear();
                    result.error = error;
                    result.launch_link_rejected = true;
                    return result;
                }
                result.options.launch_request_json = request.canonical_json;
                result.options.launch_argument_index = index as i32;
            }
            "--launch-request-json" => {
                if !result.options.launch_request_json.is_empty() {
                    result.error = "duplicate controlled launch request".to_string();
                    return result;
                }
                let mut document = String::new();
                if !read_option_value(
                    args,
                    &mut index,
                    &argument,
                    &mut document,
                    &mut result.error,
                ) {
                    return result;
                }
                let mut request = RobloxExperienceLaunchRequest::default();
                let status = parse_roblox_experience_launch_json(&document, &mut request);
                if !status.is_ok() {
                    result.error = "invalid controlled launch request".to_string();
                    return result;
                }
                result.options.raw_launch_argument = document;
                result.options.launch_request_json = request.canonical_json;
                result.options.launch_argument_index = index as i32;
            }
            _ if !argument.is_empty()
                && !argument.starts_with('-')
                && result.options.launch_request_json.is_empty() =>
            {
                if !has_roblox_scheme(&argument) {
                    result.error = "unknown argument".to_string();
                    return result;
                }
                let mut request = RobloxExperienceLaunchRequest::default();
                if let Err(error) =
                    parse_launch_link(&argument, share_link_resolver, &mut request)
                {
                    result.error = error;
                    result.launch_link_rejected = true;
                    return result;
                }
                result.options.raw_launch_argument = argument;
                result.options.launch_request_json = request.canonical_json;
                result.options.launch_argument_index = index as i32;
            }
            _ => {
                result.error = if !argument.is_empty() && !argument.starts_with('-') {
                    "unknown argument".to_string()
                } else {
                    format!("unknown option: {argument}")
                };
                return result;
            }
        }
        index += 1;
    }
    if result.options.mode == CommandMode::Settings && args.len() != 2 {
        result.error = "--settings must be used on its own".to_string();
        return result;
    }
    if result.options.force_run_latest
        && (!result.options.roblox_library_path.is_empty()
            || result.options.window_mode != WindowMode::Unspecified
            || !result.options.graphics_backend.is_empty()
            || result.options.vr_enabled.is_some()
            || result.options.allow_unverified_build
            || !result.options.launch_request_json.is_empty())
    {
        result.error = "--force-run-latest must be used on its own".to_string();
    }
    result
}

pub fn scrub_command_line_launch_arguments(
    options: &mut CommandLineOptions,
    args: &mut [String],
) {
    if options.raw_launch_argument.is_empty() {
        return;
    }
    let index = options.launch_argument_index;
    if index > 0 && (index as usize) < args.len() {
        overwrite_bytes(&mut args[index as usize]);
    }
    secure_erase(&mut options.raw_launch_argument);
    secure_erase(&mut options.launch_request_json);
    options.launch_argument_index = -1;
}

pub fn command_line_environment(
    options: &CommandLineOptions,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut values = Vec::new();
    if let Some(enabled) = options.vr_enabled {
        values.push(("TOPHAT_VR_ENABLED", if enabled { "1" } else { "0" }.to_string()));
    }
    if !options.roblox_library_path.is_empty() {
        values.push((
            "ROBLOX_LIB_PATH",
            options.roblox_library_path.clone(),
        ));
    }
    if !options.graphics_backend.is_empty() {
        values.push((
            "TOPHAT_GRAPHICS_BACKEND",
            options.graphics_backend.clone(),
        ));
    }
    if !options.profile_trace_path.is_empty() {
        let path = std::path::absolute(&options.profile_trace_path)
            .map_err(|_| "could not resolve --profile path".to_string())?;
        values.push((
            "TOPHAT_PROFILE_TRACE",
            path.to_string_lossy().into_owned(),
        ));
    }
    match options.window_mode {
        WindowMode::Headless => values.push(("TOPHAT_HEADLESS", "1".to_string())),
        WindowMode::Windowed => values.push(("TOPHAT_HEADLESS", "0".to_string())),
        WindowMode::Unspecified => {}
    }
    Ok(values)
}

pub fn apply_command_line_environment(options: &CommandLineOptions) -> Result<(), String> {
    for (name, value) in command_line_environment(options)? {
        std::env::set_var(name, value);
    }
    Ok(())
}

pub fn command_line_usage(program_name: &str) -> String {
    let program_name = if program_name.is_empty() {
        "tophat"
    } else {
        program_name
    };
    format!(
        "Usage: {program_name} [options] [roblox-uri]\n\n\
         Normal startup downloads and activates a verified managed {GUEST_ABI} Roblox payload automatically.\n\n\
         Options:\n\
           --roblox-lib <path>      Development override for a specific {GUEST_ABI} libroblox.so\n\
           --headless               Run without creating a window\n\
           --windowed               Force windowed startup (default)\n\
           -vr / --vr / --no-vr     Enable or disable VR\n\
           --graphics <backend>     direct-vulkan | opengl | system | angle-vulkan\n\
           --allow-unverified-build Run a known but unverified Build-ID profile\n\
           --force-run-latest       Download and run the provider latest once without approval\n\
           --launch-uri <uri>       Join from a Roblox website link\n\
           --profile <file>         Write a Chrome trace of Vulkan adapter work\n\
           --settings               Open the launcher on its settings\n\
           --play                   Start the game without the launcher\n\
           --version                Show the version and exit\n\
           --help, -h               Show this help\n\n\
         Auth:\n\
           When no saved Roblox session is found, Roblox's native sign-in flow opens.\n\
           Additional runtime options are available as TOPHAT_* environment variables.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_run_options_and_launch_uri() {
        let parsed = parse_command_line(
            &args(&[
                "tophat",
                "--roblox-lib",
                "/payload/libroblox.so",
                "--headless",
                "--graphics",
                "direct-vulkan",
                "--windowed",
                "--allow-unverified-build",
                "--launch-uri",
                "roblox://experiences/start?placeId=17580461965",
            ]),
            None,
        );
        assert!(parsed.is_ok(), "{}", parsed.error);
        assert_eq!(parsed.options.mode, CommandMode::Run);
        assert_eq!(parsed.options.window_mode, WindowMode::Windowed);
        assert_eq!(parsed.options.roblox_library_path, "/payload/libroblox.so");
        assert_eq!(parsed.options.graphics_backend, "direct-vulkan");
        assert!(parsed.options.allow_unverified_build);
        assert_eq!(parsed.options.launch_argument_index, 9);
        assert!(!parsed.options.launch_request_json.is_empty());
    }

    #[test]
    fn vr_and_auxiliary_modes_are_typed() {
        let parsed = parse_command_line(&args(&["tophat", "-vr", "--no-vr"]), None);
        assert!(parsed.is_ok());
        assert_eq!(parsed.options.vr_enabled, Some(false));
        assert_eq!(
            parse_command_line(&args(&["tophat", "--help"]), None)
                .options
                .mode,
            CommandMode::Help
        );
        assert_eq!(
            parse_command_line(&args(&["tophat", "--version"]), None)
                .options
                .mode,
            CommandMode::Version
        );
        assert_eq!(
            parse_command_line(&args(&["tophat", "--settings"]), None)
                .options
                .mode,
            CommandMode::Settings
        );
    }

    #[test]
    fn rejects_missing_duplicate_and_unknown_arguments() {
        for option in ["--roblox-lib", "--graphics", "--launch-uri", "--profile"] {
            let parsed = parse_command_line(&args(&["tophat", option]), None);
            assert_eq!(parsed.error, format!("missing value for {option}"));
        }
        let parsed = parse_command_line(
            &args(&[
                "tophat",
                "--launch-uri",
                "roblox://experiences/start?placeId=1",
                "--launch-uri",
                "roblox://experiences/start?placeId=2",
            ]),
            None,
        );
        assert!(parsed.error.contains("duplicate option: --launch-uri"));
        assert_eq!(
            parse_command_line(&args(&["tophat", "--unknown"]), None).error,
            "unknown option: --unknown"
        );
        assert_eq!(
            parse_command_line(&args(&["tophat", "/tmp/payload"]), None).error,
            "unknown argument"
        );
    }

    #[test]
    fn settings_and_force_latest_must_be_alone() {
        let settings = parse_command_line(&args(&["tophat", "--settings", "--play"]), None);
        assert_eq!(settings.error, "--settings must be used on its own");
        let latest = parse_command_line(&args(&["tophat", "--force-run-latest", "--vr"]), None);
        assert_eq!(latest.error, "--force-run-latest must be used on its own");
    }

    #[test]
    fn share_links_use_injected_resolver() {
        struct Resolver;
        impl ShareLinkResolver for Resolver {
            fn resolve_share_link(&self, code: &str) -> Result<String, Status> {
                assert_eq!(code, "abc-123");
                Ok("roblox://experiences/start?placeId=42&linkCode=abc-123".to_string())
            }
        }
        let parsed = parse_command_line(
            &args(&[
                "tophat",
                "roblox://navigation/share_links?type=server&code=abc-123",
            ]),
            Some(&Resolver),
        );
        assert!(parsed.is_ok(), "{}", parsed.error);
        assert!(parsed.options.launch_request_json.contains("\"placeId\":42"));

        let unavailable = parse_command_line(
            &args(&["tophat", "roblox://navigation/share_links?type=server&code=abc-123"]),
            None,
        );
        assert!(unavailable.launch_link_rejected);
        assert!(unavailable.error.contains("resolution is unavailable"));
    }

    #[test]
    fn invalid_controlled_json_is_not_echoed() {
        let parsed = parse_command_line(
            &args(&["tophat", "--launch-request-json", "SECRET-INTERNAL"]),
            None,
        );
        assert_eq!(parsed.error, "invalid controlled launch request");
        assert!(!parsed.error.contains("SECRET-INTERNAL"));
    }

    #[test]
    fn scrubs_owned_and_process_arguments() {
        let mut arguments = args(&[
            "tophat",
            "--launch-request-json",
            "{\"placeId\":42,\"accessCode\":\"private-access-code\"}",
        ]);
        let mut parsed = parse_command_line(&arguments, None);
        assert!(parsed.is_ok(), "{}", parsed.error);
        scrub_command_line_launch_arguments(&mut parsed.options, &mut arguments);
        assert!(parsed.options.raw_launch_argument.is_empty());
        assert!(parsed.options.launch_request_json.is_empty());
        assert_eq!(parsed.options.launch_argument_index, -1);
        assert!(arguments[2].bytes().all(|byte| byte == 0));
    }

    #[test]
    fn environment_values_are_absolute_and_tophat_named() {
        let mut options = CommandLineOptions::default();
        options.vr_enabled = Some(false);
        options.window_mode = WindowMode::Headless;
        options.profile_trace_path = "session.json".to_string();
        let values = command_line_environment(&options).unwrap();
        assert!(values.contains(&("TOPHAT_VR_ENABLED", "0".to_string())));
        assert!(values.contains(&("TOPHAT_HEADLESS", "1".to_string())));
        let trace = values
            .iter()
            .find(|(name, _)| *name == "TOPHAT_PROFILE_TRACE")
            .unwrap();
        assert!(PathBuf::from(&trace.1).is_absolute());
    }

    #[test]
    fn usage_lists_supported_options_only() {
        let usage = command_line_usage("tophat-test");
        assert!(usage.contains("tophat-test"));
        for option in [
            "--roblox-lib",
            "--headless",
            "--windowed",
            "--graphics",
            "--allow-unverified-build",
            "--force-run-latest",
            "--launch-uri",
            "--profile",
            "--settings",
            "--play",
            "--help",
        ] {
            assert!(usage.contains(option), "missing {option}");
        }
        assert!(!usage.contains("--login"));
        assert!(!usage.contains("--import-cookie"));
        assert!(!usage.contains("--launch-request-json"));
    }
}
