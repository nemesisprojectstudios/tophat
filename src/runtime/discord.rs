// SPDX-License-Identifier: Apache-2.0

//! Shows the current game in Discord, ported from Nightcap's discord_rpc.cc and
//! place_metadata.cc. It only talks to the Discord app on this computer, never
//! to an account, and never learns server or access codes.

#[cfg(windows)]
use super::local_stream::LocalStream as Stream;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream as Stream;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::http::Http;
use crate::logger::{info, warn};

/// Roblox's own Discord application, so Discord shows its name and icon.
const APPLICATION: &str = "363445589247131668";
const MAXIMUM_FRAME: usize = 1024 * 1024;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(8);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(5);
/// Discord takes five changes in twenty seconds.
const UPDATE_INTERVAL: Duration = Duration::from_secs(4);

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Browsing,
    Joining,
    Playing { place: i64, since: u64 },
}

static UPDATES: OnceLock<Sender<Status>> = OnceLock::new();

#[derive(Clone, Copy)]
struct Shown {
    place_name: bool,
    elapsed_time: bool,
}

#[derive(Default)]
struct Place {
    name: String,
    creator: String,
    icon: String,
}

#[cfg(unix)]
fn socket_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        for part in [
            "app/com.discordapp.Discord",
            ".flatpak/com.discordapp.Discord/xdg-run",
            "snap.discord",
        ] {
            directories.push(runtime.join(part));
        }
        directories.insert(0, runtime);
    }
    directories.push(std::env::temp_dir());
    directories
}

fn write_frame(stream: &mut Stream, kind: u32, payload: &str) -> Option<()> {
    let mut frame = Vec::with_capacity(payload.len() + 8);
    frame.extend(kind.to_le_bytes());
    frame.extend((payload.len() as u32).to_le_bytes());
    frame.extend(payload.as_bytes());
    stream.write_all(&frame).ok()
}

/// The next answer. Discord's pings are answered on the way.
fn read_answer(stream: &mut Stream) -> Option<Value> {
    loop {
        let mut header = [0; 8];
        stream.read_exact(&mut header).ok()?;
        let [kind, size] = [0, 4].map(|at| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        });
        if kind == CLOSE || size as usize > MAXIMUM_FRAME {
            return None;
        }
        let mut payload = vec![0; size as usize];
        stream.read_exact(&mut payload).ok()?;
        let payload = String::from_utf8_lossy(&payload);
        if kind != PING {
            return serde_json::from_str(&payload).ok();
        }
        write_frame(stream, PONG, &payload)?;
    }
}

fn greet(mut stream: Stream) -> Option<Stream> {
    let hello = json!({"v": 1, "client_id": APPLICATION}).to_string();
    write_frame(&mut stream, HANDSHAKE, &hello)?;
    (read_answer(&mut stream)?["evt"] == "READY").then_some(stream)
}

const TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(windows)]
fn connect() -> Option<Stream> {
    (0..10).find_map(|index| {
        greet(Stream::connect(&format!("discord-ipc-{index}"), TIMEOUT).ok()?)
    })
}

#[cfg(unix)]
fn connect() -> Option<Stream> {
    socket_directories().iter().find_map(|directory| {
        (0..10).find_map(|index| {
            let path = directory.join(format!("discord-ipc-{index}"));
            let stream = Stream::connect(path).ok()?;
            stream.set_read_timeout(Some(TIMEOUT)).ok()?;
            stream.set_write_timeout(Some(TIMEOUT)).ok()?;
            greet(stream)
        })
    })
}

/// Whether Discord sent something, or none once it is gone.
#[cfg(windows)]
fn has_news(stream: &Stream) -> Option<bool> {
    Some(stream.available().ok()? > 0)
}

#[cfg(unix)]
fn has_news(stream: &Stream) -> Option<bool> {
    let mut event = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    Some(unsafe { libc::poll(&mut event, 1, 0) } != 0)
}

