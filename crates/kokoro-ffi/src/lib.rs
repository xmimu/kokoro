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

use std::cell::{Cell, UnsafeCell};
use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use kokoro_dsp::{Biquad, Chorus, Compressor, Delay, Gain, Limiter, Reverb};
use kokoro_engine::{
    ClipDefinition, ConcurrencyMode, EngineConfig, EngineControl, EngineRenderer, EventDefinition,
    LoopMode, ParameterMapping, PlayOptions, SelectionMode, SpatialProfile, VoiceParameterTarget,
    create_engine,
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
/// Another thread is currently rendering this engine.
pub const KOKORO_ERR_BUSY: i32 = -6;
pub const KOKORO_ERR_QUEUE_FULL: i32 = -7;
pub const KOKORO_ERR_CAPACITY: i32 = -8;
pub const KOKORO_ERR_CLOSED: i32 = -9;
pub const KOKORO_ERR_BUDGET: i32 = -10;

thread_local! {
    static HANDLE_ERROR: Cell<i32> = const { Cell::new(KOKORO_OK) };
}

/// Status of this thread's last play, schedule, or async-load submission.
#[unsafe(no_mangle)]
pub extern "C" fn kokoro_last_handle_error() -> i32 {
    HANDLE_ERROR.get()
}

fn submit_handle(f: impl FnOnce() -> Result<u64, i32>) -> u64 {
    let result = catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(KOKORO_ERR_PANIC));
    HANDLE_ERROR.set(result.as_ref().err().copied().unwrap_or(KOKORO_OK));
    result.unwrap_or(0)
}

unsafe fn required_str<'a>(value: *const c_char) -> Result<&'a str, i32> {
    if value.is_null() {
        return Err(KOKORO_ERR_NULL);
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| KOKORO_ERR_UTF8)
}

// The int-returning ABI uses guard closures, while handle APIs propagate
// Result via `?`. Keep both on the same string validation path.
macro_rules! ffi_try {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(code) => return code,
        }
    };
}

mod music;
pub use music::*;
mod diagnostics;
pub use diagnostics::*;
mod programme;
pub use programme::*;
mod rooms;
pub use rooms::*;
mod middleware;
pub use middleware::*;

// `from_raw_parts` requires the complete slice layout to fit in `isize::MAX` bytes.
fn valid_slice_len<T>(len: usize) -> bool {
    let element_size = std::mem::size_of::<T>();
    element_size == 0 || len <= isize::MAX as usize / element_size
}

// SAFETY: for a nonzero count the caller provides that many initialized
// elements in one allocation, readable for the duration of the call.
unsafe fn input_slice<'a, T>(ptr: *const T, count: u32) -> Result<&'a [T], i32> {
    if count == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(KOKORO_ERR_NULL);
    }
    if !ptr.is_aligned() || !valid_slice_len::<T>(count as usize) {
        return Err(KOKORO_ERR_INVALID);
    }
    Ok(unsafe { std::slice::from_raw_parts(ptr, count as usize) })
}

fn valid_byte_len(len: usize) -> bool {
    valid_slice_len::<u8>(len)
}
/// Asynchronous asset load is still pending.
pub const KOKORO_LOAD_PENDING: i32 = 1;

/// Copyable audio-thread result; kind values are documented in kokoro.h.
#[repr(C)]
#[derive(Default)]
pub struct KokoroVoiceEvent {
    pub handle: u64,
    pub kind: u32,
    pub reason: u32,
    pub instance_id: u64,
    pub object_id: u64,
    pub event_id: u64,
    pub asset_id: u64,
    pub asset_revision: u64,
    pub requested_sample: u64,
    pub sample_position: u64,
    pub bus_id: u32,
    pub transition: u32,
    pub has_requested_sample: u32,
    pub session_id: u64,
    pub sequence: u64,
    pub parent_id: u64,
    pub sync_group: u64,
    pub target_sample: u64,
}

