// SPDX-License-Identifier: Apache-2.0

//! Roblox launch URI parsing (port of Nightcap's runtime/roblox_launch_uri.cc).
//!
//! Converts roblox:// and roblox-player:// links and WebView launchGame
//! commands into the experience launch request contract. The PlaceLauncher
//! URL is parsed by hand rather than with a URL library: Nightcap uses
//! libcurl with PATH_AS_IS, and a normalizing parser would accept dot-segment
//! paths that Nightcap rejects.
//!
//! Nightcap's RequestFollowUser patch resolves user_id to a place over the
//! network; that resolution is injected through FollowUserResolver. Without
//! a resolver, follow-user links fail with an unavailable status.

use std::collections::BTreeSet;

use serde_json::Value;

use super::launch::{
    parse_roblox_experience_launch_json, FollowUserResolver, ResolvedFollowUserPlace,
    RobloxExperienceLaunchRequest,
};
use crate::status::{Status, StatusCode};

pub const MAX_LAUNCH_URI_BYTES: usize = 64 * 1024;
const MAX_PARAMETER_COUNT: usize = 64;
const MAX_PARAMETER_KEY_BYTES: usize = 128;
const MAX_PARAMETER_VALUE_BYTES: usize = 16 * 1024;
const MODERN_EXPERIENCE_PREFIX: &str = "//experiences/start?";
const MODERN_DIRECT_PREFIX: &str = "//placeid=";
const PLACE_LAUNCHER_PATH: &str = "/game/placelauncher.ashx";

fn invalid(message: impl Into<String>) -> Status {
    Status::invalid(message)
}

#[derive(Default)]
struct LaunchFields {
    place_id: i64,
    user_id: i64,
    conversation_id: i64,
    referred_by_player_id: i64,
    request_type: String,
    game_instance_id: String,
    reserved_server_access_code: String,
    call_id: String,
    referral_page: String,
    access_code: String,
    link_code: String,
    launch_data: String,
    event_id: String,
    game_join_context: String,
    join_attempt_id: String,
    join_attempt_origin: String,
    iso_context: String,
    seen_fields: BTreeSet<String>,
}

fn ascii_lower(value: &str) -> String {
    value.to_ascii_lowercase()
}

fn contains_control_bytes(value: &str) -> bool {
    value.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn hex_digit_value(character: u8) -> i32 {
    match character {
        b'0'..=b'9' => (character - b'0') as i32,
        b'a'..=b'f' => (character - b'a' + 10) as i32,
        b'A'..=b'F' => (character - b'A' + 10) as i32,
        _ => -1,
    }
}

/// Nightcap's PercentDecode: bounded, control-byte-free UTF-8 output.
fn percent_decode(encoded: &str, plus_as_space: bool) -> Result<String, Status> {
    if encoded.len() > MAX_PARAMETER_VALUE_BYTES {
        return Err(invalid("Roblox launch parameter size is invalid"));
    }
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let mut value = bytes[index];
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(invalid(
                    "Roblox launch URI contains invalid percent encoding",
                ));
            }
            let high = hex_digit_value(bytes[index + 1]);
            let low = hex_digit_value(bytes[index + 2]);
            if high < 0 || low < 0 {
                return Err(invalid(
                    "Roblox launch URI contains invalid percent encoding",
                ));
            }
            value = ((high << 4) | low) as u8;
            index += 2;
        } else if bytes[index] == b'+' && plus_as_space {
            value = b' ';
        }
        if value < 0x20 || value == 0x7f {
            return Err(invalid("Roblox launch URI contains a control byte"));
        }
        decoded.push(value);
        index += 1;
    }
    if decoded.len() > MAX_PARAMETER_VALUE_BYTES {
        return Err(invalid("Roblox launch parameter is not bounded UTF-8"));
    }
    String::from_utf8(decoded).map_err(|_| invalid("Roblox launch parameter is not bounded UTF-8"))
}

fn read_decimal_integer(value: &str, field_name: &str, allow_zero: bool) -> Result<i64, Status> {
    if value.is_empty() || value.starts_with(['+', '-']) {
        return Err(invalid(format!(
            "Roblox launch integer is invalid: {field_name}"
        )));
    }
    let parsed = value
        .parse::<i64>()
        .map_err(|_| invalid(format!("Roblox launch integer is invalid: {field_name}")))?;
    if parsed < 0 || (!allow_zero && parsed == 0) {
        return Err(invalid(format!(
            "Roblox launch integer is invalid: {field_name}"
        )));
    }
    Ok(parsed)
}

