//! Kokoro's realtime audio runtime.
//!
//! # Architecture
//!
//! The engine is split into two halves with different threads and ownership:
//!
//! * [`EngineControl`] is used by the game / control thread. It owns asset and
//!   event registries, allocates handles and sends commands through a lock-free
//!   bounded queue.
//! * [`EngineRenderer`] is owned exclusively by the audio thread (or by an
//!   offline renderer). It consumes commands, renders voices, runs the mixer
//!   and writes PCM. Device callback entry points never allocate, block,
//!   perform I/O or log. Offline export can wait for decoder input.
//! * `EngineShared` holds only atomics for statistics and the audio clock.
//!
//! Create the pair with [`create_engine`].

#![forbid(unsafe_code)]

mod binaural;
mod command;
mod config;
mod control;
mod environment;
mod error;
mod event;
mod instance;
mod loader;
mod music;
pub use music::{
    Blend, MusicCue, MusicGroup, MusicRole, MusicTrack, Quantization, TempoMap, TempoPoint,
};
mod motion;
pub use motion::{MotionSample, SpatialReason};
mod logic;
mod parameters;
mod plan;
mod renderer;
mod rng;
mod shared;
mod snapshot;
mod source;
pub use environment::EnvironmentZone;
mod spatial;
mod stream;
mod voice;

pub use binaural::{BinauralStats, DEFAULT_BINAURAL_TAP_BUDGET, SpatialProfile};
pub use command::{LatePolicy, PlayOptions};
pub use config::{EngineConfig, default_engine_config};
pub use control::automation::{
    BusParameterMapping, BusParameterTarget, ParameterCurve, ParameterOperation,
};
pub use control::diagnostics::{
    DiagnosticStats, LOG_TEXT_BYTES, LogCategory, LogCode, LogFilter, LogLevel, LogRecord,
};
pub use control::trace::{MAX_TRACE_CAPACITY, TraceStats};
pub use control::{AssetLoadHandle, BankDiagnostic, BankUpdate, EngineControl};
pub use error::EngineError;
pub use event::{
    ClipDefinition, ConcurrencyMode, ConcurrencySettings, EventDefinition, LoopMode,
    ParameterMapping, RealizePolicy, SelectionMode, SelectorRequirement, SelectorScope,
    SpatialSettings, VoiceParameterTarget, VoicePolicy,
};
pub use instance::ParameterScope;
pub use instance::{EventInstance, EventParameters, InstanceState};
pub use kokoro_assets::LoadMode;
pub use kokoro_mixer::{Detector, Dynamics, Sidechain};
pub use kokoro_types::{AudioObjectId, EventInstanceId, MixLayerId};
pub use renderer::EngineRenderer;
pub use shared::{
    DeviceErrors, EngineStats, VoiceEvent, VoiceEventKind, VoiceManagementDiagnostics,
    VoiceRejectReason, VoiceTrace, VoiceTransitionCause,
};
pub use snapshot::{BusSendState, BusState, EffectParamState, Snapshot};
pub use source::ResamplingQuality;
pub use spatial::{Directivity, MAX_REVERB_ZONES, Occlusion, Propagation};

use std::sync::Arc;

use rtrb::RingBuffer;

/// Creates a connected control/renderer pair.
///
/// The renderer must be moved to the audio thread (for example into a backend
/// callback) or driven synchronously by an offline renderer. The control half
/// can be cloned and shared on the control side.
pub fn create_engine(config: EngineConfig) -> Result<(EngineControl, EngineRenderer), EngineError> {
    build_engine(config, None)
}

/// Opt-in loop virtualization. Pending and admitted voices share this limit.
#[derive(Clone, Debug)]
pub struct VoiceManagementConfig {
    pub max_logical_voices: usize,
    pub virtualize_below_db: f32,
    pub realize_above_db: f32,
    pub virtualize_fade_ms: f32,
    pub realize_fade_ms: f32,
    pub evaluation_interval_ms: f32,
    pub groups: Vec<VoiceGroupBudget>,
    /// Fixed spatial hash bucket count for max-within-radius queries.
    pub radius_buckets: usize,
    /// Maximum entries stored in one spatial bucket before work is deferred.
    pub radius_bucket_capacity: usize,
    /// Maximum neighbor checks per group per internal block, shared by
    /// admission, movement, handoff and recovery.
    pub max_radius_checks: usize,
}

