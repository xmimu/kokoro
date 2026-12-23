use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crossbeam_queue::ArrayQueue;
use kokoro_dsp::AudioEffect;
use kokoro_mixer::{Mixer, MixerConfig};
use kokoro_spatial::Listener;
use kokoro_types::{
    AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle, ms_to_frames,
};

use crate::command::{AudioCommand, PlayOptions};
use crate::config::EngineConfig;
use crate::event::{ConcurrencyMode, EventDefinition, LoopMode, SelectionMode};
use crate::parameters::{
    EventStateSlot, RtpcSlot, StateSlot, SwitchSlot, clip_matches, eval_rtpc_bindings, set_rtpc,
    set_state, set_switch, shuffle_step,
};
use crate::rng::XorShift64;
use crate::shared::EngineShared;
use crate::stream::StreamHandle;
use crate::voice::{EmitterSlot, SpatialPosition, Voice, VoiceInit, render_voice};

/// Objects that must be dropped on the control thread.
#[allow(dead_code)]
pub(crate) enum Garbage {
    Event(Arc<EventDefinition>),
    Effect(Box<dyn AudioEffect>),
    Name(Arc<str>),
    Stream(StreamHandle),
}

/// Audio-thread half of a Kokoro engine.
///
/// `EngineRenderer` is owned exclusively by one audio thread (or driven
/// synchronously for offline rendering). All method calls are realtime-safe:
/// no allocation, no blocking, no I/O, no logging.
pub struct EngineRenderer {
    config: EngineConfig,
    audio: AudioConfig,
    commands: Arc<ArrayQueue<AudioCommand>>,
    shared: Arc<EngineShared>,
    garbage: Arc<ArrayQueue<Garbage>>,
    pending_garbage: VecDeque<Garbage>,
    mixer: Mixer,
    voices: Vec<Voice>,
    voice_scratch: AudioBuffer,
    output_scratch: AudioBuffer,
    listener: Listener,
    emitters: Vec<EmitterSlot>,
    rtpcs: Vec<RtpcSlot>,
    switches: Vec<SwitchSlot>,
    states: Vec<StateSlot>,
    event_states: Vec<EventStateSlot>,
    rng: XorShift64,
}

impl EngineRenderer {
    pub(crate) fn new(
        config: EngineConfig,
        commands: Arc<ArrayQueue<AudioCommand>>,
        shared: Arc<EngineShared>,
        garbage: Arc<ArrayQueue<Garbage>>,
    ) -> Self {
        let audio = config.audio;
        let mixer = Mixer::new(MixerConfig {
            audio,
            max_buses: config.max_buses,
            max_effects_per_bus: config.max_effects_per_bus,
            max_sends_per_bus: config.max_sends_per_bus,
        });
        let voices = (0..config.max_voices)
            .map(|_| Voice::inactive(audio.sample_rate, config.max_effects_per_voice))
            .collect();
        let emitters = (0..config.max_emitters.max(1))
            .map(|_| EmitterSlot::new())
            .collect();
        let rtpcs = vec![RtpcSlot::default(); config.max_rtpcs];
        let switches = vec![SwitchSlot::default(); config.max_switches];
        let states = vec![StateSlot::default(); config.max_states];
        let event_states = vec![EventStateSlot::default(); config.max_event_states];
        let pending_capacity = config.max_commands + config.max_voices + 16;
        Self {
            config,
            audio,
            commands,
            shared,
            garbage,
            pending_garbage: VecDeque::with_capacity(pending_capacity),
            mixer,
            voices,
            voice_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            output_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            listener: Listener::default(),
            emitters,
            rtpcs,
            switches,
            states,
            event_states,
            rng: XorShift64::new(0x6b6f_6b6f_726f_5f01),
        }
    }

    /// Engine configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Audio configuration used by the renderer.
    pub fn audio_config(&self) -> AudioConfig {
        self.audio
    }

