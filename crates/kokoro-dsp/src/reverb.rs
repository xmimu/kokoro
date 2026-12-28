use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "room_size",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "damping",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "wet",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "dry",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "width",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
];

const COMB_TUNINGS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNINGS: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
const INPUT_GAIN: f32 = 0.015;

struct CombFilter {
    buffer: Vec<f32>,
    index: usize,
    filter_store: f32,
}

impl CombFilter {
    fn new(len: usize) -> Self {
        let len = len.max(1);
        Self {
            buffer: vec![0.0; len],
            index: 0,
            filter_store: 0.0,
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.index = 0;
        self.filter_store = 0.0;
    }

    fn process(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let output = self.buffer[self.index];
        self.filter_store = output * (1.0 - damp) + self.filter_store * damp;
        self.buffer[self.index] = input + self.filter_store * feedback;
        self.index += 1;
        if self.index >= self.buffer.len() {
            self.index = 0;
        }
        output
    }
}

struct AllpassFilter {
    buffer: Vec<f32>,
    index: usize,
}

impl AllpassFilter {
    fn new(len: usize) -> Self {
        let len = len.max(1);
        Self {
            buffer: vec![0.0; len],
            index: 0,
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.index = 0;
    }

    fn process(&mut self, input: f32) -> f32 {
        let buffered = self.buffer[self.index];
        let output = -input + buffered;
        self.buffer[self.index] = input + buffered * 0.5;
        self.index += 1;
        if self.index >= self.buffer.len() {
            self.index = 0;
        }
        output
    }
}

/// Lightweight Freeverb-style stereo reverb (8 combs + 4 allpasses per channel).
///
/// The left and right banks use slightly different delay lengths (stereo
/// spread), producing a wide tail. `room_size`, `damping`, `wet`, `dry` and
/// `width` can be changed at runtime. All delay memories are allocated in
/// [`AudioEffect::prepare`].
pub struct Reverb {
    room_size: SmoothedValue,
    damping: SmoothedValue,
    wet: SmoothedValue,
    dry: SmoothedValue,
    width: SmoothedValue,
    sample_rate: u32,
    smoothing_ms: f32,
    combs: Vec<CombFilter>,
    allpasses: Vec<AllpassFilter>,
    max_delay_len: usize,
}

impl Reverb {
    /// Creates a reverb with dry `1.0` and width `1.0`.
    pub fn new(room_size: f32, damping: f32, wet: f32) -> Self {
        Self {
            room_size: SmoothedValue::new(
                crate::finite_or(room_size, 0.5).clamp(0.0, 1.0),
                48000,
                5.,
            ),
            damping: SmoothedValue::new(crate::finite_or(damping, 0.5).clamp(0.0, 1.0), 48000, 5.),
            wet: SmoothedValue::new(crate::finite_or(wet, 0.0).clamp(0.0, 1.0), 48_000, 5.0),
            dry: SmoothedValue::new(1.0, 48_000, 5.0),
            width: SmoothedValue::new(1., 48000, 5.),
            sample_rate: 48_000,
            smoothing_ms: 5.0,
            combs: Vec::new(),
            allpasses: Vec::new(),
            max_delay_len: 0,
        }
    }

    /// Sets the dry signal level.
    pub fn with_dry(mut self, dry: f32) -> Self {
        let dry = crate::finite_or(dry, 1.0).clamp(0.0, 1.0);
        self.dry.set_immediate(dry);
        self
    }

    /// Sets the stereo width in `[0, 1]`.
    pub fn with_width(mut self, width: f32) -> Self {
        self.width
            .set_immediate(crate::finite_or(width, self.width.target()).clamp(0.0, 1.0));
        self
    }

    /// Room size in `[0, 1]`.
    pub fn room_size(&self) -> f32 {
        self.room_size.target()
    }

    /// Damping in `[0, 1]`.
    pub fn damping(&self) -> f32 {
        self.damping.target()
    }

    /// Wet level in `[0, 1]`.
    pub fn wet(&self) -> f32 {
        self.wet.current()
    }

    /// Dry level in `[0, 1]`.
    pub fn dry(&self) -> f32 {
        self.dry.current()
    }

    /// Stereo width in `[0, 1]`.
    pub fn width(&self) -> f32 {
        self.width.target()
    }

