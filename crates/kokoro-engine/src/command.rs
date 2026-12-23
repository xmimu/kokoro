use std::sync::Arc;

use kokoro_dsp::AudioEffect;
use kokoro_spatial::Listener;
use kokoro_types::{BusId, EmitterId, VoiceHandle};

use crate::EventDefinition;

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

    /// Overrides the voice priority.
    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = Some(priority);
        self
    }
}

const SHORT_NAME_MAX: usize = 32;

/// Fixed-size inline UTF-8 name used in commands so the audio thread never
/// frees heap strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShortName {
    bytes: [u8; SHORT_NAME_MAX],
    len: u8,
}

impl ShortName {
    pub(crate) fn new(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        if bytes.is_empty() || bytes.len() > SHORT_NAME_MAX {
            return None;
        }
        let mut buffer = [0_u8; SHORT_NAME_MAX];
        buffer[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            bytes: buffer,
            len: bytes.len() as u8,
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
}

/// Commands sent from the control thread to the audio thread.
///
/// Every variant is fixed-size or carries `Arc`/`Box` ownership, so the command
/// queue never allocates and is safe to use across the thread boundary.
pub(crate) enum AudioCommand {
    Play {
        handle: VoiceHandle,
        event: Arc<EventDefinition>,
        options: PlayOptions,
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
    SetVoicePosition {
        handle: VoiceHandle,
        position: [f32; 3],
    },
    StopAll {
        fade_ms: Option<f32>,
    },
    AddBus {
        id: BusId,
        name: Arc<str>,
        parent: Option<BusId>,
    },
    SetBusVolume {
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
    },
    SetBusEffectParam {
        bus: BusId,
        effect: ShortName,
        param: ShortName,
        value: f32,
    },
    SetListener {
        listener: Listener,
    },
    SetEmitterPosition {
        emitter: EmitterId,
        position: [f32; 3],
    },
}
