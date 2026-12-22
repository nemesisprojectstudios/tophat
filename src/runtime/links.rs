// SPDX-License-Identifier: Apache-2.0

//! Finds the game behind links that do not name one, ported from Nightcap's
//! roblox_presence_resolver.cc and roblox_share_link.cc: links that follow a
//! friend, and share links to a private server. Roblox only answers signed-in
//! users, so this runs after signing in, away from the main thread.

use std::time::Duration;

use serde_json::{json, Value};

use super::launch::{FollowUserResolver, ResolvedFollowUserPlace, RobloxExperienceLaunchRequest};
use super::launch_uri::{parse_roblox_launch_uri, parse_roblox_webview_launch_game};
use super::{games, session};
use crate::http::Http;
use crate::logger::{info, warn};
use crate::status::{Status, StatusCode};

const TIMEOUT: Duration = Duration::from_secs(10);
const PRESENCE_URL: &str = "https://presence.roblox.com/v1/presence/users";
const SHARE_URL: &str = "https://apis.roblox.com/sharelinks/v1/resolve-link";
const GAMES_URL: &str = "https://games.roblox.com/v1/games?universeIds=";
const IN_GAME: i64 = 2;

/// Accepts every user, to check a link before anyone is signed in.
struct Anyone;

impl FollowUserResolver for Anyone {
    fn resolve_follow_user_place(&self, _: i64) -> Result<ResolvedFollowUserPlace, Status> {
        Ok(ResolvedFollowUserPlace {
            place_id: 1,
            ..Default::default()
        })
    }
}

struct Online;

impl FollowUserResolver for Online {
    fn resolve_follow_user_place(&self, user: i64) -> Result<ResolvedFollowUserPlace, Status> {
        ask(PRESENCE_URL, &json!({"userIds": [user]}))
            .and_then(|answer| place_of(&answer))
            .map_err(|error| Status::error(StatusCode::Unavailable, error))
    }
}

/// Posts a question as the signed-in user.
fn ask(url: &str, question: &Value) -> Result<Value, String> {
    let cookie = session::current().ok_or("nobody is signed in")?;
    let cookie = format!(".ROBLOSECURITY={cookie}");
    let post = |token: Option<&str>| {
        Http::shared().post_with_cookie(url, &question.to_string(), &cookie, token, TIMEOUT)
    };
    let mut reply = post(None);
    // Roblox refuses the first request and names the token it wants.
    if let Err((Some(403), Some(token))) = &reply {
        reply = post(Some(token));
    }
    let answer = reply.map_err(|(status, _)| match status {
        Some(status) => format!("Roblox refused (HTTP {status})"),
        None => "Roblox cannot be reached".to_string(),
    })?;
    serde_json::from_str(&answer).map_err(|_| "Roblox's answer is unreadable".to_string())
}

fn place_of(answer: &Value) -> Result<ResolvedFollowUserPlace, String> {
    let presence = &answer["userPresences"][0];
    if presence["userPresenceType"].as_i64() != Some(IN_GAME) {
        return Err("that user is not in a game you can join".to_string());
    }
    let place_id = presence["placeId"].as_i64().filter(|place| *place > 0);
    Ok(ResolvedFollowUserPlace {
        place_id: place_id.ok_or("Roblox hides which game that user is in")?,
        game_instance_id: presence["gameId"].as_str().unwrap_or_default().to_string(),
    })
}

fn is_safe_code(code: &str) -> bool {
    (1..=128).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// The code in a share link to a private server.
fn share_code(uri: &str) -> Option<String> {
    let uri = url::Url::parse(uri).ok()?;
    let is_share = match uri.scheme() {
        "roblox" => uri.host_str() == Some("navigation") && uri.path() == "/share_links",
        "https" => {
            matches!(uri.host_str(), Some("www.roblox.com" | "roblox.com"))
                && matches!(uri.path(), "/share" | "/share-links")
        }
        _ => false,
    };
    let parameter = |name: &str| {
        uri.query_pairs()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.into_owned())
    };
    let is_server = parameter("type")?.eq_ignore_ascii_case("server");
    parameter("code").filter(|code| is_share && is_server && is_safe_code(code))
}

fn invited_server(answer: &Value) -> Result<(i64, String), String> {
    let invite = &answer["privateServerInviteData"];
    if !matches!(invite["status"].as_str(), Some("Valid" | "Expired")) {
        return Err("that private server link is no longer valid".to_string());
    }
    let universe = invite["universeId"].as_i64().filter(|id| *id > 0);
    let code = invite["linkCode"]
        .as_str()
        .filter(|code| is_safe_code(code));
    universe
        .zip(code.map(str::to_string))
        .ok_or_else(|| "Roblox's answer is unreadable".to_string())
}

