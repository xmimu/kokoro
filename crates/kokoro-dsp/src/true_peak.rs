//! Linked, fixed-latency true-peak protection. The fractional detector must
//! bound the *gain-modulated* waveform, even across a gain ramp boundary.
use crate::{AudioEffect, meter::interpolation_phase};
use kokoro_types::{AudioBuffer, AudioConfig};

const TAPS: usize = 24;
const PHASES: usize = 16;
type Phases = [f32; PHASES];
type Bank = [Phases; TAPS];
// Small allowance for peaks between fractional phases (about 0.052 dB).
const MARGIN: f32 = 1.006;
/// Two complete gain intervals plus the remaining interpolation history.
pub const MIN_TRUE_PEAK_FRAMES: u16 = (2 * TAPS + TAPS - 2) as u16;

#[derive(Default, Clone)]
struct Detector {
    // Contributions to the left and right endpoints of each sample's ramp.
    history: [[f32; 2]; TAPS],
    active: usize,
}

impl Detector {
    fn push(&mut self, x: f32, offset: usize, weight: f32, quiet: f32, taps: &Bank) -> f32 {
        self.history.rotate_right(1);
        self.history[0] = [x * (1. - weight), x * weight];
        if x.abs() > quiet {
            self.active = TAPS;
        } else if self.active == 0 {
            // Even the largest FIR L1 norm cannot cross the ceiling.
            return x.abs();
        }
        self.active -= 1;

        // A 24-sample FIR touches at most three gain knots a,b,c. Split
        // the dot products at the ramp boundary, keeping phases contiguous.
        let split = (offset + 1).min(TAPS);
        let mut a = [0.; PHASES];
        let mut b = [0.; PHASES];
        let mut c = [0.; PHASES];
        for ([l, r], h) in self.history[..split].iter().zip(taps) {
            for p in 0..PHASES {
                b[p] += l * h[p];
                c[p] += r * h[p];
            }
        }
        for ([l, r], h) in self.history[split..].iter().zip(&taps[split..]) {
            for p in 0..PHASES {
                a[p] += l * h[p];
                b[p] += r * h[p];
            }
        }

        // At each phase the output is a*g0 + b*g1 + c*g2. With nonnegative
        // gains <= G its magnitude is bounded by G times the larger of the
        // positive and negative sums. This preserves cancellation *within*
        // each knot, without depending on cancellation between different gains.
        let mut bound = 0.0_f32;
        for p in 0..PHASES - 1 {
            let sum = a[p] + b[p] + c[p];
            let abs = a[p].abs() + b[p].abs() + c[p].abs();
            bound = bound.max(0.5 * (sum.abs() + abs));
        }
        x.abs().max(bound * MARGIN)
    }
}

/// Stereo-linked 16x true-peak limiter. Fixed linear ceiling, 100 ms release.
/// The declared latency includes interpolation and gain prediction. Drain
/// exactly that many frames of silence at EOF to retain the last sample.
pub struct TruePeakLimiter {
    ceiling: f32,
    delay: usize,
    hop: usize,
    taps: Bank,
    quiet: f32,
    detectors: Vec<Detector>,
    ring: Vec<f32>,
    cursor: usize,
    offset: usize,
    peaks: [f32; 3],
    envelope: f32,
    release: f32,
    left: f32,
    right: f32,
}

impl TruePeakLimiter {
    /// Accepts a linear ceiling in 0.01..=1 and total delay in 70..=65535
    /// frames. Use about 5 ms for a typical master bus.
    pub fn new(ceiling: f32, frames: u16) -> Option<Self> {
        if !(0.01..=1.).contains(&ceiling) || frames < MIN_TRUE_PEAK_FRAMES {
            return None;
        }
        let mut taps = [[0.; PHASES]; TAPS];
        let mut norm = 1.0_f32;
        for p in 1..PHASES {
            let phase = interpolation_phase(p as f64 / PHASES as f64);
            norm = norm.max(phase.iter().map(|t| t.abs()).sum());
            for (row, tap) in taps.iter_mut().zip(phase) {
                row[p - 1] = tap;
            }
        }
        let delay = frames as usize;
        Some(Self {
            ceiling,
            delay,
            hop: (delay - (TAPS - 2)) / 2,
            taps,
            quiet: ceiling / (norm * MARGIN),
            detectors: Vec::new(),
            ring: Vec::new(),
            cursor: 0,
            offset: 0,
            peaks: [0.; 3],
            envelope: 0.,
            release: 0.,
            left: 1.,
            right: 1.,
        })
    }
}

impl AudioEffect for TruePeakLimiter {
    fn name(&self) -> &'static str {
        "true_peak_limiter"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.detectors = vec![Detector::default(); config.channels as usize];
        self.ring = vec![0.; self.delay * config.channels as usize];
        self.release = (-(self.hop as f32) / (0.1 * config.sample_rate.max(1) as f32)).exp();
        self.reset();
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let stride = buffer.frames();
        let data = buffer.samples_mut();
        let anchor = self.delay - 2 * self.hop;
        let step = 1. / self.hop as f32;
        for i in 0..frames.min(stride) {
            let weight = self.offset as f32 * step;
            for (ch, detector) in self.detectors.iter_mut().enumerate() {
                let sample = &mut data[ch * stride + i];
                // Leave headroom for interpolation even with hostile input.
                *sample = crate::finite_or(*sample, 0.).clamp(-1e30, 1e30);
                let peak = detector.push(*sample, self.offset, weight, self.quiet, &self.taps);
                self.peaks[2] = self.peaks[2].max(peak);
                std::mem::swap(sample, &mut self.ring[ch * self.delay + self.cursor]);
            }

            // Input interval n controls knots n and n+1. The last sample of
            // interval n-1 is still in the FIR until offset TAPS-2 in n.
            // Only now can we commit knot n-1 and emit interval n-2.
            if self.offset == anchor {
                let [a, b, c] = self.peaks;
                self.envelope = (self.envelope * self.release).max(a).max(b).max(c);
                self.left = self.right;
                self.right = self.ceiling / self.envelope.max(self.ceiling);
            }
            let pos = if self.offset >= anchor {
                self.offset - anchor
            } else {
                self.offset + self.hop - anchor
            };
            let gain = self.left + (self.right - self.left) * (pos as f32 * step);
            for ch in 0..self.detectors.len() {
                data[ch * stride + i] *= gain;
            }
            self.cursor += 1;
            if self.cursor == self.delay {
                self.cursor = 0;
            }
            self.offset += 1;
            if self.offset == self.hop {
                self.offset = 0;
                self.peaks = [self.peaks[1], self.peaks[2], 0.];
            }
        }
    }

    fn reset(&mut self) {
        self.ring.fill(0.);
        self.detectors.fill(Detector::default());
        self.cursor = 0;
        self.offset = 0;
        self.peaks = [0.; 3];
        self.envelope = 0.;
        self.left = 1.;
        self.right = 1.;
    }

    fn latency_frames(&self) -> usize {
        self.delay
    }

    fn tail_frames(&self) -> usize {
        self.delay
    }

    fn resident_bytes(&self) -> usize {
        size_of::<Self>()
            + self.ring.capacity() * size_of::<f32>()
            + self.detectors.capacity() * size_of::<Detector>()
    }
}
