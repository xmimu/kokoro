//! Allocation-free source sampling shared by all voice playback modes.
use crate::stream::{StreamFrame, StreamHandle};
use kokoro_assets::AssetSource;
use std::sync::atomic::Ordering;

const WING: usize = 16;
const MAX_WING: usize = 128;
// Include a zero guard on each end. Adjacent centres use two overlapping
// rows with one sample of offset and can share a single vectorized walk.
type BalancedKernel = [f32; 2 * MAX_WING + 3];
const STEPS: usize = 16;
const HIGH_WING: usize = 32;
const PHASES: usize = 32;
/// At 16x the High FIR spans 512 source samples. Only streams need a ring.
pub(crate) const HISTORY: usize = 256;
const BANDS: usize = 15 * STEPS;
fn balanced_wing(node: usize) -> usize {
    WING.max((STEPS + node).div_ceil(2))
}
fn high_wing(node: usize) -> usize {
    HIGH_WING.max(STEPS + node)
}

// Fade out the full-band row smoothly. A step here would amplitude
// modulate treble on sources with slight Doppler fluctuations.
#[inline]
fn smooth(x: f64) -> f32 {
    let x = x.min(1.) as f32;
    x * x * (3. - 2. * x)
}

// Append one intermediate cutoff to the first octave. Going directly
// from unity to 0.9/1.0625 would already cost 3 dB at 20 kHz / 48 kHz.
const GUARD_NODE: usize = STEPS + 1;
#[inline]
fn high_nodes(band: f64) -> (usize, usize, f32) {
    const GUARD: f64 = STEPS as f64 / 256.;
    if band <= GUARD {
        (0, GUARD_NODE, smooth(band / GUARD))
    } else if band < 0.5 {
        (GUARD_NODE, 1, smooth((band - GUARD) / (0.5 - GUARD)))
    } else if band < 1. {
        (1, 1, 0.)
    } else {
        (band as usize, band.ceil() as usize, band.fract() as f32)
    }
}

// Avoid a libm call on targets without a native fused instruction.
#[inline(always)]
fn madd(a: f32, b: f32, c: f32) -> f32 {
    if cfg!(any(target_feature = "fma", target_arch = "aarch64")) {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}

/// Runtime pitch conversion for both decoded and streaming voices. Asset
/// import and the decoder's sample-rate conversion are independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ResamplingQuality {
    /// Two-point linear interpolation, without anti-alias filtering.
    Linear = 0,
    /// 33–257 tap anti-alias filter followed by linear interpolation.
    #[default]
    Balanced = 1,
    /// Fractional-phase, 64–512 tap Blackman-windowed sinc interpolation.
    High = 2,
}

// The resampled frequency falls by an octave whenever the rate doubles.
// Halve the number of fractional phases at the same time as doubling
// support. Duplicate shared endpoints so we never interpolate across layouts.
struct Octave {
    first: usize,
    phases: usize,
    radius: usize,
    taps: Vec<f32>,
}
impl Octave {
    fn new(octave: usize) -> Self {
        use std::f64::consts::PI;
        let phases = PHASES >> octave;
        let radius = HIGH_WING << octave;
        let first = (STEPS << octave) - STEPS;
        let last = radius - STEPS + usize::from(octave == 0);
        let mut table = Vec::with_capacity((last - first + 1) * (phases + 1) * radius * 2);
        for node in first..=last {
            let wing = high_wing(node).min(radius);
            let rate = 1. + node as f64 / STEPS as f64;
            let cutoff = if node == 0 {
                1.
            } else if octave == 0 && node == GUARD_NODE {
                0.922
            } else {
                0.9 / rate
            };
            for p in 0..=phases {
                let start = table.len();
                for i in 0..radius * 2 {
                    let t = i as f64 + 1. - radius as f64 - p as f64 / phases as f64;
                    let x = PI * t;
                    let v = if t.abs() >= wing as f64 {
                        0.
                    } else if t == 0. {
                        cutoff
                    } else {
                        let angle = x / wing as f64;
                        let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2. * angle).cos();
                        (x * cutoff).sin() * window / x
                    };
                    table.push(v as f32);
                }
                let sum = table[start..].iter().sum::<f32>();
                for tap in &mut table[start..] {
                    *tap /= sum;
                }
            }
        }
        Self {
            first,
            phases,
            radius,
            taps: table,
        }
    }
    #[inline]
    fn kernel(&self, node: usize, phase: usize, wing: usize) -> &[f32] {
        let index = (node - self.first) * (self.phases + 1) + phase;
        let base = index * 2 * self.radius + self.radius - wing;
        &self.taps[base..base + 2 * wing]
    }
}

