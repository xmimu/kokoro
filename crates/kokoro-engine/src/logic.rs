//! Admission decisions and pending-start observations. No destructive action
//! is taken until all checks pass.
use crate::{ConcurrencyMode, VoiceRejectReason, event::RegisteredEvent, voice::Voice};
use kokoro_types::ms_to_frames;
use std::sync::atomic::Ordering;

pub(crate) fn replacement(
    voices: &[Voice],
    event: &RegisteredEvent,
    at: u64,
    rate: u32,
) -> Result<Option<usize>, VoiceRejectReason> {
    let same = |v: &&Voice| v.active && v.event_id == event.id;
    let cooldown = ms_to_frames(rate, event.cooldown_ms) as u64;
    if cooldown > 0
        && event.playback_state.as_ref().is_some_and(|s| {
            s.triggered.load(Ordering::Relaxed)
                && at
                    < s.last_trigger
                        .load(Ordering::Relaxed)
                        .saturating_add(cooldown)
        })
    {
        return Err(VoiceRejectReason::Cooldown);
    }
    let limit = event.concurrency.max_instances as usize;
    if limit > 0 {
        let count = voices.iter().filter(same).count();
        if count < limit {
            return Ok(None);
        }
        // A reload may have reduced the cap below the number of survivors.
        // Trading one for one would perpetuate that excess indefinitely.
        if count > limit || event.concurrency.mode == ConcurrencyMode::Reject {
            return Err(VoiceRejectReason::Concurrency);
        }
        return voices
            .iter()
            .enumerate()
            .filter(|(_, v)| same(v))
            .min_by_key(|(_, v)| (v.start_sample, v.handle))
            .filter(|(_, v)| v.music().is_none())
            .map(|(index, _)| Some(index))
            .ok_or(VoiceRejectReason::Concurrency);
    }
    Ok(None)
}

/// One readiness snapshot per block. A pending slot can appear at most once;
/// ties at the same sample follow submission order. Pop earliest from the end.
pub(crate) fn collect_starts(
    pending: &mut [Voice],
    now: u64,
    end: u64,
    starts: &mut Vec<(u64, kokoro_types::VoiceHandle, usize)>,
    events: &mut crate::shared::Notifications,
) -> u64 {
    debug_assert!(starts.is_empty() && starts.capacity() >= pending.len());
    let mut missed_grids = 0;
    for (i, v) in pending.iter_mut().enumerate() {
        if !v.active || (v.paused && v.music().is_none()) || v.start_sample >= end {
            continue;
        }
        if let Some(ctx) = &v.instance
            && let Some(m) = &ctx.music
        {
            // One entry per group. Readiness is checked for all tracks at
            // the exact boundary, including retries inside the same block.
            if ctx.ticket.id.0 == m.group {
                starts.push((v.start_sample, v.handle, i));
            }
            continue;
        }
        if v.stream.as_ref().is_some_and(|s| s.preparing()) || (v.stream.is_none() && v.streaming())
        {
            if v.late != Some(crate::LatePolicy::Skip) {
                events.stream(
                    v,
                    crate::VoiceEventKind::StreamWaiting,
                    v.start_sample.max(now),
                );
                continue;
            }
        } else if v.stream_wait.is_some()
            && v.stream
                .as_ref()
                .is_some_and(|s| !s.failed.load(Ordering::Acquire) && s.consumer.slots() > 0)
        {
            events.stream(v, crate::VoiceEventKind::StreamReady, now);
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
