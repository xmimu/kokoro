//! Allocation-free source sampling shared by all voice playback modes.
use crate::stream::{StreamFrame, StreamHandle};
use kokoro_assets::AssetSource;
use std::sync::atomic::Ordering;

const WING: usize = 16;
const STEPS: usize = 16;
const HIGH_WING: usize = 32;
const PHASES: usize = 32;
type Kernel = [f32; HIGH_WING * 2];

/// Runtime pitch conversion for both decoded and streaming voices. Asset
/// import and the decoder's sample-rate conversion are independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ResamplingQuality {
    /// Two-point linear interpolation, without anti-alias filtering.
    Linear = 0,
    /// The original 33-tap anti-alias filter followed by linear interpolation.
    #[default]
    Balanced = 1,
    /// Fractional-phase, 64-tap Blackman-windowed sinc interpolation.
    High = 2,
}

// Build once, outside rendering. All engines read immutable rate/phase tables.
fn high_kernels() -> &'static [Kernel] {
    use std::f64::consts::PI;
    static TABLE: std::sync::OnceLock<Vec<Kernel>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Vec::with_capacity((15 * STEPS + 1) * (PHASES + 1));
        for band in 0..=15 * STEPS {
            let rate = 1. + band as f64 / STEPS as f64;
            let cutoff = if band == 0 { 1. } else { 0.9 / rate };
            for phase in 0..=PHASES {
                let mut taps: Kernel = std::array::from_fn(|i| {
                    let x = PI * (i as f64 + 1. - HIGH_WING as f64 - phase as f64 / PHASES as f64);
                    let angle = x / HIGH_WING as f64;
                    let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2. * angle).cos();
                    if x == 0. {
                        cutoff as f32
                    } else {
                        ((x * cutoff).sin() * window / x) as f32
                    }
                });
                let sum = taps.iter().sum::<f32>();
                for tap in &mut taps {
                    *tap /= sum;
                }
                table.push(taps);
            }
        }
        table
    })
}

/// Carry the table reference across the queue so even the first High render
/// never enters OnceLock. Engines using the default incur no table startup.
#[derive(Default)]
pub(crate) struct PreparedQuality {
    mode: ResamplingQuality,
    high: &'static [Kernel],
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
    balanced: Vec<[f32; WING]>,
    pub(crate) quality: PreparedQuality,
}

impl PitchFilters {
    pub(crate) fn new() -> Self {
        let mut table = vec![[0.; WING]; 15 * STEPS + 1];
        for (i, taps) in table.iter_mut().enumerate().skip(1) {
            kokoro_decoder::design_lowpass(taps, 0.9 / (1. + i as f64 / STEPS as f64));
        }
        Self {
            balanced: table,
            quality: PreparedQuality::default(),
        }
    }

    #[inline]
    fn wing(&self, rate: f64, fraction: f32) -> usize {
        match self.quality.mode {
            ResamplingQuality::High if rate > 1. || fraction != 0. => HIGH_WING,
            ResamplingQuality::Balanced if rate > 1. => WING,
            _ => 0,
        }
    }

    #[inline]
    fn high_sample(&self, band: f64, fraction: f32, at: impl Fn(isize) -> [f32; 2]) -> [f32; 2] {
        let phase = fraction * PHASES as f32;
        let p = (phase as usize).min(PHASES - 1);
        let t = phase - p as f32;
        let k = band as usize;
        let u = band.fract() as f32;
        let a = k * (PHASES + 1) + p;
        let b = (k + 1).min(15 * STEPS) * (PHASES + 1) + p;
        let (a0, a1, b0, b1) = (
            &self.quality.high[a],
            &self.quality.high[a + 1],
            &self.quality.high[b],
            &self.quality.high[b + 1],
        );
        let center = at(0);
        let mut sum = center;
        for i in 0..HIGH_WING * 2 {
            let x = at(i as isize + 1 - HIGH_WING as isize);
            let lo = a0[i] + (a1[i] - a0[i]) * t;
            let hi = b0[i] + (b1[i] - b0[i]) * t;
            let weight = lo + (hi - lo) * u;
            for ch in 0..2 {
                sum[ch] += weight * (x[ch] - center[ch]);
            }
        }
        sum
    }

