use kokoro_dsp::AudioEffect;
use kokoro_types::{AudioBuffer, AudioConfig};

/// Pure processing latency, unlike an artistic echo. Both channels are
/// delayed exactly the reported number of frames.
pub struct Lag {
    samples: Vec<[f32; 2]>,
    pos: usize,
}

pub fn lag(frames: usize) -> Box<dyn AudioEffect> {
    Box::new(Lag {
        samples: vec![[0.; 2]; frames],
        pos: 0,
    })
}

impl AudioEffect for Lag {
    fn name(&self) -> &'static str {
        "latency"
    }
    fn prepare(&mut self, _: &AudioConfig) {}
    fn latency_frames(&self) -> usize {
        self.samples.len()
    }
    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let channels = buffer.channels() as usize;
        for frame in 0..frames {
            for (ch, sample) in self.samples[self.pos][..channels].iter_mut().enumerate() {
                std::mem::swap(sample, buffer.sample_mut(ch, frame));
            }
            self.pos = (self.pos + 1) % self.samples.len();
        }
    }
    fn reset(&mut self) {
        self.samples.fill([0.; 2]);
        self.pos = 0;
    }
}
