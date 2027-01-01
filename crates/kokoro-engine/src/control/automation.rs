//! Resolve parameter ownership on the control side. Only numeric targets cross
//! the command queue; the mixer owns the actual ramps and filter histories.
use super::*;
use std::collections::BTreeMap;

/// A bus fader, existing filter instance or post-fader send. Effect indices are
/// returned by [`EngineControl::add_bus_effect_with_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BusRtpcTarget {
    /// Linear bus fader before effects and independent user gain.
    Volume { bus: BusId },
    /// Low-pass or high-pass cutoff in Hz.
    FilterFrequency { bus: BusId, index: usize },
    /// Low-pass or high-pass quality factor.
    FilterQ { bus: BusId, index: usize },
    /// Linear gain on a configured send. Never creates a route.
    SendGain { source: BusId, target: BusId },
}

impl BusRtpcTarget {
    fn filter(self) -> Option<(BusId, usize, &'static str)> {
        match self {
            Self::FilterFrequency { bus, index } => Some((bus, index, "frequency")),
            Self::FilterQ { bus, index } => Some((bus, index, "q")),
            Self::Volume { .. } | Self::SendGain { .. } => None,
        }
    }

    fn bounds(self) -> (f32, f32) {
        match self {
            Self::FilterFrequency { .. } => (20., 20_000.),
            Self::FilterQ { .. } => (0.1, 20.),
            Self::Volume { .. } | Self::SendGain { .. } => (0., 16.),
        }
    }

    fn base(self, state: &ControlState) -> Option<f32> {
        if let Self::Volume { bus } = self {
            return Some(state.buses.get(&bus)?.volume);
        }
        if let Self::SendGain { source, target } = self {
            return state.bus_sends.get(&(source, target)).copied();
        }
        let (bus, index, param) = self.filter()?;
        let effect = state.buses.get(&bus)?.effects.get(index)?;
        if !matches!(effect.name.as_str(), "lowpass" | "highpass")
            || !effect.params.iter().any(|p| p.name == param)
        {
            return None;
        }
        state
            .effect_params
            .get(&(bus, index, param.into()))
            .copied()
            .filter(|v| v.is_finite())
    }
}

/// Shape of a clamped global bus automation mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BusRtpcCurve {
    #[default]
    Linear,
    /// Interpolate dB endpoints, then convert to amplitude. Gains only.
    Decibels,
    /// Geometric interpolation between strictly positive values.
    Logarithmic,
    /// Equal intervals, rounded down. One interval switches only at the end.
    Stepped { steps: u16 },
    /// Raise normalized input to a finite positive power.
    Power { exponent: f32 },
    /// Monotone cubic with normalized endpoint slopes in 0..=3.
    Hermite { start_slope: f32, end_slope: f32 },
}

/// Per-target combination. All active offsets precede all active scales.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BusRtpcMode {
    /// Highest priority wins. Ties favor the most recently bound parameter.
    #[default]
    Override,
    Add,
    Multiply,
}

/// A mapping from a global RTPC. Output endpoints may descend.
#[derive(Clone, Debug, PartialEq)]
pub struct Mapping<T> {
    pub parameter: String,
    pub target: T,
    pub input_min: f32,
    pub input_max: f32,
    pub output_min: f32,
    pub output_max: f32,
    pub priority: i16,
    pub curve: BusRtpcCurve,
    pub mode: BusRtpcMode,
    pub smoothing_ms: f32,
}

pub type BusRtpcBinding = Mapping<BusRtpcTarget>;
impl<T> Mapping<T> {
    /// Creates a binding at priority zero.
    pub fn new(
        parameter: impl Into<String>,
        target: T,
        input_min: f32,
        input_max: f32,
        output_min: f32,
        output_max: f32,
    ) -> Self {
        Self {
            parameter: parameter.into(),
            target,
            input_min,
            input_max,
            output_min,
            output_max,
            priority: 0,
            curve: BusRtpcCurve::Linear,
            mode: BusRtpcMode::Override,
            smoothing_ms: 5.,
        }
    }

    pub fn with_priority(mut self, priority: i16) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_curve(mut self, curve: BusRtpcCurve) -> Self {
        self.curve = curve;
        self
    }

    pub fn with_mode(mut self, mode: BusRtpcMode) -> Self {
        self.mode = mode;
        self
    }