fn high_kernels() -> &'static [Octave] {
    static TABLE: std::sync::OnceLock<[Octave; 4]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(Octave::new))
}

/// Carry the table reference across the queue so even the first High render
/// never enters OnceLock. Engines using the default incur no table startup.
#[derive(Default)]
pub(crate) struct PreparedQuality {
    mode: ResamplingQuality,
    high: &'static [Octave],
}

impl ResamplingQuality {
    pub(crate) fn prepare(self) -> PreparedQuality {
        let high = if self == Self::High {
            high_kernels()
        } else {
            &[]
        };
        PreparedQuality { mode: self, high }
    }
}

/// Rate-indexed FIRs shared by all voices. Integer positions at unity rate
/// remain a direct copy for every quality mode.
pub(crate) struct PitchFilters {
    balanced: &'static [BalancedKernel],
    pub(crate) quality: PreparedQuality,
    // One renderer walks voices serially. Cache the phase rows for just
    // one exact rate, never allocate or approximate a rate during render.
    cached_rate: f64,
    previous_rate: f64,
    rows: Box<[f32]>,
}

impl PitchFilters {
    pub(crate) fn new() -> Self {
        static TABLE: std::sync::OnceLock<Vec<BalancedKernel>> = std::sync::OnceLock::new();
        let table = TABLE.get_or_init(|| {
            let mut v = vec![[0.; 2 * MAX_WING + 3]; BANDS + 1];
            for (i, taps) in v.iter_mut().enumerate() {
                kokoro_decoder::design_lowpass(
                    &mut taps[MAX_WING + 2..MAX_WING + 2 + balanced_wing(i)],
                    0.9 / (1. + i as f64 / STEPS as f64),
                );
                for j in 0..MAX_WING {
                    taps[MAX_WING - j] = taps[MAX_WING + 2 + j];
                }
                taps[MAX_WING + 1] = 1. - 2. * taps[MAX_WING + 2..].iter().sum::<f32>();
            }
            v
        });
        Self {
            balanced: table,
            quality: PreparedQuality::default(),
            cached_rate: 0.,
            previous_rate: 0.,
            rows: vec![0.; 2 * HISTORY * ((PHASES >> 3) + 1)].into_boxed_slice(),
        }
    }

    #[inline]
    fn wing(&self, rate: f64, fraction: f32) -> usize {
        let end = ((rate - 1.) * STEPS as f64).ceil() as usize;
        match self.quality.mode {
            ResamplingQuality::High if rate > 1. || fraction != 0. => high_wing(end),
            ResamplingQuality::Balanced if rate > 1. => balanced_wing(end),
            _ => 0,
        }
    }

    #[inline]
    fn prepare_planar(&mut self, rate: f64, wing: usize) -> bool {
        if rate <= 2. {
            return false;
        }
        let band = (rate - 1.) * STEPS as f64;
        if band.fract() == 0. {
            return true;
        }
        if self.quality.mode != ResamplingQuality::High {
            return false;
        }
        // A moving Doppler/parameter ramp can change on every sample. Only
        // prepare the full phase bank after observing a repeated rate.
        if std::mem::replace(&mut self.previous_rate, rate) != rate || self.cached_rate == rate {
            return true;
        }
        let bank = self.octave(wing);
        let stride = bank.radius * 2 * (bank.phases + 1);
        let base = (band as usize - bank.first) * stride;
        let (a, b) = bank.taps[base..base + 2 * stride].split_at(stride);
        let u = band.fract() as f32;
        for ((dst, &x), &y) in self.rows[..stride].iter_mut().zip(a).zip(b) {
            *dst = x + u * (y - x);
        }
        self.cached_rate = rate;
        true
    }