impl From<kokoro_engine::VoiceTrace> for KokoroVoiceEvent {
    fn from(trace: kokoro_engine::VoiceTrace) -> Self {
        use kokoro_engine::VoiceEventKind::*;
        use kokoro_engine::VoiceTransitionCause::*;
        let event = trace.event;
        let kind = match event.kind {
            Started => 0,
            Rejected => 1,
            Finished => 2,
            Stolen => 3,
            EffectAdded => 4,
            EffectRejected => 5,
            StreamFailed => 6,
            Scheduled => 7,
            Cancelled => 8,
            Virtualized => 9,
            Realized => 10,
            StreamWaiting => 11,
            StreamStarved => 12,
            StreamReady => 13,
            StreamWaitCancelled => 14,
            RouteMuted => 15,
            RouteRestored => 16,
            Deferred => 17,
        };
        let transition = match event.transition {
            None => 0,
            Some(BelowThreshold) => 1,
            Some(OverLimit) => 2,
            Some(Radius) => 3,
            Some(HostControl) => 4,
            Some(Recovered) => 5,
            Some(RadiusBudget) => 6,
        };
        Self {
            handle: event.handle.raw(),
            kind,
            reason: event.reason.map_or(0, |r| r as u32),
            instance_id: trace.instance.map_or(0, |x| x.0),
            object_id: trace.object.map_or(0, |x| x.0),
            event_id: trace.event_id.map_or(0, |x| x.0),
            asset_id: trace.asset_id.map_or(0, |x| x.0),
            asset_revision: trace.asset_revision,
            requested_sample: trace.requested_sample.unwrap_or_default(),
            sample_position: event.sample_position,
            bus_id: trace.bus.map_or(u32::MAX, |x| x.0),
            transition,
            has_requested_sample: u32::from(trace.requested_sample.is_some()),
            session_id: trace.session_id,
            sequence: trace.sequence,
            parent_id: trace.parent.map_or(0, |v| v.0),
            sync_group: trace.sync_group.unwrap_or_default(),
            target_sample: trace.target_sample.unwrap_or_default(),
        }
    }
}

#[repr(C)]
#[derive(Default)]
pub struct KokoroDiagnostics {
    pub dropped_notifications: u64,
    pub stream_underruns: u64,
    pub session_id: u64,
    pub dropped_details: u64,
    pub filtered_logs: u64,
    pub merged_logs: u64,
    pub dropped_logs: u64,
    pub full_log_keys: u64,
    pub busy_logs: u64,
    pub pending_logs: u64,
}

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
    /// Maximum send routes per bus.
    pub max_sends_per_bus: u32,
    /// Global parameter slots and maximum mappings per event.
    pub max_parameters: u32,
    /// Maximum selector keys per scope.
    pub max_selectors: u32,
    /// Maximum per-event runtime state slots.
    pub max_event_states: u32,
    pub log_level: u32,
    pub log_categories: u32,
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
            max_sends_per_bus: 4,
            max_parameters: 64,
            max_selectors: 64,
            max_event_states: 2048,
            log_level: kokoro_engine::LogLevel::Warn as u32,
            log_categories: kokoro_engine::LogFilter::ALL,
        }
    }
}

/// One selector condition targeting a zero-based clip index.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KokoroSelectorRequirement {
    pub clip_index: u32,
    pub scope: u32,
    pub name: *const c_char,
    pub value: *const c_char,
}

/// Parameter mapping description for [`kokoro_engine_register_event`] (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KokoroParameterMapping {
    /// Parameter name, null-terminated UTF-8.
    pub parameter: *const c_char,
    /// Target: 0 = gain, 1 = pitch, 2 = pan.
    pub target: u32,
    /// Lower input bound.
    pub input_min: f32,
    /// Upper input bound.
    pub input_max: f32,
    /// Output value at lower input bound.
    pub output_min: f32,
    /// Output value at upper input bound.
    pub output_max: f32,
    pub curve: u32,
    pub steps: u32,
    pub exponent: f32,
    pub start_slope: f32,
    pub end_slope: f32,
    pub mode: u32,
    pub smoothing_ms: f32,
    pub priority: i16,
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
    /// 0 = single, 1 = random, 2 = weighted, 3 = sequential, 4 = shuffle.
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
    /// SpatialProfile code (0 = Auto). Inheritance applies only to voices.
    pub spatial_profile: i32,
    /// Fade-in time in ms.
    pub fade_in_ms: f32,
    /// Default fade-out time in ms.
    pub fade_out_ms: f32,
    /// Volume randomization in `[0, 1]`.
    pub volume_randomization: f32,
    /// Pitch randomization in semitones.
    pub pitch_randomization: f32,
    /// Minimum cooldown between accepted plays in ms.
    pub cooldown_ms: f32,
    /// Optional per-clip loop start frames (null = 0).
    pub clip_loop_starts: *const u64,
    /// Optional per-clip loop end frames (null or 0 = asset end).
    pub clip_loop_ends: *const u64,
    /// Number of parameter mappings.
    pub parameter_mapping_count: u32,
    /// Optional array of parameter mappings.
    pub parameter_mappings: *const KokoroParameterMapping,
    pub selector_requirement_count: u32,
    pub selector_requirements: *const KokoroSelectorRequirement,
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
    renderer: UnsafeCell<EngineRenderer>,
    rendering: AtomicBool,
    logs: diagnostics::Callback,
    audio: AudioConfig,
}

