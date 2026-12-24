use kokoro_types::VoiceHandle;
use rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// An audio-thread execution result. Queue acceptance alone does not imply playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceEvent {
    pub handle: VoiceHandle,
    pub kind: VoiceEventKind,
    pub reason: Option<VoiceRejectReason>,
}

/// Reason why a submitted voice operation could not be applied.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceRejectReason {
    Conditions = 1,
    Cooldown = 2,
    Concurrency = 3,
    Priority = 4,
    SourceUnavailable = 5,
    UnknownVoice = 6,
    EffectCapacity = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceEventKind {
    Started,
    Rejected,
    Finished,
    Stolen,
    EffectAdded,
    EffectRejected,
    StreamFailed,
}

/// Shared statistics and clock between control thread and audio thread.
///
/// Only atomics live here. No locks, no heap allocations on the audio thread.
#[derive(Debug)]
pub(crate) struct EngineShared {
    pub(crate) renderer_alive: AtomicBool,
    pub(crate) dropped_notifications: AtomicU64,
    pub(crate) stream_underruns: AtomicU64,
    pub(crate) active_voices: AtomicU32,
    pub(crate) peak_voices: AtomicU32,
    pub(crate) total_plays: AtomicU64,
    pub(crate) completed_voices: AtomicU64,
    pub(crate) stolen_voices: AtomicU64,
    pub(crate) rejected_plays: AtomicU64,
    pub(crate) dropped_commands: AtomicU64,
    pub(crate) commands_processed: AtomicU64,
    pub(crate) sample_position: AtomicU64,
    pub(crate) last_block_frames: AtomicU32,
    pub(crate) master_peak_bits: AtomicU32,
}

/// Snapshot of engine statistics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineStats {
    /// Execution notifications lost because the host did not poll them.
    pub dropped_notifications: u64,
    /// Blocks in which a streaming voice had no decoded input ready.
    pub stream_underruns: u64,
    /// Voices currently active.
    pub active_voices: u32,
    /// Highest number of simultaneously active voices observed.
    pub peak_voices: u32,
    /// Total voices started (including ones later stolen).
    pub total_plays: u64,
    /// Voices that finished, were faded out or stopped.
    pub completed_voices: u64,
    /// Voices stopped or rejected by voice stealing.
    pub stolen_voices: u64,
    /// Play requests rejected by concurrency or priority rules.
    pub rejected_plays: u64,
    /// Commands rejected because the queue was full.
    pub dropped_commands: u64,
    /// Commands processed by the audio thread.
    pub commands_processed: u64,
    /// Total frames rendered since engine start.
    pub sample_position: u64,
    /// Current audio clock in seconds.
    pub audio_time_seconds: f64,
    /// Peak absolute master output level observed since engine start.
    pub master_peak: f32,
    /// Number of frames in the last rendered block.
    pub last_block_frames: u32,
}

impl EngineShared {
    pub(crate) fn new() -> Self {
        Self {
            renderer_alive: AtomicBool::new(true),
            dropped_notifications: AtomicU64::new(0),
            stream_underruns: AtomicU64::new(0),
            active_voices: AtomicU32::new(0),
            peak_voices: AtomicU32::new(0),
            total_plays: AtomicU64::new(0),
            completed_voices: AtomicU64::new(0),
            stolen_voices: AtomicU64::new(0),
            rejected_plays: AtomicU64::new(0),
            dropped_commands: AtomicU64::new(0),
            commands_processed: AtomicU64::new(0),
            sample_position: AtomicU64::new(0),
            last_block_frames: AtomicU32::new(0),
            master_peak_bits: AtomicU32::new(0),
        }
    }
}

pub(crate) struct Notifications {
    pub(crate) notifications: Producer<VoiceEvent>,
    pub(crate) shared: Arc<EngineShared>,
}

impl Notifications {
    pub(crate) fn notify(&mut self, handle: VoiceHandle, kind: VoiceEventKind) {
        self.notify_reason(handle, kind, None);
    }

    pub(crate) fn notify_reason(
        &mut self,
        handle: VoiceHandle,
        kind: VoiceEventKind,
        reason: Option<VoiceRejectReason>,
    ) {
        if self
            .notifications
            .push(VoiceEvent {
                handle,
                kind,
                reason,
            })
            .is_err()
        {
            self.shared
                .dropped_notifications
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl EngineShared {
    pub(crate) fn snapshot(&self, sample_rate: u32) -> EngineStats {
        let sample_position = self.sample_position.load(Ordering::Relaxed);
        let master_peak = f32::from_bits(self.master_peak_bits.load(Ordering::Relaxed));
        EngineStats {
            dropped_notifications: self.dropped_notifications.load(Ordering::Relaxed),
            stream_underruns: self.stream_underruns.load(Ordering::Relaxed),
            active_voices: self.active_voices.load(Ordering::Relaxed),
            peak_voices: self.peak_voices.load(Ordering::Relaxed),
            total_plays: self.total_plays.load(Ordering::Relaxed),
            completed_voices: self.completed_voices.load(Ordering::Relaxed),
            stolen_voices: self.stolen_voices.load(Ordering::Relaxed),
            rejected_plays: self.rejected_plays.load(Ordering::Relaxed),
            dropped_commands: self.dropped_commands.load(Ordering::Relaxed),
            commands_processed: self.commands_processed.load(Ordering::Relaxed),
            sample_position,
            audio_time_seconds: if sample_rate == 0 {
                0.0
            } else {
                sample_position as f64 / sample_rate as f64
            },
            master_peak,
            last_block_frames: self.last_block_frames.load(Ordering::Relaxed),
        }
    }
}
