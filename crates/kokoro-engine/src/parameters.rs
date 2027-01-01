use crate::{
    ParameterOperation,
    event::{RegisteredEvent, VoiceParameterTarget},
};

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
pub(crate) struct ParameterSlot {
    pub(crate) active: bool,
    pub(crate) name: ShortName,
    pub(crate) value: f32,
}

pub(crate) fn set_parameter(slots: &mut [ParameterSlot], name: ShortName, value: f32) {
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

#[derive(Default, Copy, Clone)]
struct Accumulator {
    owner: Option<(i16, f32)>,
    winner: Option<(i16, f64)>,
    sum: f64,
    log_scale: f64,
}
pub(crate) fn eval_parameter_mappings(
    event: &RegisteredEvent,
    parameters: &[ParameterSlot],
    instance: Option<&crate::instance::InstanceData>,
) -> (f32, f32, f32, [Option<f32>; 3]) {
    let mut targets = [Accumulator::default(); 3];
    for (i, b) in event.parameter_mappings.iter().enumerate() {
        let Some(value) = instance
            .and_then(|ctx| ctx.value(i))
            .or_else(|| {
                let v =
                    f32::from_bits(event.parameters[i].load(std::sync::atomic::Ordering::Relaxed));
                v.is_finite().then_some(v)
            })
            .or_else(|| {
                parameters
                    .iter()
                    .find(|s| s.active && s.name.as_str() == b.parameter)
                    .map(|s| s.value)
            })
        else {
            continue;
        };
        let a = &mut targets[b.target as usize];
        if a.owner.is_none_or(|(p, _)| p <= b.priority) {
            a.owner = Some((b.priority, b.smoothing_ms));
        }
        match b.mode {
            ParameterOperation::Override => {
                if a.winner.is_none_or(|(p, _)| p <= b.priority) {
                    a.winner = Some((b.priority, b.map(value)));
                }
            }
            ParameterOperation::Add => a.sum += b.map(value),
            ParameterOperation::Multiply => a.log_scale += b.map(value).ln(),
        }
    }
    let result = |t: VoiceParameterTarget, base| {
        let a = targets[t as usize];
        let (lo, hi) = t.bounds();
        let v = a.winner.map_or(base, |(_, v)| v) + a.sum;
        if v == 0. {
            lo.max(0.)
        } else {
            ((v * a.log_scale.exp()) as f32).clamp(lo, hi)
        }
    };
    let mut gain = result(VoiceParameterTarget::Gain, 1.);
    if let Some(ctx) = instance
        && let Some((name, low, high)) = ctx.music.as_ref().and_then(|m| m.blend)
    {
        let value = ctx
            .value(event.parameter_mappings.len())
            .or_else(|| {
                let i = event
                    .parameter_mappings
                    .iter()
                    .position(|b| b.parameter == name.as_str())?;
                let v =
                    f32::from_bits(event.parameters[i].load(std::sync::atomic::Ordering::Relaxed));
                v.is_finite().then_some(v)
            })
            .or_else(|| {
                parameters
                    .iter()
                    .find(|p| p.active && p.name == name)
                    .map(|p| p.value)
            })
            .unwrap_or(0.);
        gain *= ((f64::from(value) - f64::from(low)) / (f64::from(high) - f64::from(low)))
            .clamp(0., 1.) as f32;
    }
    (
        gain,
        result(VoiceParameterTarget::Pitch, 1.),
        result(VoiceParameterTarget::Pan, 0.),
        targets.map(|a| a.owner.map(|(_, ms)| ms)),
    )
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
