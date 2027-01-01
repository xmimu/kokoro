use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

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
    /// Play clips in order, cycling back to the first permanently eligible clip.
    Sequential,
    /// Traverse eligible clips in an affine permutation with a new random offset each cycle.
    Shuffle,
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

/// Action when a voice is below the audibility threshold or exceeds real capacity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoicePolicy {
    /// Keep playing below the silence threshold; invalid for over-limit pressure.
    ContinueToPlay,
    /// Reject new requests and permanently finish admitted instances.
    Kill,
    /// Allow direct virtual start and retain the handle for later realization.
    Virtualize,
    /// Resolve to `Kill` for one-shot clips and `Virtualize` for loops.
    #[default]
    KillIfFiniteElseVirtual,
}

impl VoicePolicy {
    pub(crate) fn resolve(self, looping: bool) -> Self {
        match self {
            Self::KillIfFiniteElseVirtual if looping => Self::Virtualize,
            Self::KillIfFiniteElseVirtual => Self::Kill,
            other => other,
        }
    }
}

/// Source timeline position when a virtual voice returns to a real slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RealizePolicy {
    /// Select the default policy from the loop mode and source type.
    Auto,
    /// Restart the source from the beginning when realized.
    #[default]
    Restart,
    /// Resume from the frozen fractional cursor.
    Resume,
    /// Advance the source timeline using the engine clock while virtual.
    PlayFromElapsedTime,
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

/// Target property driven by a continuous parameter mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceParameterTarget {
    /// Multiplies the voice gain.
    Gain,
    /// Multiplies the voice pitch/playback rate.
    Pitch,
    /// Adds a stereo balance pan offset in `[-1, 1]`.
    Pan,
}

/// Voice mapping. Missing inputs do not participate.
pub type ParameterMapping = crate::control::automation::Mapping<VoiceParameterTarget>;
impl VoiceParameterTarget {
    pub(crate) fn bounds(self) -> (f32, f32) {
        match self {
            Self::Gain => (0., 16.),
            Self::Pitch => (0.01, 16.),
            Self::Pan => (-1., 1.),
        }
    }
}

/// Where a clip condition reads its selector at submission time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SelectorScope {
    /// First defined value wins: submission, object, then global.
    #[default]
    Inherited,
    /// Ignore local overrides, even when no global value is defined.
    GlobalOnly,
}

/// A discrete condition on one clip. All conditions must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectorRequirement {
    pub name: String,
    pub value: String,
    pub scope: SelectorScope,
}

impl SelectorRequirement {
    /// Returns the first invalid condition's original index and reason.
    pub fn validate_all(conditions: &[Self]) -> Result<(), (usize, &'static str)> {
        let mut seen = HashMap::new();
        for (index, r) in conditions.iter().enumerate() {
            if crate::parameters::ShortName::new(&r.name).is_none() {
                return Err((index, "selector name must be 1..=32 bytes"));
            }
            if crate::parameters::ShortName::new(&r.value).is_none() {
                return Err((index, "selector value must be 1..=32 bytes"));
            }
            if let Some(previous) = seen.insert((r.scope, &r.name), &r.value)
                && previous != &r.value
            {
                return Err((
                    index,
                    "contradictory selector requirements for the same name and scope",
                ));
            }
        }
        Ok(())
    }

    pub fn new(name: impl Into<String>, value: impl Into<String>, scope: SelectorScope) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            scope,
        }
    }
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
    /// Selector conditions evaluated once when submitting a play or schedule.
    pub selector_requirements: Vec<SelectorRequirement>,
    /// Loop start in asset frames (applies only when the event is looping).
    pub loop_start_frames: u64,
    /// Optional loop end in asset frames; `None` loops to the asset end.
    pub loop_end_frames: Option<u64>,
}

impl ClipDefinition {
    /// Check the half-open loop against a measured engine-rate duration.
    /// `None` leaves the upper bound to the decoder at EOF.
    pub fn validate_loop_region(
        &self,
        frames: Option<u64>,
    ) -> Result<(), (&'static str, &'static str)> {
        if self
            .loop_end_frames
            .is_some_and(|end| self.loop_start_frames >= end)
        {
            return Err((
                "loop_start_frames",
                "clip loop_start_frames must be < loop_end_frames",
            ));
        }
        if let Some(total) = frames {
            if self.loop_start_frames >= total {
                return Err((
                    "loop_start_frames",
                    "clip loop_start_frames is outside the asset",
                ));
            }
            if self.loop_end_frames.is_some_and(|end| end > total) {
                return Err((
                    "loop_end_frames",
                    "clip loop_end_frames is outside the asset",
                ));
            }
        }
        Ok(())
    }

    /// Check the same lookup order in runtime selection and offline probes.
    /// A local mismatch must not fall through to a matching global value.
    pub fn matches_conditions(
        &self,
        global: &HashMap<String, String>,
        object: Option<&HashMap<String, String>>,
        submission: Option<&HashMap<String, String>>,
    ) -> bool {
        self.selector_requirements.iter().all(|r| {
            let local = match r.scope {
                SelectorScope::Inherited => submission
                    .and_then(|m| m.get(&r.name))
                    .or_else(|| object.and_then(|m| m.get(&r.name))),
                SelectorScope::GlobalOnly => None,
            };
            local.or_else(|| global.get(&r.name)) == Some(&r.value)
        })
    }