    // Consecutive planar samples and coefficient rows can use independent
    // SIMD lanes. High uses four rows on changing rates and two after
    // caching. Loop seams and streams can have non-contiguous samples.
    #[inline]
    fn planar(
        &self,
        rate: f64,
        fraction: f32,
        left: &[f32],
        right: &[f32],
        center: usize,
        wing: usize,
    ) -> [f32; 2] {
        let band = (rate - 1.) * STEPS as f64;
        let node = band as usize;
        let mut next = None;
        let (a, b, t, base) = if self.quality.mode == ResamplingQuality::High {
            let bank = self.octave(wing);
            let phase = fraction * bank.phases as f32;
            let p = (phase as usize).min(bank.phases - 1);
            if rate != self.cached_rate && band.fract() != 0. {
                next = Some((
                    bank.kernel(node + 1, p, wing),
                    bank.kernel(node + 1, p + 1, wing),
                    band.fract() as f32,
                ));
            }
            let kernel = |phase| {
                if rate == self.cached_rate {
                    let start = phase * bank.radius * 2 + bank.radius - wing;
                    &self.rows[start..start + 2 * wing]
                } else {
                    bank.kernel(node, phase, wing)
                }
            };
            (
                kernel(p),
                kernel(p + 1),
                phase - p as f32,
                center + 1 - wing,
            )
        } else {
            let w = &self.balanced[node];
            let start = MAX_WING - wing;
            let end = MAX_WING + wing + 2;
            (&w[start + 1..=end], &w[start..end], fraction, center - wing)
        };
        let x = &left[base..base + a.len()];
        let y = &right[base..base + a.len()];
        const LANES: usize = 8;
        let mut l = [0.; LANES];
        let mut r = [0.; LANES];
        let lc = left[center];
        let rc = right[center];
        let (xs, ys) = (x.as_chunks::<LANES>().0, y.as_chunks::<LANES>().0);
        let (lo, hi) = (a.as_chunks::<LANES>().0, b.as_chunks::<LANES>().0);
        if let Some((c, d, blend)) = next {
            let (next_lo, next_hi) = (c.as_chunks::<LANES>().0, d.as_chunks::<LANES>().0);
            let (aa, bb, cc, dd) = (
                (1. - t) * (1. - blend),
                t * (1. - blend),
                (1. - t) * blend,
                t * blend,
            );
            for (((((u, v), a), b), c), d) in
                xs.iter().zip(ys).zip(lo).zip(hi).zip(next_lo).zip(next_hi)
            {
                for i in 0..LANES {
                    let w = madd(dd, d[i], madd(cc, c[i], madd(bb, b[i], aa * a[i])));
                    l[i] = madd(w, u[i] - lc, l[i]);
                    r[i] = madd(w, v[i] - rc, r[i]);
                }
            }
        } else if t == 0. {
            for ((u, v), w) in xs.iter().zip(ys).zip(lo) {
                for i in 0..LANES {
                    l[i] = madd(w[i], u[i] - lc, l[i]);
                    r[i] = madd(w[i], v[i] - rc, r[i]);
                }
            }
        } else {
            for (((u, v), a), b) in xs.iter().zip(ys).zip(lo).zip(hi) {
                for i in 0..LANES {
                    let w = madd(t, b[i] - a[i], a[i]);
                    l[i] = madd(w, u[i] - lc, l[i]);
                    r[i] = madd(w, v[i] - rc, r[i]);
                }
            }
        }
        let mut l = lc + l.iter().sum::<f32>();
        let mut r = rc + r.iter().sum::<f32>();
        for i in xs.len() * LANES..a.len() {
            let mut w = madd(t, b[i] - a[i], a[i]);
            if let Some((c, d, blend)) = next {
                let high = madd(t, d[i] - c[i], c[i]);
                w = madd(blend, high - w, w);
            }
            l += w * (x[i] - lc);
            r += w * (y[i] - rc);
        }
        [l, r]
    }
    #[inline]
    fn octave(&self, wing: usize) -> &'static Octave {
        &self.quality.high[match wing {
            0..=32 => 0,
            33..=64 => 1,
            65..=128 => 2,
            _ => 3,
        }]
    }

    #[inline]
    fn high_sample(&self, band: f64, fraction: f32, at: impl Fn(isize) -> [f32; 2]) -> [f32; 2] {
        let (node, end, u) = high_nodes(band);
        let wing = high_wing(band.ceil() as usize);
        let bank = self.octave(wing);
        let phase = fraction * bank.phases as f32;
        let p = (phase as usize).min(bank.phases - 1);
        let t = phase - p as f32;
        let a0 = bank.kernel(node, p, wing);
        let center = at(0);
        let mut sum = center;
        // Static integer rates need only one side of a symmetric impulse.
        if fraction == 0. && u == 0. {
            for (i, &weight) in a0[wing..].iter().enumerate() {
                let n = i as isize + 1;
                let (l, r) = (at(-n), at(n));
                for c in 0..2 {
                    sum[c] += weight * ((l[c] - center[c]) + (r[c] - center[c]));
                }
            }
            return sum;
        }
        let a1 = bank.kernel(node, p + 1, wing);
        let b0 = bank.kernel(end, p, wing);
        let b1 = bank.kernel(end, p + 1, wing);
        for i in 0..wing * 2 {
            let x = at(i as isize + 1 - wing as isize);
            let lo = a0[i] + (a1[i] - a0[i]) * t;
            let hi = b0[i] + (b1[i] - b0[i]) * t;
            let weight = lo + (hi - lo) * u;
            for c in 0..2 {
                sum[c] += weight * (x[c] - center[c]);
            }
        }
        sum
    }
    #[inline]
    fn sample(&self, rate: f64, fraction: f32, at: impl Fn(isize) -> [f32; 2]) -> [f32; 2] {
        let band = ((rate - 1.) * STEPS as f64).clamp(0., BANDS as f64);
        if self.quality.mode == ResamplingQuality::High {
            return self.high_sample(band, fraction, at);
        }
        let wing = balanced_wing(band.ceil() as usize);
        let index = band as usize;
        let lo = &self.balanced[index][MAX_WING + 2..];
        let hi = &self.balanced[(index + 1).min(self.balanced.len() - 1)][MAX_WING + 2..];
        let blend = band.fract() as f32;
        // The shorter Balanced FIR needs a gentler fade on the first
        // quarter of the interval, ending at 1 + 1/64.
        let fade = if index == 0 { smooth(band * 4.) } else { 1. };
        if fraction == 0. {
            let center = at(0);
            let mut sum = center;
            for i in 0..wing {
                let n = i as isize + 1;
                let (l, r) = (at(-n), at(n));
                let weight = (lo[i] + (hi[i] - lo[i]) * blend) * fade;
                for ch in 0..2 {
                    sum[ch] += weight * ((l[ch] - center[ch]) + (r[ch] - center[ch]));
                }
            }
            return sum;
        }
        // Convolve both adjacent centres in the same walk. Their inner
        // samples are the previous pair, and their weights are identical.
        let c = at(0);
        let d = at(1);
        let (mut a, mut b) = (c, d);
        let (mut inner_l, mut inner_r) = (c, d);
        for i in 0..wing {
            let n = i as isize + 1;
            let l = at(-n);
            let r = at(1 + n);
            let w = (lo[i] + (hi[i] - lo[i]) * blend) * fade;
            for ch in 0..2 {
                a[ch] += w * ((l[ch] - c[ch]) + (inner_r[ch] - c[ch]));
                b[ch] += w * ((inner_l[ch] - d[ch]) + (r[ch] - d[ch]));
            }
            (inner_l, inner_r) = (l, r);
        }
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * fraction)
    }
}

