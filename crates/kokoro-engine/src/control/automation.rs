//! Resolve parameter ownership on the control side. Only numeric targets cross
//! the command queue; the mixer owns the actual ramps and filter histories.
use super::*;
use std::collections::BTreeMap;

/// An existing bus filter instance or post-fader send. Effect indices are
/// returned by [`EngineControl::add_bus_effect_with_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BusRtpcTarget {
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
            Self::SendGain { .. } => None,
        }
    }

    fn base(self, state: &ControlState) -> Option<f32> {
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

/// A clamped linear mapping from a named global RTPC. Output endpoints may
/// descend. For each target the highest active priority wins, then newest bind.
#[derive(Clone, Debug, PartialEq)]
pub struct BusRtpcBinding {
    pub parameter: String,
    pub target: BusRtpcTarget,
    pub input_min: f32,
    pub input_max: f32,
    pub output_min: f32,
    pub output_max: f32,
    pub priority: i16,
}

impl BusRtpcBinding {
    /// Creates a binding at priority zero.
    pub fn new(
        parameter: impl Into<String>,
        target: BusRtpcTarget,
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
        }
    }

    pub fn with_priority(mut self, priority: i16) -> Self {
        self.priority = priority;
        self
    }

    fn validate(&self) -> EngineResult<()> {
        let range = match self.target {
            BusRtpcTarget::FilterFrequency { .. } => 20.0..=20_000.0,
            BusRtpcTarget::FilterQ { .. } => 0.1..=20.0,
            BusRtpcTarget::SendGain { .. } => 0.0..=16.0,
        };
        if ShortName::new(&self.parameter).is_none()
            || !self.input_min.is_finite()
            || !self.input_max.is_finite()
            || self.input_min >= self.input_max
            || !range.contains(&self.output_min)
            || !range.contains(&self.output_max)
        {
            return Err(EngineError::InvalidValue("invalid bus RTPC name or range"));
        }
        Ok(())
    }

    fn map(&self, value: f32) -> f32 {
        // Even a range spanning both finite f32 extrema must not overflow.
        let t = ((f64::from(value) - f64::from(self.input_min))
            / (f64::from(self.input_max) - f64::from(self.input_min)))
        .clamp(0., 1.);
        (f64::from(self.output_min) * (1. - t) + f64::from(self.output_max) * t) as f32
    }
}

pub(super) type Bindings = BTreeMap<BusRtpcTarget, Vec<BusRtpcBinding>>;

#[derive(Clone, Copy)]
pub(crate) struct BusUpdate(BusRtpcTarget, f32);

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
    pub(crate) fn apply(self, mixer: &mut kokoro_mixer::Mixer) {
        if let Some((bus, index, param)) = self.0.filter() {
            mixer.set_effect_param_at(bus, index, param, self.1);
        } else if let BusRtpcTarget::SendGain { source, target } = self.0 {
            mixer.set_send_gain(source, target, self.1);
        }
    }
}

impl ControlState {
    fn resolve(
        &self,
        bindings: &[BusRtpcBinding],
        change: Option<(&str, Option<f32>)>,
    ) -> Option<f32> {
        // max_by_key returns the last equal entry. Rebinding moves a pair to
        // the end; changing a value does not change tie-breaking order.
        bindings
            .iter()
            .filter_map(|binding| {
                let value = match change {
                    Some((name, next)) if binding.parameter == name => next,
                    _ => self.rtpcs.get(&binding.parameter).copied(),
                }?;
                Some((binding, value))
            })
            .max_by_key(|(binding, _)| binding.priority)
            .map(|(binding, value)| binding.map(value))
    }

    pub(super) fn automated(&self, target: BusRtpcTarget) -> Option<f32> {
        self.resolve(self.bindings.get(&target)?, None)
    }

    pub(super) fn effect_value(&self, bus: BusId, index: usize, param: &str, base: f32) -> f32 {
        let target = match param {
            "frequency" => BusRtpcTarget::FilterFrequency { bus, index },
            "q" => BusRtpcTarget::FilterQ { bus, index },
            _ => return base,
        };
        self.automated(target).unwrap_or(base)
    }
}

impl EngineControl {
    /// Bind or replace a `(parameter, target)` pair. Only explicitly set
    /// global values participate. At most `max_rtpcs` bindings per target.
    pub fn bind_bus_rtpc(&self, binding: BusRtpcBinding) -> EngineResult<()> {
        binding.validate()?;
        let mut state = self.lock_state();
        let target = binding.target;
        if target.base(&state).is_none() {
            return Err(EngineError::InvalidValue("unknown bus filter or send"));
        }
        let mut next = state.bindings.get(&target).cloned().unwrap_or_default();
        next.retain(|b| b.parameter != binding.parameter);
        if next.len() >= self.config().max_rtpcs {
            return Err(EngineError::CapacityExceeded("bus RTPC bindings"));
        }
        next.push(binding);
        self.submit_bindings(&mut state, target, next)
    }

    /// Remove a binding, restoring the next active binding or latest base.
    pub fn unbind_bus_rtpc(&self, parameter: &str, target: BusRtpcTarget) -> EngineResult<()> {
        let mut state = self.lock_state();
        let mut next = state.bindings.get(&target).cloned().unwrap_or_default();
        let Some(i) = next.iter().position(|b| b.parameter == parameter) else {
            return Err(EngineError::InvalidValue("unknown bus RTPC binding"));
        };
        next.remove(i);
        self.submit_bindings(&mut state, target, next)
    }

    fn submit_bindings(
        &self,
        state: &mut ControlState,
        target: BusRtpcTarget,
        next: Vec<BusRtpcBinding>,
    ) -> EngineResult<()> {
        let update = target
            .base(state)
            .map(|base| BusUpdate(target, state.resolve(&next, None).unwrap_or(base)));
        self.send(AudioCommand::SetBusAutomation(update))?;
        if next.is_empty() {
            state.bindings.remove(&target);
        } else {
            state.bindings.insert(target, next);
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
            // Filter indices are stable. Sends can be temporarily absent,
            // including when a snapshot predates creation of the route.
            if let BusRtpcTarget::SendGain { source, target } = target
                && !state.bus_sends.contains_key(&(source, target))
            {
                continue;
            }
            let next = state.resolve(bindings, Some((name, value)));
            if next != state.resolve(bindings, None)
                && let Some(gain) = next.or_else(|| target.base(&state))
            {
                updates.push(BusUpdate(target, gain));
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
