use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "delay_ms",
        unit: "ms",
        kind: ParamKind::Float {
            min: 1.0,
            max: 2_000.0,
        },
    },
    ParamDesc {
        name: "feedback",
        unit: "linear",
        kind: ParamKind::Normalized,
    },
    ParamDesc {
        name: "mix",
        unit: "linear",
        kind: ParamKind::Normalized,
    },
];

/// Feedback delay line with preallocated ring buffer.
///
/// The delay line is allocated in [`AudioEffect::prepare`]. `process` only
/// touches the preallocated buffer and never allocates.
pub struct Delay {
    delay_ms: f32,
    max_delay_ms: f32,
    feedback: f32,
    mix: f32,
    sample_rate: u32,
    channels: u16,
    buffer: Vec<f32>,
    max_frames: usize,
    write_pos: usize,
    delay_frames: usize,
    tap: SmoothedValue,
    wet: SmoothedValue,
    regeneration: SmoothedValue,
    history: usize,
}

impl Delay {
    /// Creates a delay effect with a default `2 second` maximum delay.
    pub fn new(delay_ms: f32, feedback: f32, mix: f32) -> Self {
        Self::with_max_delay(delay_ms, feedback, mix, 2_000.0)
    }

    /// Creates a delay effect with a custom maximum delay time.
    pub fn with_max_delay(delay_ms: f32, feedback: f32, mix: f32, max_delay_ms: f32) -> Self {
        let max_delay_ms = crate::finite_or(max_delay_ms, 2_000.0).clamp(1.0, 60_000.0);
        Self {
            delay_ms: crate::finite_or(delay_ms, 1.0).clamp(1.0, max_delay_ms),
            max_delay_ms,
            feedback: crate::finite_or(feedback, 0.0).clamp(0.0, 0.99),
            mix: crate::finite_or(mix, 0.0).clamp(0.0, 1.0),
            sample_rate: 48_000,
            channels: 1,
            buffer: Vec::new(),
            max_frames: 0,
            write_pos: 0,
            delay_frames: 1,
            tap: SmoothedValue::new(1.0, 48000, 5.0),
            wet: SmoothedValue::new(0.0, 48000, 5.0),
            regeneration: SmoothedValue::new(0.0, 48000, 5.0),
            history: 0,
        }
    }

    /// Sets the delay time in milliseconds.
    pub fn set_delay_ms(&mut self, delay_ms: f32) {
        self.delay_ms = crate::finite_or(delay_ms, self.delay_ms).clamp(1.0, self.max_delay_ms);
        self.update_delay_frames();
        self.tap.set_target(self.delay_frames as f32);
    }

    /// Sets feedback amount in `[0, 0.99]`.
    pub fn set_feedback(&mut self, feedback: f32) {
        self.feedback = crate::finite_or(feedback, self.feedback).clamp(0.0, 0.99);
        self.regeneration.set_target(self.feedback);
    }

    /// Sets the wet/dry mix in `[0, 1]`.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix = crate::finite_or(mix, self.mix).clamp(0.0, 1.0);
        self.wet.set_target(self.mix);
    }

    fn update_delay_frames(&mut self) {
        if self.max_frames == 0 {
            return;
        }
        let frames = (self.delay_ms as f64 / 1000.0 * self.sample_rate as f64).round() as usize;
        self.delay_frames = frames.clamp(1, self.max_frames.saturating_sub(1).max(1));
    }
}

impl AudioEffect for Delay {
    fn name(&self) -> &'static str {
        "delay"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        let max_frames =
            (self.max_delay_ms as f64 / 1000.0 * config.sample_rate as f64).ceil() as usize + 1;
        let max_frames = max_frames.max(2);
        let required = max_frames * config.channels as usize;
        self.buffer = vec![0.0; required];
        self.max_frames = max_frames;
        self.channels = config.channels;
        self.sample_rate = config.sample_rate;
        self.write_pos = 0;
        self.update_delay_frames();
        self.history = 0;
        self.tap = SmoothedValue::from_config(self.delay_frames as f32, config, 5.0);
        self.wet = SmoothedValue::from_config(self.mix, config, 5.0);
        self.regeneration = SmoothedValue::from_config(self.feedback, config, 5.0);
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        if self.max_frames < 2 || self.buffer.is_empty() {
            return;
        }
        let channels = buffer.channels().min(self.channels) as usize;
        let frames = frames.min(buffer.frames());
        let max_frames = self.max_frames;
        for frame in 0..frames {
            let tap = self.tap.next().clamp(1.0, (max_frames - 1) as f32);
            let delay_frames = (tap as usize).min(max_frames - 1);
            let fraction = tap.fract();
            let feedback = self.regeneration.next();
            let mix = self.wet.next();
            let dry = 1.0 - mix;
            let read_pos = (self.write_pos + max_frames - delay_frames) % max_frames;
            for channel in 0..channels {
                let ring_idx = channel * max_frames;
                let a = if delay_frames <= self.history {
                    self.buffer[ring_idx + read_pos]
                } else {
                    0.0
                };
                let b = if delay_frames < self.history {
                    self.buffer[ring_idx + (read_pos + max_frames - 1) % max_frames]
                } else {
                    0.0
                };
                let delayed = a + (b - a) * fraction;
                let input = buffer.sample(channel, frame);
                let output = input * dry + delayed * mix;
                self.buffer[ring_idx + self.write_pos] = input + delayed * feedback;
                *buffer.sample_mut(channel, frame) = output;
            }
            self.write_pos += 1;
            self.history = (self.history + 1).min(max_frames - 1);
            if self.write_pos >= max_frames {
                self.write_pos = 0;
            }
        }
    }

    fn reset(&mut self) {
        // Samples from before reset become unreadable until overwritten.
        self.history = 0;
        self.tap.set_immediate(self.delay_frames as f32);
        self.regeneration.set_immediate(self.feedback);
        self.wet.set_immediate(self.mix);
        self.write_pos = 0;
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "delay_ms" => {
                self.set_delay_ms(value);
                true
            }
            "feedback" => {
                self.set_feedback(value);
                true
            }
            "mix" => {
                self.set_mix(value);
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
        if self.mix == 0.0 {
            0
        } else {
            self.delay_frames
                .saturating_mul(crate::decay_repeats(self.feedback))
        }
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "delay_ms" => Some(self.delay_ms),
            "feedback" => Some(self.feedback),
            "mix" => Some(self.mix),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Delay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delay")
            .field("delay_ms", &self.delay_ms)
            .field("feedback", &self.feedback)
            .field("mix", &self.mix)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn produces_echo_after_delay_time() {
        let config = AudioConfig {
            sample_rate: 1_000,
            channels: 1,
            max_block_size: 256,
        };
        let mut delay = Delay::with_max_delay(10.0, 0.5, 1.0, 10.0);
        delay.prepare(&config);
        let mut buffer = AudioBuffer::new(1, 32);
        *buffer.sample_mut(0, 0) = 1.0;
        let frames = buffer.frames();
        delay.process(&mut buffer, frames);
        assert!(buffer.sample(0, 0).abs() < 1e-6);
        // First echo after 10 frames.
        assert!((buffer.sample(0, 10) - 1.0).abs() < 1e-5);
        // Second echo after another 10 frames.
        assert!((buffer.sample(0, 20) - 0.5).abs() < 1e-5);
    }
}
