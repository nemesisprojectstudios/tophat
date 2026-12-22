// SPDX-License-Identifier: Apache-2.0

//! Voice chat's microphone and speaker, ported from Nightcap's
//! webrtc_jni_audio_bridge.cc and the Java classes it answers for.
//!
//! Roblox's WebRTC drives Android's recorder and player through three Java
//! classes. Each side shares one 10 ms buffer with a thread of ours. The
//! microphone is open only between Roblox's start and stop.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;

use super::audio::{lock, Device, Direction, Format};
use super::jni_ffi::{JValue, JniEnv};
use super::jni_runtime::JniRuntime;
use crate::logger::{info, warn};

const MANAGER: &str = "org/webrtc/voiceengine/WebRtcAudioManager";
const RECORDER: &str = "org/webrtc/voiceengine/WebRtcAudioRecord";
const PLAYER: &str = "org/webrtc/voiceengine/WebRtcAudioTrack";
const RATE: i32 = 48_000;
const BUFFERS_PER_SECOND: i32 = 100;

type Env = *mut JniEnv;
type Object = *mut c_void;

static JNI: OnceLock<JniRuntime> = OnceLock::new();
static MUTED: AtomicBool = AtomicBool::new(false);
static MANAGER_READY: AtomicBool = AtomicBool::new(false);
/// What WebRTC calls itself, by the Java object that carries it.
static OWNERS: Mutex<Option<HashMap<usize, i64>>> = Mutex::new(None);
static SESSIONS: Mutex<Option<HashMap<usize, Arc<Session>>>> = Mutex::new(None);

pub fn microphone_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let config = crate::config::load_text();
        crate::yamlcfg::get(&config, "audio.input_device").as_deref() != Some("disabled")
    })
}

struct Session {
    direction: Direction,
    format: Format,
    buffer: *mut i8,
    size: usize,
    /// Held during each call into WebRTC, so none happens after a stop.
    running: Mutex<bool>,
    calling: Mutex<Option<ThreadId>>,
    stopped: AtomicBool,
}

// WebRTC and our thread take turns with the buffer through the call.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        let buffer = std::ptr::slice_from_raw_parts_mut(self.buffer, self.size);
        drop(unsafe { Box::from_raw(buffer) });
    }
}

type Exchange = unsafe extern "sysv64" fn(Env, Object, i32, i64);

impl Session {
    fn new(direction: Direction, rate: i32, channels: i32) -> Option<Session> {
        if rate % BUFFERS_PER_SECOND != 0 || !matches!(channels, 1 | 2) {
            return None;
        }
        let format = Format::new(channels, rate, rate / BUFFERS_PER_SECOND, 4)?;
        let size = (rate / BUFFERS_PER_SECOND * channels * 2) as usize;
        let buffer = Box::into_raw(vec![0_i8; size].into_boxed_slice()).cast();
        Some(Session {
            direction,
            format,
            buffer,
            size,
            running: Mutex::new(false),
            calling: Mutex::new(None),
            stopped: AtomicBool::new(false),
        })
    }

    /// Whether WebRTC still wants to be called.
    fn exchange(&self, exchange: Exchange, env: Env, object: Object, owner: i64) -> bool {
        let running = lock(&self.running);
        let is_wanted = *running && !self.stopped.load(Ordering::Acquire);
        if is_wanted {
            *lock(&self.calling) = Some(std::thread::current().id());
            unsafe { exchange(env, object, self.size as i32, owner) };
            *lock(&self.calling) = None;
        }
        is_wanted
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // WebRTC may stop from inside its own call, which holds the lock.
        if *lock(&self.calling) != Some(std::thread::current().id()) {
            *lock(&self.running) = false;
        }
    }

    fn run(&self, jni: &JniRuntime, exchange: Exchange, object: Object, owner: i64) {
        let Ok(env) = jni.attach_current_thread() else {
            return;
        };
        let device = Device::new(self.format, self.direction);
        let mut block = vec![0_i8; self.size];
        let buffer = |block: &mut [i8], to_webrtc: bool| unsafe {
            if to_webrtc {
                std::ptr::copy_nonoverlapping(block.as_ptr(), self.buffer, self.size);
            } else {
                std::ptr::copy_nonoverlapping(self.buffer, block.as_mut_ptr(), self.size);
            }
        };
        loop {
            if self.direction == Direction::Record {
                device.transfer(&mut block);
                if MUTED.load(Ordering::Relaxed) {
                    block.fill(0);
                }
                buffer(&mut block, true);
            }
            if !self.exchange(exchange, env, object, owner) {
                break;
            }
            if self.direction == Direction::Play {
                buffer(&mut block, false);
                device.transfer(&mut block);
            }
        }
        drop(device);
        let _ = jni.detach_current_thread();
    }
}

fn argument(args: *const JValue, index: usize) -> Option<JValue> {
    (!args.is_null()).then(|| unsafe { *args.add(index) })
}

fn owner(object: Object) -> Option<i64> {
    let owners = lock(&OWNERS);
    owners.as_ref()?.get(&(object as usize)).copied()
}

