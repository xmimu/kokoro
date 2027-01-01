//! Music reservations use ordinary staging slots. Real slots stay fungible,
//! but other admissions cannot consume the last reserved slots or steal stems.
use super::*;
use crate::{MusicRole, music::PreparedTrack};

impl EngineRenderer {
    fn music_budget(&self, tracks: &[PreparedTrack]) -> Result<(), VoiceRejectReason> {
        use VoiceRejectReason::*;
        if tracks.iter().any(|t| t.clip.is_none()) {
            return Err(Conditions);
        }
        if self.pending_count + tracks.len() > self.logical_limit {
            return Err(ScheduleCapacity);
        }
        let Some(free) = self.free_real_slots().checked_sub(tracks.len()) else {
            return Err(MusicBudget);
        };
        if let Some(m) = &self.shared.management {
            if self.pending_count + self.virtual_count + self.config.max_voices
                - self.music_reserved
                - free
                > self.logical_limit
            {
                return Err(LogicalCapacity);
            }
            let mut unused = 0;
            for group in &m.groups {
                let occupied = self.same_group_real_count(group.id, None)
                    + tracks
                        .iter()
                        .filter(|t| t.event.voice_group == Some(group.id))
                        .count();
                if occupied > group.max_real_voices {
                    return Err(MusicBudget);
                }
                unused += group.reserved_real_voices.saturating_sub(occupied);
            }
            if free < unused {
                return Err(MusicBudget);
            }
        }
        Ok(())
    }

    pub(super) fn stage_music(&mut self, mut tracks: Vec<PreparedTrack>) {
        let admission = self.music_budget(&tracks);
        for t in tracks.drain(..) {
            let at = t.instance.music.as_ref().unwrap().target();
            let handle = t.instance.ticket.voice;
            if let Err(reason) = admission {
                let origin = TraceSource {
                    clip: t.clip,
                    bus: t.event.bus,
                    requested_sample: Some(at),
                };
                self.reject_play(handle, t.event, t.stream, Some(t.instance), origin, reason);
                continue;
            }
            self.handle_play(
                handle,
                t.event,
                PlayOptions::new().with_volume(t.gain),
                t.stream,
                t.clip,
                Some((at, LatePolicy::Skip)),
                Some(t.instance),
            );
            self.music_reserved += 1;
        }
        self.push_garbage(Garbage::Music(tracks));
    }

    pub(super) fn cancel_music(&mut self, group: u64, reason: VoiceRejectReason) {
        let cancelled = matches!(
            reason,
            VoiceRejectReason::Stopped | VoiceRejectReason::Superseded
        );
        for i in self.staging_start..self.voices.len() {
            let v = &self.voices[i];
            if v.music().is_none_or(|m| m.group != group) {
                continue;
            }
            let ticket = &v.instance.as_ref().unwrap().ticket;
            let kind = if cancelled {
                ticket.transition(InstanceState::Cancelled);
                VoiceEventKind::Cancelled
            } else {
                self.shared.rejected_plays.fetch_add(1, Ordering::Relaxed);
                ticket.reject_with(reason);
                VoiceEventKind::Rejected
            };
            self.events.notify_voice(v, kind, Some(reason), None);
            self.retire(i);
        }
    }

