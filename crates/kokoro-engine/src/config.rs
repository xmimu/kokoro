use kokoro_types::AudioConfig;

use crate::EngineError;

/// Configuration for a Kokoro engine instance.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineConfig {
    /// Audio format. Must match the backend output format.
    pub audio: AudioConfig,
    /// Initial host log filter, independent of detailed playback capture.
    pub log_filter: crate::LogFilter,
    /// Maximum simultaneous render slots. Pending capacity defaults to this
    /// value and uses `max_logical_voices` in managed mode.
    pub max_voices: usize,
    /// Maximum number of mixer buses including the master bus.
    pub max_buses: usize,
    /// Maximum number of effects per bus.
    pub max_effects_per_bus: usize,
    /// Maximum number of send routes per bus.
    pub max_sends_per_bus: usize,
    /// Maximum number of effects per voice.
    pub max_effects_per_voice: usize,
    /// Maximum total resident bytes for per-voice effects.
    pub max_effect_memory_bytes: usize,
    /// Ordinary command capacity, excluding additional reserved lifecycle slots.
    pub max_commands: usize,
    /// Maximum number of spatial emitters tracked by the renderer.
    pub max_emitters: usize,
    /// Maximum number of global parameters.
    pub max_parameters: usize,
    /// Maximum selector keys in each scope (global, per object, per submission).
    pub max_selectors: usize,
    /// Maximum number of registered stateful events (sequential/shuffle/cooldown).
    pub max_event_states: usize,
}

impl EngineConfig {
    // Extra physical space at the end of the same FIFO: stops cannot overtake
    // their Play, and a full block of continuous updates cannot crowd them out.
    pub(crate) fn lifecycle_reserve(&self) -> usize {
        (self.max_commands / 4).min(self.max_voices.saturating_add(1))
    }

    pub(crate) fn retirement_reserve(&self) -> usize {
        // An active and a pending pool. Each slot can own an event, a stream,
        // an instance context and a full chain of effects.
        2 * self.max_voices * (self.max_effects_per_voice + 3)
    }
    pub(crate) fn garbage_capacity(&self) -> usize {
        // Arithmetic checked during validate().
        2 * self.retirement_reserve() + self.max_commands + self.lifecycle_reserve() + 32
    }
    pub(crate) fn instance_capacity(&self) -> usize {
        // Non-terminal instances are always retained; terminal ones are evicted
        // FIFO once the registry reaches this bound.
        self.max_voices
            .saturating_mul(2)
            .saturating_add(self.max_commands)
            .saturating_add(self.lifecycle_reserve())
            .saturating_add(32)
    }
    /// Creates a configuration with sensible defaults for `audio`.
    ///
    /// Defaults: 128 voices, 64 buses, 8 effects and 4 sends per bus, 4 effects per voice, 1024 queued
    /// commands, 256 emitters, 64 each for parameters and selectors, 2048 event state slots.
    pub fn new(audio: AudioConfig) -> Self {
        Self {
            audio,
            log_filter: Default::default(),
            max_voices: 128,
            max_buses: 64,
            max_effects_per_bus: 8,
            max_sends_per_bus: 4,
            max_effects_per_voice: 4,
            max_effect_memory_bytes: 16 * 1024 * 1024,
            max_commands: 1024,
            max_emitters: 256,
            max_parameters: 64,
            max_selectors: 64,
            max_event_states: 2048,
        }
    }

    /// Validates all fields.
    pub fn validate(&self) -> Result<(), EngineError> {
        self.audio.validate().map_err(EngineError::InvalidConfig)?;
        if self.max_voices == 0 {
            return Err(EngineError::InvalidConfig(
                "max_voices must be greater than zero",
            ));
        }
        if self.max_buses == 0 {
            return Err(EngineError::InvalidConfig(
                "max_buses must be greater than zero",
            ));
        }
        if self.max_commands == 0 {
            return Err(EngineError::InvalidConfig(
                "max_commands must be greater than zero",
            ));
        }
        self.max_voices
            .checked_mul(
                self.max_effects_per_voice
                    .checked_add(3)
                    .ok_or(EngineError::InvalidConfig("capacity overflow"))?,
            )
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| n.checked_add(self.max_commands))
            .and_then(|n| n.checked_add(self.lifecycle_reserve()))
            .and_then(|n| n.checked_add(32))
            .ok_or(EngineError::InvalidConfig("capacity overflow"))?;
        Ok(())
    }

    /// Returns a builder-style copy with a different voice limit.
    pub fn with_max_voices(mut self, max_voices: usize) -> Self {
        self.max_voices = max_voices;
        self
    }

    /// Returns a builder-style copy with a different bus limit.
    pub fn with_max_buses(mut self, max_buses: usize) -> Self {
        self.max_buses = max_buses;
        self
    }

    /// Returns a builder-style copy with a different command queue capacity.
    pub fn with_max_commands(mut self, max_commands: usize) -> Self {
        self.max_commands = max_commands;
        self
    }

    /// Returns a builder-style copy with a different per-voice effect memory budget.
    pub fn with_max_effect_memory_bytes(mut self, bytes: usize) -> Self {
        self.max_effect_memory_bytes = bytes;
        self
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self::new(AudioConfig::default())
    }
}

/// Returns a default engine configuration for the given audio format.
pub fn default_engine_config(audio: AudioConfig) -> EngineConfig {
    EngineConfig::new(audio)
}