unsafe extern "sysv64" fn construct(_: Env, object: Object, args: *const JValue) -> JValue {
    if let Some(argument) = argument(args, 0) {
        lock(&OWNERS)
            .get_or_insert_default()
            .insert(object as usize, argument.j);
    }
    JValue::zero()
}

unsafe extern "sysv64" fn construct_manager(
    env: Env,
    object: Object,
    args: *const JValue,
) -> JValue {
    type CacheParameters = unsafe extern "sysv64" fn(
        Env,
        Object,
        i32,
        i32,
        i32,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        u8,
        i32,
        i32,
        i64,
    );
    let native = JNI.get().and_then(|jni| {
        jni.native_method(MANAGER, "nativeCacheAudioParameters", "(IIIZZZZZZZIIJ)V")
    });
    let (Some(native), Some(argument)) = (native, argument(args, 0)) else {
        warn("Voice chat will not work: Roblox does not take its sound format");
        return JValue::zero();
    };
    let cache = std::mem::transmute::<usize, CacheParameters>(native);
    let frames = RATE / BUFFERS_PER_SECOND;
    // One channel each way, and none of Android's hardware effects or shortcuts.
    cache(
        env, object, RATE, 1, 1, 0, 0, 0, 0, 0, 0, 0, frames, frames, argument.j,
    );
    MANAGER_READY.store(true, Ordering::Release);
    JValue::zero()
}

unsafe extern "sysv64" fn manager_ready(_: Env, _: Object, _: *const JValue) -> JValue {
    JValue {
        z: u8::from(MANAGER_READY.load(Ordering::Acquire)),
    }
}

unsafe extern "sysv64" fn mute(_: Env, _: Object, args: *const JValue) -> JValue {
    if let Some(argument) = argument(args, 0) {
        MUTED.store(argument.z != 0, Ordering::Relaxed);
    }
    JValue::zero()
}

unsafe extern "sysv64" fn yes(_: Env, _: Object, _: *const JValue) -> JValue {
    JValue { z: 1 }
}

unsafe extern "sysv64" fn full_volume(_: Env, _: Object, _: *const JValue) -> JValue {
    JValue { i: 100 }
}

fn session(object: Object) -> Option<Arc<Session>> {
    let sessions = lock(&SESSIONS);
    sessions.as_ref()?.get(&(object as usize)).cloned()
}

/// Prepares one direction and tells WebRTC where its buffer is.
fn prepare(env: Env, object: Object, class: &str, session: Session) -> Option<()> {
    type CacheBuffer = unsafe extern "sysv64" fn(Env, Object, Object, i64);
    let jni = JNI.get()?;
    let signature = "(Ljava/nio/ByteBuffer;J)V";
    let cache = jni.native_method(class, "nativeCacheDirectBufferAddress", signature)?;
    let owner = owner(object).filter(|owner| *owner != 0)?;
    let buffer = jni.direct_buffer(session.buffer.cast(), session.size)?;
    let previous = lock(&SESSIONS)
        .get_or_insert_default()
        .insert(object as usize, Arc::new(session));
    if let Some(previous) = previous {
        previous.stop();
    }
    unsafe { std::mem::transmute::<usize, CacheBuffer>(cache)(env, object, buffer, owner) };
    Some(())
}

/// The size of a buffer in frames, or -1.
unsafe extern "sysv64" fn prepare_recorder(
    env: Env,
    object: Object,
    args: *const JValue,
) -> JValue {
    let refused = JValue { i: -1 };
    let (Some(rate), Some(channels), true) =
        (argument(args, 0), argument(args, 1), microphone_enabled())
    else {
        return refused;
    };
    Session::new(Direction::Record, rate.i, channels.i)
        .and_then(|session| prepare(env, object, RECORDER, session))
        .map_or(refused, |()| JValue {
            i: rate.i / BUFFERS_PER_SECOND,
        })
}

fn player_frames(rate: i32, factor: f64) -> Option<i32> {
    let frames = rate / BUFFERS_PER_SECOND;
    (factor > 0.0 && factor <= 16.0)
        .then(|| (f64::from(frames) * factor).ceil().max(f64::from(frames)) as i32)
}

/// The size of the player's queue in bytes, or -1.
unsafe extern "sysv64" fn prepare_player(env: Env, object: Object, args: *const JValue) -> JValue {
    let refused = JValue { i: -1 };
    let (Some(rate), Some(channels), Some(factor)) =
        (argument(args, 0), argument(args, 1), argument(args, 2))
    else {
        return refused;
    };
    let Some(frames) = player_frames(rate.i, factor.d) else {
        return refused;
    };
    Session::new(Direction::Play, rate.i, channels.i)
        .and_then(|session| prepare(env, object, PLAYER, session))
        .map_or(refused, |()| JValue {
            i: frames * channels.i * 2,
        })
}

unsafe extern "sysv64" fn player_size(_: Env, object: Object, _: *const JValue) -> JValue {
    let frames = session(object).map_or(0, |session| session.size / session.format.frame_size());
    JValue { i: frames as i32 }
}

