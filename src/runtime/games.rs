// SPDX-License-Identifier: Apache-2.0

//! Joining and leaving games, ported from Nightcap's
//! roblox_experience_composition.cc, roblox_fresh_game_launch_controller.cc and
//! roblox_game_session_native_adapter.cc.
//!
//! Roblox's app asks for a game over its message bus, and the launcher starts
//! it, as the Android app does. Joining and leaving need the main thread to keep
//! serving Roblox's messages, so both run on a thread of their own.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::discord;
use super::guest::GuestLibrary;
use super::jni_ffi::JniEnv;
use super::jni_runtime::JniRuntime;
use super::jnivm::FieldValue;
use super::launch::{parse_roblox_experience_launch_json, RobloxExperienceLaunchRequest};
use crate::elfid::ElfFile;
use crate::history::{self, PastServer};
use crate::logger::{info, warn};

// Roblox's own threads need this much for their thread-local data alone.
const STACK: usize = 64 * 1024 * 1024;
const PARAMS_CLASS: &str = "com/roblox/engine/jni/autovalue/AutoValue_StartGameParams";
const ACTIVITY_CLASS: &str = "com/roblox/client/startup/MainGameActivity";

type Env = *mut JniEnv;
type Object = *mut c_void;

static REQUESTED: Mutex<Option<RobloxExperienceLaunchRequest>> = Mutex::new(None);
/// A link Tophat was started with, waiting for a signed-in user.
static LINKED: Mutex<Option<String>> = Mutex::new(None);
static LAST_FROM_BUS: Mutex<String> = Mutex::new(String::new());
/// Set when a request arrives or Roblox is back in its app.
static NEWS: AtomicBool = AtomicBool::new(false);
static RETURNED: AtomicBool = AtomicBool::new(false);
static DISCONNECTED: AtomicBool = AtomicBool::new(false);
// Ruststrap's (and Froststrap's) limits.
const REJOIN_DELAY: Duration = Duration::from_secs(3);
const MAXIMUM_REJOINS: u32 = 3;
/// A game that ran this long counts as joined, so it may be rejoined again.
const STABLE: Duration = Duration::from_secs(120);

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Asks for a game. A newer request replaces one that has not started.
pub fn request(request: RobloxExperienceLaunchRequest) {
    *lock(&REQUESTED) = Some(request);
    NEWS.store(true, Ordering::Release);
}

/// Opens a link once somebody is signed in.
pub fn open_when_signed_in(link: String) {
    *lock(&LINKED) = Some(link);
    NEWS.store(true, Ordering::Release);
}

pub fn request_from_bus(json: &str) {
    let mut launch = RobloxExperienceLaunchRequest::default();
    let status = parse_roblox_experience_launch_json(json, &mut launch);
    if !status.is_ok() {
        warn(&format!("Cannot join a game: {}", status.message()));
        return;
    }
    *lock(&LAST_FROM_BUS) = launch.canonical_json.clone();
    request(launch);
}

/// Picks up a request Roblox made while it was still leaving a game.
fn request_missed() {
    let Some(json) = super::message_bus::last_launch() else {
        return;
    };
    let mut launch = RobloxExperienceLaunchRequest::default();
    if parse_roblox_experience_launch_json(&json, &mut launch).is_ok()
        && launch.canonical_json != *lock(&LAST_FROM_BUS)
    {
        request_from_bus(&json);
    }
}

fn request_linked() {
    let mut linked = lock(&LINKED);
    if linked.is_none() {
        return;
    }
    if super::session::known_account().is_none() {
        NEWS.store(true, Ordering::Release);
        return;
    }
    if let Some(link) = linked.take() {
        super::links::open(link);
    }
}

/// Roblox left the game by itself and shows its app again.
pub fn returned_to_app() {
    RETURNED.store(true, Ordering::Release);
    NEWS.store(true, Ordering::Release);
}

