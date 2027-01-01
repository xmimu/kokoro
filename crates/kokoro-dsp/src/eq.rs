//! Cascaded parametric EQ. Design and filter in f64 so low-frequency poles
//! remain well resolved even when the output device runs at 192 kHz.
use crate::{AudioEffect, ParamDesc, ParamKind};
use kokoro_types::{AudioBuffer, AudioConfig};

pub const MAX_EQ_BANDS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EqKind {
    Peak,
    LowShelf,
    HighShelf,
}

/// A peak's center or a shelf's midpoint (Hz), quality factor and gain in dB.
/// For monotonic shelves use Q = 1/sqrt(2). Higher Q introduces resonance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqBand {
    pub kind: EqKind,
    pub frequency: f32,
    pub q: f32,
    pub gain_db: f32,
}

const fn param(name: &'static str, unit: &'static str, min: f32, max: f32) -> ParamDesc {
    ParamDesc {
        name,
        unit,
        kind: ParamKind::Bounded { min, max },
    }
}

macro_rules! parameters {
    ($($n:literal),*) => { &[$(
        param(concat!("b", $n, ".frequency"), "Hz", 20., 20_000.),
        param(concat!("b", $n, ".q"), "Q", 0.1, 12.),
        param(concat!("b", $n, ".gain_db"), "dB", -24., 24.),
    )*] }
}
const PARAMS: &[ParamDesc] = parameters!(1, 2, 3, 4, 5, 6, 7, 8);

fn valid(index: usize, value: f32) -> bool {
    let ParamKind::Bounded { min, max } = PARAMS[index].kind else {
        return false;
    };
    (min..=max).contains(&value)
}

#[derive(Clone, Copy, Default)]
struct Section {
    b: [f64; 3],
    a: [f64; 2],
    state: [[f64; 2]; 2],
    tail: usize,
}

impl Section {
    fn design(band: EqBand, rate: u32) -> Self {
        if band.gain_db == 0. {
            return Self {
                b: [1., 0., 0.],
                ..Self::default()
            };
        }
        let frequency = f64::from(band.frequency).min(0.45 * f64::from(rate));
        let (s, c) = (std::f64::consts::TAU * frequency / f64::from(rate)).sin_cos();
        let alpha = s / (2. * f64::from(band.q));
        let g = 10f64.powf(f64::from(band.gain_db) / 40.);
        let p = g + 1.;
        let m = g - 1.;
        let t = 2. * g.sqrt() * alpha;
        // RBJ constant-Q peaking and shelving sections. Opposite gains
        // exchange numerator and denominator up to a shared scale.
        let [b0, b1, b2, a0, a1, a2] = match band.kind {
            EqKind::Peak => [
                1. + alpha * g,
                -2. * c,
                1. - alpha * g,
                1. + alpha / g,
                -2. * c,
                1. - alpha / g,
            ],
            EqKind::LowShelf => [
                g * (p - m * c + t),
                2. * g * (m - p * c),
                g * (p - m * c - t),
                p + m * c + t,
                -2. * (m + p * c),
                p + m * c - t,
            ],
            EqKind::HighShelf => [
                g * (p + m * c + t),
                -2. * g * (m + p * c),
                g * (p + m * c - t),
                p - m * c + t,
                2. * (m - p * c),
                p - m * c - t,
            ],
        };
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
            tail: 2 + (1e-8_f64.ln() / radius.ln()).ceil() as usize,
        }
    }

    #[inline]
    fn tick(&mut self, x: f64, ch: usize) -> f64 {
        let z = &mut self.state[ch];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

struct BandState {
    target: EqBand,
    active: EqBand,
    current: Section,
    old: Section,
    remaining: usize,
}

impl BandState {
    fn new(target: EqBand, rate: u32) -> Self {
        Self {
            target,
            active: target,
            current: Section::design(target, rate),
            old: Section::default(),
            remaining: 0,
        }
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize, rate: u32, fade: usize) {
        let stride = buffer.frames();
        let channels = (buffer.channels() as usize).min(2);
        let data = buffer.samples_mut();
        for frame in 0..frames.min(stride) {
            if self.remaining == 0 {
                if self.active != self.target {
                    self.old = self.current;
                    self.active = self.target;
                    self.current = Section::design(self.target, rate);
                    self.remaining = fade;
                } else if self.active.gain_db == 0. {
                    return;
                }
            }
            let blend = if self.remaining != 0 {
                (self.remaining - 1) as f64 / fade as f64
            } else {
                0.
            };
            for ch in 0..channels {
                let sample = &mut data[ch * stride + frame];
                let x = f64::from(*sample);
                let y = self.current.tick(x, ch);
                let out = if self.remaining != 0 {
                    y + (self.old.tick(x, ch) - y) * blend
                } else {
                    y
                };
                *sample = out.clamp(-f64::from(f32::MAX), f64::from(f32::MAX)) as f32;
            }
            self.remaining = self.remaining.saturating_sub(1);
        }
    }
}

/// One zero-latency effect slot. Parameter names are b1.frequency, b1.q,
/// b1.gain_db, ... in insertion order. Retuning fades between stable filters
/// over 5 ms; updates during a fade coalesce until the next free sample.
pub struct ParametricEq {
    bands: Box<[BandState]>,
    rate: u32,
    fade: usize,
}

impl ParametricEq {
    /// Validate all sections before publishing a new effect. Frequencies are
    /// limited to 45% of the device rate when computing coefficients.
    pub fn new(bands: &[EqBand]) -> Option<Self> {
        if !(1..=MAX_EQ_BANDS).contains(&bands.len())
            || bands
                .iter()
                .any(|b| !valid(0, b.frequency) || !valid(1, b.q) || !valid(2, b.gain_db))
        {
            return None;
        }
        Some(Self {
            bands: bands
                .iter()
                .map(|&band| BandState::new(band, 48000))
                .collect(),
            rate: 48000,
            fade: 240,
        })
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.params().iter().position(|p| p.name == name)
    }
}

impl AudioEffect for ParametricEq {
    fn name(&self) -> &'static str {
        "parametric_eq"
    }
    fn prepare(&mut self, config: &AudioConfig) {
        self.rate = config.sample_rate.max(1);
        self.fade = config.ms_to_frames(5.).max(1);
        self.reset();
    }
    fn reset(&mut self) {
        for state in &mut self.bands {
            *state = BandState::new(state.target, self.rate);
        }
    }
    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(&*self.bands)
    }
    fn tail_frames(&self) -> usize {
        self.bands
            .iter()
            .map(|s| s.current.tail.max(s.old.tail.min(s.remaining)))
            .sum()
    }
    fn params(&self) -> &'static [ParamDesc] {
        &PARAMS[..3 * self.bands.len()]
    }
    fn param_value(&self, name: &str) -> Option<f32> {
        let i = self.index(name)?;
        let b = self.bands[i / 3].target;
        Some([b.frequency, b.q, b.gain_db][i % 3])
    }
    fn set_param(&mut self, name: &str, value: f32) -> bool {
        let Some(i) = self.index(name) else {
            return false;
        };
        if !valid(i, value) {
            return false;
        }
        let band = &mut self.bands[i / 3].target;
        let field = match i % 3 {
            0 => &mut band.frequency,
            1 => &mut band.q,
            _ => &mut band.gain_db,
        };
        *field = value;
        true
    }
    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        for band in &mut self.bands {
            band.process(buffer, frames, self.rate, self.fade);
        }
    }
}
