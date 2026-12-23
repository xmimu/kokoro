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
//!   and writes PCM. It never allocates, blocks, performs I/O or logs.
//! * `EngineShared` holds only atomics for statistics and the audio clock.
//!
//! Create the pair with [`create_engine`].

#![forbid(unsafe_code)]

mod command;
mod config;
mod control;
mod error;
mod event;
mod parameters;
mod renderer;
mod rng;
mod shared;
mod snapshot;
mod stream;
mod voice;

pub use command::PlayOptions;
pub use config::{EngineConfig, default_engine_config};
pub use control::{AssetLoadHandle, EngineControl};
pub use error::EngineError;
pub use event::{
    ClipDefinition, ConcurrencyMode, ConcurrencySettings, EventDefinition, LoopMode, RtpcBinding,
    RtpcTarget, SelectionMode, SpatialSettings, StateRequirement, SwitchRequirement,
};
pub use kokoro_assets::LoadMode;
pub use renderer::EngineRenderer;
pub use shared::EngineStats;
pub use snapshot::{BusSendState, BusState, EffectParamState, Snapshot};

use std::sync::Arc;

use crossbeam_queue::ArrayQueue;

use crate::command::AudioCommand;
use crate::renderer::Garbage;

/// Creates a connected control/renderer pair.
///
/// The renderer must be moved to the audio thread (for example into a backend
/// callback) or driven synchronously by an offline renderer. The control half
/// can be cloned and shared on the control side.
pub fn create_engine(config: EngineConfig) -> Result<(EngineControl, EngineRenderer), EngineError> {
    config.validate()?;
    let max_commands = config.max_commands.max(1);
    let commands = Arc::new(ArrayQueue::<AudioCommand>::new(max_commands));
    let garbage = Arc::new(ArrayQueue::<Garbage>::new(
        config.max_voices + max_commands + 16,
    ));
    let shared = Arc::new(shared::EngineShared::default());

    let renderer = EngineRenderer::new(
        config.clone(),
        commands.clone(),
        shared.clone(),
        garbage.clone(),
    );
    let control = EngineControl::new(config, commands, shared, garbage);
    Ok((control, renderer))
}