/// Whether Roblox logged a connection that broke by itself. Kicks, moderation,
/// idling and joining elsewhere are meant to end the game.
fn is_disconnect(message: &str) -> bool {
    if message.contains("ID_CONNECTION_LOST") {
        return true;
    }
    let reason = message
        .split_once("Disconnect reason received: ")
        .and_then(|(_, reason)| reason.trim().parse::<u32>().ok());
    matches!(reason, Some(259..=262 | 274 | 277 | 279))
}

/// What was asked for, until Roblox says which server it got.
static ASKED: Mutex<Option<PastServer>> = Mutex::new(None);
static REMEMBERS: AtomicBool = AtomicBool::new(false);

pub fn remember_servers(remembers: bool) {
    REMEMBERS.store(remembers, Ordering::Release);
}

fn asked_server(request: &RobloxExperienceLaunchRequest) -> PastServer {
    let mut server = PastServer {
        place_id: request.place_id,
        link_code: request.link_code.clone(),
        reserved_code: request.reserved_server_access_code.clone(),
        access_code: request.access_code.clone(),
        ..Default::default()
    };
    server.is_public = !server.is_private();
    server
}

/// Without a request for this game, another game sent the player there.
fn joined_server(asked: Option<PastServer>, job_id: String, place_id: i64) -> PastServer {
    let asked = asked.filter(|asked| asked.place_id == place_id);
    PastServer {
        place_id,
        job_id,
        ..asked.unwrap_or_default()
    }
}

fn remember(mut server: PastServer) {
    server.last_played = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    // Neither the disk nor the network may hold up Roblox's thread.
    std::thread::spawn(move || {
        let file = history::file();
        let place_id = server.place_id;
        let result = history::add(&file, server).and_then(|()| {
            let is_named =
                |known: &PastServer| known.place_id == place_id && !known.name.is_empty();
            if history::load(&file).iter().any(is_named) {
                return Ok(());
            }
            let name = discord::place_name(place_id);
            name.map_or(Ok(()), |name| history::set_name(&file, place_id, &name))
        });
        if let Err(error) = result {
            warn(&format!("Cannot remember this server: {error}"));
        }
    });
}

pub fn observe_log(message: &str) {
    if REMEMBERS.load(Ordering::Acquire) {
        if let Some((job_id, place_id)) = history::joined_in_log(message) {
            remember(joined_server(lock(&ASKED).take(), job_id, place_id));
        }
    }
    if is_disconnect(message) {
        DISCONNECTED.store(true, Ordering::Release);
    }
}

/// How the game is joined, as numbered by the Android app.
fn join_type(request: &RobloxExperienceLaunchRequest) -> i32 {
    if request.conversation_id > 0 {
        6
    } else if request.user_id > 0 {
        1
    } else if !request.access_code.is_empty() || !request.link_code.is_empty() {
        2
    } else if !request.game_instance_id.is_empty() {
        3
    } else if !request.reserved_server_access_code.is_empty() {
        8
    } else {
        0
    }
}

struct Calls {
    jni: JniRuntime,
    class: Object,
    asset_path: String,
    set_background: unsafe extern "sysv64" fn(Env, Object, u8, Object),
    start: unsafe extern "sysv64" fn(Env, Object, Object) -> i32,
    update_surface: unsafe extern "sysv64" fn(Env, Object, Object, Object, Object),
    pause: unsafe extern "sysv64" fn(Env, Object),
    leave: unsafe extern "sysv64" fn(Env, Object),
}

// The Java objects are never freed, and each call attaches its own thread.
unsafe impl Send for Calls {}
unsafe impl Sync for Calls {}