// SAFETY: control supports concurrent calls. Renderer access is exclusive via
// the nonblocking rendering flag. Destruction requires all callers to be stopped.
unsafe impl Sync for KokoroEngine {}

struct RenderGuard<'a>(&'a AtomicBool);
impl Drop for RenderGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(KOKORO_ERR_PANIC)
}

unsafe fn engine_ref<'a>(engine: *mut KokoroEngine) -> Option<&'a KokoroEngine> {
    if engine.is_null() {
        None
    } else {
        Some(unsafe { &*engine })
    }
}

fn map_audio_error(error: kokoro_engine::EngineError) -> i32 {
    use kokoro_engine::EngineError::*;
    match error {
        CommandQueueFull => KOKORO_ERR_QUEUE_FULL,
        CapacityExceeded(_) | TooManyEmitters => KOKORO_ERR_CAPACITY,
        Closed => KOKORO_ERR_CLOSED,
        InvalidConfig(_) | InvalidValue(_) => KOKORO_ERR_INVALID,
        Asset(kokoro_assets::AssetError::MemoryBudgetExceeded { .. }) => KOKORO_ERR_BUDGET,
        _ => KOKORO_ERR_ENGINE,
    }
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
    let defaults = EngineConfig::default();
    unsafe {
        kokoro_engine_create_with_effect_limits(
            config,
            defaults.max_effects_per_bus as u32,
            defaults.max_effects_per_voice as u32,
        )
    }
}

/// Same lifetime contract as `kokoro_engine_create`, with explicit effect limits.
/// The original config struct layout remains compatible with existing C hosts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create_with_effect_limits(
    config: *const KokoroEngineConfig,
    per_bus: u32,
    per_voice: u32,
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
        engine_config.max_effects_per_bus = per_bus as usize;
        engine_config.max_effects_per_voice = per_voice as usize;
        engine_config.max_voices = cfg.max_voices as usize;
        engine_config.max_buses = cfg.max_buses as usize;
        engine_config.max_emitters = cfg.max_emitters as usize;
        engine_config.max_commands = cfg.max_commands as usize;
        engine_config.max_sends_per_bus = cfg.max_sends_per_bus as usize;
        engine_config.max_parameters = cfg.max_parameters as usize;
        engine_config.max_selectors = cfg.max_selectors as usize;
        engine_config.max_event_states = cfg.max_event_states as usize;
        let Some(filter) = kokoro_engine::LogFilter::new(cfg.log_level, cfg.log_categories) else {
            return ptr::null_mut();
        };
        engine_config.log_filter = filter;
        match create_engine(engine_config) {
            Ok((control, renderer)) => Box::into_raw(Box::new(KokoroEngine {
                control,
                renderer: UnsafeCell::new(renderer),
                rendering: AtomicBool::new(false),
                logs: Default::default(),
                audio,
            })),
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
/// All rendering and control calls must have returned before destruction.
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
        let path = ffi_try!(unsafe { required_str(path) });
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
        if !valid_byte_len(len) {
            return KOKORO_ERR_INVALID;
        }
        let key = ffi_try!(unsafe { required_str(key) });
        let extension = if extension.is_null() {
            None
        } else {
            Some(ffi_try!(unsafe { required_str(extension) }))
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
        let name = ffi_try!(unsafe { required_str(name) });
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
    unsafe { register_event(engine, desc, out_event_id, false, None, None, None) }
}

/// Registers or replaces a definition, retaining its logical ID and cooldown.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_replace_event(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    out_event_id: *mut u64,
) -> i32 {
    unsafe { register_event(engine, desc, out_event_id, true, None, None, None) }
}

