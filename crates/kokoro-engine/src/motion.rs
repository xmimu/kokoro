//! One opt-in voice probe. Its bounded atomic snapshot never competes with
//! playback notifications or requires a retry on the audio thread.
use crate::{SpatialProfile, binaural::PreparedBinaural, spatial::SpatialScene, voice::Voice};
use kokoro_types::VoiceHandle;
use std::sync::atomic::{AtomicU64, Ordering, fence};

/// Reason for the selected spatial target, before its transition completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpatialReason {
    Requested = 0,
    Disabled = 1,
    VoiceBudget = 2,
    TapBudget = 3,
    Adaptive = 4,
    ParametricBank = 5,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionSample {
    pub voice: VoiceHandle,
    /// Start of the most recent real render span of this voice.
    pub frame: u64,
    pub frames: u32,
    /// Voice rendering only. Includes source reading, DSP and binaural processing.
    pub render_ns: u64,
    pub listener: Option<u8>,
    pub distance: f32,
    pub pitch: f32,
    pub flags: u8,
    pub requested: SpatialProfile,
    pub selected: SpatialProfile,
    pub reason: SpatialReason,
}

impl MotionSample {
    pub(crate) fn capture(
        voice: &Voice,
        scene: &SpatialScene,
        pool: Option<&PreparedBinaural>,
        index: usize,
        frame: u64,
        render_ns: u64,
    ) -> Self {
        let target = scene.target(voice);
        let requested = voice.spatial_profile;
        let (selected, reason) = if requested == SpatialProfile::Pan {
            (requested, SpatialReason::Requested)
        } else if let Some(pool) = pool {
            pool.selection(index, requested)
        } else {
            (SpatialProfile::Pan, SpatialReason::Disabled)
        };
        Self {
            voice: voice.handle,
            frame,
            frames: voice.rendered_frames,
            render_ns,
            listener: target.dominant,
            distance: target.distance,
            pitch: target.mix.pitch,
            flags: target.flags,
            requested,
            selected,
            reason,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct MotionProbe {
    revision: AtomicU64,
    handle: AtomicU64,
    frame: AtomicU64,
    render_ns: AtomicU64,
    levels: AtomicU64,
    selection: AtomicU64,
    frames: AtomicU64,
}
impl MotionProbe {
    pub fn publish(&self, data: Option<MotionSample>) {
        use Ordering::Relaxed;
        let version = self.revision.load(Relaxed);
        self.revision.store(version.wrapping_add(1), Relaxed);
        fence(Ordering::Release);
        if let Some(s) = data {
            self.handle.store(s.voice.0, Relaxed);
            self.frame.store(s.frame, Relaxed);
            self.render_ns.store(s.render_ns, Relaxed);
            self.frames.store(s.frames as u64, Relaxed);
            self.levels.store(
                (u64::from(s.pitch.to_bits()) << 32) | u64::from(s.distance.to_bits()),
                Relaxed,
            );
            self.selection.store(
                u64::from_le_bytes([
                    s.listener.unwrap_or(u8::MAX),
                    s.requested as u8,
                    s.selected as u8,
                    s.reason as u8,
                    s.flags,
                    0,
                    0,
                    0,
                ]),
                Relaxed,
            );
        } else {
            self.handle.store(0, Relaxed);
        }
        self.revision
            .store(version.wrapping_add(2), Ordering::Release);
    }
    pub fn read(&self) -> Option<MotionSample> {
        use Ordering::Relaxed;
        let version = self.revision.load(Ordering::Acquire);
        if version & 1 != 0 {
            return None;
        }
        let voice = VoiceHandle(self.handle.load(Relaxed));
        if voice.0 == 0 {
            return None;
        }
        let frame = self.frame.load(Relaxed);
        let render_ns = self.render_ns.load(Relaxed);
        let frames = self.frames.load(Relaxed) as u32;
        let levels = self.levels.load(Relaxed);
        let [listener, requested, selected, reason, flags, ..] =
            self.selection.load(Relaxed).to_le_bytes();
        fence(Ordering::Acquire);
        if self.revision.load(Relaxed) != version {
            return None;
        }
        Some(MotionSample {
            voice,
            frame,
            render_ns,
            frames,
            listener: (listener != u8::MAX).then_some(listener),
            flags,
            pitch: f32::from_bits((levels >> 32) as u32),
            distance: f32::from_bits(levels as u32),
            requested: SpatialProfile::from_u8(requested)?,
            selected: SpatialProfile::from_u8(selected)?,
            reason: match reason {
                0 => SpatialReason::Requested,
                1 => SpatialReason::Disabled,
                2 => SpatialReason::VoiceBudget,
                3 => SpatialReason::TapBudget,
                4 => SpatialReason::Adaptive,
                5 => SpatialReason::ParametricBank,
                _ => return None,
            },
        })
    }
}