/// Answers pings that came meanwhile. False once Discord is gone.
fn keep_alive(stream: &mut Stream) -> bool {
    match has_news(stream) {
        Some(true) => {}
        Some(false) => return true,
        None => return false,
    }
    let mut header = [0; 8];
    if stream.read_exact(&mut header).is_err() || header[0] != PING as u8 {
        return false;
    }
    let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let mut payload = vec![0; size.min(MAXIMUM_FRAME)];
    stream.read_exact(&mut payload).is_ok()
        && write_frame(stream, PONG, &String::from_utf8_lossy(&payload)).is_some()
}

pub fn place_name(place: i64) -> Option<String> {
    look_up(place)
        .map(|place| place.name)
        .filter(|name| !name.is_empty())
}

fn look_up(place: i64) -> Option<Place> {
    let ask = |url: &str| -> Option<Value> {
        let text = Http::shared().get_string_within(url, LOOKUP_TIMEOUT).ok()?;
        serde_json::from_str(&text).ok()
    };
    let universe = ask(&format!(
        "https://apis.roblox.com/universes/v1/places/{place}/universe"
    ))?["universeId"]
        .as_i64()
        .filter(|id| *id > 0)?;
    let games = ask(&format!(
        "https://games.roblox.com/v1/games?universeIds={universe}"
    ))?;
    let icons = ask(&format!(
        "https://thumbnails.roblox.com/v1/games/icons?universeIds={universe}\
         &returnPolicy=PlaceHolder&size=512x512&format=Png&isCircular=false"
    ));
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let game = &games["data"][0];
    Some(Place {
        name: text(&game["name"]),
        creator: text(&game["creator"]["name"]),
        icon: icons.map_or_else(String::new, |icons| text(&icons["data"][0]["imageUrl"])),
    })
}

/// Discord refuses empty texts and cuts none itself.
fn put(activity: &mut Value, key: &str, text: &str) {
    if !text.is_empty() {
        activity[key] = text.chars().take(128).collect::<String>().into();
    }
}

fn activity(status: Status, place: Option<&Place>, shown: Shown) -> Value {
    let mut activity = json!({"type": 0, "instance": true});
    match status {
        Status::Browsing => put(&mut activity, "details", "Browsing experiences"),
        Status::Joining => put(&mut activity, "details", "Joining an experience"),
        Status::Playing { since, .. } => {
            match place.filter(|place| shown.place_name && !place.name.is_empty()) {
                Some(place) => {
                    put(&mut activity, "details", &format!("Playing {}", place.name));
                    if !place.creator.is_empty() {
                        put(&mut activity, "state", &format!("by {}", place.creator));
                    }
                    if place.icon.starts_with("https://") && place.icon.len() <= 256 {
                        activity["assets"] = json!({"large_image": place.icon});
                        put(&mut activity["assets"], "large_text", &place.name);
                    }
                }
                None => put(&mut activity, "details", "Playing an experience"),
            }
            if shown.elapsed_time {
                activity["timestamps"] = json!({"start": since});
            }
        }
    }
    activity
}

fn publish(stream: &mut Stream, activity: Value) -> bool {
    let request = json!({
        "cmd": "SET_ACTIVITY",
        "args": {"pid": std::process::id(), "activity": activity},
        "nonce": "1",
    });
    let Some(answer) =
        write_frame(stream, FRAME, &request.to_string()).and_then(|()| read_answer(stream))
    else {
        return false;
    };
    if answer["evt"] == "ERROR" {
        warn(&format!(
            "Discord refused the status (code {})",
            answer["data"]["code"]
        ));
    }
    true
}

