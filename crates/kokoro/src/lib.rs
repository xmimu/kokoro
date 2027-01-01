//! # Kokoro
//!
//! Kokoro (心, Japanese for "heart") is a Rust game audio middleware inspired
//! by FMOD Core and Wwise. It includes an engine-independent runtime, a CPAL
//! standalone backend and an offline renderer. The [Godot 4 adapter](https://github.com/xmimu/kokoro-godot)
//! is distributed separately.
//!
//! ## Quick start
//!
//! ```no_run
//! use kokoro::prelude::*;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let config = EngineConfig::new(AudioConfig::stereo_48k());
//! let (control, mut renderer) = create_engine(config)?;
//!
//! // Load an asset and create an event.
//! let asset_id = control.load_asset_file("boom.ogg")?;
//! let asset = control.asset(asset_id).unwrap();
//! let event = EventDefinition::new("SFX.Boom", BusId::MASTER)
//!     .with_clip(ClipDefinition::new(asset));
//! control.register_event(event)?;
//!
//! // Play it; the renderer produces PCM.
//! control.play_event("SFX.Boom")?;
//! let mut pcm = vec![0.0_f32; 1024 * 2];
//! renderer.render_interleaved(&mut pcm);
//! # Ok(())
//! # }
//! ```
//!
//! ## Module layout
//!
//! * [`engine`] — control/renderer split, events, voices, commands
//! * [`dsp`] — realtime-safe effects
//! * [`mixer`] — buses, routing, volume/mute/solo
//! * [`assets`] / [`decoder`] — decoding and asset sharing
//! * [`spatial`] — attenuation and stereo panning
//! * [`backend`] — CPAL and offline output
//! * [`types`] — identifiers and planar audio buffers

#![forbid(unsafe_code)]

pub use kokoro_assets as assets;
pub use kokoro_backend as backend;
pub use kokoro_decoder as decoder;
pub use kokoro_dsp as dsp;
pub use kokoro_engine as engine;
pub use kokoro_mixer as mixer;
pub use kokoro_spatial as spatial;
pub use kokoro_types as types;

/// Version of the Kokoro workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Commonly used types and functions.
pub mod prelude {
    pub use crate::assets::{
        AssetManager, AssetSource, AudioAsset, AudioMetadata, LoadMode, StreamingSource,
    };
    pub use crate::dsp::{
        AudioEffect, Biquad, Chorus, Compressor, Delay, EffectChain, EqBand, EqKind, FilterKind,
        Gain, Limiter, Pan, ParametricEq, Reverb, TruePeakLimiter,
    };
    pub use crate::engine::{
        AssetLoadHandle, AudioObjectId, BankDiagnostic, BankUpdate, Blend, BusParameterMapping,
        BusParameterTarget, BusSendState, ClipDefinition, ConcurrencyMode, ConcurrencySettings,
        DEFAULT_BINAURAL_TAP_BUDGET, Detector, DiagnosticStats, Directivity, Dynamics,
        EngineConfig, EngineControl, EngineError, EngineRenderer, EngineStats, EventDefinition,
        EventInstance, EventInstanceId, EventParameters, InstanceState, LatePolicy, LogCategory,
        LogCode, LogFilter, LogLevel, LogRecord, LoopMode, MAX_REVERB_ZONES, MaxWithinRadius,
        MixLayerId, MusicCue, MusicGroup, MusicRole, MusicTrack, Occlusion, ParameterCurve,
        ParameterMapping, ParameterOperation, ParameterScope, PlayOptions, Propagation,
        Quantization, RealizePolicy, ResamplingQuality, SelectionMode, SelectorRequirement,
        SelectorScope, Sidechain, SpatialProfile, SpatialSettings, TempoMap, TempoPoint,
        TraceStats, VoiceEvent, VoiceEventKind, VoiceGroupBudget, VoiceManagementConfig,
        VoiceManagementDiagnostics, VoiceParameterTarget, VoicePolicy, VoiceRejectReason,
        VoiceTrace, VoiceTransitionCause, create_engine, create_engine_with_voice_management,
        default_engine_config,
    };
    pub use crate::mixer::{BusMeter, MAX_GROUP_LATENCY, RoutingPlan};
    pub use crate::spatial::{
        AttenuationCurve, AttenuationModel, BinauralMode, HrirBank, HrirDirection, Listener,
        MAX_HRIR_DIRECTIONS, MAX_HRIR_TAPS, MAX_LISTENERS, ReverbZone, SpatialConfig,
        SpatialListener, SpatialMix, SpatialOutput, spatialize, spatialize_from,
        spatialize_listeners,
    };
    pub use crate::types::{
        AssetId, AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle,
    };
}
