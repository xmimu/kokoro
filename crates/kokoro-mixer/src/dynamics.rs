use kokoro_types::{AudioBuffer, BusId};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Detector {
    Peak,
    Rms { window_ms: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dynamics {
    Compress { ratio: f32 },
    Duck { depth_db: f32 },
}

/// One post-fader key per target. Durations are in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sidechain {
    pub source: BusId,
    pub detector: Detector,
    pub dynamics: Dynamics,
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
}

impl Sidechain {
    pub(super) fn valid(self) -> bool {
        let valid_time = |v: f32| (0.0..=60000.).contains(&v);
        valid_time(self.attack_ms)
            && valid_time(self.hold_ms)
            && valid_time(self.release_ms)
            && (-120.0..=24.).contains(&self.threshold_db)
            && match self.detector {
                Detector::Peak => true,
                Detector::Rms { window_ms } => valid_time(window_ms) && window_ms > 0.,
            }
            && match self.dynamics {
                Dynamics::Compress { ratio } => (1.0..=100.).contains(&ratio),
                Dynamics::Duck { depth_db } => (0.0..=120.).contains(&depth_db),
            }
    }
}

pub(super) struct Envelope {
    pub key: Sidechain,
    attack: f64,
    release: f64,
    hold: u32,
    remaining: u32,
    rms: f64,
    power: f64,
    threshold: f32,
    gain: f64,
    duck: f32,
}
impl Envelope {
    pub fn new(key: Sidechain, rate: u32) -> Self {
        let frames = |ms: f32| rate as f64 * ms as f64 / 1000.;
        let weight = |ms| {
            if ms == 0. {
                1.
            } else {
                -(-1. / frames(ms)).exp_m1()
            }
        };
        Self {
            key,
            attack: weight(key.attack_ms),
            release: weight(key.release_ms),
            hold: frames(key.hold_ms).round() as u32,
            remaining: 0,
            rms: match key.detector {
                Detector::Peak => 0.,
                Detector::Rms { window_ms } => weight(window_ms),
            },
            power: 0.,
            threshold: 10f32.powf(key.threshold_db / 20.),
            gain: 1.,
            duck: match key.dynamics {
                Dynamics::Duck { depth_db } => 10f32.powf(-depth_db / 20.),
                _ => 1.,
            },
        }
    }
    pub fn apply(&mut self, key: &AudioBuffer, out: &mut AudioBuffer, frames: usize) {
        let channels = out.channels() as usize;
        for i in 0..frames {
            let level = match self.key.detector {
                Detector::Peak => (0..channels)
                    .map(|ch| key.sample(ch, i).abs())
                    .fold(0., f32::max),
                Detector::Rms { .. } => {
                    let mean = (0..channels)
                        .map(|ch| f64::from(key.sample(ch, i)).powi(2))
                        .sum::<f64>()
                        / channels as f64;
                    self.power += self.rms * (mean - self.power);
                    self.power.max(0.).sqrt() as f32
                }
            };
            let target = if level > self.threshold {
                match self.key.dynamics {
                    Dynamics::Compress { ratio } => {
                        (self.threshold / level).powf(1. - ratio.recip())
                    }
                    Dynamics::Duck { .. } => self.duck,
                }
            } else {
                1.
            };
            let target = f64::from(target);
            if target <= self.gain {
                self.remaining = self.hold;
                self.gain += self.attack * (target - self.gain);
            } else if self.remaining > 0 {
                self.remaining -= 1;
            } else {
                self.gain += self.release * (target - self.gain);
            }
            for ch in 0..channels {
                *out.sample_mut(ch, i) *= self.gain as f32;
            }
        }
    }
}
