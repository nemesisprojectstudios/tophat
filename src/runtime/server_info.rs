// SPDX-License-Identifier: Apache-2.0

//! The game server's place and ping, ported from Nightcap's server_info.cc,
//! server_locations.cc, server_monitor.cc and stun_ping.cc. Nightcap also asks
//! ipinfo.io; Tophat does not, so nobody learns which servers are visited.

use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::http::Http;
use crate::logger::warn;

/// File, address and days until it is downloaded again, in lookup order.
const LISTS: [(&str, &str, u64); 2] = [
    (
        "nightcap-server-locations.json",
        "https://gist.githubusercontent.com/CoderDayton/74581a0fcf4ef7c20823161e1d7a43ef/raw/server-locations.json",
        1,
    ),
    (
        "server-locations.json",
        "https://raw.githubusercontent.com/Maneetbal/roblox-server-locations/main/database.json",
        7,
    ),
];
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
// Roblox's game servers answer only the game, but the STUN servers at these
// hosts of the same /24 answer everybody.
const STUN_PORT: u16 = 3478;
const STUN_HOSTS: std::ops::RangeInclusive<u8> = 65..=79;
const STUN_COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const PING_INTERVAL: Duration = Duration::from_secs(1);
const STALE: Duration = Duration::from_secs(5);
const SEARCHES: u32 = 3;
const SAMPLES: usize = 5;

#[derive(Default)]
struct Shared {
    server: Option<Ipv4Addr>,
    /// Counts joins, so that an answer for the last server is dropped.
    joins: u64,
    place: Option<(String, Instant)>,
    ping: Option<u32>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    server: None,
    joins: 0,
    place: None,
    ping: None,
});
static JOINED: Condvar = Condvar::new();
static WANTS_PLACE: AtomicBool = AtomicBool::new(false);
static WANTS_PING: AtomicBool = AtomicBool::new(false);
static STARTED: Once = Once::new();

fn shared() -> MutexGuard<'static, Shared> {
    SHARED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn server_in_log(message: &str) -> Option<Ipv4Addr> {
    let (_, rest) = message.split_once("UDMUX Address = ")?;
    rest.split(',').next()?.trim().parse().ok()
}

pub fn observe_log(message: &str) {
    if let Some(server) = server_in_log(message) {
        let mut shared = shared();
        shared.server = Some(server);
        shared.joins += 1;
        shared.place = None;
        shared.ping = None;
        JOINED.notify_all();
    }
}

pub fn left() {
    let mut shared = shared();
    shared.server = None;
    shared.joins += 1;
    shared.place = None;
    shared.ping = None;
}

pub fn ping() -> Option<u32> {
    shared().ping
}

/// The server's city, for `time` after it was found.
pub fn new_place(time: Duration) -> Option<String> {
    let shared = shared();
    let (place, found) = shared.place.as_ref()?;
    (found.elapsed() < time).then(|| place.clone())
}

#[derive(Debug, PartialEq)]
struct Range {
    network: u32,
    prefix: u32,
    place: String,
    has_stun: bool,
}

impl Range {
    fn parse(entry: &Value) -> Option<Range> {
        let text = |name: &str| entry.get(name).and_then(Value::as_str).unwrap_or_default();
        // One of the lists spells it that way.
        let block = [text("cidr"), text("cdir")].concat();
        let (network, prefix) = block.split_once('/')?;
        let prefix: u32 = prefix.parse().ok()?;
        let network = u32::from(network.parse::<Ipv4Addr>().ok()?);
        let city = [text("city"), text("region")]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_default();
        let place = [city, text("country")]
            .into_iter()
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let place: String = place.chars().filter(|c| !c.is_control()).take(48).collect();
        // Wider than a /8 is no single site.
        ((8..=32).contains(&prefix) && !place.is_empty()).then(|| Range {
            network: network & mask(prefix),
            prefix,
            place,
            has_stun: !text("pop").is_empty(),
        })
    }
}

fn mask(prefix: u32) -> u32 {
    u32::MAX << (32 - prefix)
}

/// The lists are arrays or bare objects one after the other.
fn parse_list(text: &str) -> Vec<Range> {
    let mut ranges = Vec::new();
    for value in serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .map_while(Result::ok)
    {
        match &value {
            Value::Array(entries) => ranges.extend(entries.iter().filter_map(Range::parse)),
            entry => ranges.extend(Range::parse(entry)),
        }
    }
    ranges
}

fn find(ranges: &[Range], server: Ipv4Addr) -> Option<&Range> {
    let server = u32::from(server);
    ranges
        .iter()
        .filter(|range| server & mask(range.prefix) == range.network)
        .max_by_key(|range| range.prefix)
}

/// Where else to look for a STUN server in the same city.
fn stun_block(ranges: &[Range], own: &Range) -> Option<Ipv4Addr> {
    let nearby = |range: &&Range| range.has_stun && range.place == own.place;
    let found = ranges.iter().find(nearby).filter(|_| !own.has_stun)?;
    Some(Ipv4Addr::from(found.network))
}