pub(crate) enum ReadResult {
    Sample { stereo: [f32; 2], ended: bool },
    Underrun,
    End,
}

#[derive(Default)]
pub(crate) struct SourceReader {
    cursor: f64,
    current: Option<StreamFrame>,
    next: Option<StreamFrame>,
    fraction: f64,
    last: bool,
    history_pos: usize,
    wrapped: bool,
}

impl SourceReader {
    pub(crate) fn cursor(&self) -> f64 {
        self.cursor
    }
    pub(crate) fn decoded_span(&self, end: f64, rate: f64) -> usize {
        // Leave the last fractional step to the reader's exact EOF check.
        (((end - self.cursor) / rate) as usize).max(1)
    }

    /// Lower bound on distance to EOF using only frames already published.
    /// Include the interpolation pair and account for pending pitch skips.
    pub(crate) fn stream_span<const OFFLINE: bool>(
        &self,
        stream: &StreamHandle,
        rate: f64,
        frames: usize,
    ) -> usize {
        let ready = stream.consumer.slots()
            + usize::from(self.current.is_some())
            + usize::from(self.next.is_some());
        // A live decoder without an interpolation pair stalls the source clock.
        // Let read_stream retry at this segment's start, then mix silence until
        // the next boundary instead of splitting the entire graph every frame.
        // Offline rendering can wait for more input, so keep its EOF bound.
        if !OFFLINE
            && ready < self.fraction as usize + 2
            && !stream.finished.load(Ordering::Acquire)
        {
            return frames;
        }
        frames.min((((ready as f64 - self.fraction) / rate) as usize).max(1))
    }

    /// Keep lookahead through the next source position, so even a fast pitch
    /// that skips the last frame sees EOF before this output sample completes.
    pub(crate) fn wait_for_stream_input(&self, stream: &StreamHandle, rate: f64) {
        let needed = (self.fraction + rate).ceil() as usize + 2 + HISTORY;
        if stream.consumer.slots() < needed {
            stream.wait_for_prefill();
        }
    }