    /// Transition time in milliseconds. Zero requests an immediate change.
    pub fn with_smoothing_ms(mut self, smoothing_ms: f32) -> Self {
        self.smoothing_ms = smoothing_ms;
        self
    }

    pub(crate) fn validate_range(&self, (lo, hi): (f32, f32), gain: bool) -> EngineResult<()> {
        let range = match self.mode {
            BusRtpcMode::Override => lo..=hi,
            BusRtpcMode::Add => -hi..=hi,
            BusRtpcMode::Multiply => 0.0..=16.0,
        };
        let range = if self.curve == BusRtpcCurve::Decibels {
            -120.0..=24.0
        } else {
            range
        };
        let valid_curve = match self.curve {
            BusRtpcCurve::Linear => true,
            BusRtpcCurve::Decibels => gain && self.mode != BusRtpcMode::Add,
            BusRtpcCurve::Logarithmic => self.output_min > 0. && self.output_max > 0.,
            BusRtpcCurve::Stepped { steps } => steps > 0,
            BusRtpcCurve::Power { exponent } => exponent.is_finite() && exponent > 0.,
            BusRtpcCurve::Hermite {
                start_slope,
                end_slope,
            } => (0.0..=3.0).contains(&start_slope) && (0.0..=3.0).contains(&end_slope),
        };
        if ShortName::new(&self.parameter).is_none()
            || !self.input_min.is_finite()
            || !self.input_max.is_finite()
            || self.input_min >= self.input_max
            || !range.contains(&self.output_min)
            || !range.contains(&self.output_max)
            || !(0.0..=60_000.0).contains(&self.smoothing_ms)
            || !valid_curve
        {
            return Err(EngineError::InvalidValue(
                "invalid RTPC name, curve, range or smoothing",
            ));
        }
        Ok(())
    }

    pub(crate) fn map(&self, value: f32) -> f64 {
        // Even a range spanning both finite f32 extrema must not overflow.
        let t = ((f64::from(value) - f64::from(self.input_min))
            / (f64::from(self.input_max) - f64::from(self.input_min)))
        .clamp(0., 1.);
        let a = f64::from(self.output_min);
        let b = f64::from(self.output_max);
        let blend = |u: f64| a * (1. - u) + b * u;
        match self.curve {
            BusRtpcCurve::Linear => blend(t),
            BusRtpcCurve::Decibels => 10f64.powf(blend(t) / 20.),
            BusRtpcCurve::Logarithmic => ((1. - t) * a.ln() + t * b.ln()).exp(),
            BusRtpcCurve::Stepped { steps } => {
                let n = f64::from(steps);
                blend((t * n).floor() / n)
            }
            BusRtpcCurve::Power { exponent } => blend(t.powf(f64::from(exponent))),
            BusRtpcCurve::Hermite {
                start_slope,
                end_slope,
            } => {
                let u = t * t * (3. - 2. * t)
                    + t * (1. - t) * ((1. - t) * f64::from(start_slope) - t * f64::from(end_slope));
                blend(u.clamp(0., 1.))
            }
        }
    }
}

impl BusRtpcBinding {
    fn validate(&self) -> EngineResult<()> {
        self.validate_range(self.target.bounds(), self.target.filter().is_none())
    }
}
pub(super) type Bindings = BTreeMap<BusRtpcTarget, Vec<BusRtpcBinding>>;

#[derive(Clone, Copy)]
pub(crate) struct BusUpdate(BusRtpcTarget, f32, f32);

/// The common case (frequency, Q and one send) fits inside the command.
/// Larger fan-outs still consume just one FIFO entry and one retirement.
#[derive(Default)]
pub(crate) struct BusUpdates {
    inline: [Option<BusUpdate>; 3],
    extra: Vec<BusUpdate>,
}

impl BusUpdates {
    fn push(&mut self, update: BusUpdate) {
        if let Some(slot) = self.inline.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(update);
        } else {
            self.extra.push(update);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inline[0].is_none()
    }

    pub(crate) fn apply(self, mixer: &mut kokoro_mixer::Mixer) -> Vec<BusUpdate> {
        for update in self
            .inline
            .into_iter()
            .flatten()
            .chain(self.extra.iter().copied())
        {
            update.apply(mixer);
        }
        self.extra
    }
}