    /// Sets room size in `[0, 1]`.
    pub fn set_room_size(&mut self, room_size: f32) {
        self.room_size
            .set_target(crate::finite_or(room_size, self.room_size()).clamp(0., 1.));
    }

    /// Sets damping in `[0, 1]`.
    pub fn set_damping(&mut self, damping: f32) {
        self.damping
            .set_target(crate::finite_or(damping, self.damping()).clamp(0., 1.));
    }

    /// Sets wet level in `[0, 1]`.
    pub fn set_wet(&mut self, wet: f32) {
        self.wet.set_target(wet.clamp(0.0, 1.0));
    }

    /// Sets dry level in `[0, 1]`.
    pub fn set_dry(&mut self, dry: f32) {
        self.dry.set_target(dry.clamp(0.0, 1.0));
    }

    /// Sets stereo width in `[0, 1]`.
    pub fn set_width(&mut self, width: f32) {
        self.width
            .set_target(crate::finite_or(width, self.width()).clamp(0., 1.));
    }
}

impl AudioEffect for Reverb {
    fn name(&self) -> &'static str {
        "reverb"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        let scale = (config.sample_rate as f32 / 44_100.0).max(0.1);
        self.combs.clear();
        self.allpasses.clear();
        self.max_delay_len = 0;
        for channel in 0..2 {
            let spread = if channel == 1 { STEREO_SPREAD } else { 0 };
            for tuning in COMB_TUNINGS {
                let len = ((tuning + spread) as f32 * scale).round() as usize;
                let len = len.max(1);
                self.max_delay_len = self.max_delay_len.max(len);
                self.combs.push(CombFilter::new(len));
            }
            for tuning in ALLPASS_TUNINGS {
                let len = ((tuning + spread) as f32 * scale).round() as usize;
                let len = len.max(1);
                self.max_delay_len = self.max_delay_len.max(len);
                self.allpasses.push(AllpassFilter::new(len));
            }
        }
        for parameter in [
            &mut self.wet,
            &mut self.dry,
            &mut self.room_size,
            &mut self.damping,
            &mut self.width,
        ] {
            *parameter = SmoothedValue::from_config(parameter.target(), config, self.smoothing_ms);
        }
        self.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let frames = frames.min(buffer.frames());
        if self.combs.len() < 16 || self.allpasses.len() < 8 {
            return;
        }
        let channels = buffer.channels().min(2) as usize;
        for frame in 0..frames {
            let feedback = 0.7 + 0.28 * self.room_size.next();
            let damp = self.damping.next() * 0.4;
            let width = self.width.next();
            let in_l = buffer.sample(0, frame);
            let in_r = if channels >= 2 {
                buffer.sample(1, frame)
            } else {
                in_l
            };
            let input = (in_l + in_r) * INPUT_GAIN;

            let mut wet_l = 0.0_f32;
            for comb in &mut self.combs[0..8] {
                wet_l += comb.process(input, feedback, damp);
            }
            for allpass in &mut self.allpasses[0..4] {
                wet_l = allpass.process(wet_l);
            }

            let mut wet_r = 0.0_f32;
            if channels >= 2 {
                for comb in &mut self.combs[8..16] {
                    wet_r += comb.process(input, feedback, damp);
                }
                for allpass in &mut self.allpasses[4..8] {
                    wet_r = allpass.process(wet_r);
                }
            }

            let wet_level = self.wet.next();
            let dry_level = self.dry.next();
            if channels >= 2 {
                let wet1 = wet_level * (width * 0.5 + 0.5);
                let wet2 = wet_level * ((1.0 - width) * 0.5);
                *buffer.sample_mut(0, frame) = dry_level * in_l + wet1 * wet_l + wet2 * wet_r;
                *buffer.sample_mut(1, frame) = dry_level * in_r + wet1 * wet_r + wet2 * wet_l;
            } else {
                *buffer.sample_mut(0, frame) = dry_level * in_l + wet_level * wet_l;
            }
        }
    }

    fn reset(&mut self) {
        for comb in &mut self.combs {
            comb.reset();
        }
        for allpass in &mut self.allpasses {
            allpass.reset();
        }
        for parameter in [
            &mut self.wet,
            &mut self.dry,
            &mut self.room_size,
            &mut self.damping,
            &mut self.width,
        ] {
            parameter.set_immediate(parameter.target());
        }
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "room_size" => {
                self.set_room_size(value);
                true
            }
            "damping" => {
                self.set_damping(value);
                true
            }
            "wet" => {
                self.set_wet(value);
                true
            }
            "dry" => {
                self.set_dry(value);
                true
            }
            "width" => {
                self.set_width(value);
                true
            }
            _ => false,
        }
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }

