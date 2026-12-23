//! Bus hierarchy, routing and realtime mixing for Kokoro.
//!
//! A [`Mixer`] owns a fixed pool of preallocated buses. Voices are mixed into
//! a target bus, buses apply smoothed volume and their effect chain, and the
//! result is routed to the parent bus. The master bus writes the final output.
//!
//! # Realtime safety
//!
//! All bus slots and scratch buffers are allocated in [`Mixer::new`].
//! [`Mixer::add_bus`], [`Mixer::begin_block`], [`Mixer::add_to_bus`] and
//! [`Mixer::process`] never allocate.

#![forbid(unsafe_code)]

use std::sync::Arc;

use kokoro_dsp::{AudioEffect, EffectChain, SmoothedValue};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

/// Configuration for the mixer.
#[derive(Clone, Copy, Debug)]
pub struct MixerConfig {
    /// Audio format shared with the engine.
    pub audio: AudioConfig,
    /// Maximum number of buses including the master bus.
    pub max_buses: usize,
    /// Maximum number of effects per bus.
    pub max_effects_per_bus: usize,
}

impl MixerConfig {
    /// Creates a mixer config with `64` buses and `8` effects per bus.
    pub fn new(audio: AudioConfig) -> Self {
        Self {
            audio,
            max_buses: 64,
            max_effects_per_bus: 8,
        }
    }
}

impl Default for MixerConfig {
    fn default() -> Self {
        Self::new(AudioConfig::default())
    }
}

/// Mixer operation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixerError {
    /// The bus pool is full.
    TooManyBuses,
    /// A bus with the same id already exists.
    DuplicateBus(BusId),
    /// The parent bus does not exist.
    UnknownParent(BusId),
    /// The requested bus does not exist.
    UnknownBus(BusId),
    /// The master bus cannot be added or removed.
    MasterBusProtected,
}

impl std::fmt::Display for MixerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MixerError::TooManyBuses => write!(f, "too many buses"),
            MixerError::DuplicateBus(id) => write!(f, "duplicate bus {:?}", id),
            MixerError::UnknownParent(id) => write!(f, "unknown parent bus {:?}", id),
            MixerError::UnknownBus(id) => write!(f, "unknown bus {:?}", id),
            MixerError::MasterBusProtected => write!(f, "master bus is protected"),
        }
    }
}

impl std::error::Error for MixerError {}

struct BusSlot {
    active: bool,
    id: BusId,
    name: Arc<str>,
    parent: Option<BusId>,
    volume: SmoothedValue,
    muted: bool,
    solo: bool,
    audible: bool,
    effects: EffectChain,
    scratch: AudioBuffer,
}

impl BusSlot {
    fn new(audio: &AudioConfig, max_effects: usize) -> Self {
        Self {
            active: false,
            id: BusId(u32::MAX),
            name: Arc::from(""),
            parent: None,
            volume: SmoothedValue::new(1.0, audio.sample_rate, 5.0),
            muted: false,
            solo: false,
            audible: false,
            effects: EffectChain::new(max_effects),
            scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
        }
    }
}

/// Fixed-capacity realtime mixer.
pub struct Mixer {
    config: MixerConfig,
    buses: Vec<BusSlot>,
}

impl Mixer {
    /// Creates a mixer with a preallocated master bus and room for
    /// `max_buses - 1` additional buses.
    pub fn new(config: MixerConfig) -> Self {
        let max_buses = config.max_buses.max(1);
        let mut buses = Vec::with_capacity(max_buses);
        for _ in 0..max_buses {
            buses.push(BusSlot::new(&config.audio, config.max_effects_per_bus));
        }
        if let Some(master) = buses.first_mut() {
            master.active = true;
            master.id = BusId::MASTER;
            master.name = Arc::from("Master");
            master.parent = None;
            master.audible = true;
        }
        Self { config, buses }
    }

    /// Mixer configuration.
    pub fn config(&self) -> &MixerConfig {
        &self.config
    }

    /// Returns `true` if `bus` exists.
    pub fn contains_bus(&self, bus: BusId) -> bool {
        self.find_index(bus).is_some()
    }

    /// Number of active buses.
    pub fn active_bus_count(&self) -> usize {
        self.buses.iter().filter(|b| b.active).count()
    }

    /// Number of allocated bus slots.
    pub fn capacity(&self) -> usize {
        self.buses.len()
    }

    fn find_index(&self, bus: BusId) -> Option<usize> {
        self.buses
            .iter()
            .position(|slot| slot.active && slot.id == bus)
    }