    /// Creates a clip with weight `1.0`, volume `1.0` and pitch `1.0`.
    pub fn new(asset: Arc<AudioAsset>) -> Self {
        Self {
            asset,
            weight: 1.0,
            volume: 1.0,
            pitch: 1.0,
            selector_requirements: Vec::new(),
            loop_start_frames: 0,
            loop_end_frames: None,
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

    /// Matches the most local value at submission.
    pub fn with_selector(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.selector_requirements.push(SelectorRequirement::new(
            name,
            value,
            SelectorScope::Inherited,
        ));
        self
    }

    /// Matches only the global value at submission.
    pub fn with_global_selector(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.selector_requirements.push(SelectorRequirement::new(
            name,
            value,
            SelectorScope::GlobalOnly,
        ));
        self
    }

    /// Sets a loop region in asset frames (end `None` means asset end).
    pub fn with_loop_region(mut self, start_frames: u64, end_frames: Option<u64>) -> Self {
        self.loop_start_frames = start_frames;
        self.loop_end_frames = end_frames;
        self
    }
}

/// A data-driven audio event.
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
    /// Continuous parameter mappings applied to every voice of this event.
    pub parameter_mappings: Vec<ParameterMapping>,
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
    /// Directional rendering policy for positioned plays. Defaults to automatic.
    pub spatial_profile: crate::SpatialProfile,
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
    /// Minimum time between accepted plays of this event in milliseconds (`0` = no cooldown).
    pub cooldown_ms: f32,
    /// Optional Voice Management group used for a hard real-slot budget.
    pub voice_group: Option<u32>,
    /// Action when estimated audibility is at or below the virtualize threshold.
    pub below_threshold: VoicePolicy,
    /// Action when no real slot or group/radius budget is available.
    pub over_limit: VoicePolicy,
    /// Source position rule when a virtual voice is realized.
    pub on_realize: RealizePolicy,
    /// Maximum time a finite virtual voice may wait before termination.
    pub max_virtual_ms: Option<f32>,
}

impl EventDefinition {
    /// Creates a minimal event on `bus` with no clips.
    pub fn new(name: impl Into<String>, bus: BusId) -> Self {
        Self {
            id: EventId(0),
            name: name.into(),
            clips: Vec::new(),
            parameter_mappings: Vec::new(),
            bus,
            volume: 1.0,
            pitch: 1.0,
            loop_mode: LoopMode::Once,
            selection: SelectionMode::Random,
            concurrency: ConcurrencySettings::default(),
            priority: 128,
            spatial: SpatialSettings::default(),
            spatial_profile: crate::SpatialProfile::Auto,
            fade_in_ms: 0.0,
            fade_out_ms: 5.0,
            volume_randomization: 0.0,
            pitch_randomization: 0.0,
            cooldown_ms: 0.0,
            voice_group: None,
            below_threshold: VoicePolicy::default(),
            over_limit: VoicePolicy::default(),
            on_realize: RealizePolicy::Auto,
            max_virtual_ms: None,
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

    /// Adds a parameter mapping and returns the event for chaining.
    pub fn with_parameter_mapping(mut self, binding: ParameterMapping) -> Self {
        self.parameter_mappings.push(binding);
        self
    }

    /// Adds a parameter mapping in place.
    pub fn add_parameter_mapping(&mut self, binding: ParameterMapping) -> &mut Self {
        self.parameter_mappings.push(binding);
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

    pub fn with_voice_group(mut self, group: u32) -> Self {
        self.voice_group = Some(group);
        self
    }

    /// Sets the below-threshold voice policy.
    pub fn with_below_threshold(mut self, policy: VoicePolicy) -> Self {
        self.below_threshold = policy;
        self
    }

    /// Sets the over-limit voice policy.
    pub fn with_over_limit(mut self, policy: VoicePolicy) -> Self {
        self.over_limit = policy;
        self
    }

    /// Sets the source timeline rule used when a virtual voice is realized.
    pub fn with_on_realize(mut self, policy: RealizePolicy) -> Self {
        self.set_on_realize(policy);
        self
    }

    /// Sets the rule. `Auto` is resolved at registration once all clips are known.
    pub fn set_on_realize(&mut self, policy: RealizePolicy) {
        self.on_realize = policy;
    }

    /// Sets the finite virtual timeout in milliseconds.
    pub fn with_max_virtual_ms(mut self, max_virtual_ms: f32) -> Self {
        self.max_virtual_ms = Some(max_virtual_ms);
        self
    }

    /// Sets the preferred rendering profile. The global headphone switch and
    /// priority budget still apply. A position or emitter is required.
    pub fn with_spatial_profile(mut self, profile: crate::SpatialProfile) -> Self {
        self.spatial_profile = profile;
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

    /// Sets the minimum time between accepted plays in milliseconds.
    pub fn with_cooldown_ms(mut self, cooldown_ms: f32) -> Self {
        self.cooldown_ms = cooldown_ms;
        self
    }
}

/// A versioned runtime registration. Authoring data contains no live state.
pub(crate) struct RegisteredEvent {
    pub(crate) parameters: Vec<std::sync::atomic::AtomicU32>,
    pub(crate) definition: Arc<EventDefinition>,
    pub(crate) playback_state: Option<Arc<EventPlaybackState>>,
}

impl std::ops::Deref for RegisteredEvent {
    type Target = EventDefinition;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}

/// Lifetime follows the event and its remaining voices, including after unregister.
/// Only the renderer writes these fields; atomics keep EventDefinition Send + Sync.
#[derive(Debug, Default)]
pub(crate) struct EventPlaybackState {
    pub(crate) last_trigger: AtomicU64,
    pub(crate) triggered: AtomicBool,
}
