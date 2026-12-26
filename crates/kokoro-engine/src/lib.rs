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

mod command;
mod config;
mod control;
mod error;
mod event;
mod instance;
mod loader;
mod logic;
mod parameters;
mod plan;
mod renderer;
mod rng;
mod shared;
mod snapshot;
mod source;
mod stream;
mod voice;

pub use command::{LatePolicy, PlayOptions};
pub use config::{EngineConfig, default_engine_config};
pub use control::{AssetLoadHandle, BankUpdate, EngineControl};
pub use error::EngineError;
pub use event::{
    ClipDefinition, ConcurrencyMode, ConcurrencySettings, EventDefinition, LoopMode, RtpcBinding,
    RtpcTarget, SelectionMode, SpatialSettings, StateRequirement, SwitchRequirement,
};
pub use instance::{EventInstance, EventParameters, InstanceState};
pub use kokoro_assets::LoadMode;
pub use kokoro_types::{AudioObjectId, EventInstanceId, MixStateId};
pub use renderer::EngineRenderer;
pub use shared::{EngineStats, VoiceEvent, VoiceEventKind, VoiceRejectReason};
pub use snapshot::{BusSendState, BusState, EffectParamState, Snapshot};

use std::sync::{Arc, Mutex};

use rtrb::RingBuffer;

/// Creates a connected control/renderer pair.
///
/// The renderer must be moved to the audio thread (for example into a backend
/// callback) or driven synchronously by an offline renderer. The control half
/// can be cloned and shared on the control side.
pub fn create_engine(config: EngineConfig) -> Result<(EngineControl, EngineRenderer), EngineError> {
    build_engine(config, None)
}

/// Opt-in PCM loop virtualization. Pending and admitted voices share this limit.
#[derive(Clone, Copy, Debug)]
pub struct VoiceManagementConfig {
    pub max_logical_voices: usize,
}

/// Restart displaced decoded loops when a render slot opens.
pub fn create_engine_with_voice_management(
    config: EngineConfig,
    management: VoiceManagementConfig,
) -> Result<(EngineControl, EngineRenderer), EngineError> {
    build_engine(config, Some(management.max_logical_voices))
}

fn build_engine(
    config: EngineConfig,
    logical: Option<usize>,
) -> Result<(EngineControl, EngineRenderer), EngineError> {
    config.validate()?;
    let slots = logical.unwrap_or(config.max_voices);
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
    let (events, receive) = RingBuffer::new(capacity);
    let shared = Arc::new(shared::EngineShared::new(config.max_buses, logical));
    let logic_plan = Arc::new(plan::LogicPlanMailbox::new(slots * 2));
    let send = Arc::new(Mutex::new(send));
    let renderer = EngineRenderer::new(
        config.clone(),
        commands,
        send.clone(),
        shared.clone(),
        logic_plan.clone(),
        garbage,
        events,
    );
    let control = EngineControl::new(config, send, shared, logic_plan, collect, receive);
    Ok((control, renderer))
}
