//! Wet-only, uniformly partitioned FFT convolution. All IR preparation,
//! twiddle generation and allocation happen in the constructor.
use crate::AudioEffect;
use kokoro_types::{AudioBuffer, AudioConfig};
use std::f32::consts::TAU;

/// Maximum per-channel IR length, in audio frames.
pub const MAX_CONVOLUTION_FRAMES: usize = 131_072;
/// The fixed delay introduced by gathering a partition.
pub const CONVOLUTION_LATENCY: usize = 256;
const P: usize = CONVOLUTION_LATENCY;
const N: usize = 2 * P;

#[derive(Default, Copy, Clone)]
struct Complex {
    re: f32,
    im: f32,
}

struct Fft {
    swaps: Vec<(usize, usize)>,
    // Stage of width 2m uses roots[m..2m].
    roots: Vec<Complex>,
    scratch: Vec<Complex>,
}

impl Fft {
    fn new() -> Self {
        let swaps = (0..N)
            .filter_map(|i| {
                let j = i.reverse_bits() >> (usize::BITS - N.ilog2());
                (i < j).then_some((i, j))
            })
            .collect();
        let mut roots = vec![Complex::default(); N];
        for (k, root) in roots.iter_mut().enumerate().skip(1) {
            let m = 1usize << k.ilog2();
            let (im, re) = (-TAU * (k - m) as f32 / (2 * m) as f32).sin_cos();
            *root = Complex { re, im };
        }
        Self {
            swaps,
            roots,
            scratch: vec![Complex::default(); N],
        }
    }

    fn transform(&mut self) {
        let data = &mut self.scratch;
        for &(a, b) in &self.swaps {
            data.swap(a, b);
        }
        let mut m = 1;
        while m < N {
            let roots = &self.roots[m..2 * m];
            for group in data.chunks_exact_mut(2 * m) {
                let (a, b) = group.split_at_mut(m);
                for ((u, v), w) in a.iter_mut().zip(b).zip(roots) {
                    let re = v.re * w.re - v.im * w.im;
                    let im = v.re * w.im + v.im * w.re;
                    v.re = u.re - re;
                    v.im = u.im - im;
                    u.re += re;
                    u.im += im;
                }
            }
            m *= 2;
        }
    }

    fn analyze(&mut self, dst: &mut Spectrum, input: &[f32]) {
        self.scratch.fill(Complex::default());
        for (bin, &sample) in self.scratch.iter_mut().zip(input) {
            bin.re = sample;
        }
        self.transform();
        for (i, x) in self.scratch[..=P].iter().enumerate() {
            dst.re[i] = x.re;
            dst.im[i] = x.im;
        }
    }

    fn synthesize(&mut self, src: &Spectrum) {
        // A forward FFT of the conjugated spectrum yields N times the
        // desired real sequence. Restore the omitted negative frequencies.
        for i in 0..=P {
            self.scratch[i] = Complex {
                re: src.re[i],
                im: -src.im[i],
            };
        }
        for i in 1..P {
            self.scratch[N - i] = Complex {
                re: src.re[i],
                im: src.im[i],
            };
        }
        self.transform();
    }

    fn bytes(&self) -> usize {
        self.swaps.capacity() * size_of::<(usize, usize)>()
            + (self.roots.capacity() + self.scratch.capacity()) * size_of::<Complex>()
    }
}

// Separate contiguous lanes let the compiler vectorize the long IR work.
#[derive(Clone)]
struct Spectrum {
    re: [f32; P + 1],
    im: [f32; P + 1],
}

impl Spectrum {
    const ZERO: Self = Self {
        re: [0.; P + 1],
        im: [0.; P + 1],
    };
    fn accumulate(&mut self, x: &Self, h: &Self) {
        for i in 0..=P {
            self.re[i] += x.re[i] * h.re[i] - x.im[i] * h.im[i];
            self.im[i] += x.re[i] * h.im[i] + x.im[i] * h.re[i];
        }
    }
}

struct Return {
    kernels: Vec<Spectrum>,
    output: [f32; P],
    overlap: [f32; P],
}

/// Mono-input convolution with a mono or stereo impulse response. Stereo
/// excitation is averaged. A mono IR feeds both outputs, stereo IRs fold
/// down to their mean on a mono device. No dry path or gain normalization.
pub struct ConvolutionReverb {
    fft: Fft,
    returns: Vec<Return>,
    history: Vec<Spectrum>,
    present: Vec<bool>,
    valid: usize,
    cursor: usize,
    input: [f32; P],
    offset: usize,
    tail: usize,
    remaining: usize,
}