impl BusUpdate {
    fn apply(self, mixer: &mut kokoro_mixer::Mixer) {
        let Self(target, value, ms) = self;
        if let Some((bus, index, param)) = target.filter() {
            mixer.set_effect_param_at_smoothed(bus, index, param, value, ms);
        } else if let BusRtpcTarget::SendGain { source, target } = target {
            mixer.set_send_gain_smoothed(source, target, value, ms);
        } else if let BusRtpcTarget::Volume { bus } = target {
            let _ = mixer.set_bus_volume_smoothed(bus, value, ms);
        }
    }
}

impl ControlState {
    // The highest-priority active contributor owns the shared ramp. Later
    // bindings break ties. Values never reorder bindings.
    fn resolve(
        &self,
        base: f32,
        bindings: &[BusRtpcBinding],
        change: Option<(&str, Option<f32>)>,
    ) -> Option<(f32, f32)> {
        let mut owner: Option<&BusRtpcBinding> = None;
        let mut winner: Option<(i16, f64)> = None;
        let mut sum = 0.;
        // Summing logs keeps a long chain of multipliers from overflowing
        // before a later attenuation or zero factor is applied.
        let mut log_scale = 0.;
        for binding in bindings {
            let Some(value) = (match change {
                Some((name, next)) if binding.parameter == name => next,
                _ => self.rtpcs.get(&binding.parameter).copied(),
            }) else {
                continue;
            };
            if owner.is_none_or(|prev| binding.priority >= prev.priority) {
                owner = Some(binding);
            }
            match binding.mode {
                BusRtpcMode::Override => {
                    if winner.is_none_or(|(priority, _)| binding.priority >= priority) {
                        winner = Some((binding.priority, binding.map(value)));
                    }
                }
                BusRtpcMode::Add => sum += binding.map(value),
                BusRtpcMode::Multiply => log_scale += binding.map(value).ln(),
            }
        }
        let owner = owner?;
        let initial = winner.map_or(f64::from(base), |(_, value)| value) + sum;
        let (lo, hi) = owner.target.bounds();
        let value = if initial <= 0. {
            lo
        } else {
            (initial * log_scale.exp()) as f32
        };
        Some((value.clamp(lo, hi), owner.smoothing_ms))
    }

    pub(super) fn automated(&self, target: BusRtpcTarget, base: f32) -> (f32, f32) {
        self.bindings
            .get(&target)
            .and_then(|bindings| self.resolve(base, bindings, None))
            .unwrap_or((base, 5.))
    }

    pub(super) fn effect_value(
        &self,
        bus: BusId,
        index: usize,
        param: &str,
        base: f32,
    ) -> (f32, f32) {
        let target = match param {
            "frequency" => BusRtpcTarget::FilterFrequency { bus, index },
            "q" => BusRtpcTarget::FilterQ { bus, index },
            _ => return (base, 5.),
        };
        self.automated(target, base)
    }

    fn binding_update(
        &self,
        target: BusRtpcTarget,
        bindings: &[BusRtpcBinding],
        change: Option<(&str, Option<f32>)>,
    ) -> Option<BusUpdate> {
        // A removed send remains dormant until its route is restored.
        let base = target.base(self)?;
        let old = self
            .bindings
            .get(&target)
            .and_then(|b| self.resolve(base, b, None));
        let new = self.resolve(base, bindings, change);
        if old == new {
            return None;
        }
        // On clearing the final contributor, use its fade to the current base.
        let (value, ms) = new.unwrap_or_else(|| (base, old.unwrap().1));
        Some(BusUpdate(target, value, ms))
    }
}

impl EngineControl {
    /// Bind or replace a single (parameter, target) pair.
    pub fn bind_bus_rtpc(&self, binding: BusRtpcBinding) -> EngineResult<()> {
        self.bind_bus_rtpcs(std::slice::from_ref(&binding))
    }

