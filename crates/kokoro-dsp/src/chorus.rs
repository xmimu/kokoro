use std::f32::consts::TAU;

use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "rate_hz",
        unit: "Hz",
        kind: ParamKind::Float {
            min: 0.05,
            max: 10.0,
        },
    },
    ParamDesc {
        name: "depth_ms",
        unit: "ms",
        kind: ParamKind::Float {
            min: 0.0,
            max: 20.0,
        },
    },
    ParamDesc {
        name: "delay_ms",
        unit: "ms",
        kind: ParamKind::Float {
            min: 1.0,
            max: 50.0,
        },
    },
    ParamDesc {
        name: "mix",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "feedback",
        unit: "normalized",
        kind: ParamKind::Normalized,
    },
];

const MAX_DELAY_MS: f32 = 100.0;
const SMOOTHING_MS: f32 = 5.0;

/// Stereo modulated-delay chorus.
///
/// The right channel LFO is offset by 90 degrees (quarter cycle) for a wider
/// image. All parameters are smoothed; the delay line and scratch state are
/// allocated in [`AudioEffect::prepare`].
pub struct Chorus {
    rate_hz: SmoothedValue,
    depth_ms: SmoothedValue,
    delay_ms: SmoothedValue,
    mix: SmoothedValue,
    feedback: SmoothedValue,
    sample_rate: u32,
    channels: u16,
    buffer: Vec<f32>,
    max_frames: usize,
    write_pos: usize,
    phase: f32,
}

impl Chorus {
    /// Creates a chorus with zero feedback.
    pub fn new(rate_hz: f32, depth_ms: f32, delay_ms: f32, mix: f32) -> Self {
        Self {
            rate_hz: SmoothedValue::new(
                crate::finite_or(rate_hz, 0.5).clamp(0.05, 10.0),
                48_000,
                SMOOTHING_MS,
            ),
            depth_ms: SmoothedValue::new(
                crate::finite_or(depth_ms, 0.0).clamp(0.0, 20.0),
                48_000,
                SMOOTHING_MS,
            ),
            delay_ms: SmoothedValue::new(
                crate::finite_or(delay_ms, 10.0).clamp(1.0, 50.0),
                48_000,
                SMOOTHING_MS,
            ),
            mix: SmoothedValue::new(
                crate::finite_or(mix, 0.0).clamp(0.0, 1.0),
                48_000,
                SMOOTHING_MS,
            ),
            feedback: SmoothedValue::new(0.0, 48_000, SMOOTHING_MS),
            sample_rate: 48_000,
            channels: 1,
            buffer: Vec::new(),
            max_frames: 0,
            write_pos: 0,
            phase: 0.0,
        }
    }

    /// Sets feedback amount in `[0, 0.95]`.
    pub fn with_feedback(mut self, feedback: f32) -> Self {
        let feedback = crate::finite_or(feedback, 0.0).clamp(0.0, 0.95);
        self.feedback.set_immediate(feedback);
        self
    }

    /// Sets the LFO rate in Hz.
    pub fn set_rate_hz(&mut self, rate_hz: f32) {
        self.rate_hz.set_target(rate_hz.clamp(0.05, 10.0));
    }

    /// Sets modulation depth in milliseconds.
    pub fn set_depth_ms(&mut self, depth_ms: f32) {
        self.depth_ms.set_target(depth_ms.clamp(0.0, 20.0));
    }

    /// Sets base delay in milliseconds.
    pub fn set_delay_ms(&mut self, delay_ms: f32) {
        self.delay_ms.set_target(delay_ms.clamp(1.0, 50.0));
    }

    /// Sets wet/dry mix in `[0, 1]`.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix.set_target(mix.clamp(0.0, 1.0));
    }

    /// Sets feedback in `[0, 0.95]`.
    pub fn set_feedback(&mut self, feedback: f32) {
        self.feedback.set_target(feedback.clamp(0.0, 0.95));
    }
}

