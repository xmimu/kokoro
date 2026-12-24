use crate::event::{RtpcBinding, RtpcTarget};

const SHORT_NAME_MAX: usize = 32;

/// Fixed-size inline UTF-8 name used in commands and parameter tables so the
/// audio thread never frees heap strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RtpcSlot {
    pub(crate) active: bool,
    pub(crate) name: ShortName,
    pub(crate) value: f32,
}

pub(crate) fn set_rtpc(slots: &mut [RtpcSlot], name: ShortName, value: f32) {
    for slot in slots.iter_mut() {
        if slot.active && slot.name == name {
            slot.value = value;
            return;
        }
    }
    for slot in slots.iter_mut() {
        if !slot.active {
            slot.active = true;
            slot.name = name;
            slot.value = value;
            return;
        }
    }
}

pub(crate) fn rtpc_value(slots: &[RtpcSlot], name: &str) -> f32 {
    slots
        .iter()
        .find(|slot| slot.active && slot.name.as_str() == name)
        .map(|slot| slot.value)
        .unwrap_or(0.0)
}

/// Evaluates all RTPC bindings against the current global RTPC values.
///
/// Returns `(gain_multiplier, pitch_multiplier, pan_offset)`.
pub(crate) fn eval_rtpc_bindings(
    bindings: &[RtpcBinding],
    rtpcs: &[RtpcSlot],
    instance: Option<&crate::instance::InstanceData>,
) -> (f32, f32, f32) {
    let mut gain = 1.0_f32;
    let mut pitch = 1.0_f32;
    let mut pan = 0.0_f32;

    for (index, binding) in bindings.iter().enumerate() {
        let value = instance
            .and_then(|ctx| ctx.value(index))
            .unwrap_or_else(|| rtpc_value(rtpcs, &binding.parameter));
        let span = binding.input_max - binding.input_min;
        let normalized = if span.abs() <= f32::EPSILON {
            if value >= binding.input_max { 1.0 } else { 0.0 }
        } else {
            ((value - binding.input_min) / span).clamp(0.0, 1.0)
        };
        let mapped = binding.output_min + (binding.output_max - binding.output_min) * normalized;
        match binding.target {
            RtpcTarget::Gain => gain *= mapped.max(0.0),
            RtpcTarget::Pitch => pitch *= mapped.max(0.01),
            RtpcTarget::Pan => pan += mapped,
        }
    }

    (gain, pitch.clamp(0.01, 16.0), pan.clamp(-1.0, 1.0))
}

/// Returns a deterministic step coprime to `count` derived from `seed`.
pub(crate) fn shuffle_step(count: usize, seed: u64) -> usize {
    if count <= 1 {
        return 1;
    }
    let mut step = ((seed as usize) % count).max(1);
    loop {
        if step < count && gcd(step, count) == 1 {
            return step;
        }
        step += 1;
        if step >= count {
            step = 1;
        }
    }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}
