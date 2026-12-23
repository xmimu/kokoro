use std::sync::Arc;

use kokoro_assets::AudioAsset;
use kokoro_spatial::SpatialConfig;
use kokoro_types::{BusId, EventId};

/// How an event chooses among its clips when played.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SelectionMode {
    /// Always play the first clip.
    Single,
    /// Choose a clip uniformly at random.
    #[default]
    Random,
    /// Choose a clip randomly with probability proportional to `weight`.
    WeightedRandom,
}

/// Loop behavior of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LoopMode {
    /// Play once and finish.
    #[default]
    Once,
    /// Loop the whole asset until stopped.
    Loop,
}

/// What to do when an event reaches its concurrency limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ConcurrencyMode {
    /// Reject the new play request.
    #[default]
    Reject,
    /// Stop the oldest instance of the event and start the new one.
    StealOldest,
}

/// Per-event concurrency settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConcurrencySettings {
    /// Maximum simultaneous instances of this event. `0` means unlimited.
    pub max_instances: u32,
    /// Behavior at the limit.
    pub mode: ConcurrencyMode,
}

impl Default for ConcurrencySettings {
    fn default() -> Self {
        Self {
            max_instances: 0,
            mode: ConcurrencyMode::Reject,
        }
    }
}

/// Spatialization settings for an event.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpatialSettings {
    /// Enables spatialization when a play request supplies a position or emitter.
    pub enabled: bool,
    /// Distance attenuation and gain configuration.
    pub config: SpatialConfig,
}

/// One playable clip inside an [`EventDefinition`].
///
/// A clip owns a strong reference to its decoded asset, so assets stay alive
/// for as long as any event referencing them exists.
#[derive(Clone, Debug)]
pub struct ClipDefinition {
    /// Decoded asset at the engine sample rate.
    pub asset: Arc<AudioAsset>,
    /// Selection weight for [`SelectionMode::WeightedRandom`].
    pub weight: f32,
    /// Linear volume multiplier for this clip.
    pub volume: f32,
    /// Pitch multiplier for this clip.
    pub pitch: f32,
}

impl ClipDefinition {
    /// Creates a clip with weight `1.0`, volume `1.0` and pitch `1.0`.
    pub fn new(asset: Arc<AudioAsset>) -> Self {
        Self {
            asset,
            weight: 1.0,
            volume: 1.0,
            pitch: 1.0,
        }
    }

    /// Sets the selection weight.
    pub fn with_weight(mut self, weight: f32) -> Self {
        self.weight = weight;
        self
    }

    /// Sets the clip volume.
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    /// Sets the clip pitch.
    pub fn with_pitch(mut self, pitch: f32) -> Self {
        self.pitch = pitch;
        self
    }
}

/// A data-driven audio event, analogous to an FMOD event or Wwise event.
///
/// An event describes *what* to play: a set of clips, selection strategy,
/// routing, concurrency and spatial settings. Each play creates an independent
/// voice (event instance) on the audio thread.
#[derive(Clone, Debug)]
pub struct EventDefinition {
    /// Identifier assigned by [`crate::EngineControl::register_event`].
    pub id: EventId,
    /// Unique event name, for example `SFX.Gun.Fire`.
    pub name: String,
    /// Clips that can be selected when the event plays.
    pub clips: Vec<ClipDefinition>,
    /// Target bus. Defaults to the master bus.
    pub bus: BusId,
    /// Linear volume applied to the event.
    pub volume: f32,
    /// Pitch multiplier applied to the event.
    pub pitch: f32,
    /// Loop behavior.
    pub loop_mode: LoopMode,
    /// Clip selection mode.
    pub selection: SelectionMode,
    /// Concurrency settings.
    pub concurrency: ConcurrencySettings,
    /// Voice priority. Higher values survive voice stealing longer.
    pub priority: u8,
    /// Spatialization settings.
    pub spatial: SpatialSettings,
    /// Fade-in time in milliseconds. `0` disables fade-in.
    pub fade_in_ms: f32,
    /// Default fade-out time in milliseconds when stopped. `0` stops abruptly.
    pub fade_out_ms: f32,
    /// Random volume variation in `[0, 1]`. The final factor is uniform in
    /// `[1 - r, 1 + r]`.
    pub volume_randomization: f32,
    /// Random pitch variation in semitones, uniform in `[-r, +r]`.
    pub pitch_randomization: f32,
}

impl EventDefinition {
    /// Creates a minimal event on `bus` with no clips.
    pub fn new(name: impl Into<String>, bus: BusId) -> Self {
        Self {
            id: EventId(0),
            name: name.into(),
            clips: Vec::new(),
            bus,
            volume: 1.0,
            pitch: 1.0,
            loop_mode: LoopMode::Once,
            selection: SelectionMode::Random,
            concurrency: ConcurrencySettings::default(),
            priority: 128,
            spatial: SpatialSettings::default(),
            fade_in_ms: 0.0,
            fade_out_ms: 5.0,
            volume_randomization: 0.0,
            pitch_randomization: 0.0,
        }
    }

    /// Adds a clip and returns the event for chaining.
    pub fn with_clip(mut self, clip: ClipDefinition) -> Self {
        self.clips.push(clip);
        self
    }

    /// Adds a clip in place.
    pub fn add_clip(&mut self, clip: ClipDefinition) -> &mut Self {
        self.clips.push(clip);
        self
    }

    /// Sets the event volume.
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = volume;
        self
    }

    /// Sets the event pitch.
    pub fn with_pitch(mut self, pitch: f32) -> Self {
        self.pitch = pitch;
        self
    }

    /// Sets the loop mode.
    pub fn with_loop_mode(mut self, loop_mode: LoopMode) -> Self {
        self.loop_mode = loop_mode;
        self
    }

    /// Sets the clip selection mode.
    pub fn with_selection(mut self, selection: SelectionMode) -> Self {
        self.selection = selection;
        self
    }

    /// Sets the concurrency settings.
    pub fn with_concurrency(mut self, max_instances: u32, mode: ConcurrencyMode) -> Self {
        self.concurrency = ConcurrencySettings {
            max_instances,
            mode,
        };
        self
    }

    /// Sets the voice priority.
    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Enables spatialization with the given configuration.
    pub fn with_spatial(mut self, config: SpatialConfig) -> Self {
        self.spatial = SpatialSettings {
            enabled: true,
            config,
        };
        self
    }

    /// Sets fade-in and fade-out times in milliseconds.
    pub fn with_fades(mut self, fade_in_ms: f32, fade_out_ms: f32) -> Self {
        self.fade_in_ms = fade_in_ms;
        self.fade_out_ms = fade_out_ms;
        self
    }

    /// Sets volume and pitch randomization.
    pub fn with_randomization(
        mut self,
        volume_randomization: f32,
        pitch_randomization_semitones: f32,
    ) -> Self {
        self.volume_randomization = volume_randomization;
        self.pitch_randomization = pitch_randomization_semitones;
        self
    }

    /// Sets the target bus.
    pub fn with_bus(mut self, bus: BusId) -> Self {
        self.bus = bus;
        self
    }
}
