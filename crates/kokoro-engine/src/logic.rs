//! Pure admission decisions. No destructive action is taken until all checks pass.
use crate::{ConcurrencyMode, VoiceRejectReason, event::RegisteredEvent, voice::Voice};
use kokoro_types::ms_to_frames;
use std::sync::atomic::Ordering;

pub(crate) fn admit(
    voices: &[Voice],
    event: &RegisteredEvent,
    priority: u8,
    at: u64,
    rate: u32,
) -> Result<usize, VoiceRejectReason> {
    let same = |v: &&Voice| v.active && v.event_id == event.id;
    let cooldown = ms_to_frames(rate, event.cooldown_ms) as u64;
    if cooldown > 0
        && (event.playback_state.as_ref().is_some_and(|s| {
            s.triggered.load(Ordering::Relaxed)
                && at
                    < s.last_trigger
                        .load(Ordering::Relaxed)
                        .saturating_add(cooldown)
        }) || voices
            .iter()
            .filter(same)
            .any(|v| !v.has_started && at.abs_diff(v.start_sample) < cooldown))
    {
        return Err(VoiceRejectReason::Cooldown);
    }
    let limit = event.concurrency.max_instances as usize;
    if limit > 0 && voices.iter().filter(same).count() >= limit {
        if event.concurrency.mode == ConcurrencyMode::Reject {
            return Err(VoiceRejectReason::Concurrency);
        }
        return voices
            .iter()
            .enumerate()
            .filter(|(_, v)| same(v))
            .min_by_key(|(_, v)| (v.start_sample, v.handle))
            .map(|(index, _)| index)
            .ok_or(VoiceRejectReason::Concurrency);
    }
    if let Some(empty) = voices.iter().position(|v| !v.active) {
        return Ok(empty);
    }
    voices
        .iter()
        .enumerate()
        .min_by_key(|(_, v)| (v.priority, v.start_sample, v.handle))
        .filter(|(_, v)| v.priority <= priority)
        .map(|(index, _)| index)
        .ok_or(VoiceRejectReason::Priority)
}

/// One readiness snapshot per block. A pending slot can appear at most once;
/// ties at the same sample follow submission order. Pop earliest from the end.
pub(crate) fn collect_starts(
    pending: &mut [Voice],
    now: u64,
    end: u64,
    starts: &mut Vec<(u64, kokoro_types::VoiceHandle, usize)>,
) -> u64 {
    debug_assert!(starts.is_empty() && starts.capacity() >= pending.len());
    let mut missed_grids = 0;
    for (i, v) in pending.iter_mut().enumerate() {
        if !v.active || v.paused || v.start_sample >= end {
            continue;
        }
        if v.stream.as_ref().is_some_and(|s| s.preparing())
            && v.late != Some(crate::LatePolicy::Skip)
        {
            continue;
        }
        if let Some(crate::LatePolicy::NextGrid(q)) = v.late
            && v.start_sample < now
        {
            v.start_sample = (now / q).saturating_add(1).saturating_mul(q);
            missed_grids += 1;
            if v.start_sample >= end {
                continue;
            }
        }
        starts.push((v.start_sample, v.handle, i));
    }
    starts.sort_unstable_by(|a, b| b.cmp(a));
    missed_grids
}
