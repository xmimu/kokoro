//! C ABI bindings for the Kokoro audio middleware.
//!
//! This crate provides a small, stable C surface around [`kokoro_engine`].
//! The host drives rendering explicitly via [`kokoro_engine_render_interleaved`];
//! it can send the resulting PCM to any audio API (SDL, miniaudio, AVAudio,
//! WASAPI, ...) or write it to disk. For a ready-made realtime backend use the
//! Rust `kokoro-backend` crate or the Godot adapter.
//!
//! All functions are panic-safe and null-checked. Error codes are negative.
//! See `include/kokoro.h` for the C header.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use kokoro_engine::{
    ClipDefinition, ConcurrencyMode, EngineConfig, EngineControl, EngineRenderer, EventDefinition,
    LoopMode, PlayOptions, SelectionMode, create_engine,
};
use kokoro_spatial::{AttenuationModel, Listener, SpatialConfig};
use kokoro_types::{AudioConfig, BusId, EmitterId, VoiceHandle};

/// Operation succeeded.
pub const KOKORO_OK: i32 = 0;
/// A required pointer argument was null.
pub const KOKORO_ERR_NULL: i32 = -1;
/// A string argument was not valid UTF-8.
pub const KOKORO_ERR_UTF8: i32 = -2;
/// The engine returned an error.
pub const KOKORO_ERR_ENGINE: i32 = -3;
/// A Rust panic was caught at the FFI boundary.
pub const KOKORO_ERR_PANIC: i32 = -4;
/// An index or value argument was out of range.
pub const KOKORO_ERR_INVALID: i32 = -5;

/// Special parent value used to attach a bus to the master bus.
pub const KOKORO_MASTER_BUS: u32 = 0;

/// Engine creation parameters (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KokoroEngineConfig {
    /// Output sample rate in Hz.
    pub sample_rate: u32,
    /// Output channel count (1 or 2).
    pub channels: u16,
    /// Maximum internal block size in frames.
    pub max_block_size: u32,
    /// Maximum simultaneous voices.
    pub max_voices: u32,
    /// Maximum mixer buses including master.
    pub max_buses: u32,
    /// Maximum spatial emitters.
    pub max_emitters: u32,
    /// Command queue capacity.
    pub max_commands: u32,
}

impl Default for KokoroEngineConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            max_block_size: 512,
            max_voices: 128,
            max_buses: 64,
            max_emitters: 256,
            max_commands: 1024,
        }
    }
}

/// Event description for [`kokoro_engine_register_event`] (C ABI).
///
/// Optional array pointers may be null to use default values.
#[repr(C)]
pub struct KokoroEventDesc {
    /// Event name, null-terminated UTF-8.
    pub name: *const c_char,
    /// Target bus id (`0` = master).
    pub bus_id: u32,
    /// Number of clips.
    pub clip_count: u32,
    /// Array of `clip_count` asset ids.
    pub asset_ids: *const u64,
    /// Optional array of clip volumes (default `1.0`).
    pub clip_volumes: *const f32,
    /// Optional array of clip pitches (default `1.0`).
    pub clip_pitches: *const f32,
    /// Optional array of clip weights (default `1.0`).
    pub clip_weights: *const f32,
    /// Event volume.
    pub volume: f32,
    /// Event pitch.
    pub pitch: f32,
    /// 0 = single, 1 = random, 2 = weighted random.
    pub selection_mode: u32,
    /// 0 = once, 1 = loop.
    pub loop_mode: u32,
    /// Voice priority (higher survives stealing longer).
    pub priority: u32,
    /// Max event instances (`0` = unlimited).
    pub max_instances: u32,
    /// 0 = reject, 1 = steal oldest.
    pub concurrency_mode: u32,
    /// Non-zero enables spatialization.
    pub spatial_enabled: u32,
    /// Fade-in time in ms.
    pub fade_in_ms: f32,
    /// Default fade-out time in ms.
    pub fade_out_ms: f32,
    /// Volume randomization in `[0, 1]`.
    pub volume_randomization: f32,
    /// Pitch randomization in semitones.
    pub pitch_randomization: f32,
}

