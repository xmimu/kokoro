mod programme;
pub use programme::{ProgrammeMeter, analyze_programme};

use kokoro_types::AudioBuffer;
use std::f64::consts::PI;

/// Fractional delay about the centre of the 24-tap Blackman-windowed sinc.
/// Shared by the 4x meter and 16x limiter. The integer phase uses direct PCM.
pub(crate) fn interpolation_phase(fraction: f64) -> [f32; 24] {
    debug_assert!(fraction > 0. && fraction < 1.);
    let mut taps = std::array::from_fn(|i| {
        let x = PI * (i as f64 - 11. - fraction);
        (x.sin() / x * (0.42 + 0.5 * (x / 12.).cos() + 0.08 * (x / 6.).cos())) as f32
    });
    let dc = taps.iter().sum::<f32>();
    for t in &mut taps {
        *t /= dc;
    }
    taps
}

#[derive(Clone, Default)]
struct Channel {
    history: [f32; 24],
    state: [[f64; 2]; 2],
}

/// Momentary K-weighted loudness and fourfold interpolated peak (mono/stereo).
pub struct MasterMeter {
    channels: Vec<Channel>,
    filters: [[f64; 5]; 2],
    phases: [[f32; 24]; 3],
    energy: Vec<f64>,
    sum: f64,
    cursor: usize,
}
impl MasterMeter {
    pub fn new(rate: u32, channels: usize) -> Self {
        let tan = |hz: f64| (PI * hz / (rate as f64)).tan();
        let section = |k: f64, q: f64, h: f64, b: f64| {
            let d = 1. + k / q + k * k;
            [
                (h + b * k / q + k * k) / d,
                2. * (k * k - h) / d,
                (h - b * k / q + k * k) / d,
                2. * (k * k - 1.) / d,
                (1. - k / q + k * k) / d,
            ]
        };
        let h = 10f64.powf(3.99984385397 / 20.);
        let shelf = section(tan(1681.97445), 0.70717524, h, h.powf(0.499666774));
        let mut hp = section(tan(38.13547), 0.500327, 1., 1.);
        hp[..3].copy_from_slice(&[1., -2., 1.]);
        let phases = std::array::from_fn(|p| interpolation_phase((p + 1) as f64 * 0.25));
        Self {
            channels: vec![Channel::default(); channels],
            filters: [shelf, hp],
            phases,
            energy: vec![0.; (rate as usize * 2 / 5).max(1)],
            sum: 0.,
            cursor: 0,
        }
    }
    /// Returns LUFS (silence floor -120) and linear peak for this block.
    pub fn measure(&mut self, input: &AudioBuffer, frames: usize) -> (f32, f32) {
        let mut peak = 0f32;
        for i in 0..frames.min(input.frames()) {
            let mut power = 0.;
            for (ch, x) in self
                .channels
                .iter_mut()
                .zip(input.samples().chunks_exact(input.frames()))
            {
                peak = peak.max(x[i].abs());
                ch.history.rotate_right(1);
                ch.history[0] = x[i];
                for taps in &self.phases {
                    let v = taps.iter().zip(ch.history).map(|(a, b)| a * b).sum::<f32>();
                    peak = peak.max(v.abs());
                }
                let mut v = x[i] as f64;
                for ([a, b, c, d, e], s) in self.filters.iter().zip(&mut ch.state) {
                    let y = a * v + s[0];
                    s[0] = b * v - d * y + s[1];
                    s[1] = c * v - e * y;
                    v = y;
                }
                power += v * v;
            }
            self.sum += power - self.energy[self.cursor];
            self.energy[self.cursor] = power;
            self.cursor = (self.cursor + 1) % self.energy.len();
        }
        (
            (-0.691 + 10. * (self.sum / self.energy.len() as f64).log10()).max(-120.) as f32,
            peak,
        )
    }
}

#[test]
fn intersample_peak_and_loudness_survive_splits() {
    let samples: Vec<_> = (0..19200)
        .map(|i| if i % 4 < 2 { 0.5 } else { -0.5 })
        .collect();
    let mut m = MasterMeter::new(48000, 1);
    let mut peak = 0f32;
    let mut loud = -120.;
    for chunk in samples.chunks(37) {
        let (l, p) = m.measure(
            &AudioBuffer::from_planar(1, chunk.len(), chunk.to_vec()),
            chunk.len(),
        );
        peak = peak.max(p);
        loud = l;
    }
    let full =
        MasterMeter::new(48000, 1).measure(&AudioBuffer::from_planar(1, 19200, samples), 19200);
    assert_eq!((loud, peak), full);
    assert!((0.70..0.73).contains(&peak));
}
