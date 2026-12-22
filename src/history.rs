// SPDX-License-Identifier: Apache-2.0

//! The servers played on last, ported from Nightcap's server_history.cc. The
//! file can hold codes of private servers, so only its owner may read it and
//! nothing from it is logged.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const KEPT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PastServer {
    pub place_id: i64,
    pub job_id: String,
    pub name: String,
    /// Seconds since 1970.
    pub last_played: u64,
    pub is_public: bool,
    pub link_code: String,
    pub access_code: String,
    pub reserved_code: String,
}

impl PastServer {
    fn is_same(&self, other: &PastServer) -> bool {
        self.place_id == other.place_id && self.job_id == other.job_id
    }

    pub fn is_private(&self) -> bool {
        [&self.link_code, &self.access_code, &self.reserved_code]
            .iter()
            .any(|code| !code.is_empty())
    }

    /// A server a game sent the player to has no way back.
    pub fn can_rejoin(&self) -> bool {
        self.is_private() || self.is_public
    }

    pub fn link(&self) -> String {
        let way = [
            ("linkCode", &self.link_code),
            ("reservedServerAccessCode", &self.reserved_code),
            ("accessCode", &self.access_code),
            ("gameInstanceId", &self.job_id),
        ];
        let way = way.iter().find(|(_, code)| !code.is_empty());
        let way = way.map_or(String::new(), |(name, code)| format!("&{name}={code}"));
        format!("roblox://experiences/start?placeId={}{way}", self.place_id)
    }

    /// Names the server on a command line, which other users can read.
    pub fn reference(&self) -> String {
        format!("recent:{}/{}", self.place_id, self.job_id)
    }

    fn is_sound(&self) -> bool {
        let is_code = |code: &String| {
            code.len() <= 128
                && code
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        };
        let codes = [&self.link_code, &self.access_code, &self.reserved_code];
        self.place_id > 0 && is_code(&self.job_id) && codes.into_iter().all(is_code)
    }
}

pub fn file() -> PathBuf {
    let environment = &crate::runtime::ProcessEnvironment;
    let paths = crate::runtime::paths::RuntimePaths::from_environment(environment, None);
    paths.state_root.join("servers.json")
}

pub fn load(file: &Path) -> Vec<PastServer> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut servers: Vec<PastServer> = serde_json::from_str(&text).unwrap_or_default();
    servers.retain(PastServer::is_sound);
    servers
}

pub fn find(file: &Path, reference: &str) -> Option<PastServer> {
    let mut servers = load(file).into_iter();
    servers.find(|server| server.reference() == reference)
}

fn save(file: &Path, servers: &[PastServer]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(servers).map_err(|error| error.to_string())?;
    crate::runtime::client_settings::replace_file(file, &text).map_err(|error| error.to_string())
}

pub fn clear(file: &Path) -> Result<(), String> {
    save(file, &[])
}

/// Puts a server first. What is known from an earlier visit is kept.
pub fn add(file: &Path, mut server: PastServer) -> Result<(), String> {
    if !server.is_sound() {
        return Ok(());
    }
    let mut servers = load(file);
    if let Some(old) = servers.iter().position(|old| old.is_same(&server)) {
        let old = servers.remove(old);
        if !server.can_rejoin() {
            server = PastServer {
                last_played: server.last_played,
                ..old
            };
        }
    }
    if server.name.is_empty() {
        let mut known = servers.iter().filter(|old| old.place_id == server.place_id);
        server.name = known.next().map_or(String::new(), |old| old.name.clone());
    }
    servers.insert(0, server);
    while servers.len() > KEPT {
        // Servers without a way back go first.
        let stale = servers.iter().rposition(|old| !old.can_rejoin());
        servers.remove(stale.unwrap_or(KEPT));
    }
    save(file, &servers)
}

pub fn set_name(file: &Path, place_id: i64, name: &str) -> Result<(), String> {
    let mut servers = load(file);
    for server in servers.iter_mut().filter(|one| one.place_id == place_id) {
        server.name = name.to_string();
    }
    save(file, &servers)
}

/// The server and game in Roblox's log line about a join.
pub fn joined_in_log(message: &str) -> Option<(String, i64)> {
    let (_, rest) = message.split_once("! Joining game '")?;
    let (job, rest) = rest.split_once("' place ")?;
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let place = rest[..digits].parse().ok().filter(|place| *place > 0)?;
    Some((job.to_string(), place))
}

/// "5 minutes ago".
pub fn age(seconds: u64) -> String {
    let (number, unit) = match seconds {
        0..60 => return "just now".to_string(),
        60..3600 => (seconds / 60, "minute"),
        3600..86400 => (seconds / 3600, "hour"),
        _ => (seconds / 86400, "day"),
    };
    let end = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{end} ago")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(place_id: i64, job: &str) -> PastServer {
        PastServer {
            place_id,
            job_id: job.to_string(),
            is_public: true,
            ..Default::default()
        }
    }

    #[test]
    fn servers_are_kept_newest_first_with_what_is_known() {
        let name = format!("tophat-history-{}.json", std::process::id());
        let file = std::env::temp_dir().join(name);
        let private = PastServer {
            is_public: false,
            link_code: "abc-1".to_string(),
            ..server(5, "aa")
        };
        add(&file, private.clone()).unwrap();
        set_name(&file, 5, "Game").unwrap();
        for number in 0..KEPT + 3 {
            add(&file, server(7, &format!("b{number}"))).unwrap();
        }
        assert_eq!(load(&file).len(), KEPT);
        add(&file, private.clone()).unwrap();
        // Roblox sent the player back there by itself.
        let teleport = PastServer {
            is_public: false,
            last_played: 9,
            ..server(5, "aa")
        };
        add(&file, teleport).unwrap();
        let first = load(&file).remove(0);
        assert_eq!((first.link_code.as_str(), first.last_played), ("abc-1", 9));
        assert_eq!(find(&file, "recent:5/aa").unwrap(), first);
        assert!(first.link().ends_with("?placeId=5&linkCode=abc-1"));
        assert!(!first.reference().contains("abc"));
        let bad = PastServer {
            access_code: "a&b".to_string(),
            ..server(5, "cc")
        };
        add(&file, bad).unwrap();
        assert_eq!(load(&file)[0], first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = file.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
        clear(&file).unwrap();
        assert!(load(&file).is_empty());
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn joins_are_read_from_the_log() {
        let line = "[FLog::Output] ! Joining game '1b-2c' place 286090429 at 10.1.2.3";
        assert_eq!(joined_in_log(line), Some(("1b-2c".to_string(), 286090429)));
        assert_eq!(joined_in_log("! Joining game 'a' place x"), None);
        assert_eq!(joined_in_log("Joining"), None);
        assert_eq!(age(59), "just now");
        assert_eq!(age(3700), "1 hour ago");
        assert_eq!(age(200_000), "2 days ago");
    }
}