fn load_list(cache: &Path, (name, url, days): (&str, &str, u64)) -> Vec<Range> {
    let file = cache.join(name);
    let is_fresh = std::fs::metadata(&file)
        .and_then(|data| data.modified())
        .is_ok_and(|time| {
            time.elapsed()
                .is_ok_and(|age| age.as_secs() < days * 24 * 3600)
        });
    if !is_fresh {
        match Http::shared().get_string_within(url, LIST_TIMEOUT) {
            Ok(text) if !parse_list(&text).is_empty() => {
                if let Err(error) = super::client_settings::replace_file(&file, &text) {
                    warn(&format!("Cannot save the server list: {error}"));
                }
                return parse_list(&text);
            }
            Ok(_) => warn("A server location list has an unknown format"),
            Err(error) => warn(&format!("Cannot load a server location list: {error}")),
        }
    }
    std::fs::read_to_string(&file).map_or_else(|_| Vec::new(), |text| parse_list(&text))
}

#[derive(Default)]
struct PingSamples {
    recent: VecDeque<Duration>,
}

impl PingSamples {
    /// Adds one and returns the median in milliseconds.
    fn add(&mut self, time: Duration) -> u32 {
        self.recent.push_back(time);
        if self.recent.len() > SAMPLES {
            self.recent.pop_front();
        }
        let mut sorted: Vec<_> = self.recent.iter().collect();
        sorted.sort();
        (sorted[(sorted.len() - 1) / 2].as_micros() as u32 + 500) / 1000
    }
}

struct Pinger {
    socket: UdpSocket,
    port: u16,
    transaction: [u8; 12],
}

impl Pinger {
    fn new(port: u16) -> std::io::Result<Pinger> {
        let random = || RandomState::new().build_hasher().finish().to_le_bytes();
        let mut transaction = [0; 12];
        transaction[..8].copy_from_slice(&random());
        transaction[8..].copy_from_slice(&random()[..4]);
        Ok(Pinger {
            socket: UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?,
            port,
            transaction,
        })
    }

    /// The first of `hosts` to answer within `PING_INTERVAL`, and how long it
    /// took.
    fn ask(&mut self, hosts: &[Ipv4Addr]) -> Option<(Ipv4Addr, Duration)> {
        let sequence = u16::from_le_bytes([self.transaction[10], self.transaction[11]]);
        self.transaction[10..].copy_from_slice(&sequence.wrapping_add(1).to_le_bytes());
        let request = [&[0, 1, 0, 0], &STUN_COOKIE[..], &self.transaction].concat();
        let sent = Instant::now();
        for host in hosts {
            let _ = self.socket.send_to(&request, (*host, self.port));
        }
        let mut answer = [0; 512];
        loop {
            let left = PING_INTERVAL
                .checked_sub(sent.elapsed())
                .filter(|left| !left.is_zero())?;
            self.socket.set_read_timeout(Some(left)).ok()?;
            let Ok((length, from)) = self.socket.recv_from(&mut answer) else {
                if sent.elapsed() < PING_INTERVAL {
                    std::thread::sleep(Duration::from_millis(1));
                }
                continue;
            };
            let time = sent.elapsed();
            let is_answer =
                length >= 20 && answer[..2] == [1, 1] && answer[4..20] == request[4..20];
            if let (true, SocketAddr::V4(from)) = (is_answer, from) {
                if from.port() == self.port && hosts.contains(from.ip()) {
                    return Some((*from.ip(), time));
                }
            }
        }
    }
}

fn stun_hosts(block: Ipv4Addr) -> impl Iterator<Item = Ipv4Addr> {
    let [a, b, c, _] = block.octets();
    STUN_HOSTS.map(move |host| Ipv4Addr::new(a, b, c, host))
}

/// Runs until another server is joined or this one is left.
fn measure(pinger: &mut Pinger, blocks: &[Ipv4Addr], join: u64) {
    let everyone: Vec<_> = blocks.iter().copied().flat_map(stun_hosts).collect();
    let mut searches = 0;
    let mut found: Option<(Ipv4Addr, Instant)> = None;
    let mut samples = PingSamples::default();
    while shared().joins == join {
        let started = Instant::now();
        let answer = match found {
            Some((host, _)) => pinger.ask(&[host]),
            // Not every datacenter has them.
            None if searches >= SEARCHES => return,
            None => {
                searches += 1;
                pinger.ask(&everyone)
            }
        };
        let ping = answer.map(|(host, time)| {
            found = Some((host, Instant::now()));
            searches = 0;
            samples.add(time)
        });
        let is_stale = found.is_none_or(|(_, heard)| heard.elapsed() >= STALE);
        if is_stale {
            found = None;
            samples = PingSamples::default();
        }
        let mut shared = shared();
        if shared.joins != join {
            return;
        }
        if ping.is_some() || is_stale {
            shared.ping = ping;
        }
        let rest = PING_INTERVAL.saturating_sub(started.elapsed());
        drop(JOINED.wait_timeout(shared, rest));
    }
}