    fn check_music(&self, group: u64, now: u64) -> Result<(), VoiceRejectReason> {
        use VoiceRejectReason::*;
        let members = || {
            self.voices[self.staging_start..]
                .iter()
                .filter(|v| v.music().is_some_and(|m| m.group == group))
        };
        let mut transient = None;
        for v in members() {
            let e = v.event.as_ref().unwrap();
            if e.clips[v.clip_index]
                .asset
                .decoded_buffer()
                .is_some_and(|b| b.is_empty())
            {
                return Err(SourceUnavailable);
            }
            if let Some(s) = &v.stream {
                if s.failed.load(Ordering::Acquire)
                    || (s.finished.load(Ordering::Acquire) && s.consumer.slots() == 0)
                {
                    return Err(SourceUnavailable);
                }
                if s.preparing() {
                    transient = Some(NotReady);
                }
            }
            if v.paused {
                transient = Some(NotReady);
            }
            if now > v.start_sample {
                transient = Some(MissedStart);
            }
            // Never take a victim on behalf of a partial group. Include
            // siblings, which are still in staging during this dry run.
            if e.cooldown_ms > 0. || e.concurrency.max_instances > 0 {
                let live = &self.voices[..self.staging_start];
                if logic::replacement(live, e, now, self.audio.sample_rate)?.is_some() {
                    return Err(Concurrency);
                }
                let count = members().filter(|other| other.event_id == e.id).count();
                if count > 1 && ms_to_frames(self.audio.sample_rate, e.cooldown_ms) > 0 {
                    return Err(Cooldown);
                }
                let limit = e.concurrency.max_instances as usize;
                if limit > 0
                    && count
                        + live
                            .iter()
                            .filter(|other| other.active && other.event_id == e.id)
                            .count()
                        > limit
                {
                    return Err(Concurrency);
                }
            }
        }
        transient.map_or(Ok(()), Err)
    }

