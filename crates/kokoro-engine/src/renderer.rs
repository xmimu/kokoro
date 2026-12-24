use std::sync::Arc;
use std::sync::atomic::Ordering;

use kokoro_dsp::AudioEffect;
use kokoro_mixer::{Mixer, MixerConfig};
use kokoro_spatial::Listener;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, VoiceHandle, ms_to_frames};
use rtrb::{Consumer, Producer};

use crate::command::{AudioCommand, PlayOptions};
use crate::config::EngineConfig;
use crate::event::{ConcurrencyMode, EventDefinition, LoopMode};
use crate::parameters::{RtpcSlot, eval_rtpc_bindings, set_rtpc};
use crate::rng::XorShift64;
use crate::shared::{EngineShared, Notifications, VoiceEvent, VoiceEventKind, VoiceRejectReason};
use crate::stream::StreamHandle;
use crate::voice::{EmitterSlot, SpatialPosition, Voice, VoiceInit, render_voice};

/// Objects that must be dropped on the control thread.
#[allow(dead_code)]
pub(crate) enum Garbage {
    Event(Arc<EventDefinition>),
    Effect(Box<dyn AudioEffect>),
    Name(Arc<str>),
    Stream(StreamHandle),
    Snapshot(Box<crate::Snapshot>),
}

/// Audio-thread half of a Kokoro engine.
///
/// `EngineRenderer` is owned exclusively by one audio thread (or driven
/// synchronously for offline rendering). All method calls are realtime-safe:
/// no allocation, no blocking, no I/O, no logging.
pub struct EngineRenderer {
    config: EngineConfig,
    audio: AudioConfig,
    commands: Consumer<AudioCommand>,
    shared: Arc<EngineShared>,
    garbage: Producer<Garbage>,
    events: Notifications,
    mixer: Mixer,
    voices: Vec<Voice>,
    voice_scratch: AudioBuffer,
    output_scratch: AudioBuffer,
    listener: Listener,
    emitters: Vec<EmitterSlot>,
    rtpcs: Vec<RtpcSlot>,
    retirement_reserve: usize,
    rng: XorShift64,
}

