use kokoro_types::{AudioBuffer, AudioConfig};

/// Describes a parameter exposed by an effect.
#[derive(Clone, Copy, Debug)]
pub struct ParamDesc {
    /// Parameter name accepted by [`AudioEffect::set_param`].
    pub name: &'static str,
    /// Human readable unit (for example `ms`, `Hz`, `dB`).
    pub unit: &'static str,
    /// Kind of value.
    pub kind: ParamKind,
}

/// Hint about a parameter's valid range.
#[derive(Clone, Copy, Debug)]
pub enum ParamKind {
    /// Unbounded or externally bounded float.
    Float { min: f32, max: f32 },
    /// Strict bounds, also checked on the control side before publishing a change.
    Bounded { min: f32, max: f32 },
    /// Normalized value in `[0, 1]`.
    Normalized,
}

/// A realtime-safe audio effect.
///
/// # Contract
///
/// * [`AudioEffect::prepare`] may allocate and is called on a control thread
///   before the effect enters the audio thread.
/// * [`AudioEffect::process`] must not allocate, block, perform I/O or log.
/// * [`AudioEffect::reset`] must not allocate and clears internal state.
/// * Effects are processed in place on a planar [`AudioBuffer`].
pub trait AudioEffect: Send {
    /// Short human readable effect name.
    fn name(&self) -> &'static str;

    /// Prepares internal buffers for `config`. Called on the control thread.
    fn prepare(&mut self, config: &AudioConfig);

    /// Processes the first `frames` frames of the buffer in place.
    ///
    /// `frames` may be smaller than `buffer.frames()` because scratch buffers
    /// are allocated for `max_block_size` while callbacks vary in length.
    /// Must be realtime-safe.
    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize);

    /// Clears internal state (delay lines, filter states, envelopes).
    fn reset(&mut self);

    /// Sets a parameter by name. Returns `true` when the parameter exists.
    /// Called on the audio thread: must not allocate, block, perform I/O or log.
    fn set_param(&mut self, _param: &str, _value: f32) -> bool {
        false
    }

    /// Request a transition in milliseconds. Effects without custom ramp
    /// durations retain their native handling. Same realtime contract as set_param.
    fn set_param_smoothed(&mut self, param: &str, value: f32, _ms: f32) -> bool {
        self.set_param(param, value)
    }

    /// Describes the parameters exposed by this effect.
    fn params(&self) -> &'static [ParamDesc] {
        &[]
    }

    /// Returns the configured parameter value for control-side snapshot capture.
    fn param_value(&self, _param: &str) -> Option<f32> {
        None
    }

    /// Number of frames of tail produced after input stops.
    fn tail_frames(&self) -> usize {
        0
    }

    /// Processing latency in frames. For bus compensation this is sampled
    /// after `prepare` and must remain fixed across parameter changes. Do not
    /// include audible delays such as echoes, pre-delay or interaural offsets.
    fn latency_frames(&self) -> usize {
        0
    }

    /// Approximate resident heap bytes including the boxed value and owned
    /// buffer capacities, excluding allocator bookkeeping.
    fn resident_bytes(&self) -> usize {
        0
    }

    /// Whether [`AudioEffect::reset`] safely clears state on virtualization
    /// handoff. Effects that need continuous history may return `false`.
    fn supports_handoff_reset(&self) -> bool {
        true
    }
}

/// A fixed-capacity chain of effects processed in insertion order.
///
/// The chain preallocates its `Vec` capacity in [`EffectChain::new`]. Pushing
/// an already-prepared effect on the audio thread does not allocate as long as
/// the capacity is not exceeded.
pub struct EffectChain {
    effects: Vec<Box<dyn AudioEffect>>,
    capacity: usize,
}

impl EffectChain {
    /// Creates an empty chain with room for `capacity` effects.
    pub fn new(capacity: usize) -> Self {
        Self {
            effects: Vec::with_capacity(capacity),
            capacity,
        }
    }

    /// Adds an effect if capacity allows.
    ///
    /// Does not allocate when capacity was reserved and at least one slot is
    /// free. Returns the effect back if the chain is full.
    pub fn push(&mut self, effect: Box<dyn AudioEffect>) -> Result<(), Box<dyn AudioEffect>> {
        if self.effects.len() >= self.capacity {
            return Err(effect);
        }
        self.effects.push(effect);
        Ok(())
    }

    /// Removes and returns the last effect without dropping it on the caller's
    /// thread. Useful for returning effects through a garbage queue.
    pub fn pop(&mut self) -> Option<Box<dyn AudioEffect>> {
        self.effects.pop()
    }

    /// Returns the number of effects in the chain.
    pub fn len(&self) -> usize {
        self.effects.len()
    }

    /// Returns `true` if the chain has no effects.
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    /// Maximum number of effects allowed in this chain.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Prepares every effect in order.
    pub fn prepare(&mut self, config: &AudioConfig) {
        for effect in &mut self.effects {
            effect.prepare(config);
        }
    }

    /// Resets every effect in order.
    pub fn reset(&mut self) {
        for effect in &mut self.effects {
            effect.reset();
        }
    }

    /// Resets only effects that opt into bounded handoff reset.
    pub fn reset_handoff(&mut self) {
        for effect in &mut self.effects {
            if effect.supports_handoff_reset() {
                effect.reset();
            }
        }
    }

    /// Total resident bytes reported by effects in this chain.
    pub fn resident_bytes(&self) -> usize {
        self.effects.iter().fold(0usize, |sum, effect| {
            sum.saturating_add(effect.resident_bytes())
        })
    }

    /// Processes the first `frames` frames through every effect in order.
    pub fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        for effect in &mut self.effects {
            effect.process(buffer, frames);
        }
    }

    /// Sets a parameter on the first effect whose name matches `effect_name`.
    pub fn set_effect_param(&mut self, effect_name: &str, param: &str, value: f32) -> bool {
        for effect in &mut self.effects {
            if effect.name() == effect_name {
                return effect.set_param(param, value);
            }
        }
        false
    }

    /// Sets a parameter on one effect instance by its insertion index.
    pub fn set_param_at(&mut self, index: usize, param: &str, value: f32) -> bool {
        self.effects
            .get_mut(index)
            .is_some_and(|effect| effect.set_param(param, value))
    }

    /// Sets one parameter with a requested smoothing time in milliseconds.
    pub fn set_param_at_smoothed(
        &mut self,
        index: usize,
        param: &str,
        value: f32,
        ms: f32,
    ) -> bool {
        self.effects
            .get_mut(index)
            .is_some_and(|effect| effect.set_param_smoothed(param, value, ms))
    }

    /// Iterates over the effects.
    pub fn iter<'a>(&'a self) -> impl Iterator<Item = &'a (dyn AudioEffect + 'static)> + 'a {
        self.effects.iter().map(|e| e.as_ref())
    }

    /// Iterates mutably over the effects.
    pub fn iter_mut<'a>(
        &'a mut self,
    ) -> impl Iterator<Item = &'a mut (dyn AudioEffect + 'static)> + 'a {
        self.effects.iter_mut().map(|e| e.as_mut())
    }

    /// Total tail frames of all effects.
    pub fn tail_frames(&self) -> usize {
        self.effects
            .iter()
            .fold(0usize, |total, e| total.saturating_add(e.tail_frames()))
    }

    /// Total latency frames of all effects.
    pub fn latency_frames(&self) -> usize {
        self.effects
            .iter()
            .fold(0usize, |total, e| total.saturating_add(e.latency_frames()))
    }
}

impl Default for EffectChain {
    fn default() -> Self {
        Self::new(8)
    }
}