    pub(super) fn activate_music(&mut self, leader: usize, now: u64, end: u64) {
        let part = self.voices[leader].music().unwrap();
        let (group, parent, role, requested) =
            (part.group, part.parent, part.role, part.targets[0]);
        if let Err(reason) = self.check_music(group, now) {
            if reason == VoiceRejectReason::MissedStart {
                self.shared.late_plays.fetch_add(1, Ordering::Relaxed);
            }
            let next = part.targets.partition_point(|&target| target <= now);
            if !matches!(
                reason,
                VoiceRejectReason::MissedStart | VoiceRejectReason::NotReady
            ) || next == part.targets.len()
            {
                self.cancel_music(group, reason);
                return;
            }
            let at = part.targets[next];
            for v in &mut self.voices[self.staging_start..] {
                if let Some(m) = v.instance.as_mut().and_then(|ctx| ctx.music.as_mut())
                    && m.group == group
                {
                    m.attempt = next;
                    v.start_sample = at;
                    self.events
                        .notify_voice(v, VoiceEventKind::Deferred, Some(reason), None);
                }
            }
            if at < end {
                // One entry was just popped. Reinsert in reverse clock order.
                let entry = (at, self.voices[leader].handle, leader - self.staging_start);
                let i = self.starts.partition_point(|e| *e > entry);
                self.starts.insert(i, entry);
            }
            return;
        }

        let mut fade = 0;
        if let MusicRole::Segment { crossfade_frames } = role {
            fade = crossfade_frames;
            // Remove obsolete retries only once a newer segment actually starts.
            for i in self.staging_start..self.voices.len() {
                if let Some(m) = self.voices[i].music()
                    && m.parent == parent
                    && matches!(m.role, MusicRole::Segment { .. })
                    && (m.targets[0], m.group) < (requested, group)
                {
                    self.cancel_music(m.group, VoiceRejectReason::Superseded);
                }
            }
            for i in 0..self.config.max_voices {
                let v = &mut self.voices[i];
                if v.music().is_some_and(|m| {
                    m.parent == parent && matches!(m.role, MusicRole::Segment { .. })
                }) {
                    if fade == 0 || !v.has_started || v.paused {
                        self.deactivate_voice(i, false);
                    } else if !v.stopping {
                        v.stopping = true;
                        v.fade_out_frames = fade;
                        v.fade_out_remaining = fade;
                    }
                }
            }
        }
        let mut slot = 0;
        for i in self.staging_start..self.voices.len() {
            if self.voices[i].music().is_none_or(|m| m.group != group) {
                continue;
            }
            while self.voices[slot].active {
                slot += 1;
            }
            if fade != 0 {
                self.voices[i].fade_in_frames = fade;
            }
            self.voices.swap(i, slot);
            self.pending_count -= 1;
            self.music_reserved -= 1;
            self.start_admitted(slot, now);
            slot += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ClipDefinition, EventDefinition, MusicCue, MusicTrack, Quantization, TempoMap, TempoPoint,
        create_engine,
    };
    // Replace only the consumer with a controlled empty ring, so this test
    // depends on no decoder timing, sleeps or machine speed.
    #[test]
    fn late_prefill_retries_or_rejects_every_stem_and_failure_preserves_segment() {
        for scenario in ["ready", "stall", "failure", "superseded"] {
            let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(5)).unwrap();
            let o = c.create_audio_object().unwrap();
            let pcm = c
                .register_asset_buffer(None, AudioBuffer::from_planar(1, 16, vec![0.25; 16]), 48000)
                .unwrap();
            let stream = c
                .load_asset_bytes_streaming("stem", kokoro_testdata::TONE_WAV, Some("wav"))
                .unwrap();
            for (name, id) in [("pcm", pcm), ("stream", stream)] {
                c.register_event(
                    EventDefinition::new(name, BusId::MASTER)
                        .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                        .with_loop_mode(LoopMode::Loop),
                )
                .unwrap();
            }
            let map = TempoMap::new(
                48000,
                0,
                &[TempoPoint {
                    beat: 0,
                    bpm: 28800.,
                    beats_per_bar: 4,
                }],
            )
            .unwrap();
            let segment = |at, tracks| MusicCue {
                role: MusicRole::Segment {
                    crossfade_frames: 0,
                },
                ..MusicCue::layer(at, tracks)
            };
            let old = c
                .post_music(o, map, segment(0, vec![MusicTrack::new("pcm")]))
                .unwrap();
            let new = c
                .schedule_music(
                    old.parent,
                    MusicCue {
                        grid: Quantization::Beat,
                        retries: 1,
                        ..segment(100, vec![MusicTrack::new("pcm"), MusicTrack::new("stream")])
                    },
                )
                .unwrap();
            r.render_block(1);
            let index = r.find_voice(new.children[1].voice).unwrap();
            let (mut tx, rx) = rtrb::RingBuffer::new(4);
            let s = r.voices[index].stream.as_mut().unwrap();
            s.consumer = rx;
            s.finished = Default::default();
            s.failed = Default::default();
            if scenario == "failure" {
                s.failed.store(true, Ordering::Release);
            }
            r.render_block(100);
            assert_eq!(old.children[0].state(), InstanceState::Playing);
            assert!(
                new.children
                    .iter()
                    .all(|t| t.state() != InstanceState::Playing)
            );
            if scenario == "ready" {
                for _ in 0..4 {
                    tx.push(crate::stream::StreamFrame {
                        left: 0.25,
                        right: 0.25,
                    })
                    .unwrap();
                }
            } else if scenario == "superseded" {
                c.schedule_music(old.parent, segment(150, vec![MusicTrack::new("pcm")]))
                    .unwrap();
            }
            r.render_block(100);
            let rows: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace())
                .filter(|t| t.sync_group == Some(new.sync_group))
                .collect();
            for child in &new.children {
                let trace = rows.iter().rfind(|t| t.instance == Some(child.id)).unwrap();
                match scenario {
                    "ready" => {
                        assert_eq!(child.state(), InstanceState::Playing);
                        assert_eq!(trace.event.sample_position, 200);
                    }
                    "superseded" => {
                        assert_eq!(trace.event.reason, Some(VoiceRejectReason::Superseded))
                    }
                    "failure" => assert_eq!(
                        child.reject_reason(),
                        Some(VoiceRejectReason::SourceUnavailable)
                    ),
                    _ => assert_eq!(child.reject_reason(), Some(VoiceRejectReason::NotReady)),
                }
            }
            assert_eq!(
                old.children[0].state() == InstanceState::Playing,
                matches!(scenario, "failure" | "stall")
            );
            assert_eq!(r.music_reserved, 0);
        }
    }
}
