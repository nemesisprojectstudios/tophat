// SPDX-License-Identifier: Apache-2.0

//! Experience launch request contract (port of the pure-JSON parts of
//! Nightcap's runtime/roblox_experience_launch_bridge.cc).
//!
//! The JNI message-bus bridge itself is deferred; this module covers the
//! owned launch request, its JSON parsing and the GameJoinRequest mapping.

use serde_json::Value;

use crate::status::Status;

pub const MAX_LAUNCH_JSON_BYTES: usize = 64 * 1024;
const MAX_LAUNCH_STRING_BYTES: usize = 16 * 1024;

/// Nightcap's RobloxExperienceLaunchRequest (APK ug.l launch contract).
#[derive(Default, Debug, Clone, PartialEq)]
pub struct RobloxExperienceLaunchRequest {
    pub place_id: i64,
    pub user_id: i64,
    pub conversation_id: i64,
    pub referred_by_player_id: i64,
    pub game_instance_id: String,
    pub reserved_server_access_code: String,
    pub call_id: String,
    pub referral_page: String,
    pub access_code: String,
    pub link_code: String,
    pub launch_data: String,
    pub event_id: String,
    pub game_join_context: String,
    pub join_attempt_id: String,
    pub join_attempt_origin: String,
    pub iso_context: String,
    pub game_id_to_exclude: String,
    pub canonical_json: String,
}

/// Nightcap's GameJoinRequest (game_session_coordinator.h).
#[derive(Debug, Clone, PartialEq)]
pub struct GameJoinRequest {
    pub request_id: u64,
    pub place_id: i64,
    pub launch_parameters: String,
}

/// Nightcap's ResolvedFollowUserPlace (roblox_presence_resolver.h). The
/// network resolution itself is injected by the caller.
#[derive(Default, Debug, Clone)]
pub struct ResolvedFollowUserPlace {
    pub place_id: i64,
    pub game_instance_id: String,
}

/// Resolves a follow-user request to a place. Production resolves over the
/// network with the stored cookie; tests and offline commands can inject a
/// stub or none at all.
pub trait FollowUserResolver {
    fn resolve_follow_user_place(&self, user_id: i64) -> Result<ResolvedFollowUserPlace, Status>;
}

fn read_optional_integer(object: &Value, name: &str, value: &mut i64) -> Status {
    let Some(found) = object.get(name) else {
        return Status::ok();
    };
    if found.is_null() {
        return Status::ok();
    }
    let Some(integer) = found
        .as_i64()
        .or_else(|| found.as_u64().and_then(|u| i64::try_from(u).ok()))
    else {
        return Status::invalid(format!("experience launch field is not an integer: {name}"));
    };
    if found.is_u64() && found.as_u64().unwrap_or(0) > i64::MAX as u64 {
        return Status::invalid(format!("experience launch integer is out of range: {name}"));
    }
    *value = integer;
    Status::ok()
}

fn read_optional_string(object: &Value, name: &str, value: &mut String) -> Status {
    let Some(found) = object.get(name) else {
        return Status::ok();
    };
    if found.is_null() {
        return Status::ok();
    }
    let Some(text) = found.as_str() else {
        return Status::invalid(format!("experience launch field is not a string: {name}"));
    };
    if text.len() > MAX_LAUNCH_STRING_BYTES {
        return Status::invalid(format!("experience launch field is too large: {name}"));
    }
    *value = text.to_string();
    Status::ok()
}