fn resolve_share(code: &str) -> Result<RobloxExperienceLaunchRequest, String> {
    let (universe, link_code) = invited_server(&ask(
        SHARE_URL,
        &json!({"linkId": code, "linkType": "Server"}),
    )?)?;
    let games = Http::shared().get_string_within(&format!("{GAMES_URL}{universe}"), TIMEOUT)?;
    let games: Value = serde_json::from_str(&games).unwrap_or_default();
    let place = games["data"][0]["rootPlaceId"]
        .as_i64()
        .filter(|place| *place > 0)
        .ok_or("Roblox does not say which game the server is in")?;
    parse(
        &format!("roblox://experiences/start?placeId={place}&linkCode={link_code}"),
        &Online,
    )
}

fn parse(
    uri: &str,
    resolver: &dyn FollowUserResolver,
) -> Result<RobloxExperienceLaunchRequest, String> {
    let mut request = RobloxExperienceLaunchRequest::default();
    let status = parse_roblox_launch_uri(uri, Some(resolver), &mut request);
    if !status.is_ok() {
        return Err(status.message().to_string());
    }
    Ok(request)
}

/// Whether Tophat can read a link, without asking Roblox.
pub fn check(uri: &str) -> Result<(), String> {
    if share_code(uri).is_some() {
        return Ok(());
    }
    parse(uri, &Anyone).map(|_| ())
}

fn join(find: impl FnOnce() -> Result<RobloxExperienceLaunchRequest, String> + Send + 'static) {
    std::thread::spawn(move || match find() {
        Ok(request) => games::request(request),
        Err(error) => warn(&format!("Cannot join from this link: {error}")),
    });
}

/// Joins the game behind a link. Someone must be signed in.
pub fn open(uri: String) {
    join(move || match share_code(&uri) {
        Some(code) => resolve_share(&code),
        None => parse(&uri, &Online),
    });
}

/// Joins the game a web page's Play button asks for. Returns false if the
/// message is about something else.
pub fn open_from_page(message: &str) -> bool {
    let read = |message: &str, resolver: &dyn FollowUserResolver| {
        let mut request = RobloxExperienceLaunchRequest::default();
        let status = parse_roblox_webview_launch_game(message, Some(resolver), &mut request);
        if status.is_ok() {
            Ok(request)
        } else {
            Err(status.message().to_string())
        }
    };
    if read(message, &Anyone).is_err() {
        return false;
    }
    info("A web page asked to join a game");
    let message = message.to_string();
    join(move || read(&message, &Online));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_links_are_recognised() {
        let code = |uri: &str| share_code(uri);
        assert_eq!(
            code("roblox://navigation/share_links?code=ab12&type=Server").as_deref(),
            Some("ab12")
        );
        assert_eq!(
            code("https://www.roblox.com/share?code=x&type=server").as_deref(),
            Some("x")
        );
        for other in [
            "roblox://navigation/share_links?code=ab12&type=Profile",
            "roblox://navigation/share_links?code=a%26b&type=Server",
            "https://evil.test/share?code=x&type=Server",
        ] {
            assert_eq!(code(other), None, "{other}");
        }
    }

    #[test]
    fn links_are_checked_before_signing_in() {
        assert!(check("roblox://experiences/start?request=RequestFollowUser&userId=42").is_ok());
        assert!(check("roblox://navigation/share_links?code=ab&type=Server").is_ok());
        assert!(check("https://example.com").is_err());
    }

    #[test]
    fn a_friend_is_followed_only_into_a_visible_game() {
        let presence = |kind: i64, place: Value| json!({"userPresences": [{"userPresenceType": kind, "placeId": place, "gameId": "g"}]});
        let place = place_of(&presence(2, json!(7))).unwrap();
        assert_eq!((place.place_id, place.game_instance_id.as_str()), (7, "g"));
        assert!(place_of(&presence(2, Value::Null)).is_err());
        assert!(place_of(&presence(1, json!(7))).is_err());
        assert!(place_of(&json!({})).is_err());
    }

    #[test]
    fn an_invitation_needs_a_valid_server() {
        let invite = |status: &str, code: &str| json!({"privateServerInviteData": {"status": status, "universeId": 5, "linkCode": code}});
        assert_eq!(
            invited_server(&invite("Valid", "c")),
            Ok((5, "c".to_string()))
        );
        assert!(invited_server(&invite("Revoked", "c")).is_err());
        assert!(invited_server(&invite("Valid", "c&d")).is_err());
    }
}