fn remember_field(canonical_name: &str, fields: &mut LaunchFields) -> Result<(), Status> {
    if !fields.seen_fields.insert(canonical_name.to_string()) {
        return Err(invalid("Roblox launch URI repeats a singleton field"));
    }
    Ok(())
}

fn assign_field(
    raw_key: &str,
    mut value: String,
    decode_modern_launch_data: bool,
    fields: &mut LaunchFields,
) -> Result<(), Status> {
    if raw_key.is_empty() || raw_key.len() > MAX_PARAMETER_KEY_BYTES {
        return Err(invalid("Roblox launch parameter key is invalid"));
    }
    let key = ascii_lower(raw_key);
    let canonical_key = match key.as_str() {
        "request" => "request",
        "placeid" => "placeId",
        "userid" => "userId",
        "conversationid" => "conversationId",
        "referredbyplayerid" => "referredByPlayerId",
        "gameid" | "gameinstanceid" | "instanceid" => "gameInstanceId",
        "reservedserveraccesscode" => "reservedServerAccessCode",
        "callid" => "callId",
        "referralpage" => "referralPage",
        "accesscode" => "accessCode",
        "linkcode" | "privateserverlinkcode" => "linkCode",
        "launchdata" => "launchData",
        "eventid" => "eventId",
        "gamejoincontext" => "gameJoinContext",
        "joinattemptid" => "joinAttemptId",
        "joinattemptorigin" => "joinAttemptOrigin",
        "isocontext" => "isoContext",
        _ => return Ok(()),
    };
    remember_field(canonical_key, fields)?;
    if canonical_key == "launchData" && decode_modern_launch_data && value.contains('%') {
        value = percent_decode(&value, false)?;
    }
    match canonical_key {
        "request" => fields.request_type = value,
        "placeId" => fields.place_id = read_decimal_integer(&value, "placeId", false)?,
        "userId" => fields.user_id = read_decimal_integer(&value, "userId", true)?,
        "conversationId" => {
            fields.conversation_id = read_decimal_integer(&value, "conversationId", true)?
        }
        "referredByPlayerId" => {
            fields.referred_by_player_id = read_decimal_integer(&value, "referredByPlayerId", true)?
        }
        "gameInstanceId" => fields.game_instance_id = value,
        "reservedServerAccessCode" => fields.reserved_server_access_code = value,
        "callId" => fields.call_id = value,
        "referralPage" => fields.referral_page = value,
        "accessCode" => fields.access_code = value,
        "linkCode" => fields.link_code = value,
        "launchData" => fields.launch_data = value,
        "eventId" => fields.event_id = value,
        "gameJoinContext" => fields.game_join_context = value,
        "joinAttemptId" => fields.join_attempt_id = value,
        "joinAttemptOrigin" => fields.join_attempt_origin = value,
        "isoContext" => fields.iso_context = value,
        _ => unreachable!(),
    }
    Ok(())
}

fn parse_query(
    query: &str,
    decode_modern_launch_data: bool,
    fields: &mut LaunchFields,
) -> Result<(), Status> {
    if query.is_empty() {
        return Err(invalid("Roblox launch URI query is missing"));
    }
    let mut count = 0;
    let mut begin = 0;
    while begin <= query.len() {
        count += 1;
        if count > MAX_PARAMETER_COUNT {
            return Err(invalid("Roblox launch URI has too many parameters"));
        }
        let end = query[begin..].find('&').map(|position| begin + position);
        let pair = &query[begin..end.unwrap_or(query.len())];
        if pair.is_empty() {
            return Err(invalid("Roblox launch URI contains an empty parameter"));
        }
        let Some(equals) = pair.find('=') else {
            return Err(invalid("Roblox launch URI parameter has no value"));
        };
        if equals == 0 {
            return Err(invalid("Roblox launch URI parameter has no value"));
        }
        let key = percent_decode(&pair[..equals], true)?;
        let value = percent_decode(&pair[equals + 1..], true)?;
        assign_field(&key, value, decode_modern_launch_data, fields)?;
        match end {
            Some(end) => begin = end + 1,
            None => break,
        }
    }
    Ok(())
}