    #[inline]
    fn sample(&self, rate: f64, fraction: f32, at: impl Fn(isize) -> [f32; 2]) -> [f32; 2] {
        let band = ((rate - 1.) * STEPS as f64).clamp(0., (self.balanced.len() - 1) as f64);
        if self.quality.mode == ResamplingQuality::High {
            return self.high_sample(band, fraction, at);
        }
        let index = band as usize;
        let lo = &self.balanced[index];
        let hi = &self.balanced[(index + 1).min(self.balanced.len() - 1)];
        let blend = band.fract() as f32;
        if fraction == 0. {
            let center = at(0);
            let mut sum = center;
            for i in 0..WING {
                let n = i as isize + 1;
                let (l, r) = (at(-n), at(n));
                let weight = lo[i] + (hi[i] - lo[i]) * blend;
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
        for i in 0..WING {
            let n = i as isize + 1;
            let l = at(-n);
            let r = at(1 + n);
            let w = lo[i] + (hi[i] - lo[i]) * blend;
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
    history: [[f32; 2]; HIGH_WING],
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
    pub(crate) fn stream_span(&self, stream: &StreamHandle, rate: f64) -> usize {
        let ready = stream.consumer.slots()
            + usize::from(self.current.is_some())
            + usize::from(self.next.is_some());
        (((ready as f64 - self.fraction) / rate) as usize).max(1)
    }

    /// Keep lookahead through the next source position, so even a fast pitch
    /// that skips the last frame sees EOF before this output sample completes.
    pub(crate) fn wait_for_stream_input(&self, stream: &StreamHandle, rate: f64) {
        let needed = (self.fraction + rate).ceil() as usize + 2 + HIGH_WING;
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
        filters: &PitchFilters,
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
                        filters.sample(rate, fraction, |offset| {
                            let i = i0.wrapping_add_signed(offset);
                            [left[i], right[i]]
                        })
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
                        .filter(|&n| self.wrapped && n > 0 && n < HIGH_WING as u64)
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
            self.history[self.history_pos % HIGH_WING] = [prev.left, prev.right];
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
                    return self.history[self.history_pos.wrapping_sub(back) % HIGH_WING];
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
    fn balanced_fused_windows_match_the_original_two_convolutions_exactly() {
        let filters = PitchFilters::new();
        let at = |i: isize| [(i as f32 * 1.37).sin(), (i as f32 * 0.63).cos()];
        for rate in [1.00001, 1.25, 1.333, 2., 3.74, 15.99, 16.] {
            let band = (rate - 1.) * STEPS as f64;
            let k = band as usize;
            let lo = &filters.balanced[k];
            let hi = &filters.balanced[(k + 1).min(15 * STEPS)];
            let reference = |offset: isize| {
                let c = at(offset);
                let mut sum = c;
                for i in 0..WING {
                    let n = i as isize + 1;
                    let (l, r) = (at(offset - n), at(offset + n));
                    let w = lo[i] + (hi[i] - lo[i]) * band.fract() as f32;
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
        let filters = PitchFilters::new();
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
                    a.read(&decoded, None, rate, None, &filters),
                    b.read(&streamed, Some(&mut handle), rate, None, &filters),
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
    fn underrun_preserves_pending_source_advance() {
        let filters = PitchFilters::new();
        let (mut producer, consumer) = rtrb::RingBuffer::new(16);
        let mut handle = StreamHandle {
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
            reader.read(&source, Some(&mut handle), 3.0, None, &filters),
            ReadResult::Sample {
                stereo: [0.0, 0.0],
                ..
            }
        ));
        assert!(matches!(
            reader.read(&source, Some(&mut handle), 3.0, None, &filters),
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
            reader.read(&source, Some(&mut handle), 3.0, None, &filters),
            ReadResult::Sample {
                stereo: [3.0, 3.0],
                ..
            }
        ));
    }
}
