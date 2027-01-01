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

mod dynamics;
pub use dynamics::{Detector, Dynamics, Sidechain};
mod latency;
mod routing;
pub use latency::{LatencyBudget, MAX_GROUP_LATENCY, PreparedRouting};
pub use routing::RoutingPlan;

use std::cell::{Cell, RefCell};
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
    /// A send route is invalid (master source, self target or routing cycle).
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
    sidechain: Option<dynamics::Envelope>,
    active: bool,
    id: BusId,
    name: Option<Arc<str>>,
    parent: Option<BusId>,
    volume: SmoothedValue,
    user_gain: SmoothedValue,
    mix_gain: SmoothedValue,
    layers: Vec<LayerEnvelope>,
    meter: BusMeter,
    muted: bool,
    solo: bool,
    effects: EffectChain,
    wet: Vec<SmoothedValue>,
    sends: Vec<SendSlot>,
    scratch: AudioBuffer,
}

/// One bit per layer in the control/render retirement mask.
pub const MAX_MIX_LAYERS: usize = u64::BITS as usize;

struct LayerEnvelope {
    snapshot: Option<(i32, u64, f32)>,
    slot: u8,
    gain: SmoothedValue,
    releasing: bool,
}

fn blend_snapshot(base: f32, snapshot: f32, weight: f32) -> f32 {
    let weight = weight.clamp(0., 1.);
    base * (1. - weight) + snapshot * weight
}

// Multiplying linear gains adds their dB contributions. Clamp the product
// once, so opposing layers cancel regardless of their insertion order.
fn layer_product(values: impl Iterator<Item = f32>) -> f32 {
    values
        .map(f64::from)
        .product::<f64>()
        .clamp(6.30957344480193e-8, 15.848931924611133) as f32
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
            sidechain: None,
            name: None,
            parent: None,
            volume: SmoothedValue::new(1.0, audio.sample_rate, 5.0),
            user_gain: SmoothedValue::new(1.0, audio.sample_rate, 5.0),
            mix_gain: SmoothedValue::new(1.0, audio.sample_rate, 5.0),
            layers: Vec::with_capacity(MAX_MIX_LAYERS),
            meter: BusMeter::default(),
            muted: false,
            solo: false,
            effects: EffectChain::new(max_effects),
            wet: vec![SmoothedValue::new(1., audio.sample_rate, 0.); max_effects],
            sends,
            scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
        }
    }
}

/// Fixed-capacity realtime mixer.
pub struct Mixer {
    config: MixerConfig,
    buses: Vec<BusSlot>,
    dry: AudioBuffer,
    latency: latency::LatencyPlan,
    route_ramps: Vec<Option<SmoothedValue>>,
    order: Vec<usize>,
    marked: Vec<bool>,
    route_audible: RefCell<Vec<bool>>,
    route_gains: RefCell<Vec<f32>>,
    route_cache_valid: Cell<bool>,
    falling_routes: Cell<bool>,
    projected_gains: RefCell<Vec<f32>>,
    projected_offset: Cell<Option<usize>>,
}

/// Levels at the bus output after effects, user gain and mute.
#[derive(Clone, Copy, Debug, Default)]
pub struct BusMeter {
    pub peak: f32,
    pub rms: f32,
}