    fn resident_bytes(&self) -> usize {
        let combs: usize = self
            .combs
            .iter()
            .map(|comb| comb.buffer.capacity() * std::mem::size_of::<f32>())
            .sum();
        let allpasses: usize = self
            .allpasses
            .iter()
            .map(|allpass| allpass.buffer.capacity() * std::mem::size_of::<f32>())
            .sum();
        std::mem::size_of::<Self>()
            .saturating_add(self.combs.capacity() * std::mem::size_of::<CombFilter>())
            .saturating_add(self.allpasses.capacity() * std::mem::size_of::<AllpassFilter>())
            .saturating_add(combs)
            .saturating_add(allpasses)
    }
    fn tail_frames(&self) -> usize {
        if self.wet.target() == 0.0 {
            return 0;
        }
        let comb_tail = self.max_delay_len.saturating_mul(crate::decay_repeats(
            0.7 + 0.28 * self.room_size.current().max(self.room_size.target()),
        ));
        let diffusion_tail: usize = self
            .allpasses
            .iter()
            .take(4)
            .map(|filter| filter.buffer.len())
            .sum();
        comb_tail.saturating_add(diffusion_tail.saturating_mul(crate::decay_repeats(0.5)))
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "room_size" => Some(self.room_size()),
            "damping" => Some(self.damping()),
            "wet" => Some(self.wet.target()),
            "dry" => Some(self.dry.target()),
            "width" => Some(self.width()),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Reverb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reverb")
            .field("room_size", &self.room_size)
            .field("damping", &self.damping)
            .field("wet", &self.wet.current())
            .field("dry", &self.dry.current())
            .field("width", &self.width)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AudioConfig {
        AudioConfig {
            sample_rate: 44_100,
            channels: 2,
            max_block_size: 4_096,
        }
    }

    #[test]
    fn dry_only_passes_signal_through() {
        let audio = config();
        let mut reverb = Reverb::new(0.5, 0.5, 0.0).with_dry(1.0);
        reverb.prepare(&audio);
        let mut buffer = AudioBuffer::new(2, 512);
        for i in 0..512 {
            let v = (i as f32 * 0.05).sin() * 0.5;
            *buffer.sample_mut(0, i) = v;
            *buffer.sample_mut(1, i) = -v;
        }
        let original = buffer.clone();
        let frames = buffer.frames();
        reverb.process(&mut buffer, frames);
        assert!((buffer.sample(0, 300) - original.sample(0, 300)).abs() < 1e-5);
        assert!((buffer.sample(1, 300) - original.sample(1, 300)).abs() < 1e-5);
    }

    #[test]
    fn impulse_produces_wet_tail() {
        let audio = config();
        let mut reverb = Reverb::new(0.6, 0.4, 0.8).with_dry(0.0).with_width(1.0);
        reverb.prepare(&audio);
        let mut buffer = AudioBuffer::new(2, 4_096);
        *buffer.sample_mut(0, 0) = 1.0;
        *buffer.sample_mut(1, 0) = 1.0;
        let frames = buffer.frames();
        reverb.process(&mut buffer, frames);
        let tail_energy: f32 = buffer.channel(0)[500..4_000].iter().map(|s| s * s).sum();
        assert!(tail_energy > 1e-6, "reverb tail was silent");
        assert!(buffer.samples().iter().all(|s| s.is_finite()));
    }

    #[test]
    fn reset_clears_tail() {
        let audio = config();
        let mut reverb = Reverb::new(0.7, 0.3, 1.0).with_dry(0.0);
        reverb.prepare(&audio);
        let mut impulse = AudioBuffer::new(2, 2_048);
        *impulse.sample_mut(0, 0) = 1.0;
        let frames = impulse.frames();
        reverb.process(&mut impulse, frames);
        reverb.reset();
        let mut silence = AudioBuffer::new(2, 2_048);
        let frames = silence.frames();
        reverb.process(&mut silence, frames);
        assert!(
            silence.is_silent(1e-7),
            "reverb should be silent after reset"
        );
    }
}