    /// Renders planar audio into `out`.
    ///
    /// `out.channels()` must equal the engine channel count. Any number of
    /// frames is supported; the renderer splits the request into internal
    /// blocks of at most `max_block_size`.
    pub fn render_planar(&mut self, out: &mut AudioBuffer) {
        assert_eq!(
            out.channels(),
            self.audio.channels,
            "output channel count must match engine config"
        );
        let total = out.frames();
        let max_block = self.audio.max_block_size;
        let mut offset = 0;
        while offset < total {
            let chunk = (total - offset).min(max_block);
            self.render_block(chunk);
            out.copy_prefix_into_at(offset, &self.output_scratch, chunk);
            offset += chunk;
        }
    }

    /// Renders interleaved audio into `interleaved` and returns the number of
    /// frames written.
    ///
    /// `interleaved.len()` must be a multiple of the engine channel count.
    pub fn render_interleaved(&mut self, interleaved: &mut [f32]) -> usize {
        let channels = self.audio.channels as usize;
        let total_frames = interleaved.len() / channels;
        let max_block = self.audio.max_block_size;
        let mut offset = 0;
        while offset < total_frames {
            let chunk = (total_frames - offset).min(max_block);
            self.render_block(chunk);
            let start = offset * channels;
            self.output_scratch
                .interleave_prefix_into(chunk, &mut interleaved[start..start + chunk * channels]);
            offset += chunk;
        }
        total_frames
    }

    /// Renders a single internal block of at most `max_block_size` frames.
    pub fn render_block(&mut self, frames: usize) {
        let frames = frames.min(self.audio.max_block_size);
        if frames == 0 {
            return;
        }

        flush_garbage(&mut self.pending_garbage, &self.garbage);
        self.process_commands();
        let block_start = self.shared.sample_position.load(Ordering::Relaxed);

        self.mixer.begin_block(frames);
        self.render_voices(frames, block_start);
        self.mixer.process(frames, &mut self.output_scratch);

        let peak = self.output_scratch.peak_prefix(frames);
        self.shared
            .master_peak_bits
            .fetch_max(peak.to_bits(), Ordering::Relaxed);
        self.shared
            .sample_position
            .fetch_add(frames as u64, Ordering::Relaxed);
        self.shared
            .last_block_frames
            .store(frames as u32, Ordering::Relaxed);

        flush_garbage(&mut self.pending_garbage, &self.garbage);
    }

    fn process_commands(&mut self) {
        let mut processed = 0u64;
        while let Some(command) = self.commands.pop() {
            processed += 1;
            self.handle_command(command);
        }
        if processed > 0 {
            self.shared
                .commands_processed
                .fetch_add(processed, Ordering::Relaxed);
        }
    }