impl Calls {
    fn find(
        guest: &GuestLibrary,
        elf: &ElfFile,
        asset_path: &str,
    ) -> Result<Option<Calls>, String> {
        const PREFIX: &str = "Java_com_roblox_engine_jni_NativeGLInterface_";
        macro_rules! entry {
            ($name:literal) => {{
                match guest.entry_point(elf, &format!("{PREFIX}{}", $name))? {
                    Some(address) => address,
                    None => {
                        warn(&format!("Roblox does not export {}; no games", $name));
                        return Ok(None);
                    }
                }
            }};
        }
        type SetBackground = unsafe extern "sysv64" fn(Env, Object, u8, Object);
        type Start = unsafe extern "sysv64" fn(Env, Object, Object) -> i32;
        type Update = unsafe extern "sysv64" fn(Env, Object, Object, Object, Object);
        type Simple = unsafe extern "sysv64" fn(Env, Object);
        let set_background = entry!("setTaskSchedulerBackgroundMode");
        let start = entry!("nativeAppBridgeV2StartGameWithParam");
        let update = entry!("nativeAppBridgeV2UpdateSurfaceGameWithPlatformParams");
        let pause = entry!("nativeAppBridgeV2PauseGame");
        let leave = entry!("nativeAppBridgeV2LeaveGame");
        Ok(Some(unsafe {
            Calls {
                jni: guest.jni().clone(),
                class: guest.class("com/roblox/engine/jni/NativeGLInterface")?,
                asset_path: asset_path.to_string(),
                set_background: std::mem::transmute::<u64, SetBackground>(set_background),
                start: std::mem::transmute::<u64, Start>(start),
                update_surface: std::mem::transmute::<u64, Update>(update),
                pause: std::mem::transmute::<u64, Simple>(pause),
                leave: std::mem::transmute::<u64, Simple>(leave),
            }
        }))
    }

    fn check(&self, action: &str) -> Result<(), String> {
        if self.jni.take_exception() {
            return Err(format!("Roblox raised an exception while {action}"));
        }
        Ok(())
    }

    fn params(&self, request: &RobloxExperienceLaunchRequest) -> Result<Object, String> {
        let jni = &self.jni;
        let params = jni.allocate_object(PARAMS_CLASS)?;
        let account = super::jni_roblox::account();
        let object = |object: Object| FieldValue::Object(object as u64);
        let activity = object(jni.singleton_object(ACTIVITY_CLASS)?);
        let mut fields = vec![
            (
                "surface",
                object(jni.singleton_object("android/view/Surface")?),
            ),
            (
                "platformParams",
                object(jni.platform_params(&self.asset_path, false)?),
            ),
            ("deviceParams", FieldValue::Object(0)),
            ("vrContext", activity),
            ("placeId", FieldValue::Long(request.place_id)),
            ("userId", FieldValue::Long(request.user_id)),
            ("conversationId", FieldValue::Long(request.conversation_id)),
            (
                "referredByPlayerId",
                FieldValue::Long(request.referred_by_player_id),
            ),
            ("joinRequestType", FieldValue::Int(join_type(request))),
            ("isUnder13", FieldValue::Boolean(false)),
        ];
        for (name, text) in [
            ("username", &account.1),
            ("accessCode", &request.access_code),
            ("callId", &request.call_id),
            ("linkCode", &request.link_code),
            (
                "reservedServerAccessCode",
                &request.reserved_server_access_code,
            ),
            ("gameId", &request.game_instance_id),
            ("referralPage", &request.referral_page),
            ("launchData", &request.launch_data),
            ("gameJoinContext", &request.game_join_context),
            ("eventId", &request.event_id),
            ("joinAttemptId", &request.join_attempt_id),
            ("joinAttemptOrigin", &request.join_attempt_origin),
            ("isoContext", &request.iso_context),
            ("gameIdToExclude", &request.game_id_to_exclude),
        ] {
            fields.push((name, object(jni.new_string(text)?)));
        }
        for (name, value) in fields {
            jni.set_field(params, PARAMS_CLASS, name, value)?;
        }
        Ok(params)
    }