    pub(crate) fn set_decoded_cursor(&mut self, cursor: f64) {
        self.cursor = cursor;
    }
    pub(crate) fn wrap(&mut self, cursor: f64, start: u64, end: u64) -> f64 {
        self.wrapped = true;
        start as f64 + (cursor - start as f64).rem_euclid((end - start) as f64)
    }
    pub(crate) fn set_stream_cursor(&mut self, cursor: f64) {
        self.cursor = cursor;
        self.fraction = cursor.fract();
        self.current = None;
        self.next = None;
        self.last = false;
        self.history_pos = 0;
        self.wrapped = false;
    }
    /// Copy a contiguous, unit-rate span without per-sample interpolation.
    /// The scalar reader handles wraps, fractional positions and the final block.
    pub(crate) fn copy_contiguous(
        &mut self,
        source: &AssetSource,
        output: &mut kokoro_types::AudioBuffer,
        start: usize,
        frames: usize,
        loop_end: u64,
        gain: f32,
    ) -> bool {
        let AssetSource::Decoded(buffer) = source else {
            return false;
        };
        if buffer.channels() != output.channels() || self.cursor.fract() != 0.0 {
            return false;
        }
        let offset = self.cursor as usize;
        let end = if loop_end == 0 {
            buffer.frames()
        } else {
            loop_end as usize
        };
        if offset.saturating_add(frames) >= end {
            return false;
        }
        for channel in 0..buffer.channels() as usize {
            let src = &buffer.channel(channel)[offset..offset + frames];
            let dst = &mut output.channel_mut(channel)[start..start + frames];
            if gain == 1.0 {
                dst.copy_from_slice(src);
            } else {
                for (dst, sample) in dst.iter_mut().zip(src) {
                    *dst = sample * gain;
                }
            }
        }
        self.cursor += frames as f64;
        true
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn read(
        &mut self,
        source: &AssetSource,
        stream: Option<&mut StreamHandle>,
        rate: f64,
        region: Option<(u64, u64)>,
        filters: &mut PitchFilters,
    ) -> ReadResult {
        match source {
            AssetSource::Decoded(buffer) => {
                let total = buffer.frames();
                if total == 0 {
                    return ReadResult::End;
                }
                let looping = region.is_some();
                let (start, end) = region
                    .map(|(start, end)| (start as usize, end as usize))
                    .unwrap_or((0, total));
                let end = end.min(total).max(1);
                let start = start.min(end - 1);
                if self.cursor >= end as f64 {
                    if !looping {
                        return ReadResult::End;
                    }
                    self.cursor = self.wrap(self.cursor, start as u64, end as u64);
                }
                let i0 = self.cursor.floor() as usize;
                let i1 = if i0 + 1 >= end {
                    if looping { start } else { end - 1 }
                } else {
                    i0 + 1
                };
                let fraction = (self.cursor - i0 as f64) as f32;
                let sample = |channel: usize| {
                    let plane = buffer.channel(channel.min(buffer.channels() as usize - 1));
                    plane[i0] + (plane[i1] - plane[i0]) * fraction
                };
                // After a wrap, taps to the left of the loop belong to the
                // previous iteration. The intro is only part of the first pass.
                let wing = filters.wing(rate, fraction);
                let stereo = if wing > 0
                    && (i0 >= wing || self.wrapped)
                    && (looping || end - i0 > wing + 1)
                {
                    let left = buffer.channel(0);
                    let right = buffer.channel(usize::from(buffer.channels() > 1));
                    if i0 >= wing && (!self.wrapped || i0 - wing >= start) && end - i0 > wing + 1 {
                        // No modular arithmetic or per-tap loop boundary tests.
                        if filters.prepare_planar(rate, wing) {
                            filters.planar(rate, fraction, left, right, i0, wing)
                        } else {
                            filters.sample(rate, fraction, |offset| {
                                let i = i0.wrapping_add_signed(offset);
                                [left[i], right[i]]
                            })
                        }
                    } else {
                        filters.sample(rate, fraction, |offset| {
                            let mut i = i0 as isize + offset;
                            if i >= end as isize || (self.wrapped && i < start as isize) {
                                i = start as isize
                                    + (i - start as isize).rem_euclid((end - start) as isize);
                            }
                            [left[i as usize], right[i as usize]]
                        })
                    }
                } else {
                    [sample(0), sample(1)]
                };
                self.cursor += rate;
                ReadResult::Sample {
                    stereo,
                    ended: !looping && self.cursor >= total as f64,
                }
            }
            AssetSource::Streaming(_) => match stream {
                Some(stream) => {
                    let period = region
                        .and_then(|(start, end)| end.checked_sub(start))
                        .filter(|&n| self.wrapped && n > 0 && n < HISTORY as u64)
                        .map(|n| n as usize);
                    let result = self.read_stream(stream, rate, filters, period);
                    if let Some((start, end)) = region
                        && end > start
                        && self.cursor >= end as f64
                    {
                        self.cursor = self.wrap(self.cursor, start, end);
                    }
                    result
                }
                None => ReadResult::End,
            },
        }
    }

    fn read_stream(
        &mut self,
        stream: &mut StreamHandle,
        rate: f64,
        filters: &PitchFilters,
        short_loop: Option<usize>,
    ) -> ReadResult {
        if self.current.is_none() {
            self.current = pop(stream);
            if self.current.is_none() {
                if !stream.finished.load(Ordering::Acquire) {
                    return ReadResult::Underrun;
                }
                self.current = pop(stream);
                if self.current.is_none() {
                    return ReadResult::End;
                }
            }
        }
        while self.fraction >= 1.0 {
            if self.last {
                return ReadResult::End;
            }
            if !self.fill_next(stream) {
                return ReadResult::Underrun;
            }
            if self.last {
                return ReadResult::End;
            }
            let prev = self.current.unwrap();
            stream.history[self.history_pos % HISTORY] = [prev.left, prev.right];
            self.history_pos = self.history_pos.wrapping_add(1);
            self.current = self.next.take();
            self.fraction -= 1.0;
        }
        if !self.fill_next(stream) {
            return ReadResult::Underrun;
        }
        let current = self.current.expect("current sample initialized");
        let next = self.next.unwrap_or(current);
        let fraction = self.fraction as f32;
        let mut stereo = [
            current.left + (next.left - current.left) * fraction,
            current.right + (next.right - current.right) * fraction,
        ];
        let wing = filters.wing(rate, fraction);
        if wing > 0
            && self.history_pos >= short_loop.unwrap_or(wing).min(wing)
            && let Ok(peek) = stream.consumer.read_chunk(wing)
        {
            // No commit: lookahead belongs to subsequent source reads.
            let (first, second) = peek.as_slices();
            stereo = filters.sample(rate, fraction, |offset| {
                if offset < 0 {
                    // Match the PCM loop window: once wrapped, a filter longer
                    // than the loop must repeat the loop instead of the intro.
                    let back = offset.unsigned_abs();
                    let back = short_loop.map_or(back, |period| (back - 1) % period + 1);
                    return stream.history[self.history_pos.wrapping_sub(back) % HISTORY];
                }
                let s = match offset {
                    0 => current,
                    1 => next,
                    _ => {
                        let i = offset as usize - 2;
                        if i < first.len() {
                            first[i]
                        } else {
                            second[i - first.len()]
                        }
                    }
                };
                [s.left, s.right]
            });
        }
        self.fraction += rate;
        self.cursor += rate;
        // All frames up to EOF have been published before `finished`. Count
        // the interpolation pair as well as unread frames, so a pitch > 1
        // that skips the last sample retires the voice in this very block.
        let ended = self.fraction >= 1.0
            && stream.finished.load(Ordering::Acquire)
            && self.fraction
                >= (1 + usize::from(self.next.is_some()) + stream.consumer.slots()) as f64;
        ReadResult::Sample { stereo, ended }
    }

    fn fill_next(&mut self, stream: &mut StreamHandle) -> bool {
        if self.next.is_some() || self.last {
            return true;
        }
        self.next = pop(stream);
        if self.next.is_some() {
            return true;
        }
        if stream.finished.load(Ordering::Acquire) {
            // Recheck after acquiring EOF: the final push may have raced the first pop.
            self.next = pop(stream);
            self.last = self.next.is_none();
            true
        } else {
            false
        }
    }
}

fn pop(stream: &mut StreamHandle) -> Option<StreamFrame> {
    stream.consumer.pop().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokoro_assets::StreamingSource;
    use kokoro_decoder::StreamSource;
    use std::sync::{Arc, atomic::AtomicBool};

    fn source() -> AssetSource {
        AssetSource::Streaming(Arc::new(StreamingSource {
            source: StreamSource::Bytes {
                data: Arc::from([]),
                extension: None,
            },
            target_sample_rate: 48_000,
        }))
    }

    #[test]
    fn balanced_fused_windows_match_two_separate_convolutions_exactly() {
        let filters = PitchFilters::new();
        let at = |i: isize| [(i as f32 * 1.37).sin(), (i as f32 * 0.63).cos()];
        for rate in [1.00001, 1.25, 1.333, 2., 3.74, 15.99, 16.] {
            let band = (rate - 1.) * STEPS as f64;
            let k = band as usize;
            let lo = &filters.balanced[k][MAX_WING + 2..];
            let hi = &filters.balanced[(k + 1).min(15 * STEPS)][MAX_WING + 2..];
            let reference = |offset: isize| {
                let c = at(offset);
                let mut sum = c;
                for i in 0..balanced_wing(band.ceil() as usize) {
                    let n = i as isize + 1;
                    let (l, r) = (at(offset - n), at(offset + n));
                    let w = (lo[i] + (hi[i] - lo[i]) * band.fract() as f32)
                        * if k == 0 { smooth(band * 4.) } else { 1. };
                    for ch in 0..2 {
                        sum[ch] += w * ((l[ch] - c[ch]) + (r[ch] - c[ch]));
                    }
                }
                sum
            };
            let (a, b) = (reference(0), reference(1));
            for fraction in [0., 0.001, 0.125, 0.49, 0.75, 0.99999] {
                let expected = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * fraction);
                assert_eq!(filters.sample(rate, fraction, at), expected);
            }
        }
    }

