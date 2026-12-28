//! Symmetric anti-alias filter for reducing the sample rate. Both whole-file
//! and chunked decoding evaluate the same taps in engine frame coordinates.
use std::f64::consts::PI;

#[derive(Default)]
pub(crate) struct LowPass {
    // Positive half of a unit-DC, Blackman-windowed sinc. The centre weight
    // is implicit in the differences below, preserving constant signals.
    taps: Vec<f32>,
}

/// Design the positive half of a unit-DC, symmetric Blackman-windowed sinc.
/// `cutoff` is a fraction of Nyquist. Apply tap n to the sum of the two
/// differences from the centre at distance n+1. Call outside the audio callback.
pub fn design_lowpass(taps: &mut [f32], cutoff: f64) {
    assert!(cutoff > 0. && cutoff <= 1.);
    let radius = taps.len() as f64;
    for (i, tap) in taps.iter_mut().enumerate() {
        let x = PI * (i + 1) as f64;
        let angle = x / radius;
        let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2. * angle).cos();
        *tap = ((cutoff * x).sin() * window / x) as f32;
    }
    let norm = cutoff as f32 + 2. * taps.iter().sum::<f32>();
    for tap in taps {
        *tap /= norm;
    }
}

impl LowPass {
    pub(crate) fn new(from: u32, to: u32) -> Self {
        if from <= to || to == 0 {
            return Self { taps: Vec::new() };
        }
        let ratio = f64::from(to) / f64::from(from);
        let radius = (16.0 / ratio).ceil().min(256.) as usize;
        let mut taps = vec![0.; radius];
        design_lowpass(&mut taps, 0.9 * ratio);
        Self { taps }
    }

    pub(crate) fn radius(&self) -> usize {
        self.taps.len()
    }

    fn at(&self, plane: &[f32], i: usize) -> f32 {
        let centre = plane[i];
        let mut value = centre;
        for (j, w) in self.taps.iter().enumerate() {
            let left = plane[i.saturating_sub(j + 1)];
            let right = plane[(i + j + 1).min(plane.len() - 1)];
            value += w * ((left - centre) + (right - centre));
        }
        value
    }

    pub(crate) fn sample(&self, plane: &[f32], i: usize, fraction: f32) -> f32 {
        let a = self.at(plane, i);
        if fraction == 0. {
            return a;
        }
        let b = self.at(plane, (i + 1).min(plane.len() - 1));
        a + (b - a) * fraction
    }
}