    fn join(&self, request: &RobloxExperienceLaunchRequest) -> Result<(), String> {
        let env = self.jni.attach_current_thread()?;
        let params = self.params(request)?;
        let reason = self.jni.new_string("ES.onSurfaceCreated")?;
        unsafe { (self.set_background)(env, self.class, 0, reason) };
        self.check("coming to the foreground")?;
        let result = unsafe { (self.start)(env, self.class, params) };
        info(&format!("Roblox started the game (result {result})"));
        self.check("joining a game")
    }

    fn resize(&self) -> Result<(), String> {
        let env = self.jni.attach_current_thread()?;
        let surface = self.jni.singleton_object("android/view/Surface")?;
        let platform = self.jni.platform_params(&self.asset_path, false)?;
        let activity = self.jni.singleton_object(ACTIVITY_CLASS)?;
        unsafe { (self.update_surface)(env, self.class, surface, platform, activity) };
        self.check("resizing the game")
    }

    fn leave(&self, pause: bool) -> Result<(), String> {
        let env = self.jni.attach_current_thread()?;
        if pause {
            unsafe { (self.pause)(env, self.class) };
            self.check("pausing a game")?;
        }
        unsafe { (self.leave)(env, self.class) };
        self.check("leaving a game")
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Join,
    Leave,
}

enum State {
    App,
    Working(Task, JoinHandle<Result<(), String>>),
    Playing,
}

pub struct Games {
    calls: Option<Arc<Calls>>,
    state: State,
    /// The game being joined or played.
    active: String,
    place: i64,
    resized: bool,
    /// A game was left and none was asked for since.
    has_ended: bool,
    rejoins: Option<Rejoins>,
}

/// Joins the last game again after its connection broke.
#[derive(Default)]
struct Rejoins {
    last: Option<RobloxExperienceLaunchRequest>,
    joined: Option<Instant>,
    due: Option<Instant>,
    count: u32,
}

impl Rejoins {
    fn joined(&mut self, request: &RobloxExperienceLaunchRequest, now: Instant) {
        if self
            .last
            .as_ref()
            .is_none_or(|last| last.place_id != request.place_id)
        {
            self.count = 0;
        }
        self.last = Some(request.clone());
        self.joined = Some(now);
        self.due = None;
    }

    fn disconnected(&mut self, now: Instant) {
        if self
            .joined
            .is_some_and(|joined| now.duration_since(joined) >= STABLE)
        {
            self.count = 0;
        }
        if self.due.is_none() && self.count < MAXIMUM_REJOINS {
            self.due = Some(now + REJOIN_DELAY);
        }
    }

    fn take(&mut self, now: Instant) -> Option<RobloxExperienceLaunchRequest> {
        self.due.take_if(|due| now >= *due)?;
        self.count += 1;
        let mut request = self.last.clone()?;
        // That server may be gone.
        request.game_instance_id.clear();
        Some(request)
    }
}

impl Games {
    pub fn new(
        guest: &GuestLibrary,
        elf: &ElfFile,
        asset_path: &str,
        rejoins: bool,
    ) -> Result<Games, String> {
        Ok(Games {
            calls: Calls::find(guest, elf, asset_path)?.map(Arc::new),
            state: State::App,
            active: String::new(),
            place: 0,
            resized: false,
            has_ended: false,
            rejoins: rejoins.then(Rejoins::default),
        })
    }

    pub fn has_ended(&self) -> bool {
        self.has_ended && matches!(self.state, State::App) && !NEWS.load(Ordering::Acquire)
    }

    pub fn is_playing(&self) -> bool {
        matches!(self.state, State::Playing)
    }

    fn rejoin(&mut self) {
        let is_playing = self.is_playing();
        let Some(rejoins) = &mut self.rejoins else {
            return;
        };
        let now = Instant::now();
        if DISCONNECTED.swap(false, Ordering::AcqRel) && is_playing {
            rejoins.disconnected(now);
        }
        if !is_playing {
            rejoins.due = None;
        } else if let Some(next) = rejoins.take(now) {
            info(&format!(
                "The connection was lost; rejoining ({} of {MAXIMUM_REJOINS})",
                rejoins.count
            ));
            self.active.clear();
            request(next);
        }
    }