    #[test]
    fn streamed_and_decoded_rates_match_through_eof() {
        let mut filters = PitchFilters::new();
        for rate in [0.5, 1.0, 2.0, 3.0] {
            let decoded = AssetSource::Decoded(Arc::new(kokoro_types::AudioBuffer::from_planar(
                1,
                4,
                vec![0.0, 1.0, 2.0, 3.0],
            )));
            let streamed = source();
            let (mut producer, consumer) = rtrb::RingBuffer::new(8);
            for value in [0.0, 1.0, 2.0, 3.0] {
                producer
                    .push(StreamFrame {
                        left: value,
                        right: value,
                    })
                    .unwrap();
            }
            let mut handle = StreamHandle {
                history: Box::new([[0.; 2]; HISTORY]),
                id: 1,
                consumer,
                flags: Default::default(),
                finished: Arc::new(AtomicBool::new(true)),
                failed: Arc::new(AtomicBool::new(false)),
            };
            let mut a = SourceReader::default();
            let mut b = SourceReader::default();
            for _ in 0..10 {
                match (
                    a.read(&decoded, None, rate, None, &mut filters),
                    b.read(&streamed, Some(&mut handle), rate, None, &mut filters),
                ) {
                    (
                        ReadResult::Sample {
                            stereo: a,
                            ended: a_end,
                        },
                        ReadResult::Sample {
                            stereo: b,
                            ended: b_end,
                        },
                    ) => assert_eq!((a, a_end), (b, b_end)),
                    (ReadResult::End, ReadResult::End) => break,
                    _ => panic!("source duration mismatch at rate {rate}"),
                }
            }
        }
    }