/// Engine statistics snapshot (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KokoroStats {
    /// Voices currently active.
    pub active_voices: u32,
    /// Peak simultaneous voices.
    pub peak_voices: u32,
    /// Total frames rendered.
    pub sample_position: u64,
    /// Total voices started.
    pub total_plays: u64,
    /// Voices that finished or stopped.
    pub completed_voices: u64,
    /// Voices stolen by stealing rules.
    pub stolen_voices: u64,
    /// Play requests rejected.
    pub rejected_plays: u64,
    /// Commands dropped because the queue was full.
    pub dropped_commands: u64,
    /// Commands processed by the audio thread.
    pub commands_processed: u64,
    /// Audio clock in seconds.
    pub audio_time_seconds: f64,
    /// Peak master output level.
    pub master_peak: f32,
    /// Frames in the last rendered block.
    pub last_block_frames: u32,
}

/// Opaque engine handle exposed to C.
pub struct KokoroEngine {
    control: EngineControl,
    renderer: EngineRenderer,
}

fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(KOKORO_ERR_PANIC)
}

unsafe fn engine_ref<'a>(engine: *mut KokoroEngine) -> Option<&'a mut KokoroEngine> {
    if engine.is_null() {
        None
    } else {
        Some(unsafe { &mut *engine })
    }
}

unsafe fn cstr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        None
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_str().ok()
    }
}

fn map_audio_error(error: kokoro_engine::EngineError) -> i32 {
    let _ = error;
    KOKORO_ERR_ENGINE
}

/// Returns the default engine configuration.
#[unsafe(no_mangle)]
pub extern "C" fn kokoro_engine_config_default() -> KokoroEngineConfig {
    KokoroEngineConfig::default()
}

/// Creates an engine. Returns null on failure.
///
/// # Safety
///
/// `config` must point to a valid [`KokoroEngineConfig`] or be null (defaults).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create(
    config: *const KokoroEngineConfig,
) -> *mut KokoroEngine {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let cfg = if config.is_null() {
            KokoroEngineConfig::default()
        } else {
            unsafe { *config }
        };
        let audio = AudioConfig {
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            max_block_size: cfg.max_block_size as usize,
        };
        let mut engine_config = EngineConfig::new(audio);
        engine_config.max_voices = cfg.max_voices as usize;
        engine_config.max_buses = cfg.max_buses as usize;
        engine_config.max_emitters = cfg.max_emitters as usize;
        engine_config.max_commands = cfg.max_commands as usize;
        match create_engine(engine_config) {
            Ok((control, renderer)) => Box::into_raw(Box::new(KokoroEngine { control, renderer })),
            Err(_) => ptr::null_mut(),
        }
    }));
    result.unwrap_or(ptr::null_mut())
}

/// Destroys an engine created by [`kokoro_engine_create`].
///
/// # Safety
///
/// `engine` must be a pointer returned by [`kokoro_engine_create`] or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_destroy(engine: *mut KokoroEngine) {
    if engine.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
        drop(Box::from_raw(engine));
    }));
}

