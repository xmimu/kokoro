//! Select all children and acquire stream permits before publishing one FIFO item.
use super::*;
use crate::{
    InstanceState, MusicCue, MusicGroup, MusicRole, TempoMap, VoiceRejectReason,
    music::{MusicPart, PreparedTrack},
};

pub(super) struct Parent {
    pub id: EventInstanceId,
    pub object: AudioObjectId,
    map: TempoMap,
    pub closed: bool,
    pub children: Vec<EventInstance>,
    pub parameters: HashMap<String, f32>,
    finished: bool,
}

impl Parent {
    // Each child publishes its own ticket before its notification. No ring
    // consumer is needed, even for a parent spanning several sync groups.
    pub fn status(&self) -> (InstanceState, Option<VoiceRejectReason>) {
        use InstanceState::*;
        let mut result = if self.finished {
            (Finished, None)
        } else {
            (Cancelled, None)
        };
        let rank = |s| match s {
            Playing => 6,
            Scheduled => 5,
            Submitted => 4,
            Finished => 3,
            Stolen => 2,
            Rejected => 1,
            Cancelled => 0,
        };
        for child in &self.children {
            let next = child.snapshot();
            if rank(next.0) > rank(result.0) {
                result = next;
            }
        }
        result
    }

    fn append(&mut self, children: &[EventInstance]) {
        self.children.retain(|t| {
            let state = t.state();
            self.finished |= state == InstanceState::Finished;
            !state.is_terminal()
        });
        self.children.extend_from_slice(children);
    }
}

enum Destination {
    New(AudioObjectId, TempoMap),
    Existing(EventInstanceId),
}

impl EngineControl {
    /// Create a parent and submit its first synchronized group.
    pub fn post_music(
        &self,
        object: AudioObjectId,
        map: TempoMap,
        cue: MusicCue,
    ) -> EngineResult<MusicGroup> {
        self.submit_music(Destination::New(object, map), cue)
    }

    /// Append to a live parent. Its clock continues through transitions.
    pub fn schedule_music(
        &self,
        parent: EventInstanceId,
        cue: MusicCue,
    ) -> EngineResult<MusicGroup> {
        self.submit_music(Destination::Existing(parent), cue)
    }

    fn submit_music(&self, destination: Destination, cue: MusicCue) -> EngineResult<MusicGroup> {
        let resource = match destination {
            Destination::Existing(id) => id.0,
            Destination::New(..) => 0,
        };
        let result = self.prepare_music(destination, cue);
        if let Err(e) = &result
            && !matches!(e, EngineError::CommandQueueFull)
        {
            self.report_diagnostic(
                LogCode::MusicInvalid,
                &resource.to_string(),
                "cue",
                None,
                &e.to_string(),
            );
        }
        result
    }

