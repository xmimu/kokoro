use std::sync::Arc;

use kokoro_dsp::AudioEffect;
use kokoro_spatial::{Listener, ReverbZone};
use kokoro_types::{BusId, EmitterId, VoiceHandle};

use crate::control::automation::BusUpdates;
use crate::parameters::ShortName;
use crate::stream::StreamHandle;
use crate::{AudioObjectId, EventInstanceId, event::RegisteredEvent, instance::InstanceData};

/// What to do when a scheduled play reaches the renderer after its deadline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LatePolicy {
    #[default]
    PlayImmediately,
    Skip,
    /// Skip elapsed source frames (decoded clips only).
    CatchUp,
    /// Move to the next absolute grid boundary, in sample frames.
    NextGrid(u64),
}

impl LatePolicy {
    /// Decode the shared C and Godot policy numbers. NextGrid needs a positive grid.
    pub fn from_code(code: u32, grid: u64) -> Option<Self> {
        match code {
            0 => Some(Self::PlayImmediately),
            1 => Some(Self::Skip),
            2 => Some(Self::CatchUp),
            3 if grid > 0 => Some(Self::NextGrid(grid)),
            _ => None,
        }
    }
}

/// Optional overrides for a single play request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayOptions {
    /// Initial user volume multiplier. Defaults to `1.0`.
    pub volume: f32,
    /// Pitch multiplier applied on top of event/clip pitch. Defaults to `1.0`.
    pub pitch: f32,
    /// If set, the voice follows this emitter's position.
    pub emitter: Option<EmitterId>,
    /// Fixed world-space position for this voice.
    pub position: Option<[f32; 3]>,
    /// Overrides the event's target bus.
    pub bus: Option<BusId>,
    /// Overrides the event's priority.
    pub priority: Option<u8>,
    /// Override the event profile. None inherits the event, including on scheduled plays.
    pub spatial_profile: Option<crate::SpatialProfile>,
}

impl Default for PlayOptions {
    fn default() -> Self {
        Self {
            volume: 1.0,
            pitch: 1.0,
            emitter: None,
            position: None,
            bus: None,
            priority: None,
            spatial_profile: None,
        }
    }
}

impl PlayOptions {
    /// Creates default play options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the initial user volume.
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    /// Sets the pitch multiplier.
    pub fn with_pitch(mut self, pitch: f32) -> Self {
        self.pitch = pitch;
        self
    }

    /// Attaches the voice to a moving emitter.
    pub fn on_emitter(mut self, emitter: EmitterId) -> Self {
        self.emitter = Some(emitter);
        self
    }

    /// Places the voice at a fixed world-space position.
    pub fn at_position(mut self, position: [f32; 3]) -> Self {
        self.position = Some(position);
        self
    }

    /// Overrides the target bus.
    pub fn on_bus(mut self, bus: BusId) -> Self {
        self.bus = Some(bus);
        self
    }

    /// Overrides the event's rendering profile for this play.
    pub fn with_spatial_profile(mut self, profile: crate::SpatialProfile) -> Self {
        self.spatial_profile = Some(profile);
        self
    }

    /// Overrides the voice priority.
    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = Some(priority);
        self
    }
}

/// Commands sent from the control thread to the audio thread.
///
/// Every variant is fixed-size or carries `Arc`/`Box` ownership, so the command
/// queue never allocates and is safe to use across the thread boundary.
pub(crate) enum AudioCommand {
    SetMotionConfig(kokoro_spatial::MotionConfig),
    ProbeMotion(Option<VoiceHandle>),
    SetListeners(crate::spatial::Listeners),
    Environments(Box<[crate::EnvironmentZone]>),
    SetReverbZones(BusId, Box<[ReverbZone]>),
    SetDirectivity(EmitterId, Option<crate::spatial::Cone>),
    SetAirAbsorption(EmitterId, [f32; 3]),
    SetOcclusion(
        EmitterId,
        usize,
        crate::Occlusion,
        f32,
        crate::spatial::Spectrum,
    ),
    SetBinaural(Option<crate::binaural::PreparedBinaural>),
    SetAttenuationPosition(Option<[f32; 3]>),
    EmitterBatch(Box<[(EmitterId, [f32; 3])]>),
    SetUserGain(BusId, f32),
    SetResamplingQuality(crate::source::PreparedQuality),
    SetMix(Box<crate::control::mix::MixUpdate>),
    DestroyObject(AudioObjectId),
    StopInstance(EventInstanceId),
    ObjectImportance(AudioObjectId, i16),