/// Loads and decodes an audio file. Writes its asset id to `out_asset_id`.
///
/// # Safety
///
/// All pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_file(
    engine: *mut KokoroEngine,
    path: *const c_char,
    out_asset_id: *mut u64,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_asset_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(path) = (unsafe { cstr(path) }) else {
            return KOKORO_ERR_UTF8;
        };
        match engine.control.load_asset_file(path) {
            Ok(id) => {
                unsafe { *out_asset_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Loads and decodes audio from memory. Writes its asset id to `out_asset_id`.
///
/// # Safety
///
/// `data` must point to `len` readable bytes. `extension` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_bytes(
    engine: *mut KokoroEngine,
    key: *const c_char,
    data: *const u8,
    len: usize,
    extension: *const c_char,
    out_asset_id: *mut u64,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_asset_id.is_null() || data.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(key) = (unsafe { cstr(key) }) else {
            return KOKORO_ERR_UTF8;
        };
        let extension = if extension.is_null() {
            None
        } else {
            match unsafe { cstr(extension) } {
                Some(value) => Some(value),
                None => return KOKORO_ERR_UTF8,
            }
        };
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        match engine.control.load_asset_bytes(key, bytes, extension) {
            Ok(id) => {
                unsafe { *out_asset_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Creates a mixer bus. `parent_bus` may be `KOKORO_MASTER_BUS` (0).
///
/// Writes the new bus id to `out_bus_id`.
///
/// # Safety
///
/// All pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create_bus(
    engine: *mut KokoroEngine,
    name: *const c_char,
    parent_bus: u32,
    out_bus_id: *mut u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_bus_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(name) = (unsafe { cstr(name) }) else {
            return KOKORO_ERR_UTF8;
        };
        let parent = if parent_bus == KOKORO_MASTER_BUS {
            None
        } else {
            Some(BusId(parent_bus))
        };
        match engine.control.create_bus(name, parent) {
            Ok(id) => {
                unsafe { *out_bus_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Registers an event from a [`KokoroEventDesc`].
///
/// # Safety
///
/// Pointers inside `desc` must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_register_event(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    out_event_id: *mut u64,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if desc.is_null() || out_event_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        let desc = unsafe { &*desc };
        let Some(name) = (unsafe { cstr(desc.name) }) else {
            return KOKORO_ERR_UTF8;
        };
        if desc.clip_count == 0 || desc.asset_ids.is_null() {
            return KOKORO_ERR_INVALID;
        }
        let count = desc.clip_count as usize;
        let asset_ids = unsafe { std::slice::from_raw_parts(desc.asset_ids, count) };
        let volumes = if desc.clip_volumes.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(desc.clip_volumes, count) })
        };
        let pitches = if desc.clip_pitches.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(desc.clip_pitches, count) })
        };
        let weights = if desc.clip_weights.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(desc.clip_weights, count) })
        };

        let mut event = EventDefinition::new(name, BusId(desc.bus_id));
        for (index, raw_id) in asset_ids.iter().enumerate() {
            let Some(asset) = engine.control.asset(kokoro_types::AssetId(*raw_id)) else {
                return KOKORO_ERR_INVALID;
            };
            let mut clip = ClipDefinition::new(asset);
            if let Some(volumes) = volumes {
                clip.volume = volumes[index];
            }
            if let Some(pitches) = pitches {
                clip.pitch = pitches[index];
            }
            if let Some(weights) = weights {
                clip.weight = weights[index];
            }
            event.add_clip(clip);
        }
        event.volume = desc.volume;
        event.pitch = desc.pitch;
        event.selection = match desc.selection_mode {
            0 => SelectionMode::Single,
            2 => SelectionMode::WeightedRandom,
            _ => SelectionMode::Random,
        };
        event.loop_mode = if desc.loop_mode == 1 {
            LoopMode::Loop
        } else {
            LoopMode::Once
        };
        event.priority = desc.priority.min(u8::MAX as u32) as u8;
        event.concurrency = kokoro_engine::ConcurrencySettings {
            max_instances: desc.max_instances,
            mode: if desc.concurrency_mode == 1 {
                ConcurrencyMode::StealOldest
            } else {
                ConcurrencyMode::Reject
            },
        };
        if desc.spatial_enabled != 0 {
            event.spatial = kokoro_engine::SpatialSettings {
                enabled: true,
                config: SpatialConfig {
                    min_distance: 1.0,
                    max_distance: 100.0,
                    attenuation: AttenuationModel::InverseDistance { rolloff: 1.0 },
                    gain: 1.0,
                },
            };
        }
        event.fade_in_ms = desc.fade_in_ms;
        event.fade_out_ms = desc.fade_out_ms;
        event.volume_randomization = desc.volume_randomization;
        event.pitch_randomization = desc.pitch_randomization;

        match engine.control.register_event(event) {
            Ok(id) => {
                unsafe { *out_event_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Plays an event by name and returns its voice handle (`0` on error).
///
/// # Safety
///
/// `name` must be a valid null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_play_event(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return 0;
        };
        let Some(name) = (unsafe { cstr(name) }) else {
            return 0;
        };
        engine
            .control
            .play_event(name)
            .map(|handle| handle.0)
            .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// Plays an event at a fixed 3D position. Returns its voice handle (`0` on error).
///
/// # Safety
///
/// `name` must be a valid null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_play_event_at(
    engine: *mut KokoroEngine,
    name: *const c_char,
    x: f32,
    y: f32,
    z: f32,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return 0;
        };
        let Some(name) = (unsafe { cstr(name) }) else {
            return 0;
        };
        engine
            .control
            .play_event_with(name, PlayOptions::new().at_position([x, y, z]))
            .map(|handle| handle.0)
            .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// Stops a voice with the event's default fade-out.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_stop(engine: *mut KokoroEngine, handle: u64) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.stop(VoiceHandle(handle)) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Stops all voices with their default fade-outs.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_stop_all(engine: *mut KokoroEngine) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.stop_all() {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Pauses a voice.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_pause(engine: *mut KokoroEngine, handle: u64) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.pause(VoiceHandle(handle)) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Resumes a paused voice.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_resume(engine: *mut KokoroEngine, handle: u64) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.resume(VoiceHandle(handle)) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a voice's user volume.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_voice_volume(
    engine: *mut KokoroEngine,
    handle: u64,
    volume: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.set_voice_volume(VoiceHandle(handle), volume) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a voice's pitch multiplier.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_voice_pitch(
    engine: *mut KokoroEngine,
    handle: u64,
    pitch: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.set_voice_pitch(VoiceHandle(handle), pitch) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a voice's fixed world-space position and enables spatialization.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_voice_position(
    engine: *mut KokoroEngine,
    handle: u64,
    x: f32,
    y: f32,
    z: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine
            .control
            .set_voice_position(VoiceHandle(handle), [x, y, z])
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Creates a spatial emitter and writes its id to `out_emitter_id`.
///
/// # Safety
///
/// `out_emitter_id` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create_emitter(
    engine: *mut KokoroEngine,
    out_emitter_id: *mut u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_emitter_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        match engine.control.create_emitter() {
            Ok(id) => {
                unsafe { *out_emitter_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Updates an emitter's world-space position.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_position(
    engine: *mut KokoroEngine,
    emitter_id: u32,
    x: f32,
    y: f32,
    z: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine
            .control
            .set_emitter_position(EmitterId(emitter_id), [x, y, z])
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets the listener pose.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_listener(
    engine: *mut KokoroEngine,
    px: f32,
    py: f32,
    pz: f32,
    fx: f32,
    fy: f32,
    fz: f32,
    ux: f32,
    uy: f32,
    uz: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let listener = Listener {
            position: [px, py, pz],
            forward: [fx, fy, fz],
            up: [ux, uy, uz],
        };
        match engine.control.set_listener(listener) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a bus's volume.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_volume(
    engine: *mut KokoroEngine,
    bus_id: u32,
    volume: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.set_bus_volume(BusId(bus_id), volume) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Mutes or unmutes a bus.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_mute(
    engine: *mut KokoroEngine,
    bus_id: u32,
    muted: bool,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.set_bus_mute(BusId(bus_id), muted) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Solos or unsolos a bus.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_solo(
    engine: *mut KokoroEngine,
    bus_id: u32,
    solo: bool,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.set_bus_solo(BusId(bus_id), solo) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Renders `frames` frames of interleaved stereo/mono f32 PCM into `out`.
///
/// `out` must have room for `frames * channels` floats. Returns the number of
/// frames rendered, or a negative error code.
///
/// # Safety
///
/// `out` must point to at least `frames * channels` writable floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_render_interleaved(
    engine: *mut KokoroEngine,
    out: *mut f32,
    frames: u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if frames == 0 {
            return 0;
        }
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        let channels = engine.renderer.audio_config().channels as usize;
        let len = frames as usize * channels;
        let slice = unsafe { std::slice::from_raw_parts_mut(out, len) };
        engine.renderer.render_interleaved(slice);
        match i32::try_from(frames) {
            Ok(value) => value,
            Err(_) => KOKORO_ERR_INVALID,
        }
    })
}

/// Copies a snapshot of engine statistics into `out_stats`.
///
/// # Safety
///
/// `out_stats` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_stats(
    engine: *mut KokoroEngine,
    out_stats: *mut KokoroStats,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_stats.is_null() {
            return KOKORO_ERR_NULL;
        }
        let stats = engine.control.stats();
        let out = KokoroStats {
            active_voices: stats.active_voices,
            peak_voices: stats.peak_voices,
            sample_position: stats.sample_position,
            total_plays: stats.total_plays,
            completed_voices: stats.completed_voices,
            stolen_voices: stats.stolen_voices,
            rejected_plays: stats.rejected_plays,
            dropped_commands: stats.dropped_commands,
            commands_processed: stats.commands_processed,
            audio_time_seconds: stats.audio_time_seconds,
            master_peak: stats.master_peak,
            last_block_frames: stats.last_block_frames,
        };
        unsafe { *out_stats = out };
        KOKORO_OK
    })
}

/// Drains audio-thread garbage on the control thread.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_maintain(engine: *mut KokoroEngine) {
    if let Some(engine) = unsafe { engine_ref(engine) } {
        engine.control.maintain();
    }
}

/// Returns the current audio clock in seconds, or `0.0` for a null engine.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_audio_time_seconds(engine: *mut KokoroEngine) -> f64 {
    match unsafe { engine_ref(engine) } {
        Some(engine) => engine.control.audio_time_seconds(),
        None => 0.0,
    }
}

/// Unregisters an event by name. Returns `KOKORO_OK` if removed.
///
/// # Safety
///
/// `name` must be a valid null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_unregister_event(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let Some(name) = (unsafe { cstr(name) }) else {
            return KOKORO_ERR_UTF8;
        };
        if engine.control.unregister_event(name) {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}