fn is_ascii_lower_alpha(character: u8) -> bool {
    character.is_ascii_lowercase()
}

fn is_valid_locale_segment(locale: &str) -> bool {
    match locale.find('-') {
        None => (2..=3).contains(&locale.len()) && locale.bytes().all(is_ascii_lower_alpha),
        Some(dash) => {
            let primary = &locale[..dash];
            let subtag = &locale[dash + 1..];
            (2..=3).contains(&primary.len())
                && (2..=4).contains(&subtag.len())
                && primary.bytes().all(is_ascii_lower_alpha)
                && subtag.bytes().all(is_ascii_lower_alpha)
        }
    }
}

fn is_allowed_place_launcher_path(path: &str) -> bool {
    let normalized = ascii_lower(path);
    if normalized == PLACE_LAUNCHER_PATH {
        return true;
    }
    if normalized.len() <= PLACE_LAUNCHER_PATH.len() + 1 || !normalized.starts_with('/') {
        return false;
    }
    if !normalized.ends_with(PLACE_LAUNCHER_PATH) {
        return false;
    }
    let locale = &normalized[1..normalized.len() - PLACE_LAUNCHER_PATH.len()];
    is_valid_locale_segment(locale)
}

/// Parses the PlaceLauncher URL with libcurl PATH_AS_IS semantics for the
/// narrow accepted subset: HTTPS, one of three hosts, optional :443 port, no
/// userinfo or fragment, and an allowed path. The path is kept as-is (no dot
/// segment normalization).
fn parse_place_launcher_url(launcher_url: &str, fields: &mut LaunchFields) -> Result<(), Status> {
    if launcher_url.is_empty()
        || launcher_url.len() > MAX_LAUNCH_URI_BYTES
        || contains_control_bytes(launcher_url)
    {
        return Err(invalid("Roblox PlaceLauncher URL is invalid"));
    }
    let cannot_parse = || invalid("Roblox PlaceLauncher URL cannot be parsed");
    let Some(scheme_end) = launcher_url.find("://") else {
        return Err(cannot_parse());
    };
    let scheme = &launcher_url[..scheme_end];
    let remainder = &launcher_url[scheme_end + 3..];
    let authority_end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    let after_authority = &remainder[authority_end..];

    let no_origin = || invalid("Roblox PlaceLauncher URL origin or path is not allowed");
    if ascii_lower(scheme) != "https" || authority.is_empty() || authority.contains('@') {
        return Err(no_origin());
    }
    let (host, port) = match authority.rfind(':') {
        Some(colon) => (&authority[..colon], Some(&authority[colon + 1..])),
        None => (authority, None),
    };
    if let Some(port) = port {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(cannot_parse());
        }
        if port != "443" {
            return Err(invalid("Roblox PlaceLauncher URL port is not allowed"));
        }
    }
    let normalized_host = ascii_lower(host);
    if normalized_host != "www.roblox.com"
        && normalized_host != "roblox.com"
        && normalized_host != "assetgame.roblox.com"
    {
        return Err(no_origin());
    }
    if after_authority.contains('#') {
        return Err(no_origin());
    }
    let (path, query) = if let Some(query_start) = after_authority.find('?') {
        (
            &after_authority[..query_start],
            &after_authority[query_start + 1..],
        )
    } else {
        (after_authority, "")
    };
    if path.is_empty() {
        return Err(invalid("Roblox PlaceLauncher URL has no path"));
    }
    if !is_allowed_place_launcher_path(path) {
        return Err(no_origin());
    }
    if query.is_empty() {
        return Err(invalid("Roblox PlaceLauncher URL has no query"));
    }
    parse_query(query, false, fields)
}