pub(crate) unsafe fn register_event(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    out_event_id: *mut u64,
    replace: bool,
    voice_group: Option<u32>,
    policy: Option<(
        kokoro_engine::VoicePolicy,
        kokoro_engine::VoicePolicy,
        Option<kokoro_engine::RealizePolicy>,
        Option<f32>,
    )>,
    spatial: Option<SpatialConfig>,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if desc.is_null() || out_event_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        let desc = unsafe { &*desc };
        let name = ffi_try!(unsafe { required_str(desc.name) });
        if desc.clip_count == 0 || desc.asset_ids.is_null() {
            return KOKORO_ERR_INVALID;
        }
        let count = desc.clip_count as usize;
        if !valid_slice_len::<u64>(count) {
            return KOKORO_ERR_INVALID;
        }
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
        let loop_starts = if desc.clip_loop_starts.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(desc.clip_loop_starts, count) })
        };
        let loop_ends = if desc.clip_loop_ends.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(desc.clip_loop_ends, count) })
        };
        let mut event = EventDefinition::new(name, BusId(desc.bus_id))
            .with_spatial_profile(ffi_try!(parse_spatial_profile(desc.spatial_profile)));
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
            let loop_start = loop_starts.map(|arr| arr[index]).unwrap_or(0);
            let loop_end = loop_ends.map(|arr| arr[index]).unwrap_or(0);
            if loop_start > 0 || loop_end > 0 {
                clip = clip
                    .with_loop_region(loop_start, if loop_end > 0 { Some(loop_end) } else { None });
            }
            event.add_clip(clip);
        }
        let requirements = ffi_try!(unsafe {
            input_slice(desc.selector_requirements, desc.selector_requirement_count)
        });
        for condition in requirements {
            let Some(clip) = event.clips.get_mut(condition.clip_index as usize) else {
                return KOKORO_ERR_INVALID;
            };
            let scope = match condition.scope {
                0 => kokoro_engine::SelectorScope::Inherited,
                1 => kokoro_engine::SelectorScope::GlobalOnly,
                _ => return KOKORO_ERR_INVALID,
            };
            let key = ffi_try!(unsafe { required_str(condition.name) });
            let value = ffi_try!(unsafe { required_str(condition.value) });
            clip.selector_requirements
                .push(kokoro_engine::SelectorRequirement::new(key, value, scope));
        }
        event.volume = desc.volume;
        event.pitch = desc.pitch;
        event.selection = match desc.selection_mode {
            0 => SelectionMode::Single,
            1 => SelectionMode::Random,
            2 => SelectionMode::WeightedRandom,
            3 => SelectionMode::Sequential,
            4 => SelectionMode::Shuffle,
            _ => return KOKORO_ERR_INVALID,
        };
        event.loop_mode = match desc.loop_mode {
            0 => LoopMode::Once,
            1 => LoopMode::Loop,
            _ => return KOKORO_ERR_INVALID,
        };
        event.priority = desc.priority.min(u8::MAX as u32) as u8;
        let concurrency_mode = match desc.concurrency_mode {
            0 => ConcurrencyMode::Reject,
            1 => ConcurrencyMode::StealOldest,
            _ => return KOKORO_ERR_INVALID,
        };
        event.concurrency = kokoro_engine::ConcurrencySettings {
            max_instances: desc.max_instances,
            mode: concurrency_mode,
        };
        if let Some(config) = spatial {
            event = event.with_spatial(config);
        } else if desc.spatial_enabled != 0 {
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
        event.cooldown_ms = desc.cooldown_ms;
        event.voice_group = voice_group;
        if let Some((below, over, on_realize, max_virtual_ms)) = policy {
            event.below_threshold = below;
            event.over_limit = over;
            if let Some(on_realize) = on_realize {
                event.set_on_realize(on_realize);
            }
            event.max_virtual_ms = max_virtual_ms;
        }
        if desc.parameter_mapping_count as usize > engine.control.config().max_parameters {
            return KOKORO_ERR_CAPACITY;
        }
        let mappings =
            ffi_try!(unsafe { input_slice(desc.parameter_mappings, desc.parameter_mapping_count) });
        for binding in mappings {
            let parameter = ffi_try!(unsafe { required_str(binding.parameter) });
            let target = match binding.target {
                0 => VoiceParameterTarget::Gain,
                1 => VoiceParameterTarget::Pitch,
                2 => VoiceParameterTarget::Pan,
                _ => return KOKORO_ERR_INVALID,
            };
            let (curve, mode) = ffi_try!(
                KokoroBusParameterMapping {
                    curve: binding.curve,
                    mode: binding.mode,
                    steps: binding.steps,
                    exponent: binding.exponent,
                    start_slope: binding.start_slope,
                    end_slope: binding.end_slope,
                    ..Default::default()
                }
                .shape()
            );
            event.add_parameter_mapping(
                ParameterMapping::new(
                    parameter,
                    target,
                    binding.input_min,
                    binding.input_max,
                    binding.output_min,
                    binding.output_max,
                )
                .with_curve(curve)
                .with_mode(mode)
                .with_priority(binding.priority)
                .with_smoothing_ms(binding.smoothing_ms),
            );
        }

        let result = if replace {
            engine.control.replace_event(event)
        } else {
            engine.control.register_event(event)
        };
        match result {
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
    submit_handle(|| {
        let engine = unsafe { engine_ref(engine) }.ok_or(KOKORO_ERR_NULL)?;
        let name = unsafe { required_str(name) }?;
        engine
            .control
            .play_event(name)
            .map(|handle| handle.0)
            .map_err(map_audio_error)
    })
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
    unsafe { kokoro_engine_play_event_at_with_profile(engine, name, x, y, z, -1) }
}

fn parse_spatial_profile(value: i32) -> Result<SpatialProfile, i32> {
    u8::try_from(value)
        .ok()
        .and_then(SpatialProfile::from_u8)
        .ok_or(KOKORO_ERR_INVALID)
}

fn voice_profile(value: i32) -> Result<Option<SpatialProfile>, i32> {
    if value == -1 {
        Ok(None)
    } else {
        parse_spatial_profile(value).map(Some)
    }
}

/// Submit the position and initial profile in one play command.
/// -1 inherits the event. 0 explicitly selects Auto.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_play_event_at_with_profile(
    engine: *mut KokoroEngine,
    name: *const c_char,
    x: f32,
    y: f32,
    z: f32,
    profile: i32,
) -> u64 {
    submit_handle(|| {
        let engine = unsafe { engine_ref(engine) }.ok_or(KOKORO_ERR_NULL)?;
        let name = unsafe { required_str(name) }?;
        let mut options = PlayOptions::new().at_position([x, y, z]);
        options.spatial_profile = voice_profile(profile)?;
        engine
            .control
            .play_event_with(name, options)
            .map(|handle| handle.0)
            .map_err(map_audio_error)
    })
}

