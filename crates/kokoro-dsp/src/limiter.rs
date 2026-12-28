use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "threshold",
        unit: "linear",
        kind: ParamKind::Float {
            min: 0.01,
            max: 1.0,
        },
    },
    ParamDesc {
        name: "release_ms",
        unit: "ms",
        kind: ParamKind::Float {
            min: 1.0,
            max: 2_000.0,
        },
    },
];

/// Simple peak limiter with instant attack and exponential release.
///
/// This is a safety limiter for the master bus, not a mastering-grade
/// look-ahead limiter. It guarantees the output magnitude never exceeds the
/// threshold by a meaningful amount.
pub struct Limiter {
    threshold: SmoothedValue,
    release_ms: f32,
    release_coeff: f32,
    envelope: f32,
    sample_rate: u32,
}

impl Limiter {
    /// Creates a limiter with the given linear threshold (for example `0.95`).
    pub fn new(threshold: f32) -> Self {
        Self::with_release(threshold, 100.0)
    }

    /// Creates a limiter with a custom release time.
    pub fn with_release(threshold: f32, release_ms: f32) -> Self {
        let mut limiter = Self {
            threshold: SmoothedValue::new(
                crate::finite_or(threshold, 0.95).clamp(0.01, 1.0),
                48000,
                5.,
            ),
            release_ms: crate::finite_or(release_ms, 100.0).clamp(1., 2000.),
            release_coeff: 0.0,
            envelope: 0.0,
            sample_rate: 48_000,
        };
        limiter.update_release();
        limiter
    }

    /// Lower ceilings apply immediately for peak safety. Raising the ceiling
    /// takes 5 ms, avoiding a sudden increase in output level.
    pub fn set_threshold(&mut self, threshold: f32) {
        let value = crate::finite_or(threshold, self.threshold.target()).clamp(0.01, 1.);
        if value <= self.threshold.current() {
            self.threshold.set_immediate(value);
        } else {
            self.threshold.set_target(value);
        }
    }

    /// Sets the release time in `[1, 2000]` ms. The envelope stays continuous.
    pub fn set_release_ms(&mut self, release_ms: f32) {
        self.release_ms = crate::finite_or(release_ms, self.release_ms).clamp(1., 2000.);
        self.update_release();
    }

    fn update_release(&mut self) {
        let frame_ms = 1000.0 / self.sample_rate.max(1) as f32;
        self.release_coeff = (-frame_ms / self.release_ms).exp();
    }
}

impl AudioEffect for Limiter {
    fn name(&self) -> &'static str {
        "limiter"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        self.threshold = SmoothedValue::from_config(self.threshold.target(), config, 5.);
        self.update_release();
        self.envelope = 0.0;
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let channels = buffer.channels() as usize;
        let stride = buffer.frames();
        let frames = frames.min(stride);
        let data = buffer.samples_mut();
        for frame in 0..frames {
            let mut peak = 0.0_f32;
            for channel in 0..channels {
                peak = peak.max(data[channel * stride + frame].abs());
            }
            self.envelope = peak.max(self.envelope * self.release_coeff);
            let threshold = self.threshold.next();
            let gain = if self.envelope > threshold {
                threshold / self.envelope
            } else {
                1.0
            };
            if gain < 1.0 {
                for channel in 0..channels {
                    data[channel * stride + frame] *= gain;
                }
            }
        }
    }

    fn reset(&mut self) {
        self.envelope = 0.0;
        self.threshold.set_immediate(self.threshold.target());
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "threshold" => {
                self.set_threshold(value);
                true
            }
            "release_ms" => {
                self.set_release_ms(value);
                true
            }
            _ => false,
        }
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }

    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Limiter>()
    }
    fn latency_frames(&self) -> usize {
        0
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "threshold" => Some(self.threshold.target()),
            "release_ms" => Some(self.release_ms),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Limiter")
            .field("threshold", &self.threshold)
            .field("release_ms", &self.release_ms)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_signal_above_threshold() {
        let config = AudioConfig::stereo_48k();
        let mut limiter = Limiter::new(0.5);
        limiter.prepare(&config);
        let mut buffer = AudioBuffer::new(2, 64);
        buffer.samples_mut().fill(2.0);
        let frames = buffer.frames();
        limiter.process(&mut buffer, frames);
        assert!(buffer.peak() <= 0.5 + 1e-5);
    }
}