fn start(object: Object, class: &str, native: &str) -> Option<()> {
    let jni = JNI.get()?;
    let session = session(object)?;
    let owner = owner(object)?;
    let native = jni.native_method(class, native, "(IJ)V")?;
    let exchange = unsafe { std::mem::transmute::<usize, Exchange>(native) };
    let mut running = lock(&session.running);
    if *running {
        return Some(());
    }
    *running = true;
    drop(running);
    let (name, thread_session) = match session.direction {
        Direction::Record => ("Tophat microphone", session.clone()),
        Direction::Play => ("Tophat voices", session.clone()),
    };
    let object = object as usize;
    let thread = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || thread_session.run(jni, exchange, object as Object, owner));
    if thread.is_err() {
        *lock(&session.running) = false;
        return None;
    }
    Some(())
}

unsafe extern "sysv64" fn start_recorder(_: Env, object: Object, _: *const JValue) -> JValue {
    let started = microphone_enabled() && start(object, RECORDER, "nativeDataIsRecorded").is_some();
    if started {
        info("Voice chat: the microphone is on");
    } else {
        warn("Voice chat: the microphone could not start");
    }
    JValue { z: started.into() }
}

unsafe extern "sysv64" fn start_player(_: Env, object: Object, _: *const JValue) -> JValue {
    let started = start(object, PLAYER, "nativeGetPlayoutData").is_some();
    JValue { z: started.into() }
}

unsafe extern "sysv64" fn stop(_: Env, object: Object, _: *const JValue) -> JValue {
    let session = lock(&SESSIONS)
        .as_mut()
        .and_then(|sessions| sessions.remove(&(object as usize)));
    if let Some(session) = session {
        session.stop();
        if session.direction == Direction::Record {
            info("Voice chat: the microphone is off");
        }
    }
    JValue { z: 1 }
}

/// Must run before Roblox starts its voice chat.
pub fn install(jni: &JniRuntime) -> Result<(), String> {
    let _ = JNI.set(jni.clone());
    let handle = |class, name, signature, handler| {
        jni.register_method_handler(class, name, signature, false, handler)
    };
    handle(MANAGER, "<init>", "(J)V", construct_manager)?;
    handle(MANAGER, "init", "()Z", manager_ready)?;
    handle(MANAGER, "isCommunicationModeEnabled", "()Z", manager_ready)?;
    handle(MANAGER, "setMicrophoneMute", "(Z)V", mute)?;
    // Keeps WebRTC on these classes instead of Android's native audio API.
    handle(MANAGER, "isDeviceBlacklistedForOpenSLESUsage", "()Z", yes)?;
    handle(RECORDER, "<init>", "(J)V", construct)?;
    handle(RECORDER, "initRecording", "(II)I", prepare_recorder)?;
    handle(RECORDER, "startRecording", "()Z", start_recorder)?;
    handle(RECORDER, "stopRecording", "()Z", stop)?;
    // WebRTC's own echo and noise processing stays on regardless.
    for name in ["enableBuiltInAEC", "enableBuiltInNS", "enableBuiltInAGC"] {
        handle(RECORDER, name, "(Z)Z", yes)?;
    }
    handle(RECORDER, "isAudioConfigVerified", "()Z", yes)?;
    handle(
        RECORDER,
        "isAudioSourceMatchingRecordingSession",
        "()Z",
        yes,
    )?;
    handle(PLAYER, "<init>", "(J)V", construct)?;
    handle(PLAYER, "initPlayout", "(IID)I", prepare_player)?;
    handle(PLAYER, "getBufferSizeInFrames", "()I", player_size)?;
    handle(PLAYER, "startPlayout", "()Z", start_player)?;
    handle(PLAYER, "stopPlayout", "()Z", stop)?;
    handle(PLAYER, "getStreamMaxVolume", "()I", full_volume)?;
    handle(PLAYER, "getStreamVolume", "()I", full_volume)?;
    handle(PLAYER, "setStreamVolume", "(I)Z", yes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ten_millisecond_formats_are_prepared() {
        let session = Session::new(Direction::Record, 48_000, 2).unwrap();
        assert_eq!(session.size, 1920);
        for (rate, channels) in [(44_101, 1), (48_000, 3), (0, 1), (-100, 1)] {
            assert!(Session::new(Direction::Play, rate, channels).is_none());
        }
        assert_eq!(player_frames(48_000, 2.0), Some(960));
        assert_eq!(player_frames(48_000, 0.5), Some(480));
        assert_eq!(player_frames(48_000, f64::NAN), None);
    }

    #[test]
    fn nothing_is_called_after_a_stop() {
        unsafe extern "sysv64" fn count(_: Env, calls: Object, _: i32, _: i64) {
            *calls.cast::<i32>() += 1;
        }
        let session = Session::new(Direction::Play, 16_000, 1).unwrap();
        *lock(&session.running) = true;
        let mut calls = 0_i32;
        let object = (&raw mut calls).cast();
        assert!(session.exchange(count, std::ptr::null_mut(), object, 1));
        session.stop();
        assert!(!session.exchange(count, std::ptr::null_mut(), object, 1));
        assert_eq!(calls, 1);
    }
}