    /// Adds a bus to the mixer.
    ///
    /// `parent` defaults to the master bus when `None`. The parent must already
    /// exist, which guarantees parents are processed after their children in
    /// the fixed processing order.
    pub fn add_bus(
        &mut self,
        id: BusId,
        name: Arc<str>,
        parent: Option<BusId>,
    ) -> Result<(), MixerError> {
        if id == BusId::MASTER {
            return Err(MixerError::MasterBusProtected);
        }
        if self.contains_bus(id) {
            return Err(MixerError::DuplicateBus(id));
        }
        let parent = Some(parent.unwrap_or(BusId::MASTER));
        if let Some(parent_id) = parent
            && !self.contains_bus(parent_id)
        {
            return Err(MixerError::UnknownParent(parent_id));
        }
        let Some(index) = self.buses.iter().position(|slot| !slot.active) else {
            return Err(MixerError::TooManyBuses);
        };
        // Parents must occupy a lower slot index than their children.
        if let Some(parent_id) = parent {
            let parent_index = self
                .find_index(parent_id)
                .expect("parent existence checked");
            debug_assert!(parent_index < index);
        }
        let slot = &mut self.buses[index];
        slot.active = true;
        slot.id = id;
        slot.name = name;
        slot.parent = parent;
        slot.muted = false;
        slot.solo = false;
        slot.audible = true;
        slot.volume.set_immediate(1.0);
        slot.effects.reset();
        slot.scratch.clear();
        Ok(())
    }

    /// Sets the target volume of a bus (smoothed over 5 ms).
    pub fn set_bus_volume(&mut self, bus: BusId, volume: f32) -> Result<(), MixerError> {
        let slot = self.slot_mut(bus)?;
        slot.volume.set_target(volume.clamp(0.0, 16.0));
        Ok(())
    }

    /// Returns the current volume of a bus.
    pub fn bus_volume(&self, bus: BusId) -> Option<f32> {
        self.find_index(bus)
            .map(|index| self.buses[index].volume.current())
    }

    /// Mutes or unmutes a bus.
    pub fn set_bus_mute(&mut self, bus: BusId, muted: bool) -> Result<(), MixerError> {
        self.slot_mut(bus)?.muted = muted;
        Ok(())
    }

    /// Returns whether a bus is muted.
    pub fn is_bus_muted(&self, bus: BusId) -> Option<bool> {
        self.find_index(bus).map(|index| self.buses[index].muted)
    }

    /// Solos or unsolos a bus.
    pub fn set_bus_solo(&mut self, bus: BusId, solo: bool) -> Result<(), MixerError> {
        self.slot_mut(bus)?.solo = solo;
        Ok(())
    }

    /// Returns whether a bus is soloed.
    pub fn is_bus_solo(&self, bus: BusId) -> Option<bool> {
        self.find_index(bus).map(|index| self.buses[index].solo)
    }

    /// Adds an already-prepared effect to a bus.
    ///
    /// Returns the effect back if the bus does not exist or its chain is full.
    pub fn push_effect(
        &mut self,
        bus: BusId,
        effect: Box<dyn AudioEffect>,
    ) -> Result<(), Box<dyn AudioEffect>> {
        let Some(index) = self.find_index(bus) else {
            return Err(effect);
        };
        self.buses[index].effects.push(effect)
    }

    /// Returns the number of effects on a bus.
    pub fn effect_count(&self, bus: BusId) -> usize {
        self.find_index(bus)
            .map(|index| self.buses[index].effects.len())
            .unwrap_or(0)
    }

    /// Sets a parameter on an effect of a bus by effect name.
    pub fn set_effect_param(
        &mut self,
        bus: BusId,
        effect_name: &str,
        param: &str,
        value: f32,
    ) -> bool {
        match self.find_index(bus) {
            Some(index) => self.buses[index]
                .effects
                .set_effect_param(effect_name, param, value),
            None => false,
        }
    }

    fn slot_mut(&mut self, bus: BusId) -> Result<&mut BusSlot, MixerError> {
        let Some(index) = self.find_index(bus) else {
            return Err(MixerError::UnknownBus(bus));
        };
        Ok(&mut self.buses[index])
    }

    /// Clears the input scratch buffer of every active bus for the next block.
    pub fn begin_block(&mut self, frames: usize) {
        for slot in &mut self.buses {
            if slot.active {
                slot.scratch.clear_prefix(frames);
            }
        }
    }

    /// Adds a rendered voice buffer into a bus input.
    ///
    /// Returns `false` if the bus does not exist.
    pub fn add_to_bus(&mut self, bus: BusId, src: &AudioBuffer, frames: usize) -> bool {
        let Some(index) = self.find_index(bus) else {
            return false;
        };
        self.buses[index]
            .scratch
            .add_prefix_from_scaled(src, frames, 1.0);
        true
    }

