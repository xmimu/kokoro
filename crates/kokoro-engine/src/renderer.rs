use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use kokoro_dsp::AudioEffect;
use kokoro_mixer::{Mixer, MixerConfig};
use kokoro_spatial::Listener;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, VoiceHandle, ms_to_frames};
use rtrb::{Consumer, Producer};

use crate::command::{AudioCommand, PlayOptions};
use crate::config::EngineConfig;
use crate::event::{LoopMode, RegisteredEvent};
use crate::parameters::{RtpcSlot, eval_rtpc_bindings, set_rtpc};
use crate::plan::LogicPlanMailbox;
use crate::rng::XorShift64;
use crate::shared::{EngineShared, Notification, Notifications, VoiceEventKind, VoiceRejectReason};
use crate::stream::StreamHandle;
use crate::voice::{EmitterSlot, SpatialPosition, Voice, VoiceInit, render_voice};
use crate::{InstanceState, instance::InstanceData};
use crate::{LatePolicy, logic};

/// Objects that must be dropped on the control thread.
#[allow(dead_code)]
pub(crate) enum Garbage {
    Mix(Box<crate::control::mix::MixUpdate>),
    Poses(Box<[(EmitterId, [f32; 3])]>),
    Event(Arc<RegisteredEvent>),
    Instance(Box<InstanceData>),
    Effect(Box<dyn AudioEffect>),
    Name(Arc<str>),
    Stream(StreamHandle),
    Snapshot(Box<crate::Snapshot>),
}

/// Audio-thread half of a Kokoro engine.
///
/// `EngineRenderer` is owned exclusively by one audio thread (or driven
/// synchronously for offline rendering). Only the explicit offline entry point
/// may wait for decoding. Destroy the renderer outside the callback.
pub struct EngineRenderer {
    config: EngineConfig,
    audio: AudioConfig,
    commands: Consumer<AudioCommand>,
    // Only used on destruction, never while rendering.
    submission: Arc<Mutex<Producer<AudioCommand>>>,
    shared: Arc<EngineShared>,
    logic_plan: Arc<LogicPlanMailbox>,
    adopted_plan_version: u64,
    object_version: u64,
    route_version: u64,
    garbage: Producer<Garbage>,
    events: Notifications,
    mixer: Mixer,
    voices: Vec<Voice>,
    // [0, R) renders, [R, L) holds virtual loops, [L, 2L) stages starts.
    pending_start: usize,
    virtual_count: usize,
    pending_count: usize,
    starts: Vec<(u64, VoiceHandle, usize)>,
    segment_scratch: AudioBuffer,
    // (peak, sum of segment mean squares weighted by segment duration)
    block_meters: Vec<(f32, f64)>,
    voice_scratch: AudioBuffer,
    output_scratch: AudioBuffer,
    listener: Listener,
    attenuation_position: Option<[f32; 3]>,
    emitters: Vec<EmitterSlot>,
    rtpcs: Vec<RtpcSlot>,
    retirement_reserve: usize,
    rng: XorShift64,
}

