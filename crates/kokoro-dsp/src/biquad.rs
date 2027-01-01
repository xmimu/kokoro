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
    current: Section,
    prepared: bool,
    previous: Option<Section>,
    // Keep queued parameter times separate from the active crossfade.
    requested_frames: [usize; 2],
    fading: [bool; 2],
    transition: usize,
    remaining: usize,
    // Parameters of the current coefficients, distinct from queued targets.
    applied: (f32, f32),
}

// Keep coefficients and both feedback states in f64. At high sample
// rates, rounding the poles of a 20 Hz filter to f32 shifts the resonance.
#[derive(Clone, Copy, Default)]
pub(super) struct Section {
    b: [f64; 3],
    a: [f64; 2],
    state: [[f64; 2]; 2],
    pub(super) tail: usize,
}

impl Section {
    pub(super) fn identity() -> Self {
        Self {
            b: [1., 0., 0.],
            ..Self::default()
        }
    }

    pub(super) fn new([b0, b1, b2, a0, a1, a2]: [f64; 6]) -> Self {
        // Estimate decay from the dominant pole of z² + a1*z + a2.
        let a = [a1 / a0, a2 / a0];
        let half = a[0] * 0.5;
        let disc = half * half - a[1];
        let radius = if disc < 0. {
            a[1].sqrt()
        } else {
            half.abs() + disc.sqrt()
        };
        Self {
            b: [b0 / a0, b1 / a0, b2 / a0],
            a,
            state: Default::default(),
            tail: 2usize.saturating_add((1e-8_f64.ln() / radius.ln()).ceil() as usize),
        }
    }

    #[inline]
    pub(super) fn tick(&mut self, x: f64, ch: usize) -> f64 {
        let z = &mut self.state[ch];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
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
            current: Section::identity(),
            prepared: false,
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
        let sample_rate = self.sample_rate.max(1);
        let max_frequency = sample_rate as f32 * 0.45;
        self.frequency = self
            .frequency
            .clamp(20.0_f32.min(max_frequency), max_frequency);
        self.applied = (self.frequency, self.q);
        let w0 = std::f64::consts::TAU * f64::from(self.frequency) / f64::from(sample_rate);
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * f64::from(self.q));

        let (b0, b1, b2) = match self.kind {
            FilterKind::LowPass => ((1.0 - cos_w0) * 0.5, 1.0 - cos_w0, (1.0 - cos_w0) * 0.5),
            FilterKind::HighPass => ((1.0 + cos_w0) * 0.5, -(1.0 + cos_w0), (1.0 + cos_w0) * 0.5),
        };
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha;

        self.current = Section::new([b0, b1, b2, a0, a1, a2]);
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
                self.previous = (duration > 0).then_some(self.current);
                self.update_coefficients();
                dirty = false;
                self.remaining = self.transition;
            }
            for channel in 0..channels {
                let sample = &mut data[channel * stride + frame];
                let x = f64::from(*sample);
                let y = self.current.tick(x, channel);
                let out = if let Some(old) = &mut self.previous {
                    let weight = self.remaining as f64 / self.transition as f64;
                    y + (old.tick(x, channel) - y) * weight
                } else {
                    y
                };
                *sample = out.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32;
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
        self.current.state = Default::default();
    }
    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Biquad>()
    }
    fn tail_frames(&self) -> usize {
        self.current.tail.max(
            self.previous
                .as_ref()
                .map_or(0, |old| old.tail.min(self.remaining)),
        )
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
    use std::f32::consts::PI;

    fn sine_rms(freq: f32, sample_rate: u32, frames: usize) -> f32 {
        let mut buffer = AudioBuffer::new(1, frames);
        for (i, sample) in buffer.channel_mut(0).iter_mut().enumerate() {
            *sample = (2.0 * PI * freq * i as f32 / sample_rate as f32).sin();
        }
        buffer.rms()
    }

    #[test]
    fn low_frequency_resonance_tracks_q_at_high_sample_rates() {
        for rate in [48_000, 96_000, 192_000, 384_000] {
            let period = rate as usize / 20;
            let config = AudioConfig {
                sample_rate: rate,
                channels: 1,
                max_block_size: period,
            };
            let mut cycle = AudioBuffer::new(1, period);
            for (i, sample) in cycle.samples_mut().iter_mut().enumerate() {
                *sample = 0.01 * (std::f64::consts::TAU * i as f64 / period as f64).sin() as f32;
            }
            // For both RBJ responses the steady-state gain at cutoff is Q.
            for kind in [FilterKind::LowPass, FilterKind::HighPass] {
                let mut filter = Biquad::new(kind, 20., 20.);
                filter.prepare(&config);
                let mut output = AudioBuffer::new(1, period);
                for _ in 0..96 {
                    output.samples_mut().copy_from_slice(cycle.samples());
                    filter.process(&mut output, period);
                }
                let gain = output.rms() / cycle.rms();
                assert!((gain - 20.).abs() < 0.002, "{kind:?} at {rate}: {gain}");
            }
        }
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