fn parse_classic(payload: &str, fields: &mut LaunchFields) -> Result<(), Status> {
    if payload.is_empty() {
        return Err(invalid("Roblox player launch payload is missing"));
    }
    let mut begin = 0;
    let mut count = 0;
    let mut version_seen = false;
    let mut launch_mode_seen = false;
    let mut launcher_url_seen = false;
    let mut launcher_url = String::new();
    while begin <= payload.len() {
        count += 1;
        if count > MAX_PARAMETER_COUNT {
            return Err(invalid("Roblox player launch payload has too many fields"));
        }
        let end = payload[begin..].find('+').map(|position| begin + position);
        let field = &payload[begin..end.unwrap_or(payload.len())];
        if field.len() > MAX_PARAMETER_KEY_BYTES + 1 + MAX_PARAMETER_VALUE_BYTES {
            return Err(invalid("Roblox player launch field is too large"));
        }
        if !version_seen {
            if field != "1" {
                return Err(invalid("Roblox player launch version is unsupported"));
            }
            version_seen = true;
        } else {
            let Some(colon) = field.find(':') else {
                return Err(invalid("Roblox player launch field is malformed"));
            };
            if colon == 0 {
                return Err(invalid("Roblox player launch field is malformed"));
            }
            let key = ascii_lower(&field[..colon]);
            let encoded_value = &field[colon + 1..];
            if key == "launchmode" {
                if launch_mode_seen {
                    return Err(invalid("Roblox player launch repeats launchmode"));
                }
                launch_mode_seen = true;
                let launch_mode = percent_decode(encoded_value, false)?;
                if ascii_lower(&launch_mode) != "play" {
                    return Err(invalid("Roblox player launch mode is unsupported"));
                }
            } else if key == "placelauncherurl" {
                if launcher_url_seen {
                    return Err(invalid("Roblox player launch repeats PlaceLauncher URL"));
                }
                launcher_url_seen = true;
                launcher_url = percent_decode(encoded_value, false)?;
            }
            // gameinfo is an authentication ticket; unknown outer metadata is
            // never decoded or retained.
        }
        match end {
            Some(end) => begin = end + 1,
            None => break,
        }
    }
    if !version_seen || !launch_mode_seen || !launcher_url_seen {
        return Err(invalid("Roblox player launch contract is incomplete"));
    }
    parse_place_launcher_url(&launcher_url, fields)?;
    if fields.request_type.is_empty() {
        return Err(invalid("Roblox PlaceLauncher request type is missing"));
    }
    Ok(())
}

fn validate_selector(fields: &LaunchFields) -> Result<(), Status> {
    let private_join = !fields.access_code.is_empty() || !fields.link_code.is_empty();
    let selectors = [
        fields.user_id > 0,
        fields.conversation_id > 0,
        private_join,
        !fields.game_instance_id.is_empty(),
        !fields.reserved_server_access_code.is_empty(),
    ];
    let selector_count = selectors.iter().filter(|selected| **selected).count();
    if selector_count > 1 {
        return Err(invalid(
            "Roblox launch URI contains conflicting join selectors",
        ));
    }
    if fields.request_type.is_empty() {
        return Ok(());
    }
    let request = ascii_lower(&fields.request_type);
    match request.as_str() {
        "requestgame" => {
            if selector_count == 0 {
                Ok(())
            } else {
                Err(invalid("RequestGame contains a non-public join selector"))
            }
        }
        "requestgamejob" => {
            if selector_count == 0 || !fields.game_instance_id.is_empty() {
                Ok(())
            } else {
                Err(invalid(
                    "RequestGameJob contains a non-public join selector",
                ))
            }
        }
        "requestprivategame" => {
            if private_join || !fields.reserved_server_access_code.is_empty() {
                Ok(())
            } else {
                Err(invalid("RequestPrivateGame requires an access code"))
            }
        }
        "requestplaytogethergame" => {
            if fields.conversation_id > 0 {
                Ok(())
            } else {
                Err(invalid("RequestPlayTogetherGame requires a conversation"))
            }
        }
        // Nightcap's RequestFollowUser patch: MakeRequest has already
        // resolved user_id to place_id and cleared user_id.
        "requestfollowuser" => {
            if fields.place_id > 0 {
                Ok(())
            } else {
                Err(invalid("RequestFollowUser could not resolve a place"))
            }
        }
        _ => Err(invalid("Roblox PlaceLauncher request type is unsupported")),
    }
}