impl EngineRenderer {
    pub(crate) fn new(
        config: EngineConfig,
        commands: Consumer<AudioCommand>,
        submission: Arc<Mutex<Producer<AudioCommand>>>,
        shared: Arc<EngineShared>,
        logic_plan: Arc<LogicPlanMailbox>,
        garbage: Producer<Garbage>,
        notifications: Producer<Notification>,
    ) -> Self {
        let audio = config.audio;
        let mixer = Mixer::new(MixerConfig {
            audio,
            max_buses: config.max_buses,
            max_effects_per_bus: config.max_effects_per_bus,
            max_sends_per_bus: config.max_sends_per_bus,
        });
        let pending_start = shared
            .management
            .as_ref()
            .map_or(config.max_voices, |m| m.max_logical_voices);
        let voices = (0..pending_start * 2)
            .map(|_| Voice::inactive(audio.sample_rate, config.max_effects_per_voice))
            .collect();
        let emitters = (0..config.max_emitters.max(1))
            .map(|_| EmitterSlot::new())
            .collect();
        let rtpcs = vec![RtpcSlot::default(); config.max_rtpcs];
        let retirement_reserve = config
            .clone()
            .with_max_voices(pending_start)
            .retirement_reserve();
        Self {
            starts: Vec::with_capacity(pending_start),
            pending_start,
            virtual_count: 0,
            block_meters: vec![(0., 0.); config.max_buses],
            config,
            audio,
            commands,
            submission,
            events: Notifications {
                notifications,
                shared: shared.clone(),
            },
            shared,
            logic_plan,
            adopted_plan_version: 0,
            object_version: 0,
            route_version: 0,
            garbage,
            mixer,
            voices,
            pending_count: 0,
            segment_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            voice_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            output_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            listener: Listener::default(),
            attenuation_position: None,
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
        self.render_planar_impl::<false>(out);
    }

    /// For non-realtime export only. Waits for streaming input without advancing
    /// the sample clock. Never call this from a device callback.
    pub fn render_planar_offline(&mut self, out: &mut AudioBuffer) {
        self.render_planar_impl::<true>(out);
    }

    fn render_planar_impl<const OFFLINE: bool>(&mut self, out: &mut AudioBuffer) {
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
            self.render_block_impl::<OFFLINE>(chunk);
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
        self.render_block_impl::<false>(frames);
    }

    fn render_block_impl<const OFFLINE: bool>(&mut self, frames: usize) {
        let frames = frames.min(self.audio.max_block_size);
        if frames == 0 {
            return;
        }

        self.process_commands::<OFFLINE>();
        let block_start = self.shared.sample_position.load(Ordering::Relaxed);
        self.adopt_logic_plan(block_start);
        let first = self.pending_start;
        if self.pending_count > 0 {
            if OFFLINE {
                for voice in &self.voices[first..] {
                    if voice.active
                        && !voice.paused
                        && voice.start_sample < block_start + frames as u64
                        && let Some(stream) = &voice.stream
                    {
                        stream.wait_for_prefill();
                    }
                }
            }
            let missed = logic::collect_starts(
                &mut self.voices[first..],
                block_start,
                block_start + frames as u64,
                &mut self.starts,
            );
            if missed != 0 {
                self.shared.late_plays.fetch_add(missed, Ordering::Relaxed);
            }
        }

        let mut offset = 0;
        while offset < frames {
            let now = block_start + offset as u64;
            let mut count = frames - offset;
            if let Some(&(at, _, index)) = self.starts.last() {
                if at <= now {
                    self.starts.pop();
                    self.activate_scheduled(first + index, now);
                    continue;
                }
                count = (at - now) as usize;
            }
            if self.shared.management.is_some() {
                self.virtualize_quiet_loops();
            }
            if self.virtual_count > 0 {
                self.restore_loops();
                if self.virtual_count > 0 {
                    for voice in &self.voices[..self.config.max_voices] {
                        count = voice.render_span(count);
                    }
                }
            }
            self.mixer.begin_block(count);
            self.render_voices::<OFFLINE>(count, now);
            if count == frames {
                self.mixer.process(count, &mut self.output_scratch);
            } else {
                self.mixer.process(count, &mut self.segment_scratch);
                self.output_scratch
                    .copy_prefix_into_at(offset, &self.segment_scratch, count);
            }
            for index in 0..self.mixer.active_bus_count() {
                let Some(mut level) = self.mixer.meter(BusId(index as u32)) else {
                    continue;
                };
                if count != frames {
                    let (peak, power) = &mut self.block_meters[index];
                    if offset == 0 {
                        *peak = 0.;
                        *power = 0.;
                    }
                    *peak = peak.max(level.peak);
                    *power += f64::from(level.rms).powi(2) * count as f64;
                    if offset + count < frames {
                        continue;
                    }
                    level.peak = *peak;
                    level.rms = (*power / frames as f64).sqrt() as f32;
                }
                let bits = (u64::from(level.peak.to_bits()) << 32) | u64::from(level.rms.to_bits());
                self.shared.meters[index].store(bits, Ordering::Relaxed);
            }
            offset += count;
        }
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
        self.shared
            .scheduled_voices
            .store(self.pending_count as u32, Ordering::Relaxed);
        self.shared.publish();
    }

    fn process_commands<const OFFLINE: bool>(&mut self) {
        let mut processed = 0u64;
        // Bound both work and ownership transfers. One command can retire all
        // voices; keep a second reserve for voices finishing in this block.
        let budget = self
            .commands
            .slots()
            .min(self.config.max_commands + self.config.lifecycle_reserve());
        for _ in 0..budget {
            if self.garbage.slots() < self.retirement_reserve * 2 + 1 {
                break;
            }
            let Ok(command) = self.commands.pop() else {
                break;
            };
            self.shared.pending_commands.fetch_sub(1, Ordering::Relaxed);
            // During export decoder timing must not let a later immediate play
            // overtake a scoped stream. Future starts wait only when due.
            if OFFLINE
                && let AudioCommand::Play {
                    stream: Some(stream),
                    scheduled_at: None,
                    ..
                } = &command
            {
                stream.wait_for_prefill();
            }
            processed += 1;
            self.handle_command(command);
        }
        if processed > 0 {
            self.shared
                .commands_processed
                .fetch_add(processed, Ordering::Relaxed);
        }
    }

    /// Adopts the newest complete logic plan at a block boundary. Any stale
    /// snapshot, version mismatch or budget overflow leaves the previous
    /// choices in effect until a later complete plan validates.
    fn adopt_logic_plan(&mut self, now: u64) {
        if self.logic_plan.latest_version() == self.adopted_plan_version {
            return;
        }
        let plan = self.logic_plan.read_render();
        let version = plan.version();
        if version == self.adopted_plan_version {
            return;
        }
        let budget = self.voices.len();
        if !plan.complete()
            || plan.len() > budget
            || plan.object_version() != self.object_version
            || plan.route_version() != self.route_version
        {
            return;
        }
        let mut deferred = false;
        for index in 0..plan.len() {
            let Some(entry) = plan.entry(index) else {
                break;
            };
            if entry.effective_at > now {
                deferred = true;
                continue;
            }
            let Some(voice) = self
                .voices
                .iter_mut()
                .find(|voice| voice.active && voice.handle == entry.handle)
            else {
                continue;
            };
            let Some(ctx) = &voice.instance else {
                continue;
            };
            if ctx.ticket.id != entry.instance
                || ctx.ticket.generation != entry.generation
                || ctx.ticket.state().is_terminal()
            {
                continue;
            }
            voice.priority = entry.priority;
        }
        if !deferred {
            self.adopted_plan_version = version;
        }
    }

    fn handle_command(&mut self, command: AudioCommand) {
        if command.changes_objects() {
            self.object_version = self.object_version.wrapping_add(1);
        }
        if command.changes_routes() {
            self.route_version = self.route_version.wrapping_add(1);
        }
        match command {
            AudioCommand::SetAttenuationPosition(position) => self.attenuation_position = position,
            AudioCommand::EmitterBatch(updates) => {
                for &(id, p) in updates.iter() {
                    self.set_emitter_position(id, p);
                }
                self.push_garbage(Garbage::Poses(updates));
            }
            AudioCommand::SetUserGain(bus, gain) => {
                let _ = self.mixer.set_user_gain(bus, gain);
            }
            AudioCommand::SetMix(update) => {
                for &(id, gain) in &update.gains {
                    let _ = self.mixer.set_mix_gain(id, gain, update.fade_ms);
                }
                self.push_garbage(Garbage::Mix(update));
            }
            AudioCommand::DestroyObject(id) => {
                for i in 0..self.voices.len() {
                    if self.voices[i]
                        .instance
                        .as_ref()
                        .is_some_and(|v| v.ticket.object == id)
                    {
                        self.stop_voice(i, Some(0.0));
                    }
                }
            }
            AudioCommand::StopInstance(id) => {
                for i in 0..self.voices.len() {
                    if self.voices[i]
                        .instance
                        .as_ref()
                        .is_some_and(|v| v.ticket.id == id)
                    {
                        self.stop_voice(i, None);
                    }
                }
            }
            AudioCommand::ObjectImportance(id, bias) => {
                for v in &mut self.voices {
                    if let Some(ctx) = &mut v.instance
                        && ctx.ticket.object == id
                    {
                        ctx.importance = bias;
                        v.priority =
                            (i32::from(v.base_priority) + i32::from(bias)).clamp(0, 255) as u8;
                    }
                }
            }
            AudioCommand::ObjectRtpc(id, name, value) => {
                for ctx in self
                    .voices
                    .iter_mut()
                    .filter_map(|v| v.instance.as_mut())
                    .filter(|v| v.ticket.object == id)
                {
                    ctx.update(name, value, false);
                }
            }
            AudioCommand::InstanceRtpc(id, name, value) => {
                for ctx in self
                    .voices
                    .iter_mut()
                    .filter_map(|v| v.instance.as_mut())
                    .filter(|v| v.ticket.id == id)
                {
                    ctx.update(name, value, true);
                }
            }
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
                instance,
                options,
                stream,
                preselected_clip,
                scheduled_at,
                late,
            } => self.handle_play(
                handle,
                event,
                options,
                stream,
                preselected_clip,
                scheduled_at.map(|at| (at, late)),
                instance,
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
                    if let Some(stream) = &voice.stream {
                        stream.set_paused(paused);
                    }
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
                            self.voices[index].instance.as_deref(),
                            VoiceEventKind::EffectRejected,
                            Some(VoiceRejectReason::EffectCapacity),
                        );
                    } else {
                        self.events
                            .notify(&self.voices[index], VoiceEventKind::EffectAdded);
                    }
                } else {
                    self.push_garbage(Garbage::Effect(effect));
                    self.events.notify_reason(
                        handle,
                        None,
                        VoiceEventKind::EffectRejected,
                        Some(VoiceRejectReason::UnknownVoice),
                    );
                }
            }
            AudioCommand::SeekStream { handle, stream } => {
                if let Some(index) = self.find_voice(handle) {
                    stream.set_paused(self.voices[index].paused);
                    if let Some(old) = self.voices[index].stream.replace(stream) {
                        if old.failed.load(Ordering::Acquire) {
                            self.events
                                .notify(&self.voices[index], VoiceEventKind::StreamFailed);
                        }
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

    #[allow(clippy::too_many_arguments)]
    fn handle_play(
        &mut self,
        handle: VoiceHandle,
        event: Arc<RegisteredEvent>,
        options: PlayOptions,
        stream: Option<StreamHandle>,
        preselected_clip: Option<usize>,
        scheduled_at: Option<(u64, LatePolicy)>,
        instance: Option<Box<InstanceData>>,
    ) {
        let base_priority = options.priority.unwrap_or(event.priority);
        let priority = (i32::from(base_priority)
            + instance.as_ref().map_or(0, |v| i32::from(v.importance)))
        .clamp(0, 255) as u8;
        let now = self.shared.sample_position.load(Ordering::Relaxed);
        let start_sample = scheduled_at.map_or(now, |(at, _)| at);
        // Validate the new source before stopping any existing voice.
        let Some(clip_index) = preselected_clip.filter(|index| *index < event.clips.len()) else {
            self.reject_play(
                handle,
                event,
                stream,
                instance,
                VoiceRejectReason::Conditions,
            );
            return;
        };
        let preparing = instance.is_some() && stream.as_ref().is_some_and(StreamHandle::preparing);
        let pending = scheduled_at.is_some() || preparing;
        let available = match &event.clips[clip_index].asset.source {
            kokoro_assets::AssetSource::Decoded(buffer) => !buffer.is_empty(),
            kokoro_assets::AssetSource::Streaming(_) => {
                preparing
                    || stream.as_ref().is_some_and(|s| {
                        !s.failed.load(Ordering::Acquire) && s.consumer.slots() > 0
                    })
            }
        };
        if !available {
            self.reject_play(
                handle,
                event,
                stream,
                instance,
                VoiceRejectReason::SourceUnavailable,
            );
            return;
        }
        let real = self.pending_start;
        let slot = if pending {
            if self.shared.management.is_some() && self.logical_full() {
                return self.reject_play(
                    handle,
                    event,
                    stream,
                    instance,
                    VoiceRejectReason::LogicalCapacity,
                );
            }
            let Some(i) = self.voices[real..].iter().position(|v| !v.active) else {
                return self.reject_play(
                    handle,
                    event,
                    stream,
                    instance,
                    VoiceRejectReason::ScheduleCapacity,
                );
            };
            real + i
        } else {
            match self.admission(&event, clip_index, priority, now, false) {
                Ok(plan) => self.commit_slot(plan),
                Err(reason) => return self.reject_play(handle, event, stream, instance, reason),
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
            eval_rtpc_bindings(&event.rtpc_bindings, &self.rtpcs, instance.as_deref());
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
            instance,
            base_priority,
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
            fade_in_frames: clamp_u32(ms_to_frames(sample_rate, event.fade_in_ms)).max(
                if self.shared.management.is_some() {
                    clamp_u32(ms_to_frames(sample_rate, 5.0))
                } else {
                    0
                },
            ),
            default_fade_out_frames: clamp_u32(ms_to_frames(sample_rate, event.fade_out_ms)),
            sample_rate,
            loop_start,
            loop_end,
            start_sample,
            stream,
            event,
        };
        self.voices[slot].activate(init);
        if pending {
            if let Some(ctx) = &self.voices[slot].instance {
                ctx.ticket.transition(InstanceState::Scheduled);
            }
            self.voices[slot].late = scheduled_at.map(|(_, policy)| policy);
            self.pending_count += 1;
            self.events
                .notify(&self.voices[slot], VoiceEventKind::Scheduled);
        } else {
            self.start_admitted(slot, now);
        }
    }

    fn logical_full(&self) -> bool {
        self.pending_count
            + self.virtual_count
            + self.voices[..self.config.max_voices]
                .iter()
                .filter(|v| v.active)
                .count()
            >= self.pending_start
    }

    fn admission(
        &self,
        event: &RegisteredEvent,
        clip: usize,
        priority: u8,
        now: u64,
        scheduled: bool,
    ) -> Result<Admission, VoiceRejectReason> {
        let real = self.config.max_voices;
        let admitted = &self.voices[..self.pending_start];
        let replace = logic::replacement(admitted, event, now, self.audio.sample_rate)?;
        if let Some(slot) = replace.filter(|&i| i < real) {
            return Ok(Admission {
                slot,
                replace,
                park: None,
            });
        }
        let managed = self.shared.management.is_some();
        if managed && !scheduled && replace.is_none() && self.logical_full() {
            return Err(VoiceRejectReason::LogicalCapacity);
        }
        let virtual_slot = || {
            replace
                .or_else(|| {
                    admitted[real..]
                        .iter()
                        .position(|v| !v.active)
                        .map(|i| real + i)
                })
                .ok_or(VoiceRejectReason::LogicalCapacity)
        };
        let group_limit = managed.then(|| event.voice_group).flatten().and_then(|id| {
            self.shared
                .management
                .as_ref()?
                .groups
                .iter()
                .find(|group| group.id == id)
                .map(|group| group.max_real_voices)
        });
        let group_count = |id: u32| {
            admitted[..real]
                .iter()
                .enumerate()
                .filter(|(index, voice)| {
                    Some(*index) != replace
                        && voice.active
                        && voice
                            .event
                            .as_ref()
                            .is_some_and(|e| e.voice_group == Some(id))
                })
                .count()
        };
        let group_full = event
            .voice_group
            .zip(group_limit)
            .is_some_and(|(id, limit)| group_count(id) >= limit);
        if group_full && event.loop_mode != LoopMode::Loop {
            return Err(VoiceRejectReason::Priority);
        }

        let mut best: Option<usize> = None;
        for index in 0..real {
            let voice = &admitted[index];
            let eligible = if Some(index) == replace {
                true
            } else if !voice.active {
                !group_full
            } else if voice.priority > priority {
                false
            } else if !managed {
                true
            } else {
                voice
                    .event
                    .as_ref()
                    .and_then(|e| e.voice_group)
                    .is_none_or(|group| {
                        let limit = self
                            .shared
                            .management
                            .as_ref()
                            .and_then(|m| m.groups.iter().find(|g| g.id == group))
                            .map(|g| g.max_real_voices);
                        limit.is_none_or(|limit| group_count(group).saturating_sub(1) < limit)
                    })
            };
            if eligible
                && best.is_none_or(
                    |best_index| match (voice.active, admitted[best_index].active) {
                        (false, true) => true,
                        (true, false) => false,
                        _ => {
                            self.compare_voices(voice, &admitted[best_index])
                                == std::cmp::Ordering::Less
                        }
                    },
                )
            {
                best = Some(index);
            }
        }
        if let Some(slot) = best {
            let victim = &admitted[slot];
            let park = managed && victim.active && victim.can_virtualize();
            if park {
                return Ok(Admission {
                    slot,
                    replace,
                    park: Some(virtual_slot()?),
                });
            }
            return Ok(Admission {
                slot,
                replace,
                park: None,
            });
        }
        if managed && event.loop_mode == LoopMode::Loop && !event.clips[clip].asset.is_streaming() {
            return Ok(Admission {
                slot: virtual_slot()?,
                replace,
                park: None,
            });
        }
        Err(VoiceRejectReason::Priority)
    }

    fn commit_slot(&mut self, plan: Admission) -> usize {
        if let Some(index) = plan.replace {
            self.deactivate_voice(index, true);
        }
        if let Some(dest) = plan.park {
            self.voices.swap(plan.slot, dest);
            self.virtual_count += 1;
            self.events
                .notify(&self.voices[dest], VoiceEventKind::Virtualized);
        } else if self.voices[plan.slot].active {
            self.deactivate_voice(plan.slot, true);
        }
        plan.slot
    }

    fn restore_loops(&mut self) {
        let real = self.config.max_voices;
        while self.virtual_count > 0 {
            let Some(slot) = self.voices[..real].iter().position(|v| !v.active) else {
                break;
            };
            let Some((offset, _)) = self.voices[real..self.pending_start]
                .iter()
                .enumerate()
                .filter(|(_, v)| v.active && !v.paused && self.eligible_to_realize(v))
                .min_by(|(_, a), (_, b)| self.compare_voices(a, b))
            else {
                break;
            };
            self.voices.swap(slot, real + offset);
            self.virtual_count -= 1;
            self.voices[slot].restart(ms_to_frames(self.audio.sample_rate, 5.0) as u32);
            self.events
                .notify(&self.voices[slot], VoiceEventKind::Realized);
        }
    }

    fn estimated_gain(&self, voice: &Voice) -> f32 {
        let Some(event) = &voice.event else {
            return 0.0;
        };
        let (rtpc_gain, _, _) =
            eval_rtpc_bindings(&event.rtpc_bindings, &self.rtpcs, voice.instance.as_deref());
        let mut gain =
            voice.base_gain * voice.volume.current().max(voice.volume.target()) * rtpc_gain;
        if voice.spatial_enabled {
            let position = match voice.spatial_position {
                SpatialPosition::Fixed(p) => p,
                SpatialPosition::Emitter(id) => self
                    .emitters
                    .iter()
                    .find(|e| e.active && e.id == id)
                    .map_or(self.listener.position, |e| e.position),
                SpatialPosition::None => self.listener.position,
            };
            gain *= kokoro_spatial::spatialize_from(
                &self.listener,
                self.attenuation_position.unwrap_or(self.listener.position),
                position,
                &event.spatial.config,
            )
            .gain;
        }
        gain.max(0.0)
    }

    fn eligible_to_realize(&self, voice: &Voice) -> bool {
        let Some(management) = &self.shared.management else {
            return true;
        };
        let gain = self.estimated_gain(voice);
        if gain <= 0.0 || 20.0 * gain.log10() < management.realize_above_db {
            return false;
        }
        if let Some(group) = voice.event.as_ref().and_then(|e| e.voice_group)
            && let Some(budget) = management.groups.iter().find(|b| b.id == group)
            && self.voices[..self.config.max_voices]
                .iter()
                .filter(|v| {
                    v.active
                        && v.event
                            .as_ref()
                            .is_some_and(|e| e.voice_group == Some(group))
                })
                .count()
                >= budget.max_real_voices
        {
            return false;
        }
        true
    }

    fn compare_voices(&self, a: &Voice, b: &Voice) -> std::cmp::Ordering {
        b.priority
            .cmp(&a.priority)
            .then_with(|| self.estimated_gain(b).total_cmp(&self.estimated_gain(a)))
            .then_with(|| b.has_started.cmp(&a.has_started))
            .then_with(|| a.handle.cmp(&b.handle))
    }

    fn virtualize_quiet_loops(&mut self) {
        let Some(management) = &self.shared.management else {
            return;
        };
        let threshold = management.virtualize_below_db;
        let Some(index) = (0..self.config.max_voices)
            .filter(|&index| self.voices[index].active && self.voices[index].can_virtualize())
            .filter(|&index| {
                let gain = self.estimated_gain(&self.voices[index]);
                gain <= 0.0 || 20.0 * gain.log10() <= threshold
            })
            .min_by(|&a, &b| self.compare_voices(&self.voices[a], &self.voices[b]))
        else {
            return;
        };
        let Some(destination) =
            (self.config.max_voices..self.pending_start).find(|&i| !self.voices[i].active)
        else {
            return;
        };
        self.voices.swap(index, destination);
        self.virtual_count += 1;
        self.events
            .notify(&self.voices[destination], VoiceEventKind::Virtualized);
    }

    fn start_admitted(&mut self, index: usize, now: u64) {
        let voice = &mut self.voices[index];
        voice.start_sample = now;
        // A later command may steal this slot before the first sample is mixed.
        if let Some(state) = &voice.event.as_ref().expect("admitted event").playback_state {
            state.last_trigger.store(now, Ordering::Relaxed);
            state.triggered.store(true, Ordering::Relaxed);
        }
        if let Some(ctx) = &voice.instance {
            ctx.ticket.transition(InstanceState::Playing);
        }
        self.events.notify(voice, VoiceEventKind::Started);
        if index >= self.config.max_voices && index < self.pending_start {
            self.virtual_count += 1;
            self.events.notify(voice, VoiceEventKind::Virtualized);
        }
        self.shared.total_plays.fetch_add(1, Ordering::Relaxed);
    }

    fn activate_scheduled(&mut self, index: usize, now: u64) {
        let voice = &self.voices[index];
        let handle = voice.handle;
        let event = voice.event.as_ref().expect("pending event");
        // Assess lateness when the source can actually start, including after
        // Pause/Resume or asynchronous prefill. Check EOF before any steal.
        let elapsed = now.saturating_sub(voice.start_sample);
        let mut cursor = None;
        if elapsed > 0
            && let Some(policy) = voice.late
        {
            self.shared.late_plays.fetch_add(1, Ordering::Relaxed);
            if policy == LatePolicy::CatchUp {
                let (_, pitch, _) = eval_rtpc_bindings(
                    &event.rtpc_bindings,
                    &self.rtpcs,
                    voice.instance.as_deref(),
                );
                cursor = Some(
                    elapsed as f64
                        * (voice.base_pitch * voice.pitch_factor * pitch).clamp(0.01, 16.0) as f64,
                );
            }
        }
        let admission = if voice.stream.as_ref().is_some_and(|s| {
            s.failed.load(Ordering::Acquire)
                || (s.finished.load(Ordering::Acquire) && s.consumer.slots() == 0)
        }) {
            Err(VoiceRejectReason::SourceUnavailable)
        } else if cursor.is_some_and(|pos| {
            event.loop_mode == LoopMode::Once
                && pos >= event.clips[voice.clip_index].asset.frames() as f64
        }) || voice.late == Some(LatePolicy::Skip)
            && (now > voice.start_sample
                || voice.stream.as_ref().is_some_and(StreamHandle::preparing))
        {
            Err(VoiceRejectReason::MissedStart)
        } else {
            self.admission(event, voice.clip_index, voice.priority, now, true)
        };
        match admission {
            Ok(plan) => {
                let target = self.commit_slot(plan);
                if let Some(cursor) = cursor {
                    self.voices[index].catch_up(cursor, elapsed);
                }
                self.voices.swap(index, target);
                self.pending_count -= 1;
                self.start_admitted(target, now);
            }
            Err(reason) => {
                self.shared.rejected_plays.fetch_add(1, Ordering::Relaxed);
                if let Some(ctx) = &self.voices[index].instance {
                    ctx.ticket.reject_with(reason);
                }
                self.events.notify_reason(
                    handle,
                    voice.instance.as_deref(),
                    VoiceEventKind::Rejected,
                    Some(reason),
                );
                self.retire(index);
            }
        }
    }

    fn reject_play(
        &mut self,
        handle: VoiceHandle,
        event: Arc<RegisteredEvent>,
        stream: Option<StreamHandle>,
        instance: Option<Box<InstanceData>>,
        reason: VoiceRejectReason,
    ) {
        if let Some(ctx) = &instance {
            ctx.ticket.reject_with(reason);
        }
        self.events.notify_reason(
            handle,
            instance.as_deref(),
            VoiceEventKind::Rejected,
            Some(reason),
        );
        if let Some(ctx) = instance {
            self.push_garbage(Garbage::Instance(ctx));
        }
        self.shared.rejected_plays.fetch_add(1, Ordering::Relaxed);
        if let Some(stream) = stream {
            self.push_garbage(Garbage::Stream(stream));
        }
        self.push_garbage(Garbage::Event(event));
    }

    fn deactivate_voice(&mut self, index: usize, stolen: bool) {
        let voice = &self.voices[index];
        if !voice.active {
            return;
        }
        if index >= self.pending_start {
            if let Some(ctx) = &voice.instance {
                ctx.ticket.transition(InstanceState::Cancelled);
            }
            self.events.notify(voice, VoiceEventKind::Cancelled);
            self.retire(index);
            return;
        }
        if voice
            .stream
            .as_ref()
            .is_some_and(|s| s.failed.load(Ordering::Acquire))
        {
            self.events.notify(voice, VoiceEventKind::StreamFailed);
        }
        let (state, kind) = if stolen {
            self.shared.stolen_voices.fetch_add(1, Ordering::Relaxed);
            (InstanceState::Stolen, VoiceEventKind::Stolen)
        } else {
            self.shared.completed_voices.fetch_add(1, Ordering::Relaxed);
            (InstanceState::Finished, VoiceEventKind::Finished)
        };
        // A concurrent poller must already see the corresponding ticket state.
        if let Some(ctx) = &voice.instance {
            ctx.ticket.transition(state);
        }
        self.events.notify(voice, kind);
        self.retire(index);
    }

    fn retire(&mut self, index: usize) {
        if index >= self.pending_start {
            self.pending_count -= 1;
        } else if index >= self.config.max_voices {
            self.virtual_count -= 1;
        }
        let voice = &mut self.voices[index];
        voice.active = false;
        let stream = voice.stream.take();
        let event = voice.event.take();
        if let Some(ctx) = voice.instance.take() {
            self.push_garbage(Garbage::Instance(ctx));
        }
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
        if index >= self.config.max_voices
            || fade_frames == 0
            || self.voices[index].paused
            || !self.voices[index].has_started
        {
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

    fn render_voices<const OFFLINE: bool>(&mut self, frames: usize, block_start: u64) {
        let mut active_count = (self.pending_count + self.virtual_count) as u32;
        self.shared
            .virtual_voices
            .store(self.virtual_count as u32, Ordering::Relaxed);
        let mut finished_count = 0;
        for index in 0..self.config.max_voices {
            let voice = &mut self.voices[index];
            if !voice.active {
                continue;
            }
            let finished = render_voice::<OFFLINE>(
                voice,
                frames,
                &self.audio,
                &self.listener,
                self.attenuation_position.unwrap_or(self.listener.position),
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
                finished_count += 1;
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
            .fetch_max(active_count + finished_count, Ordering::Relaxed);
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

struct Admission {
    slot: usize,
    replace: Option<usize>,
    park: Option<usize>,
}

impl Drop for EngineRenderer {
    fn drop(&mut self) {
        {
            // Wait for any in-flight publisher. Release the guard before running
            // user destructors, which can themselves submit commands.
            let _guard = self.submission.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.renderer_alive.store(false, Ordering::Release);
        }
        // A control handle can outlive its renderer. Release queued instance
        // tickets now, even if the producer end remains alive.
        while let Ok(command) = self.commands.pop() {
            self.shared.pending_commands.fetch_sub(1, Ordering::Relaxed);
            drop(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parameters::ShortName;

    #[test]
    fn resume_refills_a_parked_decoder_before_the_next_callback() {
        use std::time::{Duration, Instant};
        let (c, mut r) =
            crate::create_engine(EngineConfig::default().with_max_commands(1)).unwrap();
        let id = c
            .load_asset_bytes_streaming(
                "tone",
                include_bytes!("../../../testdata/tone_440_1s.wav"),
                Some("wav"),
            )
            .unwrap();
        c.register_event(
            crate::EventDefinition::new("tone", BusId::MASTER)
                .with_clip(crate::ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
        let voice = c.play_event("tone").unwrap();
        r.render_block(1);
        c.pause(voice).unwrap();
        r.render_block(1);
        // Simulate low water at the pause boundary. No output commands may
        // be consumed while waiting for the decoder to refill the ring.
        let stream = r.voices[0].stream.as_mut().unwrap();
        while stream.consumer.pop().is_ok() {}
        c.set_voice_pitch(voice, 16.).unwrap();
        assert!(matches!(
            c.resume(voice),
            Err(crate::EngineError::CommandQueueFull)
        ));
        assert!(stream.flags.parked());
        r.render_block(1);
        c.resume(voice).unwrap();
        let stream = r.voices[0].stream.as_ref().unwrap();
        assert!(!stream.flags.parked());
        let deadline = Instant::now() + Duration::from_secs(1);
        while stream.preparing() {
            assert!(
                Instant::now() < deadline,
                "decoder stayed parked until the next render"
            );
            std::thread::yield_now();
        }
        assert!(r.voices[0].paused);
        r.render_block(64);
        assert!(!r.voices[0].paused);
        assert_eq!(c.stats().stream_underruns, 0);
        c.pause(voice).unwrap();
        assert!(!r.voices[0].stream.as_ref().unwrap().flags.parked());
        r.render_block(1);
        assert!(r.voices[0].stream.as_ref().unwrap().flags.parked());
    }

    #[test]
    fn seek_reports_failure_of_the_replaced_stream_once() {
        let (c, mut r) = crate::create_engine(EngineConfig::default()).unwrap();
        let id = c
            .load_asset_bytes_streaming(
                "tone",
                include_bytes!("../../../testdata/tone_440_1s.wav"),
                Some("wav"),
            )
            .unwrap();
        c.register_event(
            crate::EventDefinition::new("tone", BusId::MASTER)
                .with_clip(crate::ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
        let voice = c.play_event("tone").unwrap();
        r.render_block(1);
        r.voices[0]
            .stream
            .as_ref()
            .unwrap()
            .failed
            .store(true, Ordering::Release);
        c.seek_voice(voice, 0.).unwrap();
        c.stop_immediately(voice).unwrap();
        r.render_block(1);
        assert_eq!(
            std::iter::from_fn(|| c.poll_voice_event())
                .map(|e| e.kind)
                .collect::<Vec<_>>(),
            [
                VoiceEventKind::Started,
                VoiceEventKind::StreamFailed,
                VoiceEventKind::Finished
            ]
        );
    }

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
        let definition = crate::EventDefinition::new("tone", BusId::MASTER)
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
            flags: Default::default(),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
        };
        renderer.handle_play(
            VoiceHandle(1),
            control.registered_event(event).unwrap(),
            PlayOptions::default(),
            Some(stream),
            Some(0),
            None,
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

    fn plan_entry(
        instance: &crate::EventInstance,
        priority: u8,
        effective_at: u64,
    ) -> crate::plan::LogicPlanEntry {
        crate::plan::LogicPlanEntry {
            instance: instance.id,
            generation: instance.generation,
            handle: instance.voice,
            priority,
            effective_at,
        }
    }

    #[test]
    fn logic_plan_adoption_updates_priority_and_retries_stale_versions() {
        let (control, mut renderer) = crate::create_engine(EngineConfig::default()).unwrap();
        let actor = control.create_audio_object().unwrap();
        control
            .register_event(
                crate::EventDefinition::new("tone", BusId::MASTER)
                    .with_clip(crate::ClipDefinition::new(
                        control
                            .asset(
                                control
                                    .load_asset_bytes(
                                        "tone",
                                        include_bytes!("../../../testdata/tone_440_1s.wav"),
                                        Some("wav"),
                                    )
                                    .unwrap(),
                            )
                            .unwrap(),
                    ))
                    .with_priority(10)
                    .with_fades(0., 0.),
            )
            .unwrap();
        let instance = control
            .post_event("tone", actor, crate::EventParameters::default())
            .unwrap();
        renderer.render_block(16);
        assert_eq!(renderer.voices[0].priority, 10);

        {
            let mut plan = renderer.logic_plan.lock_control();
            plan.version = 1;
            plan.complete = true;
            plan.object_version = renderer.object_version + 1;
            plan.route_version = renderer.route_version;
            plan.entries.clear();
            plan.entries.push(plan_entry(&instance, 200, 0));
            plan.publish(1);
        }
        renderer.render_block(1);
        assert_eq!(renderer.voices[0].priority, 10);
        assert_eq!(renderer.adopted_plan_version, 0);

        {
            let mut plan = renderer.logic_plan.lock_control();
            plan.version = 2;
            plan.complete = true;
            plan.object_version = renderer.object_version;
            plan.route_version = renderer.route_version;
            plan.entries.clear();
            plan.entries.push(plan_entry(&instance, 150, 0));
            plan.publish(2);
        }
        renderer.render_block(1);
        assert_eq!(renderer.voices[0].priority, 150);
        assert_eq!(renderer.adopted_plan_version, 2);

        {
            let mut plan = renderer.logic_plan.lock_control();
            plan.version = 3;
            plan.complete = true;
            plan.object_version = renderer.object_version;
            plan.route_version = renderer.route_version;
            plan.entries.clear();
            let mut entry = plan_entry(&instance, 250, 0);
            entry.generation += 1;
            plan.entries.push(entry);
            plan.publish(3);
        }
        renderer.render_block(1);
        assert_eq!(renderer.voices[0].priority, 150);
        assert_eq!(renderer.adopted_plan_version, 3);
    }

    #[test]
    fn future_logic_plan_entries_retry_until_their_effective_frame() {
        let (control, mut renderer) = crate::create_engine(EngineConfig::default()).unwrap();
        let actor = control.create_audio_object().unwrap();
        control
            .register_event(
                crate::EventDefinition::new("tone", BusId::MASTER)
                    .with_clip(crate::ClipDefinition::new(
                        control
                            .asset(
                                control
                                    .load_asset_bytes(
                                        "tone",
                                        include_bytes!("../../../testdata/tone_440_1s.wav"),
                                        Some("wav"),
                                    )
                                    .unwrap(),
                            )
                            .unwrap(),
                    ))
                    .with_priority(10)
                    .with_fades(0., 0.),
            )
            .unwrap();
        let instance = control
            .post_event("tone", actor, crate::EventParameters::default())
            .unwrap();
        renderer.render_block(16);
        let effective_at = control.sample_position() + 64;
        {
            let mut plan = renderer.logic_plan.lock_control();
            plan.version = 1;
            plan.complete = true;
            plan.object_version = renderer.object_version;
            plan.route_version = renderer.route_version;
            plan.entries.clear();
            plan.entries.push(plan_entry(&instance, 220, effective_at));
            plan.publish(1);
        }
        renderer.render_block(16);
        assert_eq!(renderer.voices[0].priority, 10);
        assert_eq!(renderer.adopted_plan_version, 0);
        renderer.render_block(48);
        assert_eq!(control.sample_position(), effective_at);
        assert_eq!(renderer.voices[0].priority, 10);
        assert_eq!(renderer.adopted_plan_version, 0);
        renderer.render_block(1);
        assert_eq!(renderer.voices[0].priority, 220);
        assert_eq!(renderer.adopted_plan_version, 1);
    }
}