impl AudioEffect for Chorus {
    fn name(&self) -> &'static str {
        "chorus"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        self.channels = config.channels;
        let max_frames = (config.sample_rate as f32 * MAX_DELAY_MS / 1_000.0).ceil() as usize + 4;
        let max_frames = max_frames.max(8);
        self.max_frames = max_frames;
        self.buffer = vec![0.0; max_frames * config.channels.max(1) as usize];
        self.write_pos = 0;
        self.phase = 0.0;

        let rate = self.rate_hz.target();
        let depth = self.depth_ms.target();
        let delay = self.delay_ms.target();
        let mix = self.mix.target();
        let feedback = self.feedback.target();
        self.rate_hz = SmoothedValue::new(rate, config.sample_rate, SMOOTHING_MS);
        self.depth_ms = SmoothedValue::new(depth, config.sample_rate, SMOOTHING_MS);
        self.delay_ms = SmoothedValue::new(delay, config.sample_rate, SMOOTHING_MS);
        self.mix = SmoothedValue::new(mix, config.sample_rate, SMOOTHING_MS);
        self.feedback = SmoothedValue::new(feedback, config.sample_rate, SMOOTHING_MS);
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        if self.max_frames < 4 || self.buffer.is_empty() {
            return;
        }
        let frames = frames.min(buffer.frames());
        let buffer_channels = buffer.channels().clamp(1, 2) as usize;
        let ring_channels = (self.channels.max(1) as usize).min(2);
        let used_channels = buffer_channels.min(ring_channels).max(1);
        let max_frames = self.max_frames;
        let sample_rate = self.sample_rate.max(1) as f32;
        let max_delay_ms = (max_frames - 2) as f32 / sample_rate * 1_000.0;

