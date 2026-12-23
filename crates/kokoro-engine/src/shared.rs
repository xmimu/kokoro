use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Shared statistics and clock between control thread and audio thread.
///
/// Only atomics live here. No locks, no heap allocations on the audio thread.
#[derive(Debug, Default)]
pub(crate) struct EngineShared {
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
    pub(crate) fn snapshot(&self, sample_rate: u32) -> EngineStats {
        let sample_position = self.sample_position.load(Ordering::Relaxed);
        let master_peak = f32::from_bits(self.master_peak_bits.load(Ordering::Relaxed));
        EngineStats {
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