/// Removes a registry entry. Existing events and voices retain their asset.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_unload_asset(engine: *mut KokoroEngine, id: u64) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if engine
            .control
            .unload_asset(kokoro_types::AssetId(id))
            .is_some()
        {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}

/// Stops a voice with an explicit fade in milliseconds (zero stops immediately).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_stop_with_fade(
    engine: *mut KokoroEngine,
    handle: u64,
    fade_ms: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        engine
            .control
            .stop_with_fade(VoiceHandle(handle), fade_ms)
            .map(|_| KOKORO_OK)
            .unwrap_or_else(map_audio_error)
    })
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
/// `out` must point to exclusive, aligned storage for `frames * channels`
/// floats. The storage may be uninitialized and must not alias the engine.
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
        let Ok(written) = i32::try_from(frames) else {
            return KOKORO_ERR_INVALID;
        };
        let channels = engine.audio.channels as usize;
        let Some(len) = (frames as usize)
            .checked_mul(channels)
            .filter(|len| *len <= isize::MAX as usize / std::mem::size_of::<f32>())
        else {
            return KOKORO_ERR_INVALID;
        };
        if engine
            .rendering
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return KOKORO_ERR_BUSY;
        }
        let _render_guard = RenderGuard(&engine.rendering);
        // C callers can supply fresh, uninitialized storage. Establish valid
        // f32 values before creating a Rust slice. BUSY leaves `out` untouched.
        unsafe {
            ptr::write_bytes(out, 0, len);
        }
        let slice = unsafe { std::slice::from_raw_parts_mut(out, len) };
        // SAFETY: the atomic guard grants exclusive renderer access. Control
        // entry points only borrow the enclosing engine immutably.
        unsafe { &mut *engine.renderer.get() }.render_interleaved(slice);
        written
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
        unsafe { *out_stats = engine.control.stats().into() };
        KOKORO_OK
    })
}

impl From<kokoro_engine::EngineStats> for KokoroStats {
    fn from(stats: kokoro_engine::EngineStats) -> Self {
        Self {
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
        }
    }
}

/// Drains audio-thread garbage on the control thread.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_maintain(engine: *mut KokoroEngine) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine) = unsafe { engine_ref(engine) } {
            engine.control.maintain();
        }
    }));
}

/// Returns the current audio clock in seconds, or `0.0` for a null engine.
///
/// # Safety
///
/// `engine` must be a valid engine handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_audio_time_seconds(engine: *mut KokoroEngine) -> f64 {
    catch_unwind(AssertUnwindSafe(|| match unsafe { engine_ref(engine) } {
        Some(engine) => engine.control.audio_time_seconds(),
        None => 0.0,
    }))
    .unwrap_or(0.0)
}

/// Enable additional stream and route edges on the existing polling interface.
///
/// # Safety
/// `engine` must be a live engine or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_playback_diagnostics(
    engine: *mut KokoroEngine,
    enabled: bool,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        engine.control.set_playback_diagnostics(enabled);
        KOKORO_OK
    })
}

/// Returns 1 for a notification, 0 when empty, or a negative error code.
///
/// # Safety
/// `engine` must be a live engine or null. A non-null `out` must be aligned
/// and writable for the current `KokoroVoiceEvent` layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_poll_voice_event(
    engine: *mut KokoroEngine,
    out: *mut KokoroVoiceEvent,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(trace) = engine.control.poll_voice_trace() else {
            return 0;
        };
        unsafe { out.write(trace.into()) };
        1
    })
}

