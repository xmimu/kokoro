use std::f32::consts::PI;

use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind};

const LOWPASS_PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "frequency",
        unit: "Hz",
        kind: ParamKind::Float {
            min: 20.0,
            max: 20_000.0,
        },
    },
    ParamDesc {
        name: "q",
        unit: "q",
        kind: ParamKind::Float {
            min: 0.1,
            max: 20.0,
        },
    },
];

const HIGHPASS_PARAMS: &[ParamDesc] = &[
    ParamDesc {
        name: "frequency",
        unit: "Hz",
        kind: ParamKind::Float {
            min: 20.0,
            max: 20_000.0,
        },
    },
    ParamDesc {
        name: "q",
        unit: "q",
        kind: ParamKind::Float {
            min: 0.1,
            max: 20.0,
        },
    },
];

/// Kind of second-order filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterKind {
    /// Passes frequencies below the cutoff and attenuates above it.
    LowPass,
    /// Passes frequencies above the cutoff and attenuates below it.
    HighPass,
}

/// Second-order RBJ biquad filter (low-pass / high-pass).
///
/// Uses a transposed direct form II topology with independent state per
/// channel. Coefficients are recomputed when the filter is prepared or a
/// parameter changes.
pub struct Biquad {
    kind: FilterKind,
    frequency: f32,
    q: f32,
    sample_rate: u32,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: [f32; 2],
    z2: [f32; 2],
    prepared: bool,
    tail: usize,
    previous: Option<FilterState>,
    // Keep queued parameter times separate from the active crossfade.
    requested_frames: [usize; 2],
    fading: [bool; 2],
    transition: usize,
    remaining: usize,
    // Parameters of the current coefficients, distinct from queued targets.
    applied: (f32, f32),
}

struct FilterState {
    coeff: [f32; 5],
    z1: [f32; 2],
    z2: [f32; 2],
}

impl Biquad {
    /// Creates a low-pass filter.
    pub fn low_pass(frequency: f32, q: f32) -> Self {
        Self::new(FilterKind::LowPass, frequency, q)
    }

    /// Creates a high-pass filter.
    pub fn high_pass(frequency: f32, q: f32) -> Self {
        Self::new(FilterKind::HighPass, frequency, q)
    }

    /// Creates a filter of the given kind.
    pub fn new(kind: FilterKind, frequency: f32, q: f32) -> Self {
        Self {
            kind,
            frequency: crate::finite_or(frequency, 1_000.0).max(20.0),
            q: crate::finite_or(q, 0.707).clamp(0.1, 20.0),
            sample_rate: 48_000,
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: [0.0; 2],
            z2: [0.0; 2],
            prepared: false,
            tail: 0,
            previous: None,
            requested_frames: [0; 2],
            fading: [false; 2],
            transition: 0,
            remaining: 0,
            applied: (0., 0.),
        }
    }

    /// Filters kind.
    pub fn kind(&self) -> FilterKind {
        self.kind
    }

    /// Cutoff or center frequency in Hz.
    pub fn frequency(&self) -> f32 {
        self.frequency
    }

    /// Quality factor.
    pub fn q(&self) -> f32 {
        self.q
    }

    /// Sets cutoff frequency in Hz, clamped to `[20, sample_rate * 0.45]`.
    pub fn set_frequency(&mut self, frequency: f32) {
        self.requested_frames[0] = kokoro_types::ms_to_frames(self.sample_rate, 5.).max(1);
        let frequency = crate::finite_or(frequency, self.frequency).max(20.0);
        let frequency = if self.prepared {
            frequency.min(self.sample_rate as f32 * 0.45)
        } else {
            frequency
        };
        self.frequency = frequency;
    }

    /// Sets the quality factor, clamped to `[0.1, 20.0]`.
    pub fn set_q(&mut self, q: f32) {
        self.requested_frames[1] = kokoro_types::ms_to_frames(self.sample_rate, 5.).max(1);
        let q = crate::finite_or(q, self.q).clamp(0.1, 20.0);
        self.q = q;
    }

    fn needs_update(&self) -> bool {
        self.prepared && self.applied != (self.frequency, self.q)
    }

    fn update_coefficients(&mut self) {
        let sample_rate = self.sample_rate.max(1) as f32;
        let max_frequency = sample_rate * 0.45;
        self.frequency = self
            .frequency
            .clamp(20.0_f32.min(max_frequency), max_frequency);
        self.applied = (self.frequency, self.q);
        let frequency = self.frequency;
        let w0 = 2.0 * PI * frequency / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * self.q.max(0.05));

        let (b0, b1, b2) = match self.kind {
            FilterKind::LowPass => ((1.0 - cos_w0) * 0.5, 1.0 - cos_w0, (1.0 - cos_w0) * 0.5),
            FilterKind::HighPass => ((1.0 + cos_w0) * 0.5, -(1.0 + cos_w0), (1.0 + cos_w0) * 0.5),
        };
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha;

        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
        // Estimate decay from the dominant pole of z² + a1*z + a2. Include
        // both feed-forward taps and headroom for a near-repeated pole.
        let half = f64::from(self.a1) * 0.5;
        let discriminant = half * half - f64::from(self.a2);
        let radius = if discriminant < 0.0 {
            f64::from(self.a2).sqrt()
        } else {
            half.abs() + discriminant.sqrt()
        };
        self.tail = if radius < 1.0 {
            2 + (1e-8_f64.ln() / radius.ln()).ceil() as usize
        } else {
            self.sample_rate as usize * 10
        };
    }
}