fn run(cache: &Path) {
    let mut lists = Vec::new();
    let mut pinger = Pinger::new(STUN_PORT)
        .inspect_err(|error| warn(&format!("Cannot measure the ping: {error}")))
        .ok();
    let mut served = 0;
    loop {
        let (server, join) = {
            let mut shared = shared();
            loop {
                match shared.server {
                    Some(server) if shared.joins != served => break (server, shared.joins),
                    _ => {
                        shared = JOINED
                            .wait(shared)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                }
            }
        };
        served = join;
        if lists.is_empty() {
            lists = LISTS.map(|list| load_list(cache, list)).into();
        }
        let found = lists
            .iter()
            .find_map(|ranges| find(ranges, server).map(|own| (ranges, own)));
        let mut blocks = vec![server];
        if let Some((ranges, own)) = found {
            blocks.extend(stun_block(ranges, own));
            let mut shared = shared();
            if WANTS_PLACE.load(Ordering::Relaxed) && shared.joins == join {
                shared.place = Some((own.place.clone(), Instant::now()));
            }
        }
        let wants_ping = WANTS_PING.load(Ordering::Relaxed);
        if let Some(pinger) = pinger.as_mut().filter(|_| wants_ping) {
            measure(pinger, &blocks, join);
        }
    }
}

/// What to find out about each server that is joined from now on.
pub fn watch(place: bool, ping: bool) {
    WANTS_PLACE.store(place, Ordering::Relaxed);
    WANTS_PING.store(ping, Ordering::Relaxed);
    if !place && !ping {
        return;
    }
    STARTED.call_once(|| {
        let paths = super::paths::RuntimePaths::from_environment(&super::ProcessEnvironment, None);
        let started = std::thread::Builder::new()
            .name("server-info".to_string())
            .spawn(move || run(&paths.cache_root));
        if let Err(error) = started {
            warn(&format!("Cannot watch the game server: {error}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_read_from_roblox_log() {
        let line = "[FLog::Network] UDMUX Address = 128.116.51.33, Port = 61234 | RCC Server Address = 10.0.0.1, Port = 5";
        assert_eq!(server_in_log(line), Some(Ipv4Addr::new(128, 116, 51, 33)));
        assert_eq!(server_in_log("UDMUX Address = nonsense, Port = 1"), None);
        assert_eq!(server_in_log("Joining"), None);
    }

    #[test]
    fn the_narrowest_range_names_the_place() {
        let ranges = parse_list(
            r#"{"cdir": "128.116.0.0/16", "city": "San Mateo", "country": "United States"}
               {"cidr": "128.116.51.0/24", "city": "Sydney", "country": "Australia"}
               {"cidr": "10.0.0.0/2", "city": "Everywhere"}
               {"cidr": "9.9.9.0/24"}
               {"cidr": "7.7.7.0/24", "city": "Sydney", "country": "Australia", "pop": "SYD"}"#,
        );
        assert_eq!(ranges.len(), 3);
        let own = find(&ranges, Ipv4Addr::new(128, 116, 51, 9)).unwrap();
        assert_eq!(own.place, "Sydney, Australia");
        assert_eq!(stun_block(&ranges, own), Some(Ipv4Addr::new(7, 7, 7, 0)));
        assert_eq!(find(&ranges, Ipv4Addr::new(1, 1, 1, 1)), None);
        assert_eq!(
            parse_list(r#"[{"cidr": "9.9.9.0/24", "city": "A"}]"#).len(),
            1
        );
    }

    #[test]
    fn only_a_matching_answer_counts_as_a_ping() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let answers = std::thread::spawn(move || {
            let mut request = [0; 64];
            let (length, from) = server.recv_from(&mut request).unwrap();
            assert_eq!(length, 20);
            request[..2].copy_from_slice(&[1, 1]);
            let mut wrong = request;
            wrong[12] ^= 1;
            server.send_to(&wrong[..20], from).unwrap();
            std::thread::sleep(Duration::from_millis(30));
            server.send_to(&request[..20], from).unwrap();
        });
        let mut pinger = Pinger::new(port).unwrap();
        let (host, time) = pinger.ask(&[Ipv4Addr::LOCALHOST]).unwrap();
        assert_eq!(host, Ipv4Addr::LOCALHOST);
        assert!(time >= Duration::from_millis(30), "{time:?}");
        answers.join().unwrap();
        assert_eq!(pinger.ask(&[Ipv4Addr::LOCALHOST]), None);
    }

    #[test]
    fn one_slow_answer_does_not_change_the_ping() {
        let mut samples = PingSamples::default();
        for _ in 0..3 {
            samples.add(Duration::from_millis(30));
        }
        assert_eq!(samples.add(Duration::from_millis(900)), 30);
    }
}