impl EngineRenderer {
    pub(crate) fn new(
        config: EngineConfig,
        commands: Consumer<AudioCommand>,
        shared: Arc<EngineShared>,
        garbage: Producer<Garbage>,
        notifications: Producer<VoiceEvent>,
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
        let retirement_reserve = config.max_voices * (config.max_effects_per_voice + 2);
        Self {
            config,
            audio,
            commands,
            events: Notifications {
                notifications,
                shared: shared.clone(),
            },
            shared,
            garbage,
            mixer,
            voices,
            voice_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            output_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            listener: Listener::default(),
            emitters,
            rtpcs,
            retirement_reserve,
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
    }

    fn process_commands(&mut self) {
        let mut processed = 0u64;
        // Bound both work and ownership transfers. One command can retire all
        // voices; keep a second reserve for voices finishing in this block.
        let budget = self.commands.slots().min(self.config.max_commands);
        for _ in 0..budget {
            if self.garbage.slots() < self.retirement_reserve * 2 + 1 {
                break;
            }
            let Ok(command) = self.commands.pop() else {
                break;
            };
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
            AudioCommand::ApplySnapshot(snapshot) => {
                for entry in &snapshot.buses {
                    let _ = self.mixer.set_bus_volume(entry.bus, entry.volume);
                    let _ = self.mixer.set_bus_mute(entry.bus, entry.muted);
                    let _ = self.mixer.set_bus_solo(entry.bus, entry.solo);
                }
                self.mixer.retain_sends(|source, target| {
                    snapshot
                        .sends
                        .iter()
                        .any(|send| send.source == source && send.target == target)
                });
                for entry in &snapshot.sends {
                    let _ = self
                        .mixer
                        .set_bus_send(entry.source, entry.target, entry.gain);
                }
                for entry in &snapshot.effect_params {
                    self.mixer.set_effect_param_at(
                        entry.bus,
                        entry.index,
                        &entry.param,
                        entry.value,
                    );
                }
                self.push_garbage(Garbage::Snapshot(snapshot));
            }
            AudioCommand::RemoveBusSend { bus, target } => self.mixer.remove_bus_send(bus, target),
            AudioCommand::SetBusEffectParamAt {
                bus,
                index,
                param,
                value,
            } => {
                self.mixer
                    .set_effect_param_at(bus, index, param.as_str(), value);
            }
            AudioCommand::RemoveEmitter(emitter) => {
                let mut position = self.listener.position;
                if let Some(slot) = self
                    .emitters
                    .iter_mut()
                    .find(|slot| slot.active && slot.id == emitter)
                {
                    position = slot.position;
                    slot.active = false;
                }
                for voice in &mut self.voices {
                    if voice.spatial_position == SpatialPosition::Emitter(emitter) {
                        voice.spatial_position = SpatialPosition::Fixed(position);
                    }
                }
            }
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
                    if let Err(effect) = self.voices[index].add_effect(effect) {
                        self.push_garbage(Garbage::Effect(effect));
                        self.events.notify_reason(
                            handle,
                            VoiceEventKind::EffectRejected,
                            Some(VoiceRejectReason::EffectCapacity),
                        );
                    } else {
                        self.events.notify(handle, VoiceEventKind::EffectAdded);
                    }
                } else {
                    self.push_garbage(Garbage::Effect(effect));
                    self.events.notify_reason(
                        handle,
                        VoiceEventKind::EffectRejected,
                        Some(VoiceRejectReason::UnknownVoice),
                    );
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
            AudioCommand::SetRtpc { name, value } => {
                set_rtpc(&mut self.rtpcs, name, value);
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
        let start_sample = scheduled_at.unwrap_or(now).max(now);
        let trigger_time = start_sample;
        // Validate the new source before stopping any existing voice.
        let Some(clip_index) = preselected_clip.filter(|index| *index < event.clips.len()) else {
            self.reject_play(handle, event, stream, VoiceRejectReason::Conditions);
            return;
        };
        let available = match &event.clips[clip_index].asset.source {
            kokoro_assets::AssetSource::Decoded(buffer) => !buffer.is_empty(),
            kokoro_assets::AssetSource::Streaming(_) => {
                stream.as_ref().is_some_and(|s| s.consumer.slots() > 0)
            }
        };
        if !available {
            self.reject_play(handle, event, stream, VoiceRejectReason::SourceUnavailable);
            return;
        }
        if let Some(state) = &event.playback_state {
            let cooldown_frames = ms_to_frames(self.audio.sample_rate, event.cooldown_ms) as u64;
            if (state.triggered.load(Ordering::Relaxed)
                && trigger_time
                    < state
                        .last_trigger
                        .load(Ordering::Relaxed)
                        .saturating_add(cooldown_frames))
                || self.voices.iter().any(|voice| {
                    voice.active
                        && !voice.has_started
                        && voice.event_id == event_id
                        && trigger_time.abs_diff(voice.start_sample) < cooldown_frames
                })
            {
                self.reject_play(handle, event, stream, VoiceRejectReason::Cooldown);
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
                        self.reject_play(handle, event, stream, VoiceRejectReason::Concurrency);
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
                self.reject_play(handle, event, stream, VoiceRejectReason::Priority);
                return;
            };
            if victim_priority <= priority {
                self.deactivate_voice(victim_index, true);
                victim_index
            } else {
                self.reject_play(handle, event, stream, VoiceRejectReason::Priority);
                return;
            }
        };

        let is_streaming = event.clips[clip_index].asset.is_streaming();
        let stream = if is_streaming {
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
        let spatial_enabled = has_position;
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
        self.events.notify(handle, VoiceEventKind::Started);
        self.shared.total_plays.fetch_add(1, Ordering::Relaxed);
    }

    fn reject_play(
        &mut self,
        handle: VoiceHandle,
        event: Arc<EventDefinition>,
        stream: Option<StreamHandle>,
        reason: VoiceRejectReason,
    ) {
        self.events
            .notify_reason(handle, VoiceEventKind::Rejected, Some(reason));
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
        if voice
            .stream
            .as_ref()
            .is_some_and(|s| s.failed.load(Ordering::Acquire))
        {
            self.events
                .notify(voice.handle, VoiceEventKind::StreamFailed);
        }
        self.events.notify(
            voice.handle,
            if stolen {
                VoiceEventKind::Stolen
            } else {
                VoiceEventKind::Finished
            },
        );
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
        if fade_frames == 0 || self.voices[index].paused || !self.voices[index].has_started {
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
        let mut active_count = 0u32;
        for index in 0..self.voices.len() {
            let voice = &mut self.voices[index];
            if !voice.active {
                continue;
            }
            let finished = render_voice(
                voice,
                frames,
                &self.audio,
                &self.listener,
                &self.emitters,
                &self.rtpcs,
                block_start,
                &mut self.voice_scratch,
            );
            let bus = voice.bus;
            if voice.underrun {
                self.shared.stream_underruns.fetch_add(1, Ordering::Relaxed);
            }
            self.mixer.add_to_bus(bus, &self.voice_scratch, frames);
            if finished {
                self.deactivate_voice(index, false);
            } else {
                active_count += 1;
            }
        }
        self.shared
            .active_voices
            .store(active_count, Ordering::Relaxed);
        self.shared
            .peak_voices
            .fetch_max(active_count, Ordering::Relaxed);
    }

    fn push_garbage(&mut self, item: Garbage) {
        // The renderer is the sole writer. If no commands are consumed, each
        // remaining voice can retire only once before the next admission.
        assert!(
            self.garbage.push(item).is_ok(),
            "retirement reserve exhausted"
        );
    }
}

impl Drop for EngineRenderer {
    fn drop(&mut self) {
        self.shared.renderer_alive.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parameters::ShortName;

    #[test]
    fn stalled_stream_cannot_hold_a_stopping_voice() {
        use crate::stream::StreamFrame;
        use std::sync::atomic::AtomicBool;
        let (control, mut renderer) = crate::create_engine(EngineConfig::default()).unwrap();
        let id = control
            .load_asset_bytes_streaming(
                "tone",
                include_bytes!("../../../testdata/tone_440_1s.wav"),
                Some("wav"),
            )
            .unwrap();
        let definition = EventDefinition::new("tone", BusId::MASTER)
            .with_clip(crate::ClipDefinition::new(control.asset(id).unwrap()));
        let event = control.register_event(definition).unwrap();
        let (mut producer, consumer) = rtrb::RingBuffer::new(2);
        for _ in 0..2 {
            producer
                .push(StreamFrame {
                    left: 1.0,
                    right: 1.0,
                })
                .unwrap();
        }
        let stream = StreamHandle {
            id: 1,
            consumer,
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
        };
        renderer.handle_play(
            VoiceHandle(1),
            control.event(event).unwrap(),
            PlayOptions::default(),
            Some(stream),
            Some(0),
            None,
        );
        renderer.render_block(1);
        control.stop_with_fade(VoiceHandle(1), 1.0).unwrap();
        renderer.render_block(47);
        assert_eq!(control.stats().active_voices, 1);
        renderer.render_block(1);
        assert_eq!(control.stats().active_voices, 0);
        assert_eq!(control.stats().stream_underruns, 2);
    }

    struct RequeueEffect(Producer<AudioCommand>);
    impl AudioEffect for RequeueEffect {
        fn name(&self) -> &'static str {
            "requeue"
        }
        fn prepare(&mut self, _: &AudioConfig) {}
        fn process(&mut self, _: &mut AudioBuffer, _: usize) {}
        fn reset(&mut self) {}
        fn set_param(&mut self, _: &str, _: f32) -> bool {
            let _ = self.0.push(AudioCommand::SetBusEffectParamAt {
                bus: BusId::MASTER,
                index: 0,
                param: ShortName::new("again").unwrap(),
                value: 1.0,
            });
            true
        }
    }

    #[test]
    fn command_batch_is_bounded_even_when_each_command_replenishes_the_queue() {
        let (control, mut renderer) = crate::create_engine(EngineConfig::default()).unwrap();
        let (mut producer, consumer) = rtrb::RingBuffer::new(8);
        assert!(
            producer
                .push(AudioCommand::SetBusEffectParamAt {
                    bus: BusId::MASTER,
                    index: 0,
                    param: ShortName::new("again").unwrap(),
                    value: 1.0,
                })
                .is_ok()
        );
        control
            .add_bus_effect(BusId::MASTER, Box::new(RequeueEffect(producer)))
            .unwrap();
        renderer.render_block(1);
        renderer.commands = consumer;
        let before = control.stats().commands_processed;
        renderer.render_block(1);
        assert_eq!(control.stats().commands_processed - before, 1);
        assert_eq!(renderer.commands.slots(), 1);
        assert_eq!(control.sample_position(), 2);
    }
}