impl AudioEffect for Biquad {
    fn name(&self) -> &'static str {
        match self.kind {
            FilterKind::LowPass => "lowpass",
            FilterKind::HighPass => "highpass",
        }
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        self.requested_frames = [config.ms_to_frames(5.0).max(1); 2];
        self.update_coefficients();
        self.reset();
        self.prepared = true;
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let channels = buffer.channels() as usize;
        let stride = buffer.frames();
        let frames = frames.min(stride);
        if channels > 2 {
            debug_assert!(false, "biquad supports at most 2 channels");
        }
        let channels = channels.min(2);
        let data = buffer.samples_mut();
        let mut dirty = self.needs_update();
        // Both parameters describe a single coefficient set. Use the longer
        // request when both change before the next crossfade begins.
        let changed = [self.frequency != self.applied.0, self.q != self.applied.1];
        let duration = changed
            .into_iter()
            .zip(self.requested_frames)
            .filter_map(|(changed, frames)| changed.then_some(frames))
            .max()
            .unwrap_or(0);
        for frame in 0..frames {
            // Crossfade two fixed, stable filters. Rapid parameter updates are
            // coalesced until the current transition finishes, even mid-block.
            if dirty && (self.remaining == 0 || duration == 0) {
                self.transition = duration;
                self.fading = std::array::from_fn(|i| changed[i] && self.requested_frames[i] != 0);
                self.previous = (duration > 0).then_some(FilterState {
                    coeff: [self.b0, self.b1, self.b2, self.a1, self.a2],
                    z1: self.z1,
                    z2: self.z2,
                });
                self.z1 = [0.; 2];
                self.z2 = [0.; 2];
                self.update_coefficients();
                dirty = false;
                self.remaining = self.transition;
            }
            for channel in 0..channels {
                let sample = &mut data[channel * stride + frame];
                let x = *sample;
                let y = self.b0 * x + self.z1[channel];
                self.z1[channel] = self.b1 * x - self.a1 * y + self.z2[channel];
                self.z2[channel] = self.b2 * x - self.a2 * y;
                *sample = if let Some(old) = &mut self.previous {
                    let [b0, b1, b2, a1, a2] = old.coeff;
                    let z = b0 * x + old.z1[channel];
                    old.z1[channel] = b1 * x - a1 * z + old.z2[channel];
                    old.z2[channel] = b2 * x - a2 * z;
                    y + (z - y) * (self.remaining as f32 / self.transition as f32)
                } else {
                    y
                };
            }
            if self.remaining > 0 {
                self.remaining -= 1;
                if self.remaining == 0 {
                    self.previous = None;
                }
            }
        }
    }

    fn reset(&mut self) {
        if self.needs_update() {
            self.update_coefficients();
        }
        self.previous = None;
        self.remaining = 0;
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }
    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Biquad>()
    }
    fn tail_frames(&self) -> usize {
        self.tail
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        match param {
            "frequency" => Some(self.frequency),
            "q" => Some(self.q),
            _ => None,
        }
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "frequency" => {
                self.set_frequency(value);
                true
            }
            "q" => {
                self.set_q(value);
                true
            }
            _ => false,
        }
    }

    fn set_param_smoothed(&mut self, param: &str, value: f32, ms: f32) -> bool {
        if !ms.is_finite() || ms < 0. || !self.set_param(param, value) {
            return false;
        }
        let frames = if ms == 0. {
            0
        } else {
            kokoro_types::ms_to_frames(self.sample_rate, ms).max(1)
        };
        let index = usize::from(param == "q");
        self.requested_frames[index] = frames;
        if frames == 0 && self.remaining != 0 && !self.needs_update() {
            self.fading[index] = false;
            if !self.fading.contains(&true) {
                self.remaining = 0;
                self.previous = None;
            }
        }
        true
    }

    fn params(&self) -> &'static [ParamDesc] {
        match self.kind {
            FilterKind::LowPass => LOWPASS_PARAMS,
            FilterKind::HighPass => HIGHPASS_PARAMS,
        }
    }
}

impl std::fmt::Debug for Biquad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Biquad")
            .field("kind", &self.kind)
            .field("frequency", &self.frequency)
            .field("q", &self.q)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_rms(freq: f32, sample_rate: u32, frames: usize) -> f32 {
        let mut buffer = AudioBuffer::new(1, frames);
        for (i, sample) in buffer.channel_mut(0).iter_mut().enumerate() {
            *sample = (2.0 * PI * freq * i as f32 / sample_rate as f32).sin();
        }
        buffer.rms()
    }

    #[test]
    fn lowpass_attenuates_high_frequencies() {
        let config = AudioConfig {
            sample_rate: 48_000,
            channels: 1,
            max_block_size: 4800,
        };
        let mut filter = Biquad::low_pass(1_000.0, 0.707);
        filter.prepare(&config);

        let mut low = AudioBuffer::new(1, 4800);
        for (i, sample) in low.channel_mut(0).iter_mut().enumerate() {
            *sample = (2.0 * PI * 200.0 * i as f32 / 48_000.0).sin();
        }
        let low_in = low.rms();
        let frames = low.frames();
        filter.process(&mut low, frames);
        let low_out = low.rms();

        filter.reset();
        let mut high = AudioBuffer::new(1, 4800);
        for (i, sample) in high.channel_mut(0).iter_mut().enumerate() {
            *sample = (2.0 * PI * 10_000.0 * i as f32 / 48_000.0).sin();
        }
        let high_in = high.rms();
        let frames = high.frames();
        filter.process(&mut high, frames);
        let high_out = high.rms();

        assert!(low_out / low_in > 0.8, "low band should pass");
        assert!(high_out / high_in < 0.2, "high band should be attenuated");
        let _ = sine_rms(440.0, 48_000, 100);
    }
}