        for frame in 0..frames {
            let rate = self.rate_hz.next();
            let depth_ms = self.depth_ms.next().max(0.0);
            let base_delay_ms = self.delay_ms.next().max(0.5);
            let mix = self.mix.next().clamp(0.0, 1.0);
            let feedback = self.feedback.next().clamp(0.0, 0.95);

            self.phase += rate / sample_rate;
            if self.phase >= 1.0 {
                self.phase -= self.phase.floor();
            }

            let mut inputs = [0.0_f32; 2];
            for (channel, input) in inputs.iter_mut().enumerate().take(used_channels) {
                *input = buffer.sample(channel, frame);
            }

            for (channel, input) in inputs.iter().enumerate().take(used_channels) {
                let input = *input;
                let channel_phase = self.phase + channel as f32 * 0.25;
                let lfo = (TAU * channel_phase).sin();
                let delay_ms = (base_delay_ms + depth_ms * lfo).clamp(0.1, max_delay_ms.max(0.1));
                let delay_frames =
                    (delay_ms / 1_000.0 * sample_rate).clamp(1.0, (max_frames - 2) as f32);
                let read_pos = (self.write_pos as f32 - delay_frames).rem_euclid(max_frames as f32);
                let i0 = (read_pos.floor() as usize) % max_frames;
                let i1 = (i0 + 1) % max_frames;
                let frac = read_pos - read_pos.floor();
                let ring = channel * max_frames;
                let delayed = self.buffer[ring + i0] * (1.0 - frac) + self.buffer[ring + i1] * frac;
                let output = input * (1.0 - mix) + delayed * mix;
                self.buffer[ring + self.write_pos] = input + delayed * feedback;
                *buffer.sample_mut(channel, frame) = output;
            }

            self.write_pos += 1;
            if self.write_pos >= max_frames {
                self.write_pos = 0;
            }
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write_pos = 0;
        self.phase = 0.0;
        let rate = self.rate_hz.target();
        self.rate_hz.set_immediate(rate);
        let depth = self.depth_ms.target();
        self.depth_ms.set_immediate(depth);
        let delay = self.delay_ms.target();
        self.delay_ms.set_immediate(delay);
        let mix = self.mix.target();
        self.mix.set_immediate(mix);
        let feedback = self.feedback.target();
        self.feedback.set_immediate(feedback);
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "rate_hz" => {
                self.set_rate_hz(value);
                true
            }
            "depth_ms" => {
                self.set_depth_ms(value);
                true
            }
            "delay_ms" => {
                self.set_delay_ms(value);
                true
            }
            "mix" => {
                self.set_mix(value);
                true
            }
            "feedback" => {
                self.set_feedback(value);
                true
            }
            _ => false,
        }
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }

    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.buffer.capacity() * std::mem::size_of::<f32>())
    }
    fn tail_frames(&self) -> usize {
        if self.mix.target() == 0.0 {
            0
        } else {
            self.max_frames
                .saturating_mul(crate::decay_repeats(self.feedback.target()))
        }
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "rate_hz" => Some(self.rate_hz.target()),
            "depth_ms" => Some(self.depth_ms.target()),
            "delay_ms" => Some(self.delay_ms.target()),
            "mix" => Some(self.mix.target()),
            "feedback" => Some(self.feedback.target()),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Chorus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chorus")
            .field("rate_hz", &self.rate_hz.current())
            .field("depth_ms", &self.depth_ms.current())
            .field("delay_ms", &self.delay_ms.current())
            .field("mix", &self.mix.current())
            .field("feedback", &self.feedback.current())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn config() -> AudioConfig {
        AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            max_block_size: 2_048,
        }
    }

    #[test]
    fn zero_mix_is_dry_passthrough() {
        let audio = config();
        let mut chorus = Chorus::new(0.5, 4.0, 12.0, 0.0);
        chorus.prepare(&audio);
        let mut buffer = AudioBuffer::new(2, 512);
        for frame in 0..512 {
            let value = (TAU * 440.0 * frame as f32 / 48_000.0).sin() * 0.5;
            *buffer.sample_mut(0, frame) = value;
            *buffer.sample_mut(1, frame) = value;
        }
        let original = buffer.clone();
        let frames = buffer.frames();
        chorus.process(&mut buffer, frames);
        for frame in 0..512 {
            assert!((buffer.sample(0, frame) - original.sample(0, frame)).abs() < 1e-5);
        }
    }

    #[test]
    fn wet_impulse_is_delayed_and_modulated() {
        let audio = config();
        let mut chorus = Chorus::new(0.5, 2.0, 10.0, 1.0);
        chorus.prepare(&audio);
        let mut buffer = AudioBuffer::new(2, 1_024);
        *buffer.sample_mut(0, 0) = 1.0;
        *buffer.sample_mut(1, 0) = 1.0;
        let frames = buffer.frames();
        chorus.process(&mut buffer, frames);
        assert!(buffer.sample(0, 0).abs() < 0.05);
        let peak_after = buffer.channel(0)[300..900]
            .iter()
            .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(peak_after > 0.1, "delayed wet signal missing: {peak_after}");
        assert!(buffer.samples().iter().all(|s| s.is_finite()));
    }

    #[test]
    fn processes_sine_without_nan_or_clipping() {
        let audio = config();
        let mut chorus = Chorus::new(0.8, 3.0, 14.0, 0.5).with_feedback(0.2);
        chorus.prepare(&audio);
        let mut buffer = AudioBuffer::new(2, 2_048);
        for frame in 0..2_048 {
            let value = (2.0 * PI * 330.0 * frame as f32 / 48_000.0).sin() * 0.4;
            *buffer.sample_mut(0, frame) = value;
            *buffer.sample_mut(1, frame) = value;
        }
        let frames = buffer.frames();
        chorus.process(&mut buffer, frames);
        assert!(buffer.samples().iter().all(|s| s.is_finite()));
        assert!(buffer.peak() < 2.0);
    }

    #[test]
    fn set_param_accepts_known_parameters() {
        let mut chorus = Chorus::new(0.5, 2.0, 10.0, 0.5);
        assert!(chorus.set_param("rate_hz", 1.2));
        assert!(chorus.set_param("depth_ms", 4.0));
        assert!(chorus.set_param("delay_ms", 15.0));
        assert!(chorus.set_param("mix", 0.7));
        assert!(chorus.set_param("feedback", 0.3));
        assert!(!chorus.set_param("nope", 1.0));
    }
}