    #[test]
    fn high_unity_crossings_preserve_treble_for_tiny_pitch_changes() {
        let mut filters = PitchFilters::new();
        filters.quality = ResamplingQuality::High.prepare();
        for hz in [18000., 20000., 22000.] {
            let at = |n: isize| {
                let phase = n as f64 * std::f64::consts::TAU * hz / 48000.;
                [phase.sin() as f32, phase.cos() as f32]
            };
            for phase in [0., 0.03, 0.45, 0.999] {
                let below = filters.sample(1. - 1. / 8192., phase, at);
                let above = filters.sample(1. + 1. / 8192., phase, at);
                for ch in 0..2 {
                    assert!(
                        (below[ch] - above[ch]).abs() < 0.002,
                        "{hz} Hz phase={phase}"
                    );
                }
            }
        }
    }

    #[test]
    fn high_cached_and_per_sample_glides_follow_the_scalar_kernel() {
        let mut filters = PitchFilters::new();
        filters.quality = ResamplingQuality::High.prepare();
        let left: Vec<_> = (0..1024).map(|i| (i as f32 * 0.113).sin() * 0.3).collect();
        let right: Vec<_> = (0..1024).map(|i| (i as f32 * 0.611).cos() * 0.3).collect();
        let at = |n: isize| {
            let i = 512usize.wrapping_add_signed(n);
            [left[i], right[i]]
        };
        for i in 1..=512 {
            let rate = 2. + 14. * i as f64 / 512.;
            let phase = ((i * 23) % 127) as f32 / 127.;
            let wing = filters.wing(rate, phase);
            let expected = filters.sample(rate, phase, at);
            for _ in 0..3 {
                assert!(filters.prepare_planar(rate, wing));
                let out = filters.planar(rate, phase, &left, &right, 512, wing);
                for ch in 0..2 {
                    assert!(
                        (expected[ch] - out[ch]).abs() < 1e-6,
                        "rate={rate} phase={phase}"
                    );
                }
            }
        }
    }