fn make_request(
    fields_in: &LaunchFields,
    resolver: Option<&dyn FollowUserResolver>,
    request: &mut RobloxExperienceLaunchRequest,
) -> Result<(), Status> {
    let mut fields = LaunchFields {
        place_id: fields_in.place_id,
        user_id: fields_in.user_id,
        conversation_id: fields_in.conversation_id,
        referred_by_player_id: fields_in.referred_by_player_id,
        request_type: fields_in.request_type.clone(),
        game_instance_id: fields_in.game_instance_id.clone(),
        reserved_server_access_code: fields_in.reserved_server_access_code.clone(),
        call_id: fields_in.call_id.clone(),
        referral_page: fields_in.referral_page.clone(),
        access_code: fields_in.access_code.clone(),
        link_code: fields_in.link_code.clone(),
        launch_data: fields_in.launch_data.clone(),
        event_id: fields_in.event_id.clone(),
        game_join_context: fields_in.game_join_context.clone(),
        join_attempt_id: fields_in.join_attempt_id.clone(),
        join_attempt_origin: fields_in.join_attempt_origin.clone(),
        iso_context: fields_in.iso_context.clone(),
        seen_fields: fields_in.seen_fields.clone(),
    };
    let is_follow_user = ascii_lower(&fields.request_type) == "requestfollowuser";
    if fields.place_id <= 0 && !is_follow_user {
        return Err(invalid("Roblox launch URI requires a positive placeId"));
    }
    if fields.place_id <= 0 && is_follow_user {
        let Some(resolver) = resolver else {
            return Err(Status::error(
                StatusCode::Unavailable,
                "RequestFollowUser resolution is not available",
            ));
        };
        let resolved: ResolvedFollowUserPlace =
            resolver.resolve_follow_user_place(fields.user_id)?;
        fields.place_id = resolved.place_id;
        if !resolved.game_instance_id.is_empty() {
            fields.game_instance_id = resolved.game_instance_id;
        }
        // user_id was only needed for resolution; clear it so validation does
        // not see two conflicting selectors.
        fields.user_id = 0;
    }
    validate_selector(&fields)?;
    let mut document = serde_json::Map::new();
    document.insert("placeId".to_string(), Value::from(fields.place_id));
    let mut add_integer = |name: &str, value: i64| {
        if value > 0 {
            document.insert(name.to_string(), Value::from(value));
        }
    };
    add_integer("userId", fields.user_id);
    add_integer("conversationId", fields.conversation_id);
    add_integer("referredByPlayerId", fields.referred_by_player_id);
    drop(add_integer);
    let mut add_string = |name: &str, value: &str| {
        if !value.is_empty() {
            document.insert(name.to_string(), Value::from(value));
        }
    };
    add_string("gameInstanceId", &fields.game_instance_id);
    add_string(
        "reservedServerAccessCode",
        &fields.reserved_server_access_code,
    );
    add_string("callId", &fields.call_id);
    add_string("referralPage", &fields.referral_page);
    add_string("accessCode", &fields.access_code);
    add_string("linkCode", &fields.link_code);
    add_string("launchData", &fields.launch_data);
    add_string("eventId", &fields.event_id);
    add_string("gameJoinContext", &fields.game_join_context);
    add_string("joinAttemptId", &fields.join_attempt_id);
    add_string("joinAttemptOrigin", &fields.join_attempt_origin);
    add_string("isoContext", &fields.iso_context);
    drop(add_string);
    let status =
        parse_roblox_experience_launch_json(&serde_json::to_string(&document).unwrap(), request);
    if status.is_ok() {
        Ok(())
    } else {
        Err(status)
    }
}

fn parse_modern(payload: &str, fields: &mut LaunchFields) -> Result<(), Status> {
    let (query, decode_launch_data_twice) = if payload.len() > MODERN_EXPERIENCE_PREFIX.len()
        && ascii_lower(&payload[..MODERN_EXPERIENCE_PREFIX.len()]) == MODERN_EXPERIENCE_PREFIX
    {
        (&payload[MODERN_EXPERIENCE_PREFIX.len()..], true)
    } else if payload.len() >= MODERN_DIRECT_PREFIX.len()
        && ascii_lower(&payload[..MODERN_DIRECT_PREFIX.len()]) == MODERN_DIRECT_PREFIX
    {
        // Roblox's documented direct-app form: roblox://placeId=<id>&...
        (&payload[2..], false)
    } else {
        return Err(invalid("Roblox launch path is unsupported"));
    };
    if query.contains('#') {
        return Err(invalid(
            "Roblox launch URI contains an unsupported fragment",
        ));
    }
    parse_query(query, decode_launch_data_twice, fields)
}

