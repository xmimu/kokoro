use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "threshold_db",
        unit: "dB",
        kind: ParamKind::Float {
            min: -60.0,
            max: 0.0,
        },
    },
    ParamDesc {
        name: "ratio",
        unit: "x",
        kind: ParamKind::Float {
            min: 1.0,
            max: 20.0,
        },
    },
    ParamDesc {
        name: "attack_ms",
        unit: "ms",
        kind: ParamKind::Float {
            min: 0.1,
            max: 200.0,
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
    ParamDesc {
        name: "makeup_db",
        unit: "dB",
        kind: ParamKind::Float {
            min: -24.0,
            max: 24.0,
        },
    },
    ParamDesc {
        name: "knee_db",
        unit: "dB",
        kind: ParamKind::Float {
            min: 0.0,
            max: 24.0,
        },
    },
];

/// Stereo-linked feed-forward compressor with soft-knee support.
///
/// The detector links all channels so stereo images stay stable. Gain reduction
/// uses a one-pole attack/release envelope in dB. Curve and makeup changes
/// ramp over 5 ms without resetting that envelope.
pub struct Compressor {
    threshold_db: SmoothedValue,
    ratio: SmoothedValue,
    attack_ms: f32,
    release_ms: f32,
    makeup_db: f32,
    knee_db: SmoothedValue,
    sample_rate: u32,
    attack_coeff: f32,
    release_coeff: f32,
    envelope_db: f32,
    makeup: SmoothedValue,
    smoothing_ms: f32,
}

impl Compressor {
    /// Creates a compressor with zero knee and zero makeup gain.
    pub fn new(threshold_db: f32, ratio: f32, attack_ms: f32, release_ms: f32) -> Self {
        let mut compressor = Self {
            threshold_db: SmoothedValue::new(
                crate::finite_or(threshold_db, -12.0).clamp(-60.0, 0.0),
                48000,
                5.,
            ),
            ratio: SmoothedValue::new(crate::finite_or(ratio, 1.0).clamp(1.0, 20.0), 48000, 5.),
            attack_ms: crate::finite_or(attack_ms, 5.0).clamp(0.1, 200.0),
            release_ms: crate::finite_or(release_ms, 100.0).clamp(1.0, 2_000.0),
            makeup_db: 0.0,
            knee_db: SmoothedValue::new(0., 48000, 5.),
            sample_rate: 48_000,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            envelope_db: 0.0,
            makeup: SmoothedValue::new(1.0, 48_000, 5.0),
            smoothing_ms: 5.0,
        };
        compressor.update_coefficients();
        compressor
    }

    /// Sets makeup gain in dB.
    pub fn with_makeup_db(mut self, makeup_db: f32) -> Self {
        self.makeup_db = crate::finite_or(makeup_db, self.makeup_db).clamp(-24.0, 24.0);
        self.makeup.set_immediate(db_to_linear(self.makeup_db));
        self
    }

    /// Sets soft-knee width in dB (`0` = hard knee).
    pub fn with_knee_db(mut self, knee_db: f32) -> Self {
        self.knee_db
            .set_immediate(crate::finite_or(knee_db, self.knee_db()).clamp(0., 24.));
        self
    }

    /// Threshold in dB.
    pub fn threshold_db(&self) -> f32 {
        self.threshold_db.target()
    }

    /// Compression ratio.
    pub fn ratio(&self) -> f32 {
        self.ratio.target()
    }

    /// Attack time in milliseconds.
    pub fn attack_ms(&self) -> f32 {
        self.attack_ms
    }

    /// Release time in milliseconds.
    pub fn release_ms(&self) -> f32 {
        self.release_ms
    }

    /// Makeup gain in dB.
    pub fn makeup_db(&self) -> f32 {
        self.makeup_db
    }

    /// Soft-knee width in dB.
    pub fn knee_db(&self) -> f32 {
        self.knee_db.target()
    }

    /// Sets threshold in dB, clamped to `[-60, 0]`.
    pub fn set_threshold_db(&mut self, threshold_db: f32) {
        self.threshold_db
            .set_target(crate::finite_or(threshold_db, self.threshold_db()).clamp(-60., 0.));
    }

    /// Sets ratio, clamped to `[1, 20]`.
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio
            .set_target(crate::finite_or(ratio, self.ratio()).clamp(1., 20.));
    }

    /// Sets attack time in milliseconds, clamped to `[0.1, 200]`.
    pub fn set_attack_ms(&mut self, attack_ms: f32) {
        self.attack_ms = crate::finite_or(attack_ms, self.attack_ms).clamp(0.1, 200.0);
        self.update_coefficients();
    }

    /// Sets release time in milliseconds, clamped to `[1, 2000]`.
    pub fn set_release_ms(&mut self, release_ms: f32) {
        self.release_ms = crate::finite_or(release_ms, self.release_ms).clamp(1.0, 2_000.0);
        self.update_coefficients();
    }

    /// Sets makeup gain in dB, clamped to `[-24, 24]`.
    pub fn set_makeup_db(&mut self, makeup_db: f32) {
        self.makeup_db = crate::finite_or(makeup_db, self.makeup_db).clamp(-24.0, 24.0);
        self.makeup.set_target(db_to_linear(self.makeup_db));
    }

    /// Sets soft-knee width in dB, clamped to `[0, 24]`.
    pub fn set_knee_db(&mut self, knee_db: f32) {
        self.knee_db
            .set_target(crate::finite_or(knee_db, self.knee_db()).clamp(0., 24.));
    }

    fn update_coefficients(&mut self) {
        let sample_rate = self.sample_rate.max(1) as f32;
        let attack_samples = (self.attack_ms.max(0.1) / 1_000.0) * sample_rate;
        let release_samples = (self.release_ms.max(1.0) / 1_000.0) * sample_rate;
        self.attack_coeff = (-1.0 / attack_samples.max(1.0)).exp();
        self.release_coeff = (-1.0 / release_samples.max(1.0)).exp();
    }
}

fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

impl AudioEffect for Compressor {
    fn name(&self) -> &'static str {
        "compressor"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        self.update_coefficients();
        self.envelope_db = 0.0;
        for parameter in [
            &mut self.makeup,
            &mut self.threshold_db,
            &mut self.ratio,
            &mut self.knee_db,
        ] {
            *parameter = SmoothedValue::from_config(parameter.target(), config, self.smoothing_ms);
        }
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let channels = buffer.channels() as usize;
        let frames = frames.min(buffer.frames());
        let attack = self.attack_coeff;
        let release = self.release_coeff;
        let mut envelope = self.envelope_db;

        for frame in 0..frames {
            let threshold = self.threshold_db.next();
            let slope = 1.0 - 1.0 / self.ratio.next().max(1.0);
            let knee = self.knee_db.next();
            let mut peak = 0.0_f32;
            for channel in 0..channels {
                peak = peak.max(buffer.sample(channel, frame).abs());
            }
            let input_db = if peak > 1e-9 {
                20.0 * peak.log10()
            } else {
                -180.0
            };
            let over = input_db - threshold;
            let target_reduction = if knee > 0.0 {
                if over <= -knee * 0.5 {
                    0.0
                } else if over >= knee * 0.5 {
                    slope * over
                } else {
                    let x = over + knee * 0.5;
                    slope * x * x / (2.0 * knee)
                }
            } else {
                slope * over.max(0.0)
            };
            let target_db = -target_reduction;
            if target_db < envelope {
                envelope = attack * envelope + (1.0 - attack) * target_db;
            } else {
                envelope = release * envelope + (1.0 - release) * target_db;
            }
            let gain = 10.0_f32.powf(envelope / 20.0) * self.makeup.next();
            if (gain - 1.0).abs() > 1e-6 {
                for channel in 0..channels {
                    *buffer.sample_mut(channel, frame) *= gain;
                }
            }
        }
        self.envelope_db = envelope;
    }

    fn reset(&mut self) {
        self.envelope_db = 0.0;
        for parameter in [
            &mut self.makeup,
            &mut self.threshold_db,
            &mut self.ratio,
            &mut self.knee_db,
        ] {
            parameter.set_immediate(parameter.target());
        }
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "threshold_db" => {
                self.set_threshold_db(value);
                true
            }
            "ratio" => {
                self.set_ratio(value);
                true
            }
            "attack_ms" => {
                self.set_attack_ms(value);
                true
            }
            "release_ms" => {
                self.set_release_ms(value);
                true
            }
            "makeup_db" => {
                self.set_makeup_db(value);
                true
            }
            "knee_db" => {
                self.set_knee_db(value);
                true
            }
            _ => false,
        }
    }

    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Compressor>()
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "threshold_db" => Some(self.threshold_db()),
            "ratio" => Some(self.ratio()),
            "attack_ms" => Some(self.attack_ms),
            "release_ms" => Some(self.release_ms),
            "makeup_db" => Some(self.makeup_db),
            "knee_db" => Some(self.knee_db()),
            _ => None,
        }
    }
}

impl std::fmt::Debug for Compressor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compressor")
            .field("threshold_db", &self.threshold_db)
            .field("ratio", &self.ratio)
            .field("attack_ms", &self.attack_ms)
            .field("release_ms", &self.release_ms)
            .field("makeup_db", &self.makeup_db)
            .field("knee_db", &self.knee_db)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AudioConfig {
        AudioConfig {
            sample_rate: 48_000,
            channels: 1,
            max_block_size: 48_000,
        }
    }

    #[test]
    fn compresses_signal_above_threshold() {
        let audio = config();
        let mut compressor = Compressor::new(-12.0, 4.0, 0.1, 50.0).with_knee_db(0.0);
        compressor.prepare(&audio);
        let mut buffer = AudioBuffer::new(1, 48_000);
        buffer.samples_mut().fill(0.5);
        let frames = buffer.frames();
        compressor.process(&mut buffer, frames);
        // Input -6.02 dB, threshold -12 dB, ratio 4 => target -10.5 dB (~0.298).
        let settled = buffer.sample(0, 47_000);
        assert!(
            (settled - 0.298).abs() < 0.02,
            "expected ~0.298, got {settled}"
        );
    }

    #[test]
    fn leaves_signal_below_threshold_unchanged() {
        let audio = config();
        let mut compressor = Compressor::new(-12.0, 4.0, 1.0, 50.0).with_knee_db(0.0);
        compressor.prepare(&audio);
        let mut buffer = AudioBuffer::new(1, 4_800);
        buffer.samples_mut().fill(0.05);
        let frames = buffer.frames();
        compressor.process(&mut buffer, frames);
        assert!((buffer.sample(0, 4_700) - 0.05).abs() < 1e-4);
    }

    #[test]
    fn makeup_gain_is_applied() {
        let audio = config();
        let mut compressor = Compressor::new(-12.0, 4.0, 1.0, 50.0)
            .with_knee_db(0.0)
            .with_makeup_db(6.0);
        compressor.prepare(&audio);
        let mut buffer = AudioBuffer::new(1, 4_800);
        buffer.samples_mut().fill(0.05);
        let frames = buffer.frames();
        compressor.process(&mut buffer, frames);
        let expected = 0.05 * 2.0;
        assert!((buffer.sample(0, 4_700) - expected).abs() < 1e-3);
    }
}