impl ConvolutionReverb {
    /// Compile user-supplied interleaved PCM at the engine sample rate.
    /// Each coefficient must be finite and in [-16, 16]. The response must
    /// contain 1..=MAX_CONVOLUTION_FRAMES complete frames and at least one nonzero sample.
    pub fn new(interleaved: &[f32], channels: u16) -> Option<Self> {
        let width = usize::from(channels);
        if !(1..=2).contains(&width)
            || interleaved.is_empty()
            || interleaved.len() > MAX_CONVOLUTION_FRAMES * width
            || !interleaved.len().is_multiple_of(width)
            || !interleaved.iter().all(|x| (-16.0..=16.0).contains(x))
            || interleaved.iter().all(|&x| x == 0.)
        {
            return None;
        }
        let frames = interleaved.len() / width;
        let partitions = frames.div_ceil(P);
        let mut fft = Fft::new();
        let mut returns = Vec::with_capacity(width);
        for ch in 0..width {
            let mut kernels = vec![Spectrum::ZERO; partitions];
            for (kernel, samples) in kernels.iter_mut().zip(interleaved.chunks(width * P)) {
                let mut block = [0.; P];
                for (dst, frame) in block.iter_mut().zip(samples.chunks_exact(width)) {
                    *dst = frame[ch];
                }
                fft.analyze(kernel, &block);
            }
            returns.push(Return {
                kernels,
                output: [0.; P],
                overlap: [0.; P],
            });
        }
        Some(Self {
            fft,
            returns,
            history: vec![Spectrum::ZERO; partitions],
            present: vec![false; partitions],
            valid: 0,
            cursor: 0,
            input: [0.; P],
            offset: 0,
            tail: P + frames - 1,
            remaining: 0,
        })
    }

    fn partition(&mut self) {
        // Walk newest to oldest without modulo inside the bin loop.
        self.cursor = self.cursor.checked_sub(1).unwrap_or(self.history.len() - 1);
        // A complete partition of silence can advance a long reverb tail
        // without doing either a forward transform or any zero products.
        self.present[self.cursor] = self.input.iter().any(|&x| x != 0.);
        if self.present[self.cursor] {
            self.fft
                .analyze(&mut self.history[self.cursor], &self.input);
        }
        self.valid = (self.valid + 1).min(self.history.len());
        let mut sums = [Spectrum::ZERO, Spectrum::ZERO];
        let (old, recent) = self.present.split_at(self.cursor);
        for (k, &present) in recent.iter().chain(old).take(self.valid).enumerate() {
            if !present {
                continue;
            }
            let x = &self.history[(self.cursor + k) % self.history.len()];
            for (sum, channel) in sums.iter_mut().zip(&self.returns) {
                sum.accumulate(x, &channel.kernels[k]);
            }
        }
        for (sum, channel) in sums.iter().zip(&mut self.returns) {
            self.fft.synthesize(sum);
            for i in 0..P {
                channel.output[i] = channel.overlap[i] + self.fft.scratch[i].re / (N as f32);
                channel.overlap[i] = self.fft.scratch[i + P].re / (N as f32);
            }
        }
        self.offset = 0;
    }
}

impl AudioEffect for ConvolutionReverb {
    fn name(&self) -> &'static str {
        "convolution_reverb"
    }

    fn prepare(&mut self, _: &AudioConfig) {
        self.reset();
    }

    fn process(&mut self, b: &mut AudioBuffer, frames: usize) {
        let stride = b.frames();
        let stereo = b.channels() > 1;
        let data = b.samples_mut();
        for i in 0..frames.min(stride) {
            let sample = if stereo {
                (data[i] + data[stride + i]) * 0.5
            } else {
                data[i]
            };
            if sample != 0. {
                self.remaining = self.tail;
            } else if self.remaining == 0 {
                // A silent mono sum can come from opposite stereo samples.
                data[i] = 0.;
                if stereo {
                    data[stride + i] = 0.;
                }
                continue;
            } else {
                self.remaining -= 1;
            }
            self.input[self.offset] = sample;
            let l = self.returns[0].output[self.offset];
            let r = self.returns.last().unwrap().output[self.offset];
            if stereo {
                data[i] = l;
                data[stride + i] = r;
            } else {
                data[i] = (l + r) * 0.5;
            }
            self.offset += 1;
            if self.remaining == 0 {
                self.reset();
            } else if self.offset == P {
                self.partition();
            }
        }
    }

    fn reset(&mut self) {
        // Old input spectra are unreachable, and the next complete input
        // overwrites every sample before analysis. Independent of IR length.
        self.valid = 0;
        self.offset = 0;
        self.remaining = 0;
        for channel in &mut self.returns {
            channel.output.fill(0.);
            channel.overlap.fill(0.);
        }
    }

    fn tail_frames(&self) -> usize {
        self.tail
    }
    fn latency_frames(&self) -> usize {
        P
    }
    fn resident_bytes(&self) -> usize {
        size_of::<Self>()
            + self.fft.bytes()
            + self.present.capacity() * size_of::<bool>()
            + self.returns.capacity() * size_of::<Return>()
            + (self.history.capacity()
                + self
                    .returns
                    .iter()
                    .map(|r| r.kernels.capacity())
                    .sum::<usize>())
                * size_of::<Spectrum>()
    }
}