    Parameters(Box<crate::instance::ParameterBatch>),
    ApplyMixPlan(Box<crate::control::routing::MixPlan>),
    SetBusAutomation(BusUpdates),
    SetBusEffectBypass {
        bus: BusId,
        index: usize,
        bypass: bool,
        fade_ms: f32,
    },
    RemoveEmitter(EmitterId),
    RemoveBusSend {
        bus: BusId,
        target: BusId,
    },
    SetBusEffectParamAt {
        smoothing_ms: f32,
        bus: BusId,
        index: usize,
        param: ShortName,
        value: f32,
    },
    Music(Vec<crate::music::PreparedTrack>),
    Play {
        handle: VoiceHandle,
        event: Arc<RegisteredEvent>,
        instance: Option<Box<InstanceData>>,
        options: PlayOptions,
        stream: Option<StreamHandle>,
        preselected_clip: Option<usize>,
        scheduled_at: Option<u64>,
        late: LatePolicy,
    },
    Stop {
        handle: VoiceHandle,
        fade_ms: Option<f32>,
    },
    SetPaused {
        handle: VoiceHandle,
        paused: bool,
    },
    SetVoiceVolume {
        handle: VoiceHandle,
        volume: f32,
    },
    SetVoicePitch {
        handle: VoiceHandle,
        pitch: f32,
    },
    SetVoiceSpatialProfile {
        handle: VoiceHandle,
        profile: Option<crate::SpatialProfile>,
    },
    SetVoicePosition {
        handle: VoiceHandle,
        position: [f32; 3],
    },
    SetVoiceVirtual {
        handle: VoiceHandle,
        virtualized: bool,
    },
    StopAll {
        fade_ms: Option<f32>,
    },
    AddBus {
        id: BusId,
        name: Arc<str>,
        parent: Option<BusId>,
        routes: Option<Box<kokoro_mixer::PreparedRouting>>,
    },
    SetBusVolume {
        smoothing_ms: f32,
        bus: BusId,
        volume: f32,
    },
    SetBusMute {
        bus: BusId,
        muted: bool,
    },
    SetBusSolo {
        bus: BusId,
        solo: bool,
    },
    AddBusEffect {
        bus: BusId,
        effect: Box<dyn AudioEffect>,
        routes: Option<Box<kokoro_mixer::PreparedRouting>>,
    },
    SetBusSend {
        smoothing_ms: f32,
        bus: BusId,
        target: BusId,
        gain: f32,
    },
    AddVoiceEffect {
        handle: VoiceHandle,
        effect: Box<dyn AudioEffect>,
    },
    SeekStream {
        handle: VoiceHandle,
        target_frame: u64,
        stream: StreamHandle,
    },
    SeekManaged(VoiceHandle, u64),
    RestoreStream {
        handle: VoiceHandle,
        generation: u64,
        target_frame: u64,
        stream: StreamHandle,
    },
    SetParameter {
        name: ShortName,
        value: Option<f32>,
        updates: BusUpdates,
    },
    SetListener {
        listener: Listener,
        velocity: [f32; 3],
    },
    SetEmitterPosition {
        emitter: EmitterId,
        position: [f32; 3],
        velocity: [f32; 3],
    },
}

impl AudioCommand {
    pub(crate) fn lifecycle(&self) -> bool {
        matches!(
            self,
            Self::Stop { .. }
                | Self::StopAll { .. }
                | Self::SetPaused { .. }
                | Self::RemoveEmitter(_)
                | Self::StopInstance(_)
                | Self::DestroyObject(_)
        )
    }

    /// Commands that change object state observable by a logic plan.
    pub(crate) fn changes_objects(&self) -> bool {
        matches!(self, Self::DestroyObject(_) | Self::ObjectImportance(..))
            || matches!(self,Self::Parameters(b) if matches!(b.scope,crate::instance::ParameterScope::Object(_)))
    }

    /// Commands that change the bus/send graph or mix routing.
    pub(crate) fn changes_routes(&self) -> bool {
        matches!(
            self,
            Self::AddBus { .. }
                | Self::Environments(..)
                | Self::SetReverbZones(..)
                | Self::SetUserGain(..)
                | Self::SetMix(_)
                | Self::SetBusVolume { .. }
                | Self::SetBusMute { .. }
                | Self::SetBusSolo { .. }
                | Self::AddBusEffect { .. }
                | Self::SetBusSend { .. }
                | Self::RemoveBusSend { .. }
                | Self::SetBusEffectParamAt { .. }
                | Self::ApplyMixPlan(_)
                | Self::SetBusAutomation(_)
                | Self::SetBusEffectBypass { .. }
        ) || matches!(self, Self::SetParameter { updates, .. } if !updates.is_empty())
    }
}
