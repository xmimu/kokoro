//! Wet-only stereo early reflections and an eight-line feedback delay network.
use crate::AudioEffect;
use kokoro_types::{AudioBuffer, AudioConfig};

#[derive(Default)]
struct Line {
    samples: Vec<f32>,
    index: usize,
    feedback: f32,
    low: f32,
}
impl Line {
    fn push(&mut self, x: f32) {
        self.samples[self.index] = x;
        self.index += 1;
        if self.index == self.samples.len() {
            self.index = 0;
        }
    }
    fn read(&self, age: usize) -> f32 {
        // Lazy reset: no stale samples are reachable before one full turn.
        if age < self.samples.len() {
            0.
        } else {
            self.samples[self.index]
        }
    }
}

/// Independent early and late levels. Size sets the first arrival in ms.
/// RT60 is the low-frequency time to decay 60 dB, in seconds.
pub struct RoomReverb {
    lines: [Line; 8],
    early: [Line; 4],
    size_ms: f32,
    rt60: f32,
    damping: f32,
    levels: [f32; 2],
    pole: f32,
    age: usize,
    tail: usize,
    remaining: usize,
}
impl RoomReverb {
    pub fn new(size_ms: f32, rt60: f32, damping: f32, early: f32, late: f32) -> Option<Self> {
        if !(1.0..=80.).contains(&size_ms)
            || !(0.1..=12.).contains(&rt60)
            || ![damping, early, late]
                .iter()
                .all(|x| (0.0..=1.).contains(x))
        {
            return None;
        }
        Some(Self {
            lines: Default::default(),
            early: Default::default(),
            size_ms,
            rt60,
            damping,
            levels: [early, late],
            pole: 0.,
            age: 0,
            tail: 0,
            remaining: 0,
        })
    }
    fn tick(&mut self, x: f32) -> [f32; 2] {
        if x != 0. {
            self.remaining = self.tail;
        } else if self.remaining == 0 {
            return [0.; 2];
        } else {
            self.remaining -= 1;
        }
        let mut out = [0.; 2];
        if self.levels[0] > 0. {
            for (i, line) in self.early.iter_mut().enumerate() {
                let s = line.read(self.age) * self.levels[0] * [0.65, 0.51, -0.34, 0.26][i];
                out[i % 2] += s;
                out[1 - i % 2] += 0.23 * s;
                line.push(x);
            }
        }
        if self.levels[1] > 0. {
            // Orthogonal Householder reflection I - 2 vvᵀ, v = ones / sqrt(8).
            let mut sum = 0.;
            let mut y = [0.; 8];
            for (i, l) in self.lines.iter_mut().enumerate() {
                let s = l.read(self.age);
                out[i % 2] += s * self.levels[1] * 0.45;
                l.low = s + self.pole * (l.low - s);
                y[i] = l.low * l.feedback;
                sum += y[i];
            }
            for (i, l) in self.lines.iter_mut().enumerate() {
                l.push(y[i] - sum * 0.25 + if i & 2 == 0 { x * 0.35 } else { -x * 0.35 });
            }
        }
        self.age = self.age.saturating_add(1);
        if self.remaining == 0 {
            self.reset();
        }
        out
    }
}
impl AudioEffect for RoomReverb {
    fn name(&self) -> &'static str {
        "room_reverb"
    }
    fn prepare(&mut self, c: &AudioConfig) {
        let rate = c.sample_rate as f32;
        let first = rate * self.size_ms * 0.001;
        self.pole = self.damping.powf(48000. / rate) * 0.96;
        self.tail = 0;
        for (i, l) in self.early.iter_mut().enumerate() {
            let n = if self.levels[0] > 0. {
                (first * [1., 1.31, 1.73, 2.17][i]).round().max(1.) as usize
            } else {
                0
            };
            l.samples = vec![0.; n];
            self.tail = self.tail.max(n);
        }
        for (i, l) in self.lines.iter_mut().enumerate() {
            let n = if self.levels[1] > 0. {
                ((first * 2.2 + rate * 0.009)
                    * [1., 1.127, 1.249, 1.381, 1.493, 1.621, 1.763, 1.913][i])
                    as usize
                    | 1
            } else {
                0
            };
            l.samples = vec![0.; n];
            l.feedback = 10f32.powf(-3. * n as f32 / (rate * self.rt60));
            if n > 0 {
                self.tail = self.tail.max(n + (rate * self.rt60 * 2.) as usize);
            }
        }
        self.reset();
    }
    fn process(&mut self, b: &mut AudioBuffer, frames: usize) {
        if self.remaining == 0 && b.peak_prefix(frames.min(b.frames())) == 0. {
            return;
        }
        let stereo = b.channels() > 1;
        let stride = b.frames();
        let data = b.samples_mut();
        for i in 0..frames.min(stride) {
            let x = if stereo {
                (data[i] + data[stride + i]) * 0.5
            } else {
                data[i]
            };
            let [l, r] = self.tick(x);
            if stereo {
                data[i] = l;
                data[stride + i] = r;
            } else {
                data[i] = (l + r) * 0.5;
            }
        }
    }
    fn reset(&mut self) {
        self.age = 0;
        self.remaining = 0;
        for l in self.lines.iter_mut().chain(&mut self.early) {
            l.low = 0.;
            l.index = 0;
        }
    }
    fn resident_bytes(&self) -> usize {
        size_of::<Self>()
            + self
                .lines
                .iter()
                .chain(&self.early)
                .map(|l| l.samples.capacity() * 4)
                .sum::<usize>()
    }
    fn tail_frames(&self) -> usize {
        self.tail
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wet_only_returns_are_split_invariant_and_reset_silently() {
        for sample_rate in [44100, 48000, 96000, 192000] {
            let cfg = AudioConfig {
                sample_rate,
                ..AudioConfig::stereo_48k()
            };
            let mut room = RoomReverb::new(8., 0.6, 0.45, 0.6, 0.8).unwrap();
            room.prepare(&cfg);
            let mut run = |n: usize| {
                let mut buf = AudioBuffer::new(2, n);
                let mut out = Vec::new();
                while out.len() < sample_rate as usize {
                    buf.clear_prefix(n);
                    if out.is_empty() {
                        buf.samples_mut()[0] = 1.;
                    }
                    room.process(&mut buf, n);
                    out.extend_from_slice(buf.channel(0));
                }
                out.truncate(sample_rate as usize);
                room.reset();
                out
            };
            let a = run(37);
            assert_eq!(a, run(512));
            let first = (0.008 * sample_rate as f32).round() as usize;
            assert!(a[..first].iter().all(|x| *x == 0.));
            assert!(a[first] > 0.1);
            let power = |chunk: &[f32]| chunk.iter().map(|x| x * x).sum::<f32>();
            let n = sample_rate as usize / 10;
            let early = power(&a[n..2 * n]);
            let late = power(&a[7 * n..8 * n]);
            assert!(early > 0. && late > 0. && late < early * 0.0001);
        }
    }
}