// Repeating a target does not restart a ramp. A zero-time command may
// explicitly finish it. Every new target carries its own duration.
fn retarget(ramp: &mut SmoothedValue, value: f32, ms: f32) {
    if value.is_finite() && (value != ramp.target() || ms == 0.) {
        ramp.ramp_to(value, ms);
    }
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
        }
        let mut order = Vec::with_capacity(max_buses);
        order.push(0);
        Self {
            config,
            buses,
            dry: AudioBuffer::new(config.audio.channels, config.audio.max_block_size),
            latency: Default::default(),
            route_ramps: vec![None; max_buses],
            order,
            marked: vec![false; max_buses],
            route_audible: RefCell::new(vec![false; max_buses]),
            route_gains: RefCell::new(vec![0.0; max_buses]),
            route_cache_valid: Cell::new(false),
            falling_routes: Cell::new(false),
            projected_gains: RefCell::new(vec![0.; max_buses]),
            projected_offset: Cell::new(None),
        }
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
        self.order.len()
    }

    /// Number of allocated bus slots.
    pub fn capacity(&self) -> usize {
        self.buses.len()
    }

    fn invalidate_route_cache(&self) {
        self.route_cache_valid.set(false);
        self.projected_offset.set(None);
    }

    fn find_index(&self, bus: BusId) -> Option<usize> {
        let index = bus.raw() as usize;
        if self
            .buses
            .get(index)
            .is_some_and(|s| s.active && s.id == bus)
        {
            return Some(index);
        }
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
        slot.volume.set_immediate(1.0);
        slot.effects.reset();
        for send in &mut slot.sends {
            send.active = false;
            send.target = BusId::MASTER;
            send.gain.set_immediate(0.0);
        }
        slot.scratch.clear();
        self.order.push(index);
        self.invalidate_route_cache();
        Ok(())
    }

    /// Independent player preference, intentionally outside snapshots.
    pub fn set_user_gain(&mut self, bus: BusId, gain: f32) -> Result<(), MixerError> {
        self.slot_mut(bus)?.user_gain.set_target(gain);
        self.invalidate_route_cache();
        Ok(())
    }

    /// Aggregate gain from concurrently active mix states.
    pub fn set_mix_gain(&mut self, bus: BusId, gain: f32, fade_ms: f32) -> Result<(), MixerError> {
        self.slot_mut(bus)?.mix_gain.ramp_to(gain, fade_ms);
        self.invalidate_route_cache();
        Ok(())
    }

    /// Start or retarget one layer. `None` fades it back to unity and retires
    /// the slot. The caller owns slot assignment across all affected buses.
    pub fn set_mix_layer(&mut self, bus: BusId, slot: u8, gain: Option<f32>, fade_ms: f32) -> bool {
        self.set_weighted_layer(None, bus, slot, gain, fade_ms)
    }
    /// Snapshot tuple contains priority, insertion serial and weight.
    pub fn set_weighted_layer(
        &mut self,
        snapshot: Option<(i32, u64, f32)>,
        bus: BusId,
        slot: u8,
        gain: Option<f32>,
        fade_ms: f32,
    ) -> bool {
        if snapshot.is_some_and(|(_, _, w)| !(0.0..=1.).contains(&w)) {
            return false;
        }
        if usize::from(slot) >= MAX_MIX_LAYERS || gain.is_some_and(|g| !g.is_finite() || g < 0.) {
            return false;
        }
        let rate = self.config.audio.sample_rate;
        let Ok(bus) = self.slot_mut(bus) else {
            return false;
        };
        let entry = if let Some(i) = bus.layers.iter().position(|v| v.slot == slot) {
            &mut bus.layers[i]
        } else {
            if gain.is_none() {
                return false;
            }
            bus.layers.push(LayerEnvelope {
                slot,
                snapshot: None,
                gain: SmoothedValue::new(if snapshot.is_some() { 0. } else { 1. }, rate, 0.),
                releasing: false,
            });
            bus.layers.last_mut().unwrap()
        };
        entry.releasing = gain.is_none();
        if let Some((p, i, w)) = snapshot {
            if let Some(value) = gain {
                entry.snapshot = Some((p, i, value));
            }
            entry
                .gain
                .ramp_to(if gain.is_some() { w } else { 0. }, fade_ms);
            bus.layers
                .sort_unstable_by_key(|x| x.snapshot.map(|(p, i, _)| (p, i)));
        } else {
            entry.gain.ramp_to(gain.unwrap_or(1.), fade_ms);
        }
        self.invalidate_route_cache();
        true
    }

    /// Slots still contributing on at least one bus, including unfinished releases.
    pub fn active_mix_layers(&self) -> u64 {
        self.order
            .iter()
            .flat_map(|&i| &self.buses[i].layers)
            .fold(0, |mask, v| mask | (1u64 << v.slot))
    }

    pub fn meter(&self, bus: BusId) -> Option<BusMeter> {
        self.find_index(bus).map(|i| self.buses[i].meter)
    }

    /// Sets the target volume of a bus (smoothed over 5 ms).
    pub fn set_bus_volume(&mut self, bus: BusId, volume: f32) -> Result<(), MixerError> {
        self.set_bus_volume_smoothed(bus, volume, 5.)
    }

    /// Sets the bus fader with an explicit linear transition in milliseconds.
    pub fn set_bus_volume_smoothed(
        &mut self,
        bus: BusId,
        volume: f32,
        ms: f32,
    ) -> Result<(), MixerError> {
        retarget(&mut self.slot_mut(bus)?.volume, volume.clamp(0., 16.), ms);
        self.invalidate_route_cache();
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
        self.invalidate_route_cache();
        Ok(())
    }

    /// Returns whether a bus is muted.
    pub fn is_bus_muted(&self, bus: BusId) -> Option<bool> {
        self.find_index(bus).map(|index| self.buses[index].muted)
    }

    /// Solos or unsolos a bus.
    pub fn set_bus_solo(&mut self, bus: BusId, solo: bool) -> Result<(), MixerError> {
        self.slot_mut(bus)?.solo = solo;
        self.invalidate_route_cache();
        Ok(())
    }

    /// Returns whether a bus is soloed.
    pub fn is_bus_solo(&self, bus: BusId) -> Option<bool> {
        self.find_index(bus).map(|index| self.buses[index].solo)
    }

    /// Adds or updates a post-fader send from `bus` to `target`.
    ///
    /// Parent and send edges must form an acyclic graph. Creation order is
    /// independent of the cached processing order. Gain updates are smoothed.
    pub fn set_bus_send(&mut self, bus: BusId, target: BusId, gain: f32) -> Result<(), MixerError> {
        self.set_bus_send_smoothed(bus, target, gain, 5.)
    }

    /// Updates an existing route over the given duration. New routes start at the target.
    pub fn set_bus_send_smoothed(
        &mut self,
        bus: BusId,
        target: BusId,
        gain: f32,
        ms: f32,
    ) -> Result<(), MixerError> {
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
        let gain = gain.clamp(0.0, 16.0);
        let slot = &mut self.buses[index];
        if let Some(send) = slot
            .sends
            .iter_mut()
            .find(|s| s.active && s.target == target)
        {
            retarget(&mut send.gain, gain, ms);
            self.invalidate_route_cache();
            return Ok(());
        }
        let free = slot
            .sends
            .iter()
            .position(|s| !s.active)
            .ok_or(MixerError::TooManySends(bus))?;
        let from = self.order.iter().position(|i| *i == index).unwrap();
        let to = self.order.iter().position(|i| *i == target_index).unwrap();
        if to > from {
            // Incremental topological sort. Move the target and its downstream
            // dependencies before the source, preserving all other edge orders.
            self.marked.fill(false);
            self.marked[target_index] = true;
            for &i in self.order[from..=to].iter().rev() {
                if !self.marked[i] {
                    continue;
                }
                if i == index {
                    return Err(MixerError::InvalidSend {
                        source: bus,
                        target,
                    });
                }
                let slot = &self.buses[i];
                for (j, b) in self.buses.iter().enumerate() {
                    if b.sidechain
                        .as_ref()
                        .is_some_and(|e| e.key.source == slot.id)
                    {
                        self.marked[j] = true;
                    }
                }
                for dest in slot
                    .parent
                    .into_iter()
                    .chain(slot.sends.iter().filter(|s| s.active).map(|s| s.target))
                {
                    if let Some(j) = self.find_index(dest) {
                        self.marked[j] = true;
                    }
                }
            }
            let mut insert = from;
            for i in from..=to {
                if self.marked[self.order[i]] {
                    self.order[insert..=i].rotate_right(1);
                    insert += 1;
                }
            }
        }
        let send = &mut self.buses[index].sends[free];
        send.active = true;
        send.target = target;
        send.gain.set_immediate(gain);
        self.invalidate_route_cache();
        Ok(())
    }

    /// Retarget an existing send without changing the graph.
    pub fn set_send_gain(&mut self, bus: BusId, target: BusId, gain: f32) -> bool {
        self.set_send_gain_smoothed(bus, target, gain, 5.)
    }

    /// Retarget an existing send over the given duration in milliseconds.
    pub fn set_send_gain_smoothed(
        &mut self,
        bus: BusId,
        target: BusId,
        gain: f32,
        ms: f32,
    ) -> bool {
        let Ok(slot) = self.slot_mut(bus) else {
            return false;
        };
        let Some(send) = slot
            .sends
            .iter_mut()
            .find(|s| s.active && s.target == target)
        else {
            return false;
        };
        retarget(&mut send.gain, gain.clamp(0., 16.), ms);
        self.invalidate_route_cache();
        true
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
            let mut removed = false;
            for (slot, send) in self.buses[index].sends.iter_mut().enumerate() {
                if send.active && send.target == target {
                    if let Some(line) = self.latency.send_line(index, slot, target) {
                        line.discard();
                    }
                    send.active = false;
                    send.gain.set_immediate(0.0);
                    removed = true;
                }
            }
            if removed {
                self.invalidate_route_cache();
            }
        }
    }

    /// Releases sends absent from an atomically applied routing snapshot.
    pub fn retain_sends(&mut self, keep: impl Fn(BusId, BusId) -> bool) {
        let mut removed = false;
        for (index, bus) in self.buses.iter_mut().enumerate() {
            for (slot, send) in bus.sends.iter_mut().enumerate() {
                if send.active && !keep(bus.id, send.target) {
                    if let Some(line) = self.latency.send_line(index, slot, send.target) {
                        line.discard();
                    }
                    send.active = false;
                    send.gain.set_immediate(0.0);
                    removed = true;
                }
            }
        }
        if removed {
            self.invalidate_route_cache();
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
        let result = self.buses[index].effects.push(effect);
        if result.is_ok() {
            self.invalidate_route_cache();
        }
        result
    }

    /// Returns the number of effects on a bus.
    pub fn effect_count(&self, bus: BusId) -> usize {
        self.find_index(bus)
            .map(|index| self.buses[index].effects.len())
            .unwrap_or(0)
    }

    /// Crossfade one effect to/from dry. Even at zero wet, the effect keeps
    /// processing input, advancing its history, tails and parameter ramps.
    pub fn set_effect_bypass(
        &mut self,
        bus: BusId,
        index: usize,
        bypass: bool,
        fade_ms: f32,
    ) -> bool {
        let Ok(slot) = self.slot_mut(bus) else {
            return false;
        };
        if index >= slot.effects.len() || !fade_ms.is_finite() || fade_ms < 0. {
            return false;
        }
        let target = if bypass { 0. } else { 1. };
        if slot.wet[index].target() != target || fade_ms == 0. {
            slot.wet[index].ramp_to(target, fade_ms);
        }
        true
    }

    /// Sets a parameter on an effect of a bus by effect name.
    pub fn set_effect_param(
        &mut self,
        bus: BusId,
        effect_name: &str,
        param: &str,
        value: f32,
    ) -> bool {
        let changed = match self.find_index(bus) {
            Some(index) => self.buses[index]
                .effects
                .set_effect_param(effect_name, param, value),
            None => false,
        };
        if changed {
            self.invalidate_route_cache();
        }
        changed
    }

    /// Updates one effect instance identified by insertion index.
    pub fn set_effect_param_at(
        &mut self,
        bus: BusId,
        index: usize,
        param: &str,
        value: f32,
    ) -> bool {
        self.set_effect_param_at_smoothed(bus, index, param, value, 5.)
    }

    /// Update one parameter, requesting a specific transition time if supported.
    pub fn set_effect_param_at_smoothed(
        &mut self,
        bus: BusId,
        index: usize,
        param: &str,
        value: f32,
        ms: f32,
    ) -> bool {
        let changed = match self.find_index(bus) {
            Some(bus_index) => self.buses[bus_index]
                .effects
                .set_param_at_smoothed(index, param, value, ms),
            None => false,
        };
        if changed {
            self.invalidate_route_cache();
        }
        changed
    }

    /// Estimated linear gain from this bus through parents/sends to output.
    /// Bounds the remaining ramps in mix order without advancing them.
    pub fn estimated_route_gain(&self, bus: BusId) -> f32 {
        let Some(root) = self.find_index(bus) else {
            return 0.0;
        };
        if !self.route_cache_valid.get() {
            self.rebuild_route_cache();
        }
        self.route_gains.borrow()[root]
    }

    /// Predict the same audibility estimate after `frames` samples, without
    /// advancing any mixer state. Rising ramps already use their target.
    pub fn estimated_route_gain_after(&self, bus: BusId, frames: usize) -> f32 {
        let now = self.estimated_route_gain(bus);
        if frames == 0 || now == 0. || !self.falling_routes.get() {
            return now;
        }
        if self.projected_offset.get() != Some(frames) {
            self.route_estimates(&mut self.projected_gains.borrow_mut(), frames);
            self.projected_offset.set(Some(frames));
        }
        self.projected_gains.borrow()[self.find_index(bus).expect("active route")]
    }

    /// Solo includes descendants, plus the parent and send paths they feed.
    /// Use the same mask for admission estimates and post-effect output.
    fn update_audibility(&self) {
        let any_solo = self.buses.iter().any(|slot| slot.active && slot.solo);
        let mut audible = self.route_audible.borrow_mut();
        for (index, slot) in self.buses.iter().enumerate() {
            audible[index] = slot.active && (!any_solo || slot.solo);
        }
        if any_solo {
            for index in 1..self.buses.len() {
                if let Some(parent) = self.buses[index].parent
                    && let Some(parent_index) = self.find_index(parent)
                    && audible[parent_index]
                {
                    audible[index] = true;
                }
            }
            for &index in self.order.iter().rev() {
                if !self.buses[index].active || !audible[index] {
                    continue;
                }
                if let Some(parent_id) = self.buses[index].parent
                    && let Some(parent_index) = self.find_index(parent_id)
                {
                    audible[parent_index] = true;
                }
                for send in &self.buses[index].sends {
                    if send.active
                        && let Some(target_index) = self.find_index(send.target)
                    {
                        audible[target_index] = true;
                    }
                }
            }
        }
    }

    fn rebuild_route_cache(&self) {
        self.update_audibility();
        self.falling_routes
            .set(self.route_estimates(&mut self.route_gains.borrow_mut(), 0));
        self.route_cache_valid.set(true);
    }

    fn route_estimates(&self, gains: &mut [f32], frames: usize) -> bool {
        let mut falling = false;
        let mut snapshot_ramping = false;
        let mut estimate = |ramp: SmoothedValue| {
            falling |= ramp.current() > ramp.target();
            ramp.upper_bound_after(frames)
        };
        let audible = self.route_audible.borrow();
        gains.fill(0.0);
        // `order` is topological: parent and send targets precede the buses
        // that route into them, so every dependency is already cached.
        for &index in &self.order {
            let slot = &self.buses[index];
            if !slot.active {
                continue;
            }
            let effective = audible[index] && !slot.muted;
            let self_gain = if effective {
                let mut base = estimate(slot.volume);
                for layer in &slot.layers {
                    if let Some((_, _, value)) = layer.snapshot {
                        // The blend is monotone in the base. With that upper
                        // bound fixed, the louder weight is one of the two
                        // endpoints, even when several layers fade together.
                        let weight = layer.gain;
                        snapshot_ramping |= weight.is_smoothing();
                        let w = if value < base {
                            weight.value_after(frames).min(weight.target())
                        } else {
                            weight.upper_bound_after(frames)
                        };
                        base = blend_snapshot(base, value, w);
                    }
                }
                base * estimate(slot.user_gain)
                    * estimate(slot.mix_gain)
                    * layer_product(
                        slot.layers
                            .iter()
                            .filter(|l| l.snapshot.is_none())
                            .map(|v| estimate(v.gain)),
                    )
            } else {
                0.0
            };
            let result = if slot.id == BusId::MASTER {
                self_gain
            } else {
                let mut downstream = 0.0_f32;
                if let Some(parent_id) = slot.parent
                    && let Some(parent_index) = self.find_index(parent_id)
                {
                    downstream += gains[parent_index];
                }
                for send in &slot.sends {
                    if send.active
                        && let Some(target_index) = self.find_index(send.target)
                    {
                        let send_gain = estimate(send.gain);
                        downstream += send_gain * gains[target_index];
                    }
                }
                self_gain * downstream
            };
            gains[index] = if result.is_finite() {
                result.max(0.0)
            } else {
                0.0
            };
        }
        falling || snapshot_ramping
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

        if !self.route_cache_valid.get() {
            self.update_audibility();
        }
        let audible = self.route_audible.borrow();
        let channels = self.config.audio.channels as usize;
        // At this point scratch contains only the direct voice inputs. Child
        // and send arrivals below each have their own compensation history.
        for (slot, delays) in self.buses.iter_mut().zip(&mut self.latency.buses) {
            if delays.direct.active() {
                delays.direct.process(&mut slot.scratch, frames);
            }
        }
        for &index in self.order.iter().rev() {
            if !self.buses[index].active {
                continue;
            }
            let parent_id = self.buses[index].parent;
            let effective = audible[index] && !self.buses[index].muted;
            let is_master = self.buses[index].id == BusId::MASTER;

            {
                let slot = &mut self.buses[index];
                let volume = &mut slot.volume;
                let scratch = &mut slot.scratch;
                let stride = scratch.frames();
                for frame in 0..frames {
                    let mut base = volume.next();
                    for layer in slot.layers.iter_mut().filter(|l| l.snapshot.is_some()) {
                        let w = layer.gain.next();
                        base = blend_snapshot(base, layer.snapshot.unwrap().2, w);
                    }
                    let gain = base
                        * slot.mix_gain.next()
                        * layer_product(
                            slot.layers
                                .iter_mut()
                                .filter(|l| l.snapshot.is_none())
                                .map(|v| v.gain.next()),
                        );
                    if gain != 1.0 {
                        for channel in 0..channels {
                            let idx = channel * stride + frame;
                            scratch.samples_mut()[idx] *= gain;
                        }
                    }
                }
                slot.layers
                    .retain(|v| !v.releasing || v.gain.is_smoothing());
                for (i, (effect, wet)) in slot.effects.iter_mut().zip(&mut slot.wet).enumerate() {
                    if let Some(delay) = self
                        .latency
                        .buses
                        .get_mut(index)
                        .and_then(|bus| bus.bypass.get_mut(i))
                        .filter(|line| line.active())
                    {
                        // Always clock the dry line, including while fully wet.
                        self.dry.copy_prefix_from(scratch, frames);
                        delay.process(&mut self.dry, frames);
                        effect.process(scratch, frames);
                        if !wet.is_smoothing() {
                            if wet.current() == 0. {
                                scratch.copy_prefix_from(&self.dry, frames);
                            }
                            continue;
                        }
                    } else {
                        if !wet.is_smoothing() {
                            if wet.current() == 1. {
                                effect.process(scratch, frames);
                            } else {
                                // Keep bypassed effects warm without modifying the dry path.
                                self.dry.copy_prefix_from(scratch, frames);
                                effect.process(&mut self.dry, frames);
                            }
                            continue;
                        }
                        self.dry.copy_prefix_from(scratch, frames);
                        effect.process(scratch, frames);
                    }
                    for frame in 0..frames {
                        let mix = wet.next();
                        for channel in 0..channels {
                            let sample = scratch.sample_mut(channel, frame);
                            *sample = *sample * mix + self.dry.sample(channel, frame) * (1. - mix);
                        }
                    }
                }
            }
            if let Some(source) = self.buses[index].sidechain.as_ref().map(|s| s.key.source) {
                let [target, key] = self
                    .buses
                    .get_disjoint_mut([index, source.raw() as usize])
                    .expect("validated detector edge");
                target
                    .sidechain
                    .as_mut()
                    .unwrap()
                    .apply(&key.scratch, &mut target.scratch, frames);
            }
            {
                let slot = &mut self.buses[index];
                let scratch = &mut slot.scratch;
                // Mute/Solo gate post-FX output. The chain and all ramps keep
                // advancing so time-dependent effects never replay stale audio.
                let mut peak = 0.0_f32;
                let mut sum = 0.0_f64;
                for frame in 0..frames {
                    let user = slot.user_gain.next();
                    for channel in 0..channels {
                        let sample = scratch.sample_mut(channel, frame);
                        *sample = if effective { *sample * user } else { 0.0 };
                        peak = peak.max(sample.abs());
                        sum += f64::from(*sample).powi(2);
                    }
                }
                slot.meter = BusMeter {
                    peak,
                    rms: (sum / (frames * channels).max(1) as f64).sqrt() as f32,
                };
            }

            if is_master {
                let slot = &self.buses[index];
                out.copy_prefix_from(&slot.scratch, frames);
            } else {
                if let Some(parent_id) = parent_id
                    && let Some(parent_index) = self.find_index(parent_id)
                {
                    let [parent, source] = self
                        .buses
                        .get_disjoint_mut([parent_index, index])
                        .expect("validated parent edge");
                    if let Some(line) = self
                        .latency
                        .buses
                        .get_mut(index)
                        .map(|bus| &mut bus.parent)
                        .filter(|line| line.active())
                    {
                        for frame in 0..frames {
                            for ch in 0..channels {
                                *parent.scratch.sample_mut(ch, frame) +=
                                    line.tick(ch, source.scratch.sample(ch, frame));
                            }
                            line.advance();
                        }
                    } else {
                        parent
                            .scratch
                            .add_prefix_from_scaled(&source.scratch, frames, 1.0);
                    }
                }
                for s in 0..self.buses[index].sends.len() {
                    let send = &self.buses[index].sends[s];
                    if !send.active {
                        continue;
                    }
                    let target_index = self.find_index(send.target).expect("validated send target");
                    let [source, target] = self
                        .buses
                        .get_disjoint_mut([index, target_index])
                        .expect("validated send edge");
                    let send = &mut source.sends[s];
                    if let Some(line) = self.latency.send_line(index, s, send.target) {
                        // Gain is evaluated at the source clock, not when the
                        // previously sent sample leaves the delay line.
                        for frame in 0..frames {
                            let gain = send.gain.next();
                            for ch in 0..channels {
                                *target.scratch.sample_mut(ch, frame) +=
                                    line.tick(ch, source.scratch.sample(ch, frame) * gain);
                            }
                            line.advance();
                        }
                        continue;
                    }
                    let source_stride = source.scratch.frames();
                    let source_data = source.scratch.samples();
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
        // Smoothing advanced every ramp; route estimates depend on current values.
        self.invalidate_route_cache();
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

    #[test]
    fn snapshot_estimates_follow_mix_order_weights_and_remaining_fades() {
        let mut mixer = Mixer::new(MixerConfig::new(config()));
        let bus = BusId::MASTER;
        // Insert in reverse priority. The higher priority layer halves the
        // result of a half-weight blend from unity to three.
        assert!(mixer.set_weighted_layer(Some((2, 1, 0.5)), bus, 0, Some(0.), 0.));
        assert!(mixer.set_weighted_layer(Some((1, 2, 0.5)), bus, 1, Some(3.), 0.));
        assert!(mixer.set_weighted_layer(Some((3, 3, 0.)), bus, 2, Some(9.), 0.));
        assert_eq!(mixer.estimated_route_gain(bus), 1.);

        // Increasing the weight of a quieter snapshot makes the route fall.
        assert!(mixer.set_weighted_layer(Some((2, 1, 1.)), bus, 0, Some(0.), 5.));
        assert!((mixer.estimated_route_gain_after(bus, 120) - 0.5).abs() < 1e-5);
        assert_eq!(mixer.estimated_route_gain_after(bus, 240), 0.);
        assert_eq!(mixer.estimated_route_gain(bus), 1.);
        let mut out = AudioBuffer::new(2, 256);
        mixer.begin_block(240);
        mixer.add_to_bus(bus, &constant_buffer(240, 1.), 240);
        mixer.process(240, &mut out);
        assert!((out.sample(0, 119) - 0.5).abs() < 1e-5);
        assert_eq!(out.sample(0, 239), 0.);
        assert_eq!(mixer.estimated_route_gain(bus), 0.);

        // A release can reveal a louder route immediately for admission.
        assert!(mixer.set_weighted_layer(Some((2, 1, 0.)), bus, 0, None, 5.));
        assert_eq!(mixer.estimated_route_gain(bus), 2.);
    }

    #[test]
    fn estimated_route_gain_caches_and_invalidates_on_changes_and_process() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        mixer.add_bus(BusId(1), Arc::from("A"), None).unwrap();

        assert!((mixer.estimated_route_gain(BusId(1)) - 1.0).abs() < 1e-6);
        assert!(mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 1.0).abs() < 1e-6);
        assert!(mixer.route_cache_valid.get());

        mixer.set_bus_volume(BusId(1), 2.0).unwrap();
        assert!(!mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 2.0).abs() < 1e-6);

        // The estimate uses max(current, target): current is still 1 here.
        mixer.set_bus_volume(BusId(1), 0.25).unwrap();
        assert!(!mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 1.0).abs() < 1e-6);
        assert!(mixer.route_cache_valid.get());
        let mut out = AudioBuffer::new(2, 256);
        mixer.begin_block(256);
        mixer.process(256, &mut out);
        assert!(!mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 0.25).abs() < 1e-6);

        mixer.set_user_gain(BusId(1), 0.5).unwrap();
        assert!(!mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 0.25).abs() < 1e-6);
        mixer.begin_block(256);
        mixer.process(256, &mut out);
        assert!(!mixer.route_cache_valid.get());
        assert!((mixer.estimated_route_gain(BusId(1)) - 0.125).abs() < 1e-6);

        mixer.set_mix_gain(BusId(1), 0.5, 5.0).unwrap();
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.set_bus_mute(BusId(1), true).unwrap();
        assert!(!mixer.route_cache_valid.get());
        assert_eq!(mixer.estimated_route_gain(BusId(1)), 0.0);
        mixer.set_bus_mute(BusId(1), false).unwrap();
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.set_bus_solo(BusId(1), true).unwrap();
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.add_bus(BusId(2), Arc::from("B"), None).unwrap();
        assert!(!mixer.route_cache_valid.get());
        mixer.set_bus_solo(BusId(1), false).unwrap();
        mixer.set_bus_send(BusId(1), BusId(2), 0.5).unwrap();
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.set_bus_send(BusId(1), BusId(2), 0.25).unwrap();
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.remove_bus_send(BusId(1), BusId(2));
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));

        mixer.set_bus_send(BusId(1), BusId(2), 0.5).unwrap();
        let _ = mixer.estimated_route_gain(BusId(1));
        mixer.retain_sends(|_, _| false);
        assert!(!mixer.route_cache_valid.get());
        let _ = mixer.estimated_route_gain(BusId(1));
    }

    #[test]
    fn estimated_route_gain_uses_topological_order_and_sends() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        for id in 1..=3 {
            mixer
                .add_bus(BusId(id), Arc::from(format!("Bus{id}")), None)
                .unwrap();
        }
        // Add sends from earlier to later buses; the mixer reorders the
        // processing topology so targets are estimated first.
        mixer.set_bus_send(BusId(1), BusId(2), 0.5).unwrap();
        mixer.set_bus_send(BusId(2), BusId(3), 0.5).unwrap();

        // C = 1; B = 1 + 0.5 * C = 1.5; A = 1 + 0.5 * B = 1.75.
        assert!((mixer.estimated_route_gain(BusId(3)) - 1.0).abs() < 1e-6);
        assert!((mixer.estimated_route_gain(BusId(2)) - 1.5).abs() < 1e-6);
        assert!((mixer.estimated_route_gain(BusId(1)) - 1.75).abs() < 1e-6);
    }

    #[test]
    fn estimated_route_gain_send_bypasses_muted_parent() {
        let audio = config();
        let mut mixer = Mixer::new(MixerConfig::new(audio));
        mixer.add_bus(BusId(1), Arc::from("Parent"), None).unwrap();
        mixer.add_bus(BusId(2), Arc::from("Return"), None).unwrap();
        mixer
            .add_bus(BusId(3), Arc::from("Source"), Some(BusId(1)))
            .unwrap();
        mixer.set_bus_send(BusId(3), BusId(2), 0.5).unwrap();
        mixer.set_bus_mute(BusId(1), true).unwrap();

        // Direct parent path is muted, but the post-fader send still reaches
        // the audible return bus.
        assert!((mixer.estimated_route_gain(BusId(3)) - 0.5).abs() < 1e-6);
    }
}
