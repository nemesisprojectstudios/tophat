// SPDX-FileCopyrightText: 2026 Ruststrap Contributors
//
// SPDX-License-Identifier: MPL-2.0

//! A minimal line-based YAML scalar editor (extracted from Ruststrap's
//! mocktail.rs config.yaml editing).
//!
//! The launcher config file is written once by the program and its own
//! updates must never replace the user's edits (comments and layout
//! included). This editor changes only the targeted `key: value` lines;
//! everything else round-trips byte for byte. No YAML library is needed
//! because the config is a flat set of two-space-indented scalar keys.

fn lines_of(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect()
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// True when the line is a key line at exactly `indent` for `key`:
/// `key:` followed by a value, a comment, or nothing.
fn is_key_line(line: &str, indent: usize, key: &str) -> bool {
    if indent_of(line) != indent {
        return false;
    }
    let trimmed = line.trim_start_matches(' ');
    let Some(rest) = trimmed.strip_prefix(key) else {
        return false;
    };
    rest.starts_with(':')
}

/// End index (exclusive) of the block whose keys sit one level deeper than
/// `parent_indent`: the first key line at or above that indent, or EOF.
/// Comment and blank lines never end a block.
fn block_end(lines: &[String], from: usize, parent_indent: isize) -> usize {
    for (index, line) in lines.iter().enumerate().skip(from) {
        let trimmed = line.trim_start_matches(' ');
        if trimmed.is_empty() || trimmed.starts_with('#') || !trimmed.contains(':') {
            continue;
        }
        if (indent_of(line) as isize) <= parent_indent {
            return index;
        }
    }
    lines.len()
}

fn find_key(lines: &[String], from: usize, to: usize, indent: usize, key: &str) -> Option<usize> {
    (from..to).find(|&index| is_key_line(&lines[index], indent, key))
}

/// Walks a dot-separated path down the indentation levels, returning one
/// `(key line index, key indent)` step per part found. Stops at the first
/// missing part.
fn walk(lines: &[String], parts: &[&str]) -> Vec<(usize, usize)> {
    let mut steps = Vec::new();
    let mut from = 0;
    let mut parent_indent: isize = -1;
    let mut indent = 0usize;
    for part in parts {
        let to = block_end(lines, from, parent_indent);
        match find_key(lines, from, to, indent, part) {
            Some(index) => {
                steps.push((index, indent));
                from = index + 1;
                parent_indent = indent as isize;
                indent += 2;
            }
            None => break,
        }
    }
    steps
}

/// Reads a scalar value at a dot-separated path (`"graphics.vsync"`), or None
/// when the path is absent. Surrounding quotes and trailing comments are
/// stripped.
pub fn get(text: &str, path: &str) -> Option<String> {
    let lines = lines_of(text);
    let parts: Vec<&str> = path.split('.').collect();
    let steps = walk(&lines, &parts);
    if steps.len() != parts.len() {
        return None;
    }
    let (index, _) = steps[steps.len() - 1];
    let part = parts[parts.len() - 1];
    let trimmed = lines[index].trim_start_matches(' ');
    let value = trimmed[part.len() + 1..].trim();
    let value = value.split(" #").next().unwrap_or(value).trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(value);
    Some(value.to_string())
}

/// Sets a scalar value at a dot-separated path, creating missing sections and
/// keys. Existing comments, key order, and unknown keys are preserved.
pub fn set(text: &str, path: &str, value: &str) -> String {
    let mut lines = lines_of(text);
    let parts: Vec<&str> = path.split('.').collect();
    let steps = walk(&lines, &parts);

    if steps.len() == parts.len() {
        // full path exists: replace the value on the last key line
        let (index, _) = steps[steps.len() - 1];
        let part = parts[parts.len() - 1];
        let trimmed = lines[index].trim_start_matches(' ');
        let prefix_len = lines[index].len() - trimmed.len();
        let prefix = &lines[index][..prefix_len];
        let after_colon = &trimmed[part.len() + 1..];
        let comment = after_colon
            .find(" #")
            .map(|at| after_colon[at + 1..].to_string());
        lines[index] = match comment {
            Some(comment) => format!("{prefix}{part}: {value} {comment}"),
            None => format!("{prefix}{part}: {value}"),
        };
        return lines.join("\n");
    }

    // insert the missing tail at the end of the deepest existing block
    let (insert_at, base_indent) = match steps.last() {
        Some(&(index, indent)) => (block_end(&lines, index + 1, indent as isize), indent + 2),
        None => (block_end(&lines, 0, -1), 0),
    };
    let mut insertion: Vec<String> = Vec::new();
    for (offset, part) in parts[steps.len()..].iter().enumerate() {
        let pad = " ".repeat(base_indent + offset * 2);
        if offset + steps.len() + 1 == parts.len() {
            insertion.push(format!("{pad}{part}: {value}"));
        } else {
            insertion.push(format!("{pad}{part}:"));
        }
    }
    for (offset, line) in insertion.into_iter().enumerate() {
        lines.insert(insert_at + offset, line);
    }
    lines.join("\n")
}

/// Removes a scalar key from the config, leaving everything else untouched.
pub fn remove(text: &str, path: &str) -> String {
    let mut lines = lines_of(text);
    let parts: Vec<&str> = path.split('.').collect();
    let steps = walk(&lines, &parts);
    if steps.len() == parts.len() {
        let (index, _) = steps[steps.len() - 1];
        lines.remove(index);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = "\
# Launcher configuration.
version: 1
device: pc-windows-11

graphics:
  # String (default: direct-vulkan): graphics backend.
  backend: direct-vulkan
  # Optional string or integer: frame-rate override.
  # frame_rate_limit: -1
  vsync: auto

integrations:
  discord_rpc:
    # Boolean (default: false): publish activity to Discord.
    enabled: false
    show_place_name: true

window:
  width: 1280
  high_dpi: false
";

    #[test]
    fn get_reads_nested_scalars() {
        assert_eq!(get(EXAMPLE, "version"), Some("1".to_string()));
        assert_eq!(
            get(EXAMPLE, "graphics.backend"),
            Some("direct-vulkan".to_string())
        );
        assert_eq!(get(EXAMPLE, "graphics.vsync"), Some("auto".to_string()));
        assert_eq!(
            get(EXAMPLE, "integrations.discord_rpc.enabled"),
            Some("false".to_string())
        );
        assert_eq!(get(EXAMPLE, "graphics.frame_rate_limit"), None);
        assert_eq!(get(EXAMPLE, "window.high_dpi"), Some("false".to_string()));
        assert_eq!(get(EXAMPLE, "nope"), None);
    }

    #[test]
    fn set_replaces_value_and_keeps_comments() {
        let out = set(EXAMPLE, "graphics.backend", "opengl");
        assert!(out.contains("  backend: opengl\n"));
        assert!(out.contains("# String (default: direct-vulkan): graphics backend."));
        assert_eq!(get(&out, "graphics.backend"), Some("opengl".to_string()));
        assert_eq!(get(&out, "window.width"), Some("1280".to_string()));
    }

    #[test]
    fn set_creates_missing_key_at_end_of_section() {
        let out = set(EXAMPLE, "graphics.frame_rate_limit", "display");
        assert_eq!(
            get(&out, "graphics.frame_rate_limit"),
            Some("display".to_string())
        );
        let graphics_at = out.find("graphics:").unwrap();
        let flag_at = out.find("  frame_rate_limit: display").unwrap();
        let window_at = out.find("window:").unwrap();
        assert!(graphics_at < flag_at && flag_at < window_at);
        assert!(out.contains("# frame_rate_limit: -1"));
    }

    #[test]
    fn set_creates_missing_nested_path() {
        let out = set(EXAMPLE, "overlay.fps", "true");
        assert_eq!(get(&out, "overlay.fps"), Some("true".to_string()));
        assert!(out.contains("overlay:\n  fps: true"));
    }

    #[test]
    fn set_creates_missing_top_level_section() {
        let out = set(EXAMPLE, "assets.overlay", "true");
        assert_eq!(get(&out, "assets.overlay"), Some("true".to_string()));
        assert!(out.trim_end().ends_with("assets:\n  overlay: true"));
    }

    #[test]
    fn set_deep_path_under_existing_section() {
        let out = set(EXAMPLE, "integrations.discord_rpc.enabled", "true");
        assert_eq!(
            get(&out, "integrations.discord_rpc.enabled"),
            Some("true".to_string())
        );
        assert!(out.contains("    enabled: true"));
        assert!(out.contains("    show_place_name: true"));
    }

    #[test]
    fn remove_drops_only_the_key() {
        let out = remove(EXAMPLE, "graphics.vsync");
        assert_eq!(get(&out, "graphics.vsync"), None);
        assert_eq!(
            get(&out, "graphics.backend"),
            Some("direct-vulkan".to_string())
        );
        let out = remove(&out, "graphics.vsync");
        assert!(!out.contains("vsync"));
    }

    #[test]
    fn deep_paths_roundtrip() {
        let mut out = EXAMPLE.to_string();
        for (path, value) in [
            ("graphics.frame_rate_limit", "display"),
            ("graphics.vsync", "off"),
            ("performance.memory_limit_mb", "6144"),
            ("overlay.fps", "true"),
            ("input.system_cursor", "true"),
            ("window.close_on_leave", "true"),
        ] {
            out = set(&out, path, value);
            assert_eq!(get(&out, path), Some(value.to_string()), "{path}");
        }
        out = remove(&out, "graphics.frame_rate_limit");
        assert_eq!(get(&out, "graphics.frame_rate_limit"), None);
        assert_eq!(get(&out, "graphics.vsync"), Some("off".to_string()));
    }
}