    /// Bind a batch atomically in slice order, keeping unrelated bindings.
    /// Repeated pairs use the last mapping. An empty batch is a no-op.
    pub fn bind_bus_rtpcs(&self, bindings: &[BusRtpcBinding]) -> EngineResult<()> {
        if bindings.is_empty() {
            return Ok(());
        }
        let mut state = self.lock_state();
        let mut pending = Bindings::new();
        for binding in bindings {
            binding.validate()?;
            let target = binding.target;
            if target.base(&state).is_none() {
                return Err(EngineError::InvalidValue("unknown bus filter or send"));
            }
            let next = pending
                .entry(target)
                .or_insert_with(|| state.bindings.get(&target).cloned().unwrap_or_default());
            next.retain(|b| b.parameter != binding.parameter);
            if next.len() >= self.config().max_rtpcs {
                return Err(EngineError::CapacityExceeded("bus RTPC bindings"));
            }
            next.push(binding.clone());
        }
        self.submit_bindings(&mut state, pending)
    }

    /// Remove a binding, restoring the next active binding or latest base.
    pub fn unbind_bus_rtpc(&self, parameter: &str, target: BusRtpcTarget) -> EngineResult<()> {
        let mut state = self.lock_state();
        let mut next = state.bindings.get(&target).cloned().unwrap_or_default();
        let Some(i) = next.iter().position(|b| b.parameter == parameter) else {
            return Err(EngineError::InvalidValue("unknown bus RTPC binding"));
        };
        next.remove(i);
        self.submit_bindings(&mut state, Bindings::from([(target, next)]))
    }

    fn submit_bindings(&self, state: &mut ControlState, pending: Bindings) -> EngineResult<()> {
        let mut updates = BusUpdates::default();
        for (&target, bindings) in &pending {
            if let Some(update) = state.binding_update(target, bindings, None) {
                updates.push(update);
            }
        }
        self.send(AudioCommand::SetBusAutomation(updates))?;
        for (target, next) in pending {
            if next.is_empty() {
                state.bindings.remove(&target);
            } else {
                state.bindings.insert(target, next);
            }
        }
        Ok(())
    }

    /// Set a finite global RTPC value for voices and all bound bus targets in
    /// one command. Names must contain 1..=32 bytes.
    pub fn set_rtpc(&self, name: &str, value: f32) -> EngineResult<()> {
        self.change_rtpc(name, Some(value))
    }

    /// Release a global RTPC slot. Bus bindings become inactive; voice
    /// bindings without local overrides read their usual unset value (zero).
    pub fn clear_rtpc(&self, name: &str) -> EngineResult<()> {
        self.change_rtpc(name, None)
    }

    fn change_rtpc(&self, name: &str, value: Option<f32>) -> EngineResult<()> {
        if value.is_some_and(|v| !v.is_finite()) {
            return Err(EngineError::InvalidValue("RTPC value must be finite"));
        }
        let key = ShortName::new(name)
            .ok_or(EngineError::InvalidValue("RTPC name must be 1..=32 bytes"))?;
        let mut state = self.lock_state();
        if value.is_some()
            && !state.rtpcs.contains_key(name)
            && state.rtpcs.len() >= self.config().max_rtpcs
        {
            return Err(EngineError::CapacityExceeded("RTPC parameters"));
        }
        let mut updates = BusUpdates::default();
        for (&target, bindings) in &state.bindings {
            if !bindings.iter().any(|b| b.parameter == name) {
                continue;
            }
            if let Some(update) = state.binding_update(target, bindings, Some((name, value))) {
                updates.push(update);
            }
        }
        self.send(AudioCommand::SetRtpc {
            name: key,
            value,
            updates,
        })?;
        if let Some(value) = value {
            if let Some(current) = state.rtpcs.get_mut(name) {
                *current = value;
            } else {
                state.rtpcs.insert(name.to_owned(), value);
            }
        } else {
            state.rtpcs.remove(name);
        }
        Ok(())
    }

    /// Crossfade the selected effect to dry (`true`) or back to wet (`false`).
    /// Bypass is independent of snapshots. The effect keeps processing input.
    pub fn set_bus_effect_bypass(
        &self,
        bus: BusId,
        index: usize,
        bypass: bool,
        fade_ms: f32,
    ) -> EngineResult<()> {
        let state = self.lock_state();
        let record = state
            .buses
            .get(&bus)
            .ok_or_else(|| EngineError::BusNotFound(format!("{bus:?}")))?;
        if index >= record.effects.len() || !fade_ms.is_finite() || fade_ms < 0. {
            return Err(EngineError::InvalidValue(
                "invalid effect index or bypass fade",
            ));
        }
        self.send(AudioCommand::SetBusEffectBypass {
            bus,
            index,
            bypass,
            fade_ms,
        })
    }
}