    fn handle_command(&mut self, command: AudioCommand) {
        match command {
            AudioCommand::Play {
                handle,
                event,
                options,
                stream,
                preselected_clip,
                scheduled_at,
            } => self.handle_play(
                handle,
                event,
                options,
                stream,
                preselected_clip,
                scheduled_at,
            ),
            AudioCommand::Stop { handle, fade_ms } => {
                if let Some(index) = self.find_voice(handle) {
                    self.stop_voice(index, fade_ms);
                }
            }
            AudioCommand::SetPaused { handle, paused } => {
                if let Some(index) = self.find_voice(handle) {
                    let voice = &mut self.voices[index];
                    voice.paused = paused;
                }
            }
            AudioCommand::SetVoiceVolume { handle, volume } => {
                if let Some(index) = self.find_voice(handle) {
                    self.voices[index]
                        .volume
                        .set_target(volume.clamp(0.0, 16.0));
                }
            }
            AudioCommand::SetVoicePitch { handle, pitch } => {
                if let Some(index) = self.find_voice(handle) {
                    self.voices[index].pitch_factor = pitch.clamp(0.01, 16.0);
                }
            }
            AudioCommand::SetVoicePosition { handle, position } => {
                if let Some(index) = self.find_voice(handle) {
                    let voice = &mut self.voices[index];
                    voice.spatial_position = SpatialPosition::Fixed(position);
                    voice.spatial_enabled = true;
                }
            }
            AudioCommand::StopAll { fade_ms } => {
                for index in 0..self.voices.len() {
                    if self.voices[index].active {
                        self.stop_voice(index, fade_ms);
                    }
                }
            }
            AudioCommand::AddBus { id, name, parent } => {
                let parent = parent.unwrap_or(BusId::MASTER);
                let can_add = id != BusId::MASTER
                    && !self.mixer.contains_bus(id)
                    && self.mixer.contains_bus(parent)
                    && self.mixer.active_bus_count() < self.mixer.capacity();
                if can_add {
                    let _ = self.mixer.add_bus(id, name, Some(parent));
                } else {
                    self.push_garbage(Garbage::Name(name));
                }
            }
            AudioCommand::SetBusVolume { bus, volume } => {
                let _ = self.mixer.set_bus_volume(bus, volume);
            }
            AudioCommand::SetBusMute { bus, muted } => {
                let _ = self.mixer.set_bus_mute(bus, muted);
            }
            AudioCommand::SetBusSolo { bus, solo } => {
                let _ = self.mixer.set_bus_solo(bus, solo);
            }
            AudioCommand::AddBusEffect { bus, effect } => {
                if let Err(effect) = self.mixer.push_effect(bus, effect) {
                    self.push_garbage(Garbage::Effect(effect));
                }
            }
            AudioCommand::SetBusSend { bus, target, gain } => {
                let _ = self.mixer.set_bus_send(bus, target, gain);
            }
            AudioCommand::AddVoiceEffect { handle, effect } => {
                if let Some(index) = self.find_voice(handle) {
                    if let Err(effect) = self.voices[index].effects.push(effect) {
                        self.push_garbage(Garbage::Effect(effect));
                    }
                } else {
                    self.push_garbage(Garbage::Effect(effect));
                }
            }
            AudioCommand::SeekStream { handle, stream } => {
                if let Some(index) = self.find_voice(handle) {
                    if let Some(old) = self.voices[index].stream.replace(stream) {
                        self.push_garbage(Garbage::Stream(old));
                    }
                    self.voices[index].reset_stream_state();
                } else {
                    self.push_garbage(Garbage::Stream(stream));
                }
            }
            AudioCommand::SetBusEffectParam {
                bus,
                effect,
                param,
                value,
            } => {
                let _ = self
                    .mixer
                    .set_effect_param(bus, effect.as_str(), param.as_str(), value);
            }
            AudioCommand::SetRtpc { name, value } => {
                set_rtpc(&mut self.rtpcs, name, value);
            }
            AudioCommand::SetSwitch { group, value } => {
                set_switch(&mut self.switches, group, value);
            }
            AudioCommand::SetState { group, state } => {
                set_state(&mut self.states, group, state);
            }
            AudioCommand::SetListener { listener } => {
                self.listener = listener;
            }
            AudioCommand::SetEmitterPosition { emitter, position } => {
                self.set_emitter_position(emitter, position);
            }
        }
    }

