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
    /// Maximum number of send routes per bus.
    pub max_sends_per_bus: usize,
}

impl MixerConfig {
    /// Creates a mixer config with `64` buses and `8` effects per bus.
    pub fn new(audio: AudioConfig) -> Self {
        Self {
            audio,
            max_buses: 64,
            max_effects_per_bus: 8,
            max_sends_per_bus: 4,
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
    /// A send route is invalid (master source, self target or target created later).
    InvalidSend {
        /// Source bus.
        source: BusId,
        /// Target bus.
        target: BusId,
    },
    /// The bus already has the maximum number of send routes.
    TooManySends(BusId),
}

impl std::fmt::Display for MixerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MixerError::TooManyBuses => write!(f, "too many buses"),
            MixerError::DuplicateBus(id) => write!(f, "duplicate bus {:?}", id),
            MixerError::UnknownParent(id) => write!(f, "unknown parent bus {:?}", id),
            MixerError::UnknownBus(id) => write!(f, "unknown bus {:?}", id),
            MixerError::MasterBusProtected => write!(f, "master bus is protected"),
            MixerError::InvalidSend { source, target } => {
                write!(f, "invalid send {:?} -> {:?}", source, target)
            }
            MixerError::TooManySends(bus) => write!(f, "too many sends on bus {:?}", bus),
        }
    }
}

impl std::error::Error for MixerError {}

#[derive(Clone, Copy)]
struct SendSlot {
    active: bool,
    target: BusId,
    gain: SmoothedValue,
}

impl SendSlot {
    fn new(sample_rate: u32) -> Self {
        Self {
            active: false,
            target: BusId::MASTER,
            gain: SmoothedValue::new(0.0, sample_rate, 5.0),
        }
    }
}

struct BusSlot {
    active: bool,
    id: BusId,
    name: Option<Arc<str>>,
    parent: Option<BusId>,
    volume: SmoothedValue,
    muted: bool,
    solo: bool,
    audible: bool,
    effects: EffectChain,
    sends: Vec<SendSlot>,
    scratch: AudioBuffer,
}