    /// Processes all buses and writes the master output into `out`.
    ///
    /// `frames` must not exceed `max_block_size`. `out` must have the same
    /// channel count as the mixer. The first `frames` frames of `out` are
    /// overwritten.
    pub fn process(&mut self, frames: usize, out: &mut AudioBuffer) {
        let frames = frames
            .min(self.config.audio.max_block_size)
            .min(out.frames());
        out.clear_prefix(frames);

        let any_solo = self.buses.iter().any(|b| b.active && b.solo);
        for slot in &mut self.buses {
            slot.audible = if any_solo { slot.solo } else { true };
        }
        if any_solo {
            for index in (0..self.buses.len()).rev() {
                if !self.buses[index].active || !self.buses[index].audible {
                    continue;
                }
                if let Some(parent_id) = self.buses[index].parent
                    && let Some(parent_index) = self.find_index(parent_id)
                {
                    self.buses[parent_index].audible = true;
                }
            }
        }

        let channels = self.config.audio.channels as usize;
        for index in (0..self.buses.len()).rev() {
            if !self.buses[index].active {
                continue;
            }
            let parent_id = self.buses[index].parent;
            let effective = self.buses[index].audible && !self.buses[index].muted;
            let is_master = self.buses[index].id == BusId::MASTER;

            if !effective {
                let volume = &mut self.buses[index].volume;
                for _ in 0..frames {
                    volume.next();
                }
                continue;
            }

            {
                let slot = &mut self.buses[index];
                let volume = &mut slot.volume;
                let scratch = &mut slot.scratch;
                let stride = scratch.frames();
                for frame in 0..frames {
                    let gain = volume.next();
                    if gain != 1.0 {
                        for channel in 0..channels {
                            let idx = channel * stride + frame;
                            scratch.samples_mut()[idx] *= gain;
                        }
                    }
                }
                slot.effects.process(scratch, frames);
            }

            if is_master {
                let slot = &self.buses[index];
                out.copy_prefix_from(&slot.scratch, frames);
            } else if let Some(parent_id) = parent_id
                && let Some(parent_index) = self.find_index(parent_id)
            {
                debug_assert!(parent_index < index);
                let (left, right) = self.buses.split_at_mut(index);
                let parent = &mut left[parent_index];
                let child = &right[0];
                parent
                    .scratch
                    .add_prefix_from_scaled(&child.scratch, frames, 1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokoro_dsp::Gain;

    fn config() -> AudioConfig {
        AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            max_block_size: 256,
        }
    }

    fn constant_buffer(frames: usize, value: f32) -> AudioBuffer {
        let mut buffer = AudioBuffer::new(2, frames);
        buffer.samples_mut().fill(value);
        buffer
    }

    #[test]
    fn routes_child_bus_to_master() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        mixer
            .add_bus(BusId(1), Arc::from("SFX"), Some(BusId::MASTER))
            .unwrap();
        mixer.set_bus_volume(BusId(1), 0.5).unwrap();
        // Let the smoothing settle first.
        let mut warmup = AudioBuffer::new(2, 256);
        for _ in 0..4 {
            mixer.begin_block(256);
            mixer.process(256, &mut warmup);
        }
        mixer.begin_block(256);
        mixer.add_to_bus(BusId(1), &constant_buffer(256, 1.0), 256);
        let mut out = AudioBuffer::new(2, 256);
        mixer.process(256, &mut out);
        assert!((out.sample(0, 200) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn mute_silences_bus_and_solo_isolates_it() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        mixer
            .add_bus(BusId(1), Arc::from("SFX"), Some(BusId::MASTER))
            .unwrap();
        mixer
            .add_bus(BusId(2), Arc::from("Music"), Some(BusId::MASTER))
            .unwrap();
        mixer.begin_block(64);
        mixer.add_to_bus(BusId(1), &constant_buffer(256, 1.0), 64);
        mixer.add_to_bus(BusId(2), &constant_buffer(256, 0.5), 64);
        let mut out = AudioBuffer::new(2, 256);
        mixer.process(64, &mut out);
        assert!((out.sample(0, 32) - 1.5).abs() < 1e-3);

        // Solo SFX: music is silenced.
        mixer.set_bus_solo(BusId(1), true).unwrap();
        mixer.begin_block(64);
        mixer.add_to_bus(BusId(1), &constant_buffer(256, 1.0), 64);
        mixer.add_to_bus(BusId(2), &constant_buffer(256, 0.5), 64);
        mixer.process(64, &mut out);
        assert!((out.sample(0, 32) - 1.0).abs() < 1e-3);

        // Mute master: silence.
        mixer.set_bus_solo(BusId(1), false).unwrap();
        mixer.set_bus_mute(BusId::MASTER, true).unwrap();
        mixer.begin_block(64);
        mixer.add_to_bus(BusId(1), &constant_buffer(256, 1.0), 64);
        mixer.process(64, &mut out);
        assert!(out.is_silent(1e-6));
    }

    #[test]
    fn bus_effects_process_in_chain() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        let mut gain = Box::new(Gain::new(0.25));
        gain.prepare(&audio);
        gain.set_gain_immediate(0.25);
        assert!(mixer.push_effect(BusId::MASTER, gain).is_ok());
        mixer.begin_block(64);
        mixer.add_to_bus(BusId::MASTER, &constant_buffer(256, 1.0), 64);
        let mut out = AudioBuffer::new(2, 256);
        mixer.process(64, &mut out);
        assert!((out.sample(1, 32) - 0.25).abs() < 1e-4);
    }
}