/// Reads notification-overflow and stream-underrun counters.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_diagnostics(
    engine: *mut KokoroEngine,
    out: *mut KokoroDiagnostics,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        let stats = engine.control.diagnostic_stats();
        unsafe {
            *out = KokoroDiagnostics {
                dropped_notifications: stats.dropped_notifications,
                stream_underruns: engine.control.stats().stream_underruns,
                session_id: stats.session_id,
                dropped_details: stats.dropped_details,
                filtered_logs: stats.filtered_logs,
                merged_logs: stats.merged_logs,
                dropped_logs: stats.dropped_logs,
                full_log_keys: stats.full_log_keys,
                busy_logs: stats.busy_logs,
                pending_logs: stats.pending_logs,
            };
        }
        KOKORO_OK
    })
}

/// Cancels an outstanding load or discards its unpolled result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_cancel_asset_load(
    engine: *mut KokoroEngine,
    handle: u64,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if engine
            .control
            .cancel_asset_load(kokoro_engine::AssetLoadHandle(handle))
        {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}

/// Removes a send and returns its route slot to the pool.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_remove_bus_send(
    engine: *mut KokoroEngine,
    source: u32,
    target: u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        engine
            .control
            .remove_bus_send(BusId(source), BusId(target))
            .map(|_| KOKORO_OK)
            .unwrap_or_else(map_audio_error)
    })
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
        let name = ffi_try!(unsafe { required_str(name) });
        if engine.control.unregister_event(name) {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}

fn add_bus_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    make_effect: impl FnOnce() -> Box<dyn kokoro_dsp::AudioEffect>,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine.control.add_bus_effect(BusId(bus_id), make_effect()) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Adds a Gain effect to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_gain_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    gain: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || Box::new(Gain::new(gain)))
}

/// Adds a low-pass Biquad to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_lowpass_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    frequency: f32,
    q: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || Box::new(Biquad::low_pass(frequency, q)))
}

/// Adds a high-pass Biquad to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_highpass_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    frequency: f32,
    q: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || Box::new(Biquad::high_pass(frequency, q)))
}

/// Adds a Delay effect to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_delay_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    delay_ms: f32,
    feedback: f32,
    mix: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || {
        Box::new(Delay::new(delay_ms, feedback, mix))
    })
}

/// Adds a peak Limiter to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_limiter_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    threshold: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || Box::new(Limiter::new(threshold)))
}

/// Adds a Compressor to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_compressor_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || {
        Box::new(Compressor::new(threshold_db, ratio, attack_ms, release_ms))
    })
}

/// Adds a Reverb to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_reverb_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    room_size: f32,
    damping: f32,
    wet: f32,
    dry: f32,
    width: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || {
        Box::new(
            Reverb::new(room_size, damping, wet)
                .with_dry(dry)
                .with_width(width),
        )
    })
}

/// Adds a Chorus to a bus.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_chorus_effect(
    engine: *mut KokoroEngine,
    bus_id: u32,
    rate_hz: f32,
    depth_ms: f32,
    delay_ms: f32,
    mix: f32,
) -> i32 {
    add_bus_effect(engine, bus_id, || {
        Box::new(Chorus::new(rate_hz, depth_ms, delay_ms, mix))
    })
}