impl BusSlot {
    fn new(audio: &AudioConfig, max_effects: usize, max_sends: usize) -> Self {
        let mut sends = Vec::with_capacity(max_sends);
        for _ in 0..max_sends {
            sends.push(SendSlot::new(audio.sample_rate));
        }
        Self {
            active: false,
            id: BusId(u32::MAX),
            name: None,
            parent: None,
            volume: SmoothedValue::new(1.0, audio.sample_rate, 5.0),
            muted: false,
            solo: false,
            audible: false,
            effects: EffectChain::new(max_effects),
            sends,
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
            buses.push(BusSlot::new(
                &config.audio,
                config.max_effects_per_bus,
                config.max_sends_per_bus,
            ));
        }
        if let Some(master) = buses.first_mut() {
            master.active = true;
            master.id = BusId::MASTER;
            master.name = Some(Arc::from("Master"));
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
        slot.name = Some(name);
        slot.parent = parent;
        slot.muted = false;
        slot.solo = false;
        slot.audible = true;
        slot.volume.set_immediate(1.0);
        slot.effects.reset();
        for send in &mut slot.sends {
            send.active = false;
            send.target = BusId::MASTER;
            send.gain.set_immediate(0.0);
        }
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

    /// Adds or updates a post-fader send from `bus` to `target`.
    ///
    /// The target bus must have been created before the source bus so it is
    /// processed later in the fixed mixing order (use a return bus created
    /// before its source buses). Master cannot be a source and self-sends are
    /// rejected. The send gain is smoothed over 5 ms.
    pub fn set_bus_send(&mut self, bus: BusId, target: BusId, gain: f32) -> Result<(), MixerError> {
        if bus == BusId::MASTER || bus == target {
            return Err(MixerError::InvalidSend {
                source: bus,
                target,
            });
        }
        let Some(index) = self.find_index(bus) else {
            return Err(MixerError::UnknownBus(bus));
        };
        let Some(target_index) = self.find_index(target) else {
            return Err(MixerError::UnknownBus(target));
        };
        if target_index >= index {
            return Err(MixerError::InvalidSend {
                source: bus,
                target,
            });
        }
        let gain = gain.clamp(0.0, 16.0);
        let slot = &mut self.buses[index];
        if let Some(send) = slot
            .sends
            .iter_mut()
            .find(|s| s.active && s.target == target)
        {
            send.gain.set_target(gain);
            return Ok(());
        }
        let max_sends = slot.sends.len();
        for i in 0..max_sends {
            if !slot.sends[i].active {
                slot.sends[i].active = true;
                slot.sends[i].target = target;
                slot.sends[i].gain.set_immediate(gain);
                return Ok(());
            }
        }
        Err(MixerError::TooManySends(bus))
    }

    /// Returns the current gain of a send route, if configured.
    pub fn send_gain(&self, bus: BusId, target: BusId) -> Option<f32> {
        self.find_index(bus).and_then(|index| {
            self.buses[index]
                .sends
                .iter()
                .find(|send| send.active && send.target == target)
                .map(|send| send.gain.current())
        })
    }

    /// Number of active send routes on a bus.
    pub fn send_count(&self, bus: BusId) -> usize {
        self.find_index(bus)
            .map(|index| self.buses[index].sends.iter().filter(|s| s.active).count())
            .unwrap_or(0)
    }

    /// Removes a send route, making its fixed slot available for reuse.
    pub fn remove_bus_send(&mut self, bus: BusId, target: BusId) {
        if let Some(index) = self.find_index(bus) {
            for send in &mut self.buses[index].sends {
                if send.active && send.target == target {
                    send.active = false;
                    send.gain.set_immediate(0.0);
                }
            }
        }
    }

    /// Releases sends absent from an atomically applied routing snapshot.
    pub fn retain_sends(&mut self, keep: impl Fn(BusId, BusId) -> bool) {
        for bus in &mut self.buses {
            for send in &mut bus.sends {
                if send.active && !keep(bus.id, send.target) {
                    send.active = false;
                    send.gain.set_immediate(0.0);
                }
            }
        }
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

    /// Updates one effect instance identified by insertion index.
    pub fn set_effect_param_at(
        &mut self,
        bus: BusId,
        index: usize,
        param: &str,
        value: f32,
    ) -> bool {
        match self.find_index(bus) {
            Some(bus_index) => self.buses[bus_index]
                .effects
                .set_param_at(index, param, value),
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
            // A soloed bus includes its descendants, not just its own voices.
            // Parents always precede children in this fixed topology.
            for index in 1..self.buses.len() {
                if let Some(parent) = self.buses[index].parent
                    && let Some(parent_index) = self.find_index(parent)
                    && self.buses[parent_index].audible
                {
                    self.buses[index].audible = true;
                }
            }
            for index in (0..self.buses.len()).rev() {
                if !self.buses[index].active || !self.buses[index].audible {
                    continue;
                }
                if let Some(parent_id) = self.buses[index].parent
                    && let Some(parent_index) = self.find_index(parent_id)
                {
                    self.buses[parent_index].audible = true;
                }
                for send_index in 0..self.buses[index].sends.len() {
                    if self.buses[index].sends[send_index].active {
                        let target_id = self.buses[index].sends[send_index].target;
                        if let Some(target_index) = self.find_index(target_id) {
                            self.buses[target_index].audible = true;
                        }
                    }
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
            } else {
                let (left, right) = self.buses.split_at_mut(index);
                if let Some(parent_id) = parent_id
                    && let Some(parent_index) = find_bus_index(left, parent_id)
                {
                    debug_assert!(parent_index < index);
                    left[parent_index].scratch.add_prefix_from_scaled(
                        &right[0].scratch,
                        frames,
                        1.0,
                    );
                }
                let BusSlot { scratch, sends, .. } = &mut right[0];
                let source_stride = scratch.frames();
                let source_data = scratch.samples();
                for send in sends.iter_mut() {
                    if !send.active {
                        continue;
                    }
                    let Some(target_index) = find_bus_index(left, send.target) else {
                        for _ in 0..frames {
                            send.gain.next();
                        }
                        continue;
                    };
                    let target = &mut left[target_index];
                    let target_stride = target.scratch.frames();
                    for frame in 0..frames {
                        let gain = send.gain.next();
                        if gain == 0.0 {
                            continue;
                        }
                        for channel in 0..channels {
                            let src_idx = channel * source_stride + frame;
                            let dst_idx = channel * target_stride + frame;
                            target.scratch.samples_mut()[dst_idx] += source_data[src_idx] * gain;
                        }
                    }
                }
            }
        }
    }
}

fn find_bus_index(slots: &[BusSlot], bus: BusId) -> Option<usize> {
    slots.iter().position(|slot| slot.active && slot.id == bus)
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

    #[test]
    fn send_routes_post_fader_signal_to_return_bus() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        mixer
            .add_bus(BusId(1), Arc::from("Reverb"), Some(BusId::MASTER))
            .unwrap();
        mixer
            .add_bus(BusId(2), Arc::from("SFX"), Some(BusId::MASTER))
            .unwrap();
        mixer.set_bus_volume(BusId(2), 0.5).unwrap();
        let mut out = AudioBuffer::new(2, 256);
        for _ in 0..4 {
            mixer.begin_block(256);
            mixer.process(256, &mut out);
        }

        mixer.set_bus_send(BusId(2), BusId(1), 0.5).unwrap();
        assert_eq!(mixer.send_count(BusId(2)), 1);
        assert!(mixer.send_gain(BusId(2), BusId(1)).is_some());

        mixer.begin_block(64);
        mixer.add_to_bus(BusId(2), &constant_buffer(256, 1.0), 64);
        mixer.process(64, &mut out);
        // SFX post-fader = 0.5; direct to master 0.5 + send 0.5 * 0.5 to Reverb = 0.75.
        assert!((out.sample(0, 32) - 0.75).abs() < 1e-3);

        // Solo propagation through sends keeps the return bus audible.
        mixer.set_bus_solo(BusId(2), true).unwrap();
        mixer.begin_block(64);
        mixer.add_to_bus(BusId(2), &constant_buffer(256, 1.0), 64);
        mixer.process(64, &mut out);
        assert!((out.sample(0, 32) - 0.75).abs() < 1e-3);

        assert_eq!(
            mixer.set_bus_send(BusId(1), BusId(2), 0.5),
            Err(MixerError::InvalidSend {
                source: BusId(1),
                target: BusId(2)
            })
        );
        assert_eq!(
            mixer.set_bus_send(BusId::MASTER, BusId(1), 0.5),
            Err(MixerError::InvalidSend {
                source: BusId::MASTER,
                target: BusId(1)
            })
        );
    }
}