impl VoiceManagementConfig {
    pub fn new(max_logical_voices: usize) -> Self {
        Self {
            max_logical_voices,
            virtualize_below_db: -60.0,
            realize_above_db: -54.0,
            virtualize_fade_ms: 0.0,
            realize_fade_ms: 5.0,
            evaluation_interval_ms: 20.0,
            groups: Vec::new(),
            radius_buckets: {
                let requested = max_logical_voices.saturating_mul(2);
                if requested == 0 || requested >= 8192 {
                    8192
                } else {
                    requested.next_power_of_two().max(64)
                }
            },
            radius_bucket_capacity: 16,
            max_radius_checks: max_logical_voices.saturating_mul(32).max(4096),
        }
    }
}

/// Per-group hard real-slot budget and optional spatial neighborhood limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceGroupBudget {
    pub id: u32,
    pub max_real_voices: usize,
    pub reserved_real_voices: usize,
    pub max_within_radius: Option<MaxWithinRadius>,
}

impl VoiceGroupBudget {
    pub fn new(id: u32, max_real_voices: usize) -> Self {
        Self {
            id,
            max_real_voices,
            reserved_real_voices: 0,
            max_within_radius: None,
        }
    }

    pub fn with_reserved_real_voices(mut self, reserved: usize) -> Self {
        self.reserved_real_voices = reserved;
        self
    }

    pub fn with_max_within_radius(mut self, radius: f32, max_count: usize) -> Self {
        self.max_within_radius = Some(MaxWithinRadius { radius, max_count });
        self
    }
}

/// Limits same-group real voices found within `radius` of each source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaxWithinRadius {
    pub radius: f32,
    pub max_count: usize,
}

/// Restart displaced decoded loops and resume streaming loops asynchronously.
/// Call [`EngineControl::maintain`] regularly to service stream handoffs.
pub fn create_engine_with_voice_management(
    config: EngineConfig,
    management: VoiceManagementConfig,
) -> Result<(EngineControl, EngineRenderer), EngineError> {
    if !management.virtualize_below_db.is_finite()
        || !management.realize_above_db.is_finite()
        || !management.virtualize_fade_ms.is_finite()
        || management.virtualize_fade_ms < 0.0
        || !management.realize_fade_ms.is_finite()
        || management.realize_fade_ms < 0.0
        || !management.evaluation_interval_ms.is_finite()
        || management.evaluation_interval_ms <= 0.0
        || management.virtualize_below_db >= management.realize_above_db
        || management.radius_buckets == 0
        // Each bucket requires a head and a load counter.
        || std::alloc::Layout::array::<[u32; 2]>(management.radius_buckets).is_err()
        || management.radius_bucket_capacity == 0
        || management.max_radius_checks == 0
        || management.groups.iter().any(|group| {
            group.max_real_voices == 0
                || group.reserved_real_voices > group.max_real_voices
                || group.max_within_radius.is_some_and(|limit| {
                    !limit.radius.is_finite() || limit.radius <= 0.0 || limit.max_count == 0
                })
        })
        || management
            .groups
            .iter()
            .try_fold(0usize, |sum, group| {
                sum.checked_add(group.reserved_real_voices)
            })
            .is_none_or(|reserved| reserved > config.max_voices)
        || management
            .groups
            .iter()
            .enumerate()
            .any(|(i, group)| management.groups[..i].iter().any(|g| g.id == group.id))
    {
        return Err(EngineError::InvalidConfig(
            "invalid voice management policy",
        ));
    }
    build_engine(config, Some(management))
}

fn build_engine(
    config: EngineConfig,
    management: Option<VoiceManagementConfig>,
) -> Result<(EngineControl, EngineRenderer), EngineError> {
    config.validate()?;
    let slots = management
        .as_ref()
        .map_or(config.max_voices, |m| m.max_logical_voices);
    if slots < config.max_voices || slots > u32::MAX as usize || slots > usize::MAX / 2 {
        return Err(EngineError::InvalidConfig("invalid logical voice capacity"));
    }
    let pools = config.clone().with_max_voices(slots);
    pools.validate()?;
    let capacity = config.max_commands + slots + 16;
    let (send, commands) = RingBuffer::new(config.max_commands + config.lifecycle_reserve());
    // Keep room for all effects + event + stream of each active voice, twice:
    // StopAll may retire a full pool, then rendering may finish the next pool.
    let (garbage, collect) = RingBuffer::new(pools.garbage_capacity());
    let (events, receive) = control::trace::trace_queues(capacity);
    let shared = Arc::new(shared::EngineShared::new(config.max_buses, management));
    let logic_plan = Arc::new(plan::LogicPlanMailbox::new(slots * 2));
    let control = EngineControl::new(
        config.clone(),
        send,
        shared.clone(),
        logic_plan.clone(),
        collect,
        receive,
    );
    let renderer = EngineRenderer::new(
        config,
        commands,
        control.renderer_shutdown(),
        shared,
        logic_plan,
        garbage,
        events,
    );
    Ok((control, renderer))
}