    fn start(
        &mut self,
        task: Task,
        work: impl FnOnce(&Calls) -> Result<(), String> + Send + 'static,
    ) {
        let Some(calls) = self.calls.clone() else {
            return;
        };
        let started = std::thread::Builder::new()
            .name("roblox-game".to_string())
            .stack_size(STACK)
            .spawn(move || work(&calls));
        match started {
            Ok(thread) => self.state = State::Working(task, thread),
            Err(error) => warn(&format!("Cannot start the game thread: {error}")),
        }
    }

    /// Tells a running game about the window's new size. Returns false if the
    /// size is the app's to handle.
    pub fn resize(&mut self) -> Result<bool, String> {
        match (&self.state, &self.calls) {
            (State::App, _) | (_, None) => Ok(false),
            (State::Working(..), _) => {
                self.resized = true;
                Ok(true)
            }
            (State::Playing, Some(calls)) => {
                self.resized = true;
                calls.resize().map(|()| true)
            }
        }
    }

    /// Moves between Roblox's app and its games, on the main thread. Returns
    /// true once the app is back and has to be restarted.
    pub fn serve(&mut self) -> Result<bool, String> {
        self.rejoin();
        let is_done = match &self.state {
            State::Working(_, thread) if !thread.is_finished() => return Ok(false),
            State::Working(..) => true,
            _ => false,
        };
        if !is_done && !NEWS.load(Ordering::Acquire) {
            return Ok(false);
        }
        if is_done {
            let State::Working(task, thread) = std::mem::replace(&mut self.state, State::App)
            else {
                unreachable!("checked above");
            };
            let result = thread
                .join()
                .unwrap_or_else(|_| Err("the game thread panicked".to_string()));
            match (task, result) {
                (Task::Join, Ok(())) => {
                    discord::set(discord::playing(self.place));
                    self.state = State::Playing;
                    if std::mem::take(&mut self.resized) {
                        self.resize()?;
                    }
                }
                (_, Ok(())) => self.active.clear(),
                (_, Err(error)) => {
                    warn(&format!("The game could not be joined or left: {error}"));
                    self.active.clear();
                    discord::set(discord::Status::Browsing);
                }
            }
        }
        NEWS.store(false, Ordering::Release);
        if RETURNED.swap(false, Ordering::AcqRel) && self.is_playing() {
            info("Left the game");
            discord::set(discord::Status::Browsing);
            self.has_ended = true;
            self.state = State::App;
            self.active.clear();
            self.resized = false;
            request_missed();
            // The app is restarted before another game starts.
            NEWS.store(true, Ordering::Release);
            return Ok(true);
        }
        request_linked();
        let Some(next) = lock(&REQUESTED).take() else {
            return Ok(false);
        };
        if self.calls.is_none() || next.canonical_json == self.active {
            return Ok(false);
        }
        if self.is_playing() {
            info("Leaving the game for another one");
            // It is taken again once the game is left.
            lock(&REQUESTED).get_or_insert(next);
            NEWS.store(true, Ordering::Release);
            self.start(Task::Leave, |calls| calls.leave(false));
            return Ok(false);
        }
        self.has_ended = false;
        info(&format!("Joining place {}", next.place_id));
        if let Some(rejoins) = &mut self.rejoins {
            rejoins.joined(&next, Instant::now());
        }
        self.active = next.canonical_json.clone();
        self.place = next.place_id;
        *lock(&ASKED) = Some(asked_server(&next));
        discord::set(discord::Status::Joining);
        self.start(Task::Join, move |calls| calls.join(&next));
        Ok(false)
    }