    #[test]
    fn rate_and_quality_switches_preserve_exact_stream_and_pcm_cursors() {
        const N: usize = 49152;
        let (mut producer, consumer) = rtrb::RingBuffer::new(N);
        let mut samples = kokoro_types::AudioBuffer::new(2, N);
        for i in 0..N {
            let left = (i as f32 * 0.099).sin() * 0.5;
            let right = (i as f32 * 0.409).cos() * 0.5;
            *samples.sample_mut(0, i) = left;
            *samples.sample_mut(1, i) = right;
            producer.push(StreamFrame { left, right }).unwrap();
        }
        let mut stream = StreamHandle {
            history: Box::new([[0.; 2]; HISTORY]),
            id: 1,
            consumer,
            flags: Default::default(),
            finished: Arc::new(AtomicBool::new(true)),
            failed: Arc::new(AtomicBool::new(false)),
        };
        let streamed = source();
        let decoded = AssetSource::Decoded(Arc::new(samples));
        let (mut pcm, mut reader) = (SourceReader::default(), SourceReader::default());
        let mut filters = PitchFilters::new();
        let mut expected = 0.;
        let rates = [
            0.25, 1.0625, 2., 2.03125, 2.375, 4., 4.03125, 8., 8.03125, 12.125, 15.96875, 16., 1.,
            0.75,
        ];
        let mut i = 0;
        while expected < N as f64 {
            let rate = rates[(i / 67) % rates.len()];
            let q = [
                ResamplingQuality::High,
                ResamplingQuality::Linear,
                ResamplingQuality::Balanced,
            ][(i / 67) % 3];
            if i % 67 == 0 {
                filters.quality = q.prepare();
            }
            let ReadResult::Sample {
                stereo: a,
                ended: a_end,
            } = pcm.read(&decoded, None, rate, None, &mut filters)
            else {
                panic!("PCM ended early")
            };
            let ReadResult::Sample {
                stereo: b,
                ended: b_end,
            } = reader.read(&streamed, Some(&mut stream), rate, None, &mut filters)
            else {
                panic!("stream ended early")
            };
            expected += rate;
            assert_eq!(pcm.cursor(), expected);
            assert_eq!(reader.cursor(), expected);
            assert_eq!((a_end, b_end), (expected >= N as f64, expected >= N as f64));
            for ch in 0..2 {
                assert!(
                    (a[ch] - b[ch]).abs() < 1e-6,
                    "{q:?} rate={rate} frame={i}, {a:?} {b:?}"
                );
            }
            i += 1;
        }
    }

    #[test]
    fn underrun_preserves_pending_source_advance() {
        let mut filters = PitchFilters::new();
        let (mut producer, consumer) = rtrb::RingBuffer::new(16);
        let mut handle = StreamHandle {
            history: Box::new([[0.; 2]; HISTORY]),
            id: 1,
            consumer,
            flags: Default::default(),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
        };
        let mut reader = SourceReader::default();
        let source = source();
        for value in [0.0, 1.0] {
            producer
                .push(StreamFrame {
                    left: value,
                    right: value,
                })
                .unwrap();
        }
        assert!(matches!(
            reader.read(&source, Some(&mut handle), 3.0, None, &mut filters),
            ReadResult::Sample {
                stereo: [0.0, 0.0],
                ..
            }
        ));
        assert!(matches!(
            reader.read(&source, Some(&mut handle), 3.0, None, &mut filters),
            ReadResult::Underrun
        ));
        for value in [2.0, 3.0, 4.0, 5.0] {
            producer
                .push(StreamFrame {
                    left: value,
                    right: value,
                })
                .unwrap();
        }
        assert!(matches!(
            reader.read(&source, Some(&mut handle), 3.0, None, &mut filters),
            ReadResult::Sample {
                stereo: [3.0, 3.0],
                ..
            }
        ));
    }
}