    fn prepare_music(&self, destination: Destination, cue: MusicCue) -> EngineResult<MusicGroup> {
        let count = cue.tracks.len();
        if count == 0 || count > self.config().max_voices {
            return Err(EngineError::InvalidValue(
                "music track count outside real voice pool",
            ));
        }
        // Initialize workers outside the registry lock. Opening a non-waiting
        // session below only enqueues work; workers own all decoding and I/O.
        let mut state = self.lock_state();
        if self.inner.stream_manager.get().is_none()
            && cue.tracks.iter().any(|t| {
                state
                    .event_names
                    .get(&t.event)
                    .and_then(|k| state.events.get(k))
                    .is_some_and(|e| e.clips.iter().any(|c| c.asset.is_streaming()))
            })
        {
            drop(state);
            self.streams()?;
            state = self.lock_state();
        }
        let capacity = self.instance_capacity();
        if state.instances.len() + count > capacity
            && state
                .instances
                .iter()
                .filter(|r| !r.ticket.state().is_terminal())
                .count()
                + count
                > capacity
        {
            return Err(EngineError::CapacityExceeded("event instances"));
        }
        let mut inputs = EventParameters::default();
        let new = matches!(destination, Destination::New(..));
        let (parent, object, map) = match destination {
            Destination::New(object, map) => {
                if state.music.len() >= capacity
                    && !state.music.iter().any(|p| p.status().0.is_terminal())
                {
                    return Err(EngineError::CapacityExceeded("music parents"));
                }
                (EventInstanceId(state.next_instance), object, map)
            }
            Destination::Existing(id) => {
                let p = state
                    .music
                    .iter()
                    .find(|p| p.id == id && !p.closed && !p.status().0.is_terminal())
                    .ok_or(EngineError::InvalidValue("unknown or stopped music parent"))?;
                inputs.parameters.clone_from(&p.parameters);
                (p.id, p.object, p.map.clone())
            }
        };
        let targets = map.targets(self.audio_config().sample_rate, &cue)?;
        let owner = state
            .objects
            .get(&object)
            .ok_or(EngineError::InvalidValue("unknown audio object"))?;
        let group = state.next_instance + u64::from(new);
        let mut rng = state.rng.clone();
        let mut selection = HashMap::new();
        let mut tracks = Vec::with_capacity(count);
        let mut children = Vec::with_capacity(count);
        for (i, track) in cue.tracks.iter().enumerate() {
            let event = state
                .event_names
                .get(&track.event)
                .and_then(|k| state.events.get(k))
                .cloned()
                .ok_or_else(|| EngineError::EventNotFound(track.event.clone()))?;
            if !track.gain.is_finite()
                || !(0.0..=16.).contains(&track.gain)
                || (cue.role == MusicRole::Stinger && event.loop_mode == crate::LoopMode::Loop)
            {
                return Err(EngineError::InvalidValue(
                    "invalid music gain or looping stinger",
                ));
            }
            let blend = if let Some(b) = &track.blend {
                let name = ShortName::new(&b.parameter)
                    .ok_or(EngineError::InvalidValue("invalid blend parameter"))?;
                if !b.silent_at.is_finite() || !b.full_at.is_finite() || b.silent_at == b.full_at {
                    return Err(EngineError::InvalidValue("invalid blend endpoints"));
                }
                Some((name, b.silent_at, b.full_at))
            } else {
                None
            };
            let seq = selection.entry(event.id).or_insert_with(|| {
                state
                    .selection_states
                    .get(&event.id)
                    .copied()
                    .unwrap_or_default()
            });
            let clip = Self::select_clip_for_play(&event, &mut rng, seq, |c| {
                c.matches_conditions(&state.selectors, Some(&owner.selectors), None)
            });
            let voice = VoiceHandle(self.inner.next_voice.fetch_add(1, Ordering::Relaxed));
            let mut ticket = EventInstance::new(
                EventInstanceId(group + i as u64),
                state.next_generation + i as u64,
                object,
                voice,
                &event,
            );
            if let Some((name, ..)) = blend {
                ticket.names = ticket.names.iter().copied().chain([name]).collect();
            }
            let mut instance = InstanceData::compile(ticket.clone(), owner, &inputs);
            instance.attach_music(MusicPart {
                parent,
                group,
                role: cue.role,
                targets: targets.clone(),
                attempt: 0,
                blend,
            });
            children.push(ticket);
            tracks.push(PreparedTrack {
                event,
                clip,
                gain: track.gain,
                stream: None,
                instance: Box::new(instance),
            });
        }

        for t in &tracks {
            self.trace_selection(
                &t.event,
                Some(owner),
                Some(&inputs),
                &state.selectors,
                t.instance.ticket.voice,
            );
        }
        let mut owners = Vec::new();
        if tracks.iter().all(|t| t.clip.is_some()) {
            for t in &mut tracks {
                let clip = &t.event.clips[t.clip.unwrap()];
                if let Some(source) = clip.asset.streaming_source() {
                    let stream_id = state.next_stream_id;
                    state.next_stream_id += 1;
                    let (s, owner) = self.streams()?.open(
                        stream_id,
                        source,
                        t.event.loop_mode == crate::LoopMode::Loop,
                        (clip.loop_start_frames, clip.loop_end_frames),
                        0,
                        false,
                    )?;
                    t.stream = Some(s);
                    owners.push((stream_id, owner));
                }
            }
        }
        let priorities: Vec<_> = tracks.iter().map(|t| t.event.priority).collect();
        self.send(AudioCommand::Music(tracks))?;
        state.streams.extend(owners);
        state.rng = rng;
        for (k, v) in selection {
            if matches!(
                state.events[&k].selection,
                SelectionMode::Sequential | SelectionMode::Shuffle
            ) {
                state.selection_states.insert(k, v);
            }
        }
        state.next_instance = group + count as u64;
        state.next_generation += count as u64;
        for (child, priority) in children.iter().zip(priorities) {
            state
                .register_instance(capacity, child.clone(), priority)
                .expect("batch capacity checked");
        }
        if !new {
            state
                .music
                .iter_mut()
                .find(|p| p.id == parent)
                .unwrap()
                .append(&children);
        } else {
            if state.music.len() >= capacity {
                let oldest = state
                    .music
                    .iter()
                    .position(|p| p.status().0.is_terminal())
                    .unwrap();
                state.music.remove(oldest);
            }
            state.music.push_back(Parent {
                id: parent,
                object,
                map,
                closed: false,
                children: children.clone(),
                parameters: HashMap::new(),
                finished: false,
            });
        }
        Ok(MusicGroup {
            parent,
            sync_group: group,
            target_sample: targets[0],
            children,
        })
    }

    pub(super) fn stop_everything(&self, fade_ms: Option<f32>) -> EngineResult<()> {
        let mut state = self.lock_state();
        self.send(AudioCommand::StopAll { fade_ms })?;
        for p in &mut state.music {
            p.closed = true;
        }
        Ok(())
    }
}