/// Nightcap's ParseRobloxLaunchUri. `resolver` supplies follow-user place
/// resolution; None disables it (follow-user links then fail as unavailable).
pub fn parse_roblox_launch_uri(
    uri: &str,
    resolver: Option<&dyn FollowUserResolver>,
    request: &mut RobloxExperienceLaunchRequest,
) -> Status {
    *request = RobloxExperienceLaunchRequest::default();
    if uri.is_empty() || uri.len() > MAX_LAUNCH_URI_BYTES || contains_control_bytes(uri) {
        return invalid("Roblox launch URI size or encoding is invalid");
    }
    let Some(colon) = uri.find(':') else {
        return invalid("Roblox launch URI has no supported scheme");
    };
    if colon == 0 {
        return invalid("Roblox launch URI has no supported scheme");
    }
    let scheme = ascii_lower(&uri[..colon]);
    let payload = &uri[colon + 1..];
    let mut fields = LaunchFields::default();
    let result = if scheme == "roblox-player" {
        parse_classic(payload, &mut fields)
    } else if scheme == "roblox" {
        parse_modern(payload, &mut fields)
    } else {
        return invalid("Roblox launch URI scheme is unsupported");
    };
    if let Err(status) = result {
        return status;
    }
    match make_request(&fields, resolver, request) {
        Ok(()) => Status::ok(),
        Err(status) => status,
    }
}