    /// Leaves the game before Roblox is stopped. `turn` keeps the main thread
    /// serving Roblox meanwhile.
    pub fn stop(&mut self, mut turn: impl FnMut()) {
        if self.is_playing() {
            info("Leaving the game");
            self.start(Task::Leave, |calls| calls.leave(true));
        }
        let state = std::mem::replace(&mut self.state, State::App);
        if let State::Working(_, thread) = state {
            while !thread.is_finished() {
                turn();
            }
            if let Ok(Err(error)) = thread.join() {
                warn(&error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_char;

    #[test]
    fn only_a_broken_connection_rejoins() {
        let received = |reason| format!("[FLog::Network] Disconnect reason received: {reason}");
        assert!(is_disconnect(&received(277)));
        assert!(!is_disconnect(&received(267)));
        assert!(!is_disconnect("[FLog::Network] Joining"));
        assert!(is_disconnect("Lost connection to x: ID_CONNECTION_LOST"));
    }

    #[test]
    fn roblox_logs_a_broken_connection_with_a_format() {
        let print: unsafe extern "sysv64" fn(i32, *const c_char, *const c_char, ...) -> i32 = unsafe {
            std::mem::transmute(crate::runtime::android_stub::__android_log_print as *const ())
        };
        let (tag, format) = (c"rbx".as_ptr(), c"%s: %d".as_ptr());
        let reason = c"Disconnect reason received".as_ptr();
        unsafe { print(4, tag, format, reason, 277i32) };
        assert!(DISCONNECTED.swap(false, Ordering::AcqRel));
    }

    #[test]
    fn a_remembered_server_keeps_the_way_into_it() {
        let request = |link_code: &str| RobloxExperienceLaunchRequest {
            place_id: 5,
            link_code: link_code.to_string(),
            ..Default::default()
        };
        let join = |asked, place| joined_server(asked, "job".to_string(), place);
        let public = join(Some(asked_server(&request(""))), 5);
        assert!(public.is_public && public.link().ends_with("gameInstanceId=job"));
        let private = join(Some(asked_server(&request("code"))), 5);
        assert!(!private.is_public && private.link().ends_with("linkCode=code"));
        assert!(!join(Some(asked_server(&request("code"))), 6).can_rejoin());
        assert!(!join(None, 5).can_rejoin());
    }

    #[test]
    fn rejoining_stops_after_three_quick_failures() {
        let start = Instant::now();
        let mut now = start;
        let mut rejoins = Rejoins::default();
        let mut request = RobloxExperienceLaunchRequest {
            place_id: 7,
            game_instance_id: "gone".to_string(),
            ..Default::default()
        };
        rejoins.joined(&request, now);
        for _ in 0..MAXIMUM_REJOINS {
            rejoins.disconnected(now);
            assert!(rejoins.take(now).is_none());
            now += REJOIN_DELAY;
            request = rejoins.take(now).unwrap();
            assert_eq!(
                (request.place_id, request.game_instance_id.as_str()),
                (7, "")
            );
            rejoins.joined(&request, now);
        }
        rejoins.disconnected(now);
        assert!(rejoins.take(now + REJOIN_DELAY).is_none());
        now += STABLE;
        rejoins.disconnected(now);
        assert!(rejoins.take(now + REJOIN_DELAY).is_some());
    }

    #[test]
    fn the_join_type_follows_the_most_specific_field() {
        let mut request = RobloxExperienceLaunchRequest::default();
        assert_eq!(join_type(&request), 0);
        request.reserved_server_access_code = "r".to_string();
        assert_eq!(join_type(&request), 8);
        request.game_instance_id = "g".to_string();
        assert_eq!(join_type(&request), 3);
        request.link_code = "l".to_string();
        assert_eq!(join_type(&request), 2);
        request.user_id = 1;
        assert_eq!(join_type(&request), 1);
        request.conversation_id = 1;
        assert_eq!(join_type(&request), 6);
    }
}
