//! Control-side musical clock and synchronized event containers.
use crate::{
    EngineError, EventInstance, EventInstanceId, error::EngineResult, parameters::ShortName,
};
use std::sync::Arc;

/// Beat numbers are zero-based. A meter change begins a bar. A tempo-only
/// change preserves the current bar even if it falls in the middle of it.
#[derive(Clone, Copy, Debug)]
pub struct TempoPoint {
    pub beat: u64,
    pub bpm: f64,
    pub beats_per_bar: u32,
}

#[derive(Debug)]
struct Span {
    beat: u64,
    offset: f64,
    period: f64,
    bar_origin: u64,
    meter: u64,
}

/// Immutable tempo map. Offsets stay fractional until the final sample lookup.
/// Integer origins are added afterwards, preserving even very large host clocks.
#[derive(Clone, Debug)]
pub struct TempoMap {
    rate: u32,
    origin: u64,
    spans: Arc<[Span]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantization {
    Exact,
    Beat,
    Bar,
}

impl TempoMap {
    pub fn new(rate: u32, origin: u64, points: &[TempoPoint]) -> EngineResult<Self> {
        let invalid = EngineError::InvalidValue("invalid tempo map");
        if rate == 0 || points.first().is_none_or(|p| p.beat != 0) {
            return Err(invalid);
        }
        let mut spans = Vec::<Span>::with_capacity(points.len());
        let mut offset = 0.;
        let mut compensation = 0.;
        let mut bar_origin = 0;
        for point in points {
            let period = f64::from(rate) * 60. / point.bpm;
            let meter = u64::from(point.beats_per_bar);
            if !period.is_finite() || period < 1. || meter == 0 {
                return Err(invalid);
            }
            if let Some(last) = spans.last() {
                if point.beat <= last.beat {
                    return Err(invalid);
                }
                let delta = (point.beat - last.beat) as f64 * last.period - compensation;
                let next = offset + delta;
                compensation = (next - offset) - delta;
                offset = next;
                if meter != last.meter {
                    bar_origin = point.beat;
                }
            }
            spans.push(Span {
                beat: point.beat,
                offset,
                period,
                bar_origin,
                meter,
            });
        }
        let map = Self {
            rate,
            origin,
            spans: spans.into(),
        };
        map.sample_at_beat(points.last().unwrap().beat)?;
        Ok(map)
    }

    fn span(&self, beat: u64) -> usize {
        self.spans.partition_point(|s| s.beat <= beat) - 1
    }

    pub fn sample_at_beat(&self, beat: u64) -> EngineResult<u64> {
        let span = &self.spans[self.span(beat)];
        let offset = ((beat - span.beat) as f64)
            .mul_add(span.period, span.offset)
            .round();
        // Require unit sample precision throughout the supported timeline.
        if offset >= (1u64 << 53) as f64 {
            return Err(EngineError::InvalidValue("tempo map precision exceeded"));
        }
        self.origin
            .checked_add(offset as u64)
            .ok_or(EngineError::InvalidValue("music clock overflow"))
    }

    /// First grid point at or after the supplied engine sample, inclusive.
    pub fn quantize(&self, sample: u64, grid: Quantization) -> EngineResult<u64> {
        if grid == Quantization::Exact {
            return Ok(sample);
        }
        // Search rounded absolute targets. No inverse floating point rounding
        // at boundaries, no iteration over intervening beats.
        let (mut lo, mut hi) = (0, sample.saturating_sub(self.origin));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.sample_at_beat(mid).is_ok_and(|s| s < sample) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if grid == Quantization::Bar {
            let index = self.span(lo);
            let span = &self.spans[index];
            let phase = (lo - span.bar_origin) % span.meter;
            if phase != 0 {
                let bar = lo.saturating_add(span.meter - phase);
                lo = self.spans[index + 1..]
                    .iter()
                    .take_while(|s| s.beat < bar)
                    .find(|s| s.bar_origin == s.beat)
                    .map_or(bar, |s| s.beat);
            }
        }
        self.sample_at_beat(lo)
    }

    pub(crate) fn targets(&self, rate: u32, cue: &MusicCue) -> EngineResult<Arc<[u64]>> {
        if self.rate != rate
            || cue.retries > 16
            || (cue.grid == Quantization::Exact && cue.retries != 0)
        {
            return Err(EngineError::InvalidValue(
                "invalid music rate or retry policy",
            ));
        }
        let mut targets = vec![self.quantize(cue.at, cue.grid)?];
        for _ in 0..cue.retries {
            let next = targets
                .last()
                .unwrap()
                .checked_add(1)
                .ok_or(EngineError::InvalidValue("music clock overflow"))?;
            targets.push(self.quantize(next, cue.grid)?);
        }
        Ok(targets.into())
    }
}

/// A clamped, linear gain ramp. Swap the endpoints for a falling ramp.
/// Two opposing ramps give a complementary crossfade.
#[derive(Clone, Debug)]
pub struct Blend {
    pub parameter: String,
    pub silent_at: f32,
    pub full_at: f32,
}

#[derive(Clone, Debug)]
pub struct MusicTrack {
    pub event: String,
    pub gain: f32,
    pub blend: Option<Blend>,
}

impl MusicTrack {
    pub fn new(event: impl Into<String>) -> Self {
        Self {
            event: event.into(),
            gain: 1.,
            blend: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicRole {
    /// Add concurrent content without replacing another group.
    Layer,
    /// Replace the parent's current segment only upon successful admission.
    Segment { crossfade_frames: u32 },
    /// Overlay finite events, independent of segment changes.
    Stinger,
}

#[derive(Clone, Debug)]
pub struct MusicCue {
    pub tracks: Vec<MusicTrack>,
    pub role: MusicRole,
    pub at: u64,
    pub grid: Quantization,
    /// Additional grid boundaries to try after a missed deadline or late prefill.
    pub retries: u8,
}

impl MusicCue {
    pub fn layer(at: u64, tracks: Vec<MusicTrack>) -> Self {
        Self {
            tracks,
            role: MusicRole::Layer,
            at,
            grid: Quantization::Exact,
            retries: 0,
        }
    }
}

#[derive(Debug)]
pub struct MusicGroup {
    pub parent: EventInstanceId,
    pub sync_group: u64,
    pub target_sample: u64,
    pub children: Vec<EventInstance>,
}

pub(crate) struct MusicPart {
    pub parent: EventInstanceId,
    pub group: u64,
    pub role: MusicRole,
    pub targets: Arc<[u64]>,
    pub attempt: usize,
    pub blend: Option<(ShortName, f32, f32)>,
}

impl MusicPart {
    pub fn target(&self) -> u64 {
        self.targets[self.attempt]
    }
}

pub(crate) struct PreparedTrack {
    pub event: Arc<crate::event::RegisteredEvent>,
    pub clip: Option<usize>,
    pub gain: f32,
    pub stream: Option<crate::stream::StreamHandle>,
    pub instance: Box<crate::instance::InstanceData>,
}
