//! Allocation-free source sampling shared by all voice playback modes.
use crate::stream::{StreamFrame, StreamHandle};
use kokoro_assets::AssetSource;
use std::sync::atomic::Ordering;

const WING: usize = 16;
const STEPS: usize = 16;

/// Rate-indexed FIRs shared by all voices. The unpitched path remains a copy
/// or a linear interpolation; faster readers interpolate adjacent kernels.
pub(crate) struct PitchFilters(Vec<[f32; WING]>);

impl PitchFilters {
    pub(crate) fn new() -> Self {
        let mut table = vec![[0.; WING]; 15 * STEPS + 1];
        for (i, taps) in table.iter_mut().enumerate().skip(1) {
            kokoro_decoder::design_lowpass(taps, 0.9 / (1. + i as f64 / STEPS as f64));
        }
        Self(table)
    }

    #[inline]
    fn sample(&self, rate: f64, fraction: f32, at: impl Fn(isize) -> [f32; 2]) -> [f32; 2] {
        let band = ((rate - 1.) * STEPS as f64).clamp(0., (self.0.len() - 1) as f64);
        let index = band as usize;
        let lo = &self.0[index];
        let hi = &self.0[(index + 1).min(self.0.len() - 1)];
        let blend = band.fract() as f32;
        let filtered = |offset| {
            let c = at(offset);
            let mut sum = c;
            for i in 0..WING {
                let n = i as isize + 1;
                let l = at(offset - n);
                let r = at(offset + n);
                let w = lo[i] + (hi[i] - lo[i]) * blend;
                for ch in 0..2 {
                    sum[ch] += w * ((l[ch] - c[ch]) + (r[ch] - c[ch]));
                }
            }
            sum
        };
        let a = filtered(0);
        if fraction == 0. {
            return a;
        }
        let b = filtered(1);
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
    history: [[f32; 2]; WING],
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
        let needed = (self.fraction + rate).ceil() as usize + 2 + if rate > 1. { WING } else { 0 };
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
                let stereo = if rate > 1.
                    && (i0 >= WING || self.wrapped)
                    && (looping || end - i0 > WING + 1)
                {
                    let left = buffer.channel(0);
                    let right = buffer.channel(usize::from(buffer.channels() > 1));
                    filters.sample(rate, fraction, |offset| {
                        let mut i = i0 as isize + offset;
                        if i >= end as isize || (self.wrapped && i < start as isize) {
                            i = start as isize
                                + (i - start as isize).rem_euclid((end - start) as isize);
                        }
                        [left[i as usize], right[i as usize]]
                    })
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
                    let result = self.read_stream(stream, rate, filters);
                    if let Some((start, end)) = region
                        && end > start
                        && self.cursor >= end as f64
                    {
                        self.cursor = start as f64
                            + (self.cursor - start as f64).rem_euclid((end - start) as f64);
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
            self.history[self.history_pos % WING] = [prev.left, prev.right];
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
        if rate > 1.
            && self.history_pos >= WING
            && let Ok(peek) = stream.consumer.read_chunk(WING)
        {
            // No commit: lookahead belongs to subsequent source reads.
            let (first, second) = peek.as_slices();
            stereo = filters.sample(rate, fraction, |offset| {
                if offset < 0 {
                    return self.history[self.history_pos.wrapping_add_signed(offset) % WING];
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