/// Updates a bus effect parameter at runtime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_effect_param(
    engine: *mut KokoroEngine,
    bus_id: u32,
    effect_name: *const c_char,
    param_name: *const c_char,
    value: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let effect_name = ffi_try!(unsafe { required_str(effect_name) });
        let param_name = ffi_try!(unsafe { required_str(param_name) });
        match engine
            .control
            .set_bus_effect_param(BusId(bus_id), effect_name, param_name, value)
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a global parameter value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_parameter(
    engine: *mut KokoroEngine,
    name: *const c_char,
    value: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        match engine.control.set_parameter(name, value) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Sets a global selector value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_selector(
    engine: *mut KokoroEngine,
    name: *const c_char,
    value: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        let value = ffi_try!(unsafe { required_str(value) });
        match engine.control.set_selector(name, value) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Clears the global value for subsequent submissions.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_selector(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        match engine.control.clear_selector(name) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Adds or updates a post-fader send between two buses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_send(
    engine: *mut KokoroEngine,
    source_bus: u32,
    target_bus: u32,
    gain: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine
            .control
            .set_bus_send(BusId(source_bus), BusId(target_bus), gain)
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Saves the current mixer state as a named snapshot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_save_snapshot(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        match engine.control.save_snapshot(name) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Applies a saved snapshot by name.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_apply_snapshot(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        match engine.control.apply_snapshot(name) {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Removes a saved snapshot by name.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_remove_snapshot(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let name = ffi_try!(unsafe { required_str(name) });
        if engine.control.remove_snapshot(name) {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}

/// Schedules an event at an absolute sample position. Returns its handle (`0` on error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_schedule_event(
    engine: *mut KokoroEngine,
    name: *const c_char,
    at_sample: u64,
) -> u64 {
    submit_handle(|| {
        let engine = unsafe { engine_ref(engine) }.ok_or(KOKORO_ERR_NULL)?;
        let name = unsafe { required_str(name) }?;
        engine
            .control
            .schedule_event(name, at_sample)
            .map(|handle| handle.0)
            .map_err(map_audio_error)
    })
}

/// Registers a streaming asset from a file path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_file_streaming(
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
        let path = ffi_try!(unsafe { required_str(path) });
        match engine.control.load_asset_file_streaming(path) {
            Ok(id) => {
                unsafe { *out_asset_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Registers a streaming asset from memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_bytes_streaming(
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
        if !valid_byte_len(len) {
            return KOKORO_ERR_INVALID;
        }
        let key = ffi_try!(unsafe { required_str(key) });
        let extension = if extension.is_null() {
            None
        } else {
            Some(ffi_try!(unsafe { required_str(extension) }))
        };
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        match engine
            .control
            .load_asset_bytes_streaming(key, bytes, extension)
        {
            Ok(id) => {
                unsafe { *out_asset_id = id.0 };
                KOKORO_OK
            }
            Err(error) => map_audio_error(error),
        }
    })
}

/// Starts an asynchronous asset load from file. Returns a handle (`0` on error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_file_async(
    engine: *mut KokoroEngine,
    path: *const c_char,
) -> u64 {
    submit_handle(|| {
        let engine = unsafe { engine_ref(engine) }.ok_or(KOKORO_ERR_NULL)?;
        let path = unsafe { required_str(path) }?;
        engine
            .control
            .load_asset_file_async(path)
            .map(|handle| handle.raw())
            .map_err(map_audio_error)
    })
}

/// Starts an asynchronous asset load from memory. Returns a handle (`0` on error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_load_asset_bytes_async(
    engine: *mut KokoroEngine,
    key: *const c_char,
    data: *const u8,
    len: usize,
    extension: *const c_char,
) -> u64 {
    submit_handle(|| {
        let engine = unsafe { engine_ref(engine) }.ok_or(KOKORO_ERR_NULL)?;
        if data.is_null() {
            return Err(KOKORO_ERR_NULL);
        }
        if !valid_byte_len(len) {
            return Err(KOKORO_ERR_INVALID);
        }
        let key = unsafe { required_str(key) }?;
        let extension = if extension.is_null() {
            None
        } else {
            Some(unsafe { required_str(extension) }?)
        };
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        engine
            .control
            .load_asset_bytes_async(key, bytes, extension)
            .map(|handle| handle.raw())
            .map_err(map_audio_error)
    })
}

/// Polls an asynchronous load.
///
/// Returns `KOKORO_OK` and writes the asset id when ready,
/// `KOKORO_LOAD_PENDING` while still running, or a negative error code.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_poll_asset_load(
    engine: *mut KokoroEngine,
    handle: u64,
    out_asset_id: *mut u64,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_asset_id.is_null() {
            return KOKORO_ERR_NULL;
        }
        match engine
            .control
            .poll_asset_load(kokoro_engine::AssetLoadHandle(handle))
        {
            None => KOKORO_LOAD_PENDING,
            Some(Ok(id)) => {
                unsafe { *out_asset_id = id.0 };
                KOKORO_OK
            }
            Some(Err(error)) => map_audio_error(error),
        }
    })
}

/// Sets the asset memory budget in bytes. Pass a negative value for unlimited.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_memory_budget(
    engine: *mut KokoroEngine,
    budget_bytes: i64,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine) = unsafe { engine_ref(engine) } {
            engine.control.set_memory_budget(if budget_bytes < 0 {
                None
            } else {
                Some(budget_bytes as usize)
            });
        }
    }));
}

/// Returns current counted asset memory usage in bytes (`0` for null engine).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_memory_usage_bytes(engine: *mut KokoroEngine) -> u64 {
    catch_unwind(AssertUnwindSafe(|| match unsafe { engine_ref(engine) } {
        Some(engine) => engine.control.memory_usage_bytes() as u64,
        None => 0,
    }))
    .unwrap_or(0)
}

/// Releases an emitter. All pointer arguments follow the engine lifetime contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_destroy_emitter(
    engine: *mut KokoroEngine,
    emitter: u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        engine
            .control
            .destroy_emitter(EmitterId(emitter))
            .map(|_| KOKORO_OK)
            .unwrap_or_else(map_audio_error)
    })
}