/// Nightcap's ParseRobloxWebViewLaunchGame.
pub fn parse_roblox_webview_launch_game(
    command: &str,
    resolver: Option<&dyn FollowUserResolver>,
    request: &mut RobloxExperienceLaunchRequest,
) -> Status {
    *request = RobloxExperienceLaunchRequest::default();
    let document = if command.len() <= MAX_LAUNCH_URI_BYTES {
        serde_json::from_str::<Value>(command).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let function_name = document.get("functionName");
    if !document.is_object() || function_name.and_then(Value::as_str) != Some("launchGame") {
        return Status::error(StatusCode::Unsupported, "WebView command is not launchGame");
    }
    let Some(params) = document.get("params").and_then(Value::as_object) else {
        return invalid("Roblox launchGame has no params");
    };
    let Some(launch) = params.get("request").and_then(Value::as_object) else {
        return invalid("Roblox launchGame has no request");
    };
    if launch.len() > MAX_PARAMETER_COUNT {
        return invalid("Roblox launchGame request has too many fields");
    }
    let mut fields = LaunchFields::default();
    for (key, value) in launch {
        let text = if let Some(text) = value.as_str() {
            text.to_string()
        } else if let Some(number) = value.as_u64() {
            number.to_string()
        } else {
            continue;
        };
        if text.len() > MAX_PARAMETER_VALUE_BYTES || contains_control_bytes(&text) {
            return invalid("Roblox launchGame field is invalid");
        }
        let key = if key == "requestType" { "request" } else { key };
        if let Err(status) = assign_field(key, text, false, &mut fields) {
            return status;
        }
    }
    if fields.request_type.is_empty() {
        return invalid("Roblox launchGame request type is missing");
    }
    match make_request(&fields, resolver, request) {
        Ok(()) => Status::ok(),
        Err(status) => {
            *request = RobloxExperienceLaunchRequest::default();
            status
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(uri: &str) -> Result<RobloxExperienceLaunchRequest, Status> {
        let mut request = RobloxExperienceLaunchRequest::default();
        let status = parse_roblox_launch_uri(uri, None, &mut request);
        if status.is_ok() {
            Ok(request)
        } else {
            Err(status)
        }
    }

    #[test]
    fn parses_modern_experience_uri() {
        let request = parse("roblox://experiences/start?request=RequestGame&placeId=123").unwrap();
        assert_eq!(request.place_id, 123);
        assert!(request.canonical_json.contains("\"placeId\":123"));
        let request = parse("roblox://placeId=456&request=RequestGame").unwrap();
        assert_eq!(request.place_id, 456);
    }

    #[test]
    fn parses_private_and_job_selectors() {
        let request = parse(
            "roblox://experiences/start?request=RequestPrivateGame&placeId=1&accessCode=secret",
        )
        .unwrap();
        assert_eq!(request.access_code, "secret");
        let request =
            parse("roblox://experiences/start?request=RequestGameJob&placeId=1&gameInstanceId=g1")
                .unwrap();
        assert_eq!(request.game_instance_id, "g1");
    }

    #[test]
    fn rejects_invalid_uris() {
        assert!(!parse("https://example.com").is_ok());
        assert!(!parse("roblox://experiences/start?request=RequestGame").is_ok());
        assert!(!parse("roblox://experiences/start?request=RequestGame&placeId=0").is_ok());
        assert!(!parse("roblox://experiences/start?request=RequestGame&placeId=-1").is_ok());
        assert!(
            !parse("roblox://experiences/start?request=RequestGame&placeId=1&userId=2").is_ok()
        );
        assert!(!parse("roblox://experiences/start?request=RequestPrivateGame&placeId=1").is_ok());
        assert!(
            !parse("roblox://experiences/start?request=RequestGame&placeId=1#fragment").is_ok()
        );
        assert!(!parse("roblox://experiences/start?request=RequestGame&placeId=%zz").is_ok());
        assert!(
            !parse("roblox://experiences/start?request=RequestGame&placeId=1&placeId=2").is_ok()
        );
        assert!(!parse("roblox://unknown/path").is_ok());
    }

    #[test]
    fn parses_classic_player_uri() {
        let launcher =
            "https://www.roblox.com/game/placelauncher.ashx?request=RequestGame&placeId=123";
        let encoded: String = launcher
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let uri = format!("roblox-player:1+launchmode:play+placelauncherurl:{encoded}");
        let request = parse(&uri).unwrap();
        assert_eq!(request.place_id, 123);
        // incomplete contract
        assert!(!parse("roblox-player:1+launchmode:play").is_ok());
        // wrong version
        assert!(!parse("roblox-player:2+launchmode:play").is_ok());
    }

    #[test]
    fn place_launcher_origin_policy() {
        fn check(url: &str) -> Result<(), Status> {
            parse_place_launcher_url(url, &mut LaunchFields::default())
        }
        assert!(check(
            "https://www.roblox.com/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_ok());
        assert!(check(
            "https://www.roblox.com/en-us/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_ok());
        assert!(check(
            "http://www.roblox.com/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_err());
        assert!(check(
            "https://evil.example/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_err());
        assert!(check(
            "https://user@www.roblox.com/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_err());
        assert!(check(
            "https://www.roblox.com:8443/game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_err());
        assert!(check(
            "https://www.roblox.com/game/placelauncher.ashx:443?request=RequestGame&placeId=1"
        )
        .is_err());
        // dot segments are not normalized away (PATH_AS_IS)
        assert!(check(
            "https://www.roblox.com/game/../game/placelauncher.ashx?request=RequestGame&placeId=1"
        )
        .is_err());
    }

    #[test]
    fn parses_webview_launch_game() {
        let mut request = RobloxExperienceLaunchRequest::default();
        let status = parse_roblox_webview_launch_game(
            r#"{"functionName":"launchGame","params":{"request":{"requestType":"RequestGame","placeId":789}}}"#,
            None,
            &mut request,
        );
        assert!(status.is_ok(), "{}", status.message());
        assert_eq!(request.place_id, 789);
        let status = parse_roblox_webview_launch_game("{}", None, &mut request);
        assert_eq!(status.code(), StatusCode::Unsupported);
    }

    #[test]
    fn follow_user_requires_resolver() {
        let status_result = parse("roblox://experiences/start?request=RequestFollowUser&userId=42");
        let error = status_result.unwrap_err();
        assert_eq!(error.code(), StatusCode::Unavailable);
    }

    struct StubResolver;

    impl FollowUserResolver for StubResolver {
        fn resolve_follow_user_place(
            &self,
            user_id: i64,
        ) -> Result<ResolvedFollowUserPlace, Status> {
            assert_eq!(user_id, 42);
            Ok(ResolvedFollowUserPlace {
                place_id: 999,
                game_instance_id: String::new(),
            })
        }
    }

    #[test]
    fn follow_user_resolves_with_resolver() {
        let mut request = RobloxExperienceLaunchRequest::default();
        let status = parse_roblox_launch_uri(
            "roblox://experiences/start?request=RequestFollowUser&userId=42",
            Some(&StubResolver),
            &mut request,
        );
        assert!(status.is_ok(), "{}", status.message());
        assert_eq!(request.place_id, 999);
        assert_eq!(request.user_id, 0);
    }
}