    fn handle_play(
        &mut self,
        handle: VoiceHandle,
        event: Arc<EventDefinition>,
        options: PlayOptions,
        stream: Option<StreamHandle>,
        preselected_clip: Option<usize>,
        scheduled_at: Option<u64>,
    ) {
        let event_id = event.id;
        let priority = options.priority.unwrap_or(event.priority);
        let now = self.shared.sample_position.load(Ordering::Relaxed);
        let start_sample = scheduled_at.unwrap_or(0);
        let trigger_time = scheduled_at.unwrap_or(now).max(now);
        let state_index = self.ensure_event_state(event_id);
        if event.cooldown_ms > 0.0
            && let Some(index) = state_index
        {
            let cooldown_frames = ms_to_frames(self.audio.sample_rate, event.cooldown_ms) as u64;
            let state = &self.event_states[index];
            if state.has_triggered
                && trigger_time < state.last_trigger_sample.saturating_add(cooldown_frames)
            {
                self.reject_play(event, stream);
                return;
            }
        }

        if event.concurrency.max_instances > 0 {
            let active = self
                .voices
                .iter()
                .filter(|voice| voice.active && voice.event_id == event_id)
                .count() as u32;
            if active >= event.concurrency.max_instances {
                match event.concurrency.mode {
                    ConcurrencyMode::Reject => {
                        self.reject_play(event, stream);
                        return;
                    }
                    ConcurrencyMode::StealOldest => {
                        if let Some(index) = self
                            .voices
                            .iter()
                            .enumerate()
                            .filter(|(_, voice)| voice.active && voice.event_id == event_id)
                            .min_by_key(|(_, voice)| voice.handle.0)
                            .map(|(index, _)| index)
                        {
                            self.deactivate_voice(index, true);
                        }
                    }
                }
            }
        }

        let slot = if let Some(index) = self.voices.iter().position(|voice| !voice.active) {
            index
        } else {
            let victim = self
                .voices
                .iter()
                .enumerate()
                .filter(|(_, voice)| voice.active)
                .min_by_key(|(_, voice)| (voice.priority, voice.handle.0))
                .map(|(index, voice)| (index, voice.priority));
            let Some((victim_index, victim_priority)) = victim else {
                self.reject_play(event, stream);
                return;
            };
            if victim_priority <= priority {
                self.deactivate_voice(victim_index, true);
                victim_index
            } else {
                self.reject_play(event, stream);
                return;
            }
        };

        let clip_index = if let Some(index) = preselected_clip {
            if index >= event.clips.len() {
                self.reject_play(event, stream);
                return;
            }
            index
        } else {
            let selected = {
                let EngineRenderer {
                    event_states,
                    rng,
                    switches,
                    states,
                    ..
                } = self;
                let selection_state = state_index.map(|index| &mut event_states[index]);
                select_clip(&event, rng, switches, states, selection_state)
            };
            let Some(index) = selected else {
                self.reject_play(event, stream);
                return;
            };
            index
        };
        let is_streaming = event.clips[clip_index].asset.is_streaming();
        let stream = if is_streaming {
            if stream.is_none() {
                self.reject_play(event, None);
                return;
            }
            stream
        } else {
            if let Some(handle) = stream {
                self.push_garbage(Garbage::Stream(handle));
            }
            None
        };
        let clip = &event.clips[clip_index];
        let volume_random = if event.volume_randomization > 0.0 {
            (1.0 + event.volume_randomization * self.rng.next_signed()).max(0.0)
        } else {
            1.0
        };
        let pitch_random = if event.pitch_randomization > 0.0 {
            2.0_f32.powf((event.pitch_randomization * self.rng.next_signed()) / 12.0)
        } else {
            1.0
        };

        let base_gain = (event.volume * clip.volume).max(0.0);
        let initial_volume = (options.volume * volume_random).max(0.0);
        let base_pitch = (event.pitch * clip.pitch).max(0.01);
        let pitch_factor = (options.pitch * pitch_random).max(0.01);
        let bus = options.bus.unwrap_or(event.bus);
        let bus = if self.mixer.contains_bus(bus) {
            bus
        } else {
            BusId::MASTER
        };
        let has_position = options.position.is_some() || options.emitter.is_some();
        let spatial_enabled = (event.spatial.enabled || has_position) && has_position;
        let spatial_position = if let Some(emitter) = options.emitter {
            SpatialPosition::Emitter(emitter)
        } else if let Some(position) = options.position {
            SpatialPosition::Fixed(position)
        } else {
            SpatialPosition::None
        };
        let (rtpc_gain, rtpc_pitch, rtpc_pan) =
            eval_rtpc_bindings(&event.rtpc_bindings, &self.rtpcs);
        let (loop_start, loop_end) = if event.loop_mode == LoopMode::Loop {
            if let Some(buffer) = clip.asset.decoded_buffer() {
                let total = buffer.frames() as u64;
                let start = clip.loop_start_frames.min(total);
                let end = clip.loop_end_frames.unwrap_or(total).min(total);
                if start < end {
                    (start, end)
                } else {
                    (0, total)
                }
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };
        if let Some(index) = state_index {
            let state = &mut self.event_states[index];
            state.last_trigger_sample = trigger_time;
            state.has_triggered = true;
        }
        let sample_rate = self.audio.sample_rate;
        let clamp_u32 = |value: usize| value.min(u32::MAX as usize) as u32;
        let init = VoiceInit {
            handle,
            clip_index,
            base_gain,
            initial_volume,
            base_pitch,
            pitch_factor,
            rtpc_gain,
            rtpc_pitch,
            rtpc_pan,
            looping: event.loop_mode == LoopMode::Loop,
            bus,
            priority,
            spatial_enabled,
            spatial_config: event.spatial.config,
            spatial_position,
            fade_in_frames: clamp_u32(ms_to_frames(sample_rate, event.fade_in_ms)),
            default_fade_out_frames: clamp_u32(ms_to_frames(sample_rate, event.fade_out_ms)),
            sample_rate,
            loop_start,
            loop_end,
            start_sample,
            stream,
            event,
        };
        self.voices[slot].activate(init);
        self.shared.total_plays.fetch_add(1, Ordering::Relaxed);
    }

    fn ensure_event_state(&mut self, event_id: EventId) -> Option<usize> {
        if let Some(index) = self
            .event_states
            .iter()
            .position(|state| state.active && state.event_id == event_id)
        {
            return Some(index);
        }
        let index = self.event_states.iter().position(|state| !state.active)?;
        let state = &mut self.event_states[index];
        state.active = true;
        state.event_id = event_id;
        state.sequence = 0;
        state.shuffle_offset = 0;
        state.last_trigger_sample = 0;
        state.has_triggered = false;
        Some(index)
    }

    fn reject_play(&mut self, event: Arc<EventDefinition>, stream: Option<StreamHandle>) {
        self.shared.rejected_plays.fetch_add(1, Ordering::Relaxed);
        if let Some(stream) = stream {
            self.push_garbage(Garbage::Stream(stream));
        }
        self.push_garbage(Garbage::Event(event));
    }

    fn deactivate_voice(&mut self, index: usize, stolen: bool) {
        let voice = &mut self.voices[index];
        if !voice.active {
            return;
        }
        voice.active = false;
        let stream = voice.stream.take();
        let event = voice.event.take();
        if let Some(stream) = stream {
            self.push_garbage(Garbage::Stream(stream));
        }
        if let Some(event) = event {
            self.push_garbage(Garbage::Event(event));
        }
        loop {
            let effect = self.voices[index].effects.pop();
            match effect {
                Some(effect) => self.push_garbage(Garbage::Effect(effect)),
                None => break,
            }
        }
        if stolen {
            self.shared.stolen_voices.fetch_add(1, Ordering::Relaxed);
        } else {
            self.shared.completed_voices.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn stop_voice(&mut self, index: usize, fade_ms: Option<f32>) {
        if !self.voices[index].active {
            return;
        }
        let sample_rate = self.audio.sample_rate;
        let fade_frames = match fade_ms {
            Some(ms) => ms_to_frames(sample_rate, ms).min(u32::MAX as usize) as u32,
            None => self.voices[index].default_fade_out_frames,
        };
        if fade_frames == 0 || self.voices[index].paused {
            self.deactivate_voice(index, false);
            return;
        }
        let voice = &mut self.voices[index];
        if voice.stopping {
            return;
        }
        voice.stopping = true;
        voice.fade_out_frames = fade_frames;
        voice.fade_out_remaining = fade_frames;
    }

    fn find_voice(&self, handle: VoiceHandle) -> Option<usize> {
        self.voices
            .iter()
            .position(|voice| voice.active && voice.handle == handle)
    }

    fn set_emitter_position(&mut self, emitter: EmitterId, position: [f32; 3]) {
        if let Some(slot) = self
            .emitters
            .iter_mut()
            .find(|slot| slot.active && slot.id == emitter)
        {
            slot.position = position;
            return;
        }
        if let Some(slot) = self.emitters.iter_mut().find(|slot| !slot.active) {
            slot.active = true;
            slot.id = emitter;
            slot.position = position;
        }
    }

    fn render_voices(&mut self, frames: usize, block_start: u64) {
        let Self {
            voices,
            voice_scratch,
            audio,
            listener,
            emitters,
            mixer,
            shared,
            pending_garbage,
            garbage,
            rtpcs,
            ..
        } = self;

        let mut active_count = 0u32;
        for voice in voices.iter_mut() {
            if !voice.active {
                continue;
            }
            let finished = render_voice(
                voice,
                frames,
                audio,
                listener,
                emitters,
                rtpcs,
                block_start,
                voice_scratch,
            );
            let bus = voice.bus;
            mixer.add_to_bus(bus, voice_scratch, frames);
            if finished {
                voice.active = false;
                if let Some(stream) = voice.stream.take() {
                    queue_garbage(pending_garbage, garbage, Garbage::Stream(stream));
                }
                if let Some(event) = voice.event.take() {
                    queue_garbage(pending_garbage, garbage, Garbage::Event(event));
                }
                while let Some(effect) = voice.effects.pop() {
                    queue_garbage(pending_garbage, garbage, Garbage::Effect(effect));
                }
                shared.completed_voices.fetch_add(1, Ordering::Relaxed);
            } else {
                active_count += 1;
            }
        }
        shared.active_voices.store(active_count, Ordering::Relaxed);
        shared
            .peak_voices
            .fetch_max(active_count, Ordering::Relaxed);
    }

    fn push_garbage(&mut self, item: Garbage) {
        queue_garbage(&mut self.pending_garbage, &self.garbage, item);
    }
}

fn select_clip(
    event: &EventDefinition,
    rng: &mut XorShift64,
    switches: &[SwitchSlot],
    states: &[StateSlot],
    selection_state: Option<&mut EventStateSlot>,
) -> Option<usize> {
    let clips = &event.clips;
    if clips.is_empty() {
        return None;
    }
    match event.selection {
        SelectionMode::Single => clips
            .iter()
            .position(|clip| clip_matches(clip, switches, states)),
        SelectionMode::Random => {
            let count = clips
                .iter()
                .filter(|clip| clip_matches(clip, switches, states))
                .count();
            if count == 0 {
                return None;
            }
            let target = rng.next_bounded(count);
            clips
                .iter()
                .enumerate()
                .filter(|(_, clip)| clip_matches(clip, switches, states))
                .nth(target)
                .map(|(index, _)| index)
        }
        SelectionMode::WeightedRandom => {
            if !clips
                .iter()
                .any(|clip| clip_matches(clip, switches, states))
            {
                return None;
            }
            let total: f32 = clips
                .iter()
                .filter(|clip| clip_matches(clip, switches, states))
                .map(|clip| clip.weight.max(0.0))
                .sum();
            if total <= 0.0 {
                return clips
                    .iter()
                    .position(|clip| clip_matches(clip, switches, states));
            }
            let mut pick = rng.next_f32() * total;
            for (index, clip) in clips.iter().enumerate() {
                if !clip_matches(clip, switches, states) {
                    continue;
                }
                pick -= clip.weight.max(0.0);
                if pick < 0.0 {
                    return Some(index);
                }
            }
            clips
                .iter()
                .rposition(|clip| clip_matches(clip, switches, states))
        }
        SelectionMode::Sequential => {
            let count = clips
                .iter()
                .filter(|clip| clip_matches(clip, switches, states))
                .count();
            if count == 0 {
                return None;
            }
            let target = if let Some(state) = selection_state {
                let target = (state.sequence as usize) % count;
                state.sequence = state.sequence.wrapping_add(1);
                target
            } else {
                0
            };
            clips
                .iter()
                .enumerate()
                .filter(|(_, clip)| clip_matches(clip, switches, states))
                .nth(target)
                .map(|(index, _)| index)
        }
        SelectionMode::Shuffle => {
            let count = clips
                .iter()
                .filter(|clip| clip_matches(clip, switches, states))
                .count();
            if count == 0 {
                return None;
            }
            let target = if let Some(state) = selection_state {
                if state.sequence % count as u64 == 0 {
                    state.shuffle_offset = rng.next_bounded(count) as u64;
                }
                let step = shuffle_step(count, event.id.0);
                let position = (state.shuffle_offset as usize
                    + (state.sequence as usize % count) * step)
                    % count;
                state.sequence = state.sequence.wrapping_add(1);
                position
            } else {
                rng.next_bounded(count)
            };
            clips
                .iter()
                .enumerate()
                .filter(|(_, clip)| clip_matches(clip, switches, states))
                .nth(target)
                .map(|(index, _)| index)
        }
    }
}

fn flush_garbage(pending: &mut VecDeque<Garbage>, queue: &ArrayQueue<Garbage>) {
    while let Some(item) = pending.pop_front() {
        if let Err(item) = queue.push(item) {
            pending.push_front(item);
            break;
        }
    }
}

fn queue_garbage(pending: &mut VecDeque<Garbage>, queue: &ArrayQueue<Garbage>, item: Garbage) {
    pending.push_back(item);
    flush_garbage(pending, queue);
}