/// Nightcap's ParseRobloxExperienceLaunchJson.
pub fn parse_roblox_experience_launch_json(
    json: &str,
    request: &mut RobloxExperienceLaunchRequest,
) -> Status {
    *request = RobloxExperienceLaunchRequest::default();
    if json.is_empty() || json.len() > MAX_LAUNCH_JSON_BYTES {
        return Status::invalid("experience launch JSON size is invalid");
    }
    let Ok(document) = serde_json::from_str::<Value>(json) else {
        return Status::invalid("experience launch payload is not a JSON object");
    };
    if !document.is_object() {
        return Status::invalid("experience launch payload is not a JSON object");
    }
    let mut parsed = RobloxExperienceLaunchRequest::default();
    for (name, target) in [
        ("placeId", &mut parsed.place_id),
        ("userId", &mut parsed.user_id),
        ("conversationId", &mut parsed.conversation_id),
        ("referredByPlayerId", &mut parsed.referred_by_player_id),
    ] {
        let status = read_optional_integer(&document, name, target);
        if !status.is_ok() {
            return status;
        }
    }
    macro_rules! string_field {
        ($name:literal, $member:ident) => {
            let status = read_optional_string(&document, $name, &mut parsed.$member);
            if !status.is_ok() {
                return status;
            }
        };
    }
    string_field!("gameInstanceId", game_instance_id);
    string_field!("reservedServerAccessCode", reserved_server_access_code);
    string_field!("callId", call_id);
    string_field!("referralPage", referral_page);
    string_field!("accessCode", access_code);
    string_field!("linkCode", link_code);
    string_field!("launchData", launch_data);
    string_field!("eventId", event_id);
    string_field!("gameJoinContext", game_join_context);
    string_field!("joinAttemptId", join_attempt_id);
    string_field!("joinAttemptOrigin", join_attempt_origin);
    string_field!("isoContext", iso_context);
    string_field!("gameIdToExclude", game_id_to_exclude);

    // A launch must identify a place or a user. Place joins only: reject
    // follow-user requests at the boundary rather than launching place 0.
    if parsed.place_id <= 0 {
        return Status::invalid("experience launch requires a positive placeId");
    }
    if parsed.user_id < 0 || parsed.conversation_id < 0 || parsed.referred_by_player_id < 0 {
        return Status::invalid("experience launch identifiers cannot be negative");
    }
    parsed.canonical_json = serde_json::to_string(&document).unwrap();
    if parsed.canonical_json.len() > MAX_LAUNCH_JSON_BYTES {
        return Status::invalid("canonical experience launch JSON is too large");
    }
    *request = parsed;
    Status::ok()
}

/// Nightcap's MakeGameJoinRequest.
pub fn make_game_join_request(
    request_id: u64,
    request: &RobloxExperienceLaunchRequest,
) -> GameJoinRequest {
    GameJoinRequest {
        request_id,
        place_id: request.place_id,
        launch_parameters: request.canonical_json.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_launch_json() {
        let mut request = RobloxExperienceLaunchRequest::default();
        let status = parse_roblox_experience_launch_json(
            r#"{"placeId":123,"userId":45,"gameInstanceId":"abc"}"#,
            &mut request,
        );
        assert!(status.is_ok(), "{}", status.message());
        assert_eq!(request.place_id, 123);
        assert_eq!(request.user_id, 45);
        assert_eq!(request.game_instance_id, "abc");
        assert!(!request.canonical_json.is_empty());
        let join = make_game_join_request(7, &request);
        assert_eq!(join.request_id, 7);
        assert_eq!(join.place_id, 123);
        assert_eq!(join.launch_parameters, request.canonical_json);
    }

    #[test]
    fn rejects_invalid_launch_json() {
        let mut request = RobloxExperienceLaunchRequest::default();
        assert!(!parse_roblox_experience_launch_json("{}", &mut request).is_ok());
        assert!(!parse_roblox_experience_launch_json(
            r#"{"placeId":-1}"#,
            &mut request
        )
        .is_ok());
        assert!(!parse_roblox_experience_launch_json(
            r#"{"placeId":123,"userId":-5}"#,
            &mut request
        )
        .is_ok());
        assert!(!parse_roblox_experience_launch_json(
            r#"{"placeId":"123"}"#,
            &mut request
        )
        .is_ok());
        assert!(!parse_roblox_experience_launch_json("not json", &mut request).is_ok());
    }
}