/// Sets a parameter on one effect instance, addressed by insertion index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_effect_param_at(
    engine: *mut KokoroEngine,
    bus: u32,
    index: u32,
    param: *const c_char,
    value: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let param = ffi_try!(unsafe { required_str(param) });
        engine
            .control
            .set_bus_effect_param_at(BusId(bus), index as usize, param, value)
            .map(|_| KOKORO_OK)
            .unwrap_or_else(map_audio_error)
    })
}

fn add_voice_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    make_effect: impl FnOnce() -> Box<dyn kokoro_dsp::AudioEffect>,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine
            .control
            .add_voice_effect(VoiceHandle(voice), make_effect())
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

/// Adds a Gain effect to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_gain_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    gain: f32,
) -> i32 {
    add_voice_effect(engine, voice, || Box::new(Gain::new(gain)))
}

/// Adds a low-pass Biquad to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_lowpass_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    frequency: f32,
    q: f32,
) -> i32 {
    add_voice_effect(engine, voice, || Box::new(Biquad::low_pass(frequency, q)))
}

/// Adds a high-pass Biquad to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_highpass_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    frequency: f32,
    q: f32,
) -> i32 {
    add_voice_effect(engine, voice, || Box::new(Biquad::high_pass(frequency, q)))
}

/// Adds a Delay effect to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_delay_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    delay_ms: f32,
    feedback: f32,
    mix: f32,
) -> i32 {
    add_voice_effect(engine, voice, || {
        Box::new(Delay::new(delay_ms, feedback, mix))
    })
}

/// Adds a Limiter to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_limiter_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    threshold: f32,
) -> i32 {
    add_voice_effect(engine, voice, || Box::new(Limiter::new(threshold)))
}

/// Adds a Compressor to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_compressor_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
) -> i32 {
    add_voice_effect(engine, voice, || {
        Box::new(Compressor::new(threshold_db, ratio, attack_ms, release_ms))
    })
}

/// Adds a Reverb to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_reverb_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    room_size: f32,
    damping: f32,
    wet: f32,
    dry: f32,
    width: f32,
) -> i32 {
    add_voice_effect(engine, voice, || {
        Box::new(
            Reverb::new(room_size, damping, wet)
                .with_dry(dry)
                .with_width(width),
        )
    })
}

/// Adds a Chorus to a specific voice.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_voice_chorus_effect(
    engine: *mut KokoroEngine,
    voice: u64,
    rate_hz: f32,
    depth_ms: f32,
    delay_ms: f32,
    mix: f32,
) -> i32 {
    add_voice_effect(engine, voice, || {
        Box::new(Chorus::new(rate_hz, depth_ms, delay_ms, mix))
    })
}

/// Seeks a streaming voice to `position_seconds` from the source start.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_seek_voice(
    engine: *mut KokoroEngine,
    voice: u64,
    position_seconds: f32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        match engine
            .control
            .seek_voice(VoiceHandle(voice), position_seconds)
        {
            Ok(()) => KOKORO_OK,
            Err(error) => map_audio_error(error),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    // A test-only rendezvous keeps the first render inside the critical section.
    struct Rendezvous(Arc<Barrier>);
    impl kokoro_dsp::AudioEffect for Rendezvous {
        fn name(&self) -> &'static str {
            "rendezvous"
        }
        fn prepare(&mut self, _: &AudioConfig) {}
        fn reset(&mut self) {}
        fn process(&mut self, _: &mut kokoro_types::AudioBuffer, _: usize) {
            self.0.wait();
            self.0.wait();
        }
    }

    #[test]
    fn overlapping_render_returns_busy_without_writing() {
        let engine = unsafe { kokoro_engine_create(ptr::null()) };
        let barrier = Arc::new(Barrier::new(2));
        unsafe { &*engine }
            .control
            .add_bus_effect(BusId::MASTER, Box::new(Rendezvous(barrier.clone())))
            .unwrap();
        let addr = engine as usize;
        let first = std::thread::spawn(move || {
            let mut out = std::mem::MaybeUninit::<[f32; 2]>::uninit();
            let written = unsafe {
                kokoro_engine_render_interleaved(addr as *mut _, out.as_mut_ptr().cast(), 1)
            };
            assert_eq!(written, 1);
            assert_eq!(unsafe { out.assume_init() }, [0.0; 2]);
        });
        barrier.wait();
        let mut second = [1.0; 2];
        let status = unsafe { kokoro_engine_render_interleaved(engine, second.as_mut_ptr(), 1) };
        barrier.wait();
        first.join().unwrap();
        unsafe {
            kokoro_engine_destroy(engine);
        }
        assert_eq!(status, KOKORO_ERR_BUSY);
        assert_eq!(second, [1.0; 2]);
    }
}