fn run(updates: &Receiver<Status>, shown: Shown) {
    let mut status = Status::Browsing;
    let mut place: Option<(i64, Option<Place>)> = None;
    let mut stream = None;
    let mut is_published = false;
    loop {
        if stream.is_none() {
            stream = connect();
            is_published = false;
            if stream.is_some() {
                info("Connected to Discord");
            }
        }
        if let (Some(discord), false) = (&mut stream, is_published) {
            if let Status::Playing { place: id, .. } = status {
                if shown.place_name && place.as_ref().is_none_or(|(known, _)| *known != id) {
                    place = Some((id, look_up(id)));
                }
            }
            let known = place.as_ref().and_then(|(_, place)| place.as_ref());
            is_published = publish(discord, activity(status, known, shown));
            if !is_published {
                stream = None;
            }
            std::thread::sleep(UPDATE_INTERVAL);
        }
        let mut next = match updates.recv_timeout(RECONNECT_INTERVAL) {
            Ok(next) => next,
            Err(RecvTimeoutError::Timeout) => {
                if stream.as_mut().is_some_and(|stream| !keep_alive(stream)) {
                    stream = None;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        while let Ok(newer) = updates.try_recv() {
            next = newer;
        }
        is_published &= next == status;
        status = next;
    }
}

/// Starts showing the status if config.yaml asks for it.
pub fn start() {
    let config = crate::config::load_text();
    let setting =
        |name: &str| crate::yamlcfg::get(&config, &format!("integrations.discord_rpc.{name}"));
    if setting("enabled").as_deref() != Some("true") {
        return;
    }
    let shown = Shown {
        place_name: setting("show_place_name").as_deref() != Some("false"),
        elapsed_time: setting("show_elapsed_time").as_deref() != Some("false"),
    };
    let (sender, updates) = channel();
    let thread = std::thread::Builder::new().name("Tophat Discord".to_string());
    // The status goes away with the process, which Discord watches.
    if thread.spawn(move || run(&updates, shown)).is_ok() {
        let _ = UPDATES.set(sender);
    }
}

pub fn set(status: Status) {
    if let Some(updates) = UPDATES.get() {
        let _ = updates.send(status);
    }
}

pub fn playing(place: i64) -> Status {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    Status::Playing {
        place,
        since: since.map_or(0, |since| since.as_secs()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_or_unknown_place_is_not_named() {
        let place = Place {
            name: "Obby".to_string(),
            creator: String::new(),
            icon: "http://insecure.test/icon".to_string(),
        };
        let status = Status::Playing { place: 1, since: 9 };
        let show = |place_name| Shown {
            place_name,
            elapsed_time: place_name,
        };
        let shown = activity(status, Some(&place), show(true));
        assert_eq!(shown["details"], "Playing Obby");
        assert_eq!(shown["timestamps"]["start"], 9);
        assert!(shown.get("state").is_none() && shown.get("assets").is_none());
        for hidden in [
            activity(status, Some(&place), show(false)),
            activity(status, None, show(false)),
        ] {
            assert_eq!(hidden["details"], "Playing an experience");
            assert!(hidden.get("timestamps").is_none());
        }
    }

    #[cfg(unix)]
    fn pair() -> (Stream, Stream) {
        Stream::pair().unwrap()
    }

    #[cfg(windows)]
    fn pair() -> (Stream, Stream) {
        let name = format!("tophat-discord-{}", std::process::id());
        let mut listener =
            crate::runtime::local_stream::LocalListener::bind(&name, TIMEOUT).unwrap();
        let ours = Stream::connect(&name, TIMEOUT).unwrap();
        (ours, listener.accept().unwrap())
    }

    #[test]
    fn pings_are_answered_before_the_answer() {
        let (mut ours, mut discord) = pair();
        write_frame(&mut discord, PING, "7").unwrap();
        write_frame(&mut discord, FRAME, r#"{"evt":"READY"}"#).unwrap();
        assert_eq!(read_answer(&mut ours).unwrap()["evt"], "READY");
        let mut pong = [0; 9];
        discord.read_exact(&mut pong).unwrap();
        assert_eq!((pong[0], pong[8]), (PONG as u8, b'7'));
        assert!(keep_alive(&mut ours));
        drop(discord);
        assert!(!keep_alive(&mut ours));
    }
}
