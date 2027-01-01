mod music;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use kokoro_dsp::AudioEffect;
use kokoro_mixer::{Mixer, MixerConfig};
use kokoro_spatial::{ReverbZone, SpatialListener};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, VoiceHandle, ms_to_frames};
use rtrb::{Consumer, Producer};

use crate::binaural::PreparedBinaural;
use crate::command::{AudioCommand, PlayOptions};
use crate::config::EngineConfig;
use crate::control::{RendererShutdown, automation::BusUpdate};
use crate::event::{LoopMode, RegisteredEvent, VoicePolicy};
use crate::parameters::{ParameterSlot, eval_parameter_mappings, set_parameter};
use crate::plan::LogicPlanMailbox;
use crate::rng::XorShift64;
use crate::shared::{
    EngineShared, Notifications, TraceSource, VoiceEventKind, VoiceRejectReason,
    VoiceTransitionCause,
};
use crate::spatial::{Listeners, SpatialScene};
use crate::stream::StreamHandle;
use crate::voice::{
    PolicyTrigger, SpatialPosition, VirtualAdvance, Voice, VoiceInit, render_voice,
};
use crate::{InstanceState, MaxWithinRadius, instance::InstanceData};
use crate::{LatePolicy, logic};

/// Objects that must be dropped on the control thread.
#[allow(dead_code)]
pub(crate) enum Garbage {
    Music(Vec<crate::music::PreparedTrack>),
    Parameters(Box<crate::instance::ParameterBatch>),
    Binaural(PreparedBinaural),
    Environments(Box<[crate::EnvironmentZone]>),
    Zones(Box<[ReverbZone]>),
    Mix(Box<crate::control::mix::MixUpdate>),
    Poses(Box<[(EmitterId, [f32; 3])]>),
    Event(VoiceHandle, Arc<RegisteredEvent>),
    Instance(Box<InstanceData>),
    Effect(
        Box<dyn AudioEffect>,
        Option<Box<kokoro_mixer::PreparedRouting>>,
    ),
    VoiceEffect {
        effect: Box<dyn AudioEffect>,
        bytes: usize,
    },
    Name(Arc<str>, Option<Box<kokoro_mixer::PreparedRouting>>),
    Routes(Box<kokoro_mixer::PreparedRouting>),
    Stream(StreamHandle),
    RestoreStream {
        handle: VoiceHandle,
        generation: u64,
        target_frame: Option<u64>,
    },
    MixPlan(Box<crate::control::routing::MixPlan>),
    BusUpdates(Vec<BusUpdate>),
}

const NONE_ENTRY: u32 = u32::MAX;

struct RadiusEntry {
    slot: usize,
    group: u32,
    next: u32,
    position: [f32; 3],
}

/// Fixed-capacity spatial hash used for bounded max-within-radius queries.
struct RadiusIndex {
    heads: Vec<u32>,
    loads: Vec<u32>,
    touched: Vec<usize>,
    entries: Vec<RadiusEntry>,
    entry_count: usize,
    cell_size: f32,
    bucket_capacity: usize,
    max_checks: usize,
    checks: usize,
    overflowed: bool,
    fixed_spill: bool,
    deferred: u64,
}

impl RadiusIndex {
    fn new(
        buckets: usize,
        bucket_capacity: usize,
        max_entries: usize,
        max_checks: usize,
        cell_size: f32,
    ) -> Self {
        Self {
            heads: vec![NONE_ENTRY; buckets],
            loads: vec![0; buckets],
            touched: Vec::with_capacity(buckets.min(max_entries)),
            entries: (0..max_entries)
                .map(|_| RadiusEntry {
                    slot: 0,
                    group: 0,
                    next: NONE_ENTRY,
                    position: [0.0; 3],
                })
                .collect(),
            entry_count: 0,
            cell_size,
            bucket_capacity,
            max_checks,
            checks: 0,
            overflowed: false,
            fixed_spill: false,
            deferred: 0,
        }
    }

    fn begin(&mut self) {
        for bucket in self.touched.drain(..) {
            self.heads[bucket] = NONE_ENTRY;
            self.loads[bucket] = 0;
        }
        self.entry_count = 0;
        self.checks = 0;
        self.overflowed = false;
        self.fixed_spill = false;
        self.deferred = 0;
    }

    fn cell(&self, position: [f32; 3]) -> [i64; 3] {
        [
            (position[0] / self.cell_size).floor() as i64,
            (position[1] / self.cell_size).floor() as i64,
            (position[2] / self.cell_size).floor() as i64,
        ]
    }

    fn bucket(&self, cell: [i64; 3]) -> usize {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for axis in cell {
            hash ^= axis as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        (hash as usize) % self.heads.len()
    }

    fn insert(&mut self, slot: usize, group: u32, position: [f32; 3], fixed: bool) -> bool {
        if self.overflowed {
            return false;
        }
        let cell = self.cell(position);
        let bucket = self.bucket(cell);
        let full = self.loads[bucket] as usize >= self.bucket_capacity;
        if (full && !fixed) || self.entry_count >= self.entries.len() {
            self.overflowed = true;
            return false;
        }
        // Paused, stopping and draining owners cannot be moved. Account for
        // them in the existing R entries; visits still obey max_checks.
        self.fixed_spill |= full;
        if self.loads[bucket] == 0 {
            self.touched.push(bucket);
        }
        let index = self.entry_count;
        self.entries[index] = RadiusEntry {
            slot,
            group,
            next: self.heads[bucket],
            position,
        };
        self.heads[bucket] = index as u32;
        self.loads[bucket] += 1;
        self.entry_count += 1;
        true
    }

    /// Visits entries in the 3x3x3 cells around `position` exactly once.
    fn visit_neighbors(
        &mut self,
        position: [f32; 3],
        group: u32,
        radius: f32,
        mut visit: impl FnMut(&RadiusEntry) -> bool,
    ) -> bool {
        if self.overflowed {
            return false;
        }
        let origin = self.cell(position);
        let mut visited = [usize::MAX; 27];
        let mut visited_len = 0usize;
        let radius_sq = radius * radius;
        let tolerance = radius_sq * 1e-5 + 1e-6;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    // Float-to-integer cell conversion saturates at the i64 endpoints.
                    // The visited set also deduplicates saturated neighbor coordinates.
                    let bucket = self.bucket([
                        origin[0].saturating_add(dx),
                        origin[1].saturating_add(dy),
                        origin[2].saturating_add(dz),
                    ]);
                    if visited[..visited_len].contains(&bucket) {
                        continue;
                    }
                    visited[visited_len] = bucket;
                    visited_len += 1;
                    let mut cursor = self.heads[bucket];
                    while cursor != NONE_ENTRY {
                        if self.checks >= self.max_checks {
                            self.overflowed = true;
                            return false;
                        }
                        self.checks += 1;
                        let entry = &self.entries[cursor as usize];
                        if entry.group == group {
                            let delta = [
                                entry.position[0] - position[0],
                                entry.position[1] - position[1],
                                entry.position[2] - position[2],
                            ];
                            let distance_sq =
                                delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
                            if distance_sq <= radius_sq + tolerance && !visit(entry) {
                                return false;
                            }
                        }
                        cursor = self.entries[cursor as usize].next;
                    }
                }
            }
        }
        true
    }
}

/// Audio-thread half of a Kokoro engine. One thread owns the renderer.
/// Only the explicit offline entry point may wait for decoding. Destroy the
/// renderer outside the callback.
pub struct EngineRenderer {
    config: EngineConfig,
    audio: AudioConfig,
    commands: Consumer<AudioCommand>,
    // Only used on destruction, never while rendering.
    shutdown: RendererShutdown,
    shared: Arc<EngineShared>,
    logic_plan: Arc<LogicPlanMailbox>,
    adopted_plan_version: u64,
    object_version: u64,
    route_version: u64,
    garbage: Producer<Garbage>,
    events: Notifications,
    mixer: Mixer,
    motion_voice: Option<VoiceHandle>,
    meter: kokoro_dsp::MasterMeter,
    releasing_layers: u64,
    voices: Vec<Voice>,
    plan_slots: Vec<(VoiceHandle, usize)>,
    scores_valid: bool,
    next_evaluation: u64,
    // [0, R) renders, [R, R+L) holds virtual loops, [R+L, R+2L) stages starts.
    logical_limit: usize,
    staging_start: usize,
    virtual_count: usize,
    pending_count: usize,
    music_reserved: usize,
    starts: Vec<(u64, VoiceHandle, usize)>,
    room: Vec<f32>,
    segment_scratch: AudioBuffer,
    // (peak, sum of segment mean squares weighted by segment duration)
    block_meters: Vec<(f32, f64)>,
    voice_scratch: AudioBuffer,
    output_scratch: AudioBuffer,
    scene: SpatialScene,
    binaural: Option<PreparedBinaural>,
    pitch_filters: crate::source::PitchFilters,
    parameters: Vec<ParameterSlot>,
    retirement_reserve: usize,
    rng: XorShift64,
    radius_index: RadiusIndex,
    radius_remaining: Vec<usize>,
    radius_neighbors: Vec<[f32; 3]>,
    radius_candidates: Vec<usize>,
    radius_trials: Vec<usize>,
    radius_demotions: Vec<usize>,
    radius_kills: Vec<usize>,
    has_radius_limits: bool,
}

impl EngineRenderer {
    /// Obtain the session's error counter before handing the renderer to a device.
    pub fn device_errors(&self) -> crate::DeviceErrors {
        self.shared.device_errors.clone()
    }

    pub(crate) fn new(
        config: EngineConfig,
        commands: Consumer<AudioCommand>,
        shutdown: RendererShutdown,
        shared: Arc<EngineShared>,
        logic_plan: Arc<LogicPlanMailbox>,
        garbage: Producer<Garbage>,
        notifications: crate::control::trace::TraceWriter,
    ) -> Self {
        let audio = config.audio;
        let mixer = Mixer::new(MixerConfig {
            audio,
            max_buses: config.max_buses,
            max_effects_per_bus: config.max_effects_per_bus,
            max_sends_per_bus: config.max_sends_per_bus,
        });
        let logical_limit = shared
            .management
            .as_ref()
            .map_or(config.max_voices, |m| m.max_logical_voices);
        let virtual_capacity = if shared.management.is_some() {
            logical_limit
        } else {
            0
        };
        let staging_start = config.max_voices + virtual_capacity;
        let total_slots = staging_start + logical_limit;
        let voices = (0..total_slots)
            .map(|_| Voice::inactive(audio.sample_rate, config.max_effects_per_voice))
            .collect();
        let scene = SpatialScene::new(config.max_emitters, audio.sample_rate, config.max_buses);
        let parameters = vec![ParameterSlot::default(); config.max_parameters];
        let retirement_reserve = config
            .clone()
            .with_max_voices(logical_limit)
            .retirement_reserve();
        let management = shared.management.as_ref();
        let group_count = management.map_or(0, |m| m.groups.len());
        let has_radius_limits = management.is_some_and(|m| {
            m.groups
                .iter()
                .any(|group| group.max_within_radius.is_some())
        });
        let cell_size = management
            .and_then(|m| {
                m.groups
                    .iter()
                    .filter_map(|group| group.max_within_radius.map(|limit| limit.radius))
                    .fold(None, |max: Option<f32>, radius| {
                        Some(max.map_or(radius, |m| m.max(radius)))
                    })
            })
            .unwrap_or(1.0)
            .max(f32::MIN_POSITIVE);
        let max_real_voices = config.max_voices;
        let radius_index = management.map_or(RadiusIndex::new(1, 1, 1, 1, 1.0), |m| {
            RadiusIndex::new(
                m.radius_buckets,
                m.radius_bucket_capacity,
                max_real_voices,
                m.max_radius_checks,
                cell_size,
            )
        });
        Self {
            starts: Vec::with_capacity(logical_limit),
            logical_limit,
            staging_start,
            virtual_count: 0,
            block_meters: vec![(0., 0.); config.max_buses],
            config,
            audio,
            commands,
            shutdown,
            events: Notifications {
                sample_position: 0,
                detailed: false,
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
            motion_voice: None,
            meter: kokoro_dsp::MasterMeter::new(audio.sample_rate, audio.channels as usize),
            releasing_layers: 0,
            voices,
            plan_slots: Vec::with_capacity(total_slots),
            scores_valid: false,
            next_evaluation: 0,
            pending_count: 0,
            music_reserved: 0,
            room: vec![0.; audio.max_block_size],
            segment_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            voice_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            output_scratch: AudioBuffer::new(audio.channels, audio.max_block_size),
            scene,
            binaural: None,
            pitch_filters: crate::source::PitchFilters::new(),
            parameters,
            retirement_reserve,
            rng: XorShift64::new(0x6b6f_6b6f_726f_5f01),
            radius_index,
            radius_remaining: vec![0; group_count],
            radius_neighbors: Vec::with_capacity(max_real_voices),
            radius_candidates: Vec::with_capacity(logical_limit),
            radius_trials: Vec::with_capacity(max_real_voices),
            radius_demotions: Vec::with_capacity(max_real_voices),
            radius_kills: Vec::with_capacity(max_real_voices),
            has_radius_limits,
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

        let started = (!OFFLINE
            && self
                .binaural
                .as_ref()
                .is_some_and(|p| p.adaptive.is_some() && !p.disabling))
        .then(std::time::Instant::now);
        self.events.sample_position = self.shared.sample_position.load(Ordering::Relaxed);
        let detailed = self.shared.playback_diagnostics.load(Ordering::Relaxed);
        if self.events.detailed != detailed {
            self.events.detailed = detailed;
            for voice in &mut self.voices {
                voice.route_muted = false;
                voice.stream_wait = None;
            }
        }
        if self.has_radius_limits {
            self.radius_remaining
                .fill(self.shared.management.as_ref().unwrap().max_radius_checks);
        }
        self.scene.moved = 0;
        self.scene.expire_propagation(self.events.sample_position);
        self.process_commands::<OFFLINE>();
        if !OFFLINE && let Some(policy) = self.binaural.as_mut().and_then(|b| b.adaptive.as_mut()) {
            policy.poses(self.scene.moved, frames, self.audio.sample_rate);
        }
        self.scene.environment.update(&self.scene.listeners);
        if self.has_radius_limits {
            self.enforce_radius_limits();
        }
        if self.shared.management.is_some() {
            for i in 0..self.voices.len() {
                if i >= self.config.max_voices && i < self.staging_start {
                    continue;
                }
                let v = &self.voices[i];
                if !v.active || !v.streaming() {
                    continue;
                }
                if v.stream_restore_pending && v.stream.is_some() {
                    self.finish_restore(i);
                } else if v.stream.is_none() && !v.paused && !v.stream_restore_pending {
                    self.request_restore(i);
                }
            }
        }
        let block_start = self.shared.sample_position.load(Ordering::Relaxed);
        self.adopt_logic_plan(block_start);
        let first = self.staging_start;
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
                &mut self.events,
            );
            if missed != 0 {
                self.shared.late_plays.fetch_add(missed, Ordering::Relaxed);
            }
        }

        let mut offset = 0;
        let mut restore_due = true;
        while offset < frames {
            let now = block_start + offset as u64;
            self.events.sample_position = now;
            // Expire transmission before scoring any starts at this sample.
            let mut count = self.scene.propagation_span(now, frames - offset);
            if let Some(&(at, handle, index)) = self.starts.last() {
                if at <= now {
                    self.starts.pop();
                    let slot = first + index;
                    if !self.voices[slot].active || self.voices[slot].handle != handle {
                        continue;
                    }
                    if self.voices[slot].music().is_some() {
                        self.activate_music(slot, now, block_start + frames as u64);
                    } else {
                        self.activate_scheduled(slot, now);
                    }
                    restore_due = true;
                    continue;
                }
                count = count.min((at - now) as usize);
            }
            if self.shared.management.is_some() {
                count = self.recover_virtualizing_voices(count);
                count = self.virtualize_quiet_loops(count, &mut restore_due);
            }
            if let Some(m) = &self.shared.management {
                let evaluate = now >= self.next_evaluation;
                if evaluate {
                    let period = ms_to_frames(self.audio.sample_rate, m.evaluation_interval_ms)
                        .max(1) as u64;
                    // A block with no virtual candidates can skip multiple evaluation ticks.
                    self.next_evaluation = now.saturating_add(period - now % period);
                }
                if self.virtual_count > 0 {
                    count = count.min((self.next_evaluation - now) as usize);
                    // A conservative EOF prediction can split a block without
                    // releasing a slot. Don't rescore the same blocked group
                    // until a transition, a new command batch or the next tick.
                    if evaluate || restore_due {
                        self.restore_loops(evaluate, &mut count);
                        restore_due = false;
                    }
                }
                for voice in &self.voices[..self.config.max_voices] {
                    if self.virtual_count > 0 || voice.virtualizing {
                        count = voice.render_span::<OFFLINE>(count, &self.parameters, &self.scene);
                    }
                }
            }
            let virtual_at_start = self.virtual_count;
            if virtual_at_start > 0 {
                self.advance_virtual_voices(count);
            }
            self.mixer.begin_block(count);
            if self.scene.environment.active {
                self.room[..count].fill(0.);
            }
            restore_due |= self.render_voices::<OFFLINE>(count, now, virtual_at_start);
            if self.scene.environment.active {
                self.scene.environment.distribute(
                    &self.room[..count],
                    &mut self.voice_scratch,
                    &mut self.mixer,
                );
            }
            self.scores_valid = false;
            self.events.sample_position = now + count as u64;
            let before = self.virtual_count;
            self.finish_virtualizing_voices();
            restore_due |= before != self.virtual_count;
            if count == frames {
                self.mixer.process(count, &mut self.output_scratch);
            } else {
                self.mixer.process(count, &mut self.segment_scratch);
                self.output_scratch
                    .copy_prefix_into_at(offset, &self.segment_scratch, count);
            }
            if self.releasing_layers != 0 {
                let retired = self.releasing_layers & !self.mixer.active_mix_layers();
                if retired != 0 {
                    self.releasing_layers &= !retired;
                    self.shared.mix_slots.fetch_and(!retired, Ordering::Release);
                }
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
        // Disabling an active pool may take several blocks. Preserve garbage
        // headroom for all voices even when the control consumer has stalled.
        if self.garbage.slots() > self.retirement_reserve * 2
            && self
                .binaural
                .as_ref()
                .is_some_and(|b| b.can_retire(&self.voices))
            && let Some(pool) = self.binaural.take()
        {
            self.push_garbage(Garbage::Binaural(pool));
        }
        let (lufs, tp) = self.meter.measure(&self.output_scratch, frames);
        self.shared.loudness.store(
            (u64::from(lufs.to_bits()) << 32) | u64::from(tp.to_bits()),
            Ordering::Relaxed,
        );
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
        let mut paused = 0u32;
        let mut draining = 0u32;
        let mut preparing = 0u32;
        for voice in &self.voices {
            if !voice.active {
                continue;
            }
            paused += u32::from(voice.paused);
            draining += u32::from(voice.is_draining());
            preparing += u32::from(voice.stream_restore_pending);
        }
        self.shared.paused_voices.store(paused, Ordering::Relaxed);
        self.shared
            .draining_voices
            .store(draining, Ordering::Relaxed);
        self.shared
            .preparing_streams
            .store(preparing, Ordering::Relaxed);
        self.shared
            .virtual_voices
            .store(self.virtual_count as u32, Ordering::Relaxed);
        let stats = self
            .binaural
            .as_mut()
            .map_or(0, |p| p.finish_block(frames, started).pack());
        self.shared.binaural_stats.store(stats, Ordering::Relaxed);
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
            // The initial slots() snapshot guarantees this single consumer a
            // command. Account for it before pop makes its slot reusable.
            self.shared.pending_commands.fetch_sub(1, Ordering::Relaxed);
            let command = self
                .commands
                .pop()
                .expect("command included in block budget");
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
        // Slots move on admission, retirement and handoff. Build a transient
        // index only for a new complete plan, after all such moves this block.
        self.plan_slots.clear();
        for (i, voice) in self.voices.iter().enumerate() {
            if voice.active && voice.instance.is_some() {
                self.plan_slots.push((voice.handle, i));
            }
        }
        self.plan_slots.sort_unstable();
        let mut deferred = false;
        for index in 0..plan.len() {
            let Some(entry) = plan.entry(index) else {
                break;
            };
            if entry.effective_at > now {
                deferred = true;
                continue;
            }
            let Ok(slot) = self
                .plan_slots
                .binary_search_by_key(&entry.handle, |row| row.0)
            else {
                continue;
            };
            let voice = &mut self.voices[self.plan_slots[slot].1];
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
        // A run of plays at one sample only changes ownership. Each new owner
        // carries its own score. Other commands can change the mix or a pose.
        if !matches!(command, AudioCommand::Play { .. }) {
            self.scores_valid = false;
        }
        if command.changes_objects() {
            self.object_version = self.object_version.wrapping_add(1);
        }
        if command.changes_routes() {
            self.route_version = self.route_version.wrapping_add(1);
        }
        match command {
            AudioCommand::SetAttenuationPosition(position) => {
                self.scene.listeners.views[0].attenuation_position = position;
                self.scene.refresh_listeners();
            }
            AudioCommand::SetListeners(listeners) => {
                self.scene.listeners = listeners;
                self.scene.refresh_listeners();
            }
            AudioCommand::SetDirectivity(id, cone) => self.scene.set_directivity(id, cone),
            AudioCommand::SetAirAbsorption(id, loss) => self.scene.set_air(id, loss),
            AudioCommand::SetOcclusion(id, slot, measurement, pole, spectrum) => {
                self.scene.set_occlusion(
                    id,
                    slot,
                    measurement,
                    pole,
                    spectrum,
                    self.events.sample_position,
                )
            }
            AudioCommand::SetBinaural(Some(mut next)) => {
                if let Some(mut old) = self.binaural.take() {
                    next.inherit(&mut old);
                    self.push_garbage(Garbage::Binaural(old));
                }
                self.binaural = Some(next);
            }
            AudioCommand::SetBinaural(None) => {
                if let Some(pool) = &mut self.binaural {
                    pool.disabling = true;
                }
            }
            AudioCommand::Environments(plan) => {
                let old = self.scene.environment.replace(plan);
                self.push_garbage(Garbage::Environments(old));
            }
            AudioCommand::SetReverbZones(bus, zones) => {
                let old = std::mem::replace(&mut self.scene.zones, zones);
                self.scene.return_bus = Some(bus);
                self.push_garbage(Garbage::Zones(old));
            }
            AudioCommand::EmitterBatch(updates) => {
                for &(id, p) in updates.iter() {
                    self.scene.set_motion(id, p, [0.; 3]);
                }
                self.push_garbage(Garbage::Poses(updates));
            }
            AudioCommand::SetResamplingQuality(quality) => self.pitch_filters.quality = quality,
            AudioCommand::SetUserGain(bus, gain) => {
                let _ = self.mixer.set_user_gain(bus, gain);
            }
            AudioCommand::SetMix(update) => {
                for &(id, gain) in &update.gains {
                    let applied = self.mixer.set_weighted_layer(
                        update.snapshot,
                        id,
                        update.slot,
                        (!update.remove).then_some(gain),
                        update.fade_ms,
                    );
                    debug_assert!(applied);
                }
                if update.remove {
                    self.releasing_layers |= 1 << update.slot;
                }
                self.push_garbage(Garbage::Mix(update));
            }
            AudioCommand::Music(tracks) => self.stage_music(tracks),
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
                        .is_some_and(|v| v.belongs_to(id))
                    {
                        if i >= self.staging_start
                            && let Some(m) = self.voices[i].music()
                        {
                            self.cancel_music(m.group, VoiceRejectReason::Stopped);
                        } else {
                            self.stop_voice(i, None);
                        }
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
            AudioCommand::Parameters(batch) => {
                use crate::ParameterScope::*;
                if let Some(e) = &batch.event {
                    for (b, slot) in e.parameter_mappings.iter().zip(&e.parameters) {
                        if let Some((_, v)) = batch
                            .changes
                            .iter()
                            .rev()
                            .find(|(n, _)| n.as_str() == b.parameter)
                        {
                            slot.store(v.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
                        }
                    }
                } else {
                    for ctx in self.voices.iter_mut().filter_map(|v| v.instance.as_mut()) {
                        match batch.scope {
                            Object(id) if ctx.ticket.object == id => {}
                            Instance(id) if ctx.belongs_to(id) => {}
                            _ => continue,
                        };
                        for &(n, v) in &batch.changes {
                            ctx.update(n, v, batch.scope);
                        }
                    }
                }
                self.push_garbage(Garbage::Parameters(batch));
            }
            AudioCommand::ApplyMixPlan(mut plan) => {
                // The control lock and FIFO preserve the validated bus layout.
                if self.mixer.apply_prepared_routing(&mut plan.routes) {
                    for (entry, ms) in &plan.buses {
                        let _ = self
                            .mixer
                            .set_bus_volume_smoothed(entry.bus, entry.volume, *ms);
                        let _ = self.mixer.set_bus_mute(entry.bus, entry.muted);
                        let _ = self.mixer.set_bus_solo(entry.bus, entry.solo);
                    }
                    for (entry, ms) in &plan.params {
                        self.mixer.set_effect_param_at_smoothed(
                            entry.bus,
                            entry.index,
                            &entry.param,
                            entry.value,
                            *ms,
                        );
                    }
                }
                self.push_garbage(Garbage::MixPlan(plan));
            }
            AudioCommand::SetBusAutomation(updates) => {
                let extra = updates.apply(&mut self.mixer);
                if !extra.is_empty() {
                    self.push_garbage(Garbage::BusUpdates(extra));
                }
            }
            AudioCommand::SetBusEffectBypass {
                bus,
                index,
                bypass,
                fade_ms,
            } => {
                self.mixer.set_effect_bypass(bus, index, bypass, fade_ms);
            }
            AudioCommand::RemoveBusSend { bus, target } => self.mixer.remove_bus_send(bus, target),
            AudioCommand::SetBusEffectParamAt {
                bus,
                index,
                param,
                value,
                smoothing_ms,
            } => {
                self.mixer.set_effect_param_at_smoothed(
                    bus,
                    index,
                    param.as_str(),
                    value,
                    smoothing_ms,
                );
            }
            AudioCommand::RemoveEmitter(emitter) => {
                let position = self.scene.remove(emitter);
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
                    if index >= self.staging_start
                        && let Some(m) = self.voices[index].music()
                    {
                        self.cancel_music(m.group, VoiceRejectReason::Stopped);
                    } else {
                        self.stop_voice(index, fade_ms);
                    }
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
            AudioCommand::SetVoiceSpatialProfile { handle, profile } => {
                if let Some(index) = self.find_voice(handle) {
                    let v = &mut self.voices[index];
                    v.spatial_profile = profile
                        .unwrap_or_else(|| v.event.as_ref().expect("active voice").spatial_profile);
                }
            }
            AudioCommand::SetVoicePosition { handle, position } => {
                if let Some(index) = self.find_voice(handle) {
                    let voice = &mut self.voices[index];
                    if matches!(voice.spatial_position, SpatialPosition::Fixed(p) if p != position)
                    {
                        self.scene.moved += 1;
                    }
                    voice.spatial_position = SpatialPosition::Fixed(position);
                    voice.spatial_enabled = true;
                }
            }
            AudioCommand::SetVoiceVirtual {
                handle,
                virtualized,
            } => {
                if let Some(index) = self.find_voice(handle) {
                    if virtualized {
                        self.voices[index].forced_virtual = true;
                        self.voices[index].realize_requested = false;
                        self.virtualize_voice_index(index, VoiceTransitionCause::HostControl);
                    } else {
                        self.voices[index].forced_virtual = false;
                        self.voices[index].realize_requested =
                            (self.config.max_voices..self.staging_start).contains(&index);
                        if self.voices[index].virtualizing {
                            let fade_in = self
                                .shared
                                .management
                                .as_ref()
                                .map_or(5.0, |management| management.realize_fade_ms);
                            let frames = ms_to_frames(self.audio.sample_rate, fade_in)
                                .min(u32::MAX as usize)
                                as u32;
                            self.voices[index].cancel_virtualizing(frames);
                        }
                    }
                }
            }
            AudioCommand::StopAll { fade_ms } => {
                for index in 0..self.voices.len() {
                    if self.voices[index].active {
                        self.stop_voice(index, fade_ms);
                    }
                }
            }
            AudioCommand::AddBus {
                id,
                name,
                parent,
                routes,
            } => {
                let parent = parent.unwrap_or(BusId::MASTER);
                let can_add = id != BusId::MASTER
                    && !self.mixer.contains_bus(id)
                    && self.mixer.contains_bus(parent)
                    && self.mixer.active_bus_count() < self.mixer.capacity();
                if can_add {
                    let _ = self.mixer.add_bus(id, name, Some(parent));
                    if let Some(mut routes) = routes {
                        self.mixer.apply_prepared_routing(&mut routes);
                        self.push_garbage(Garbage::Routes(routes));
                    }
                } else {
                    self.push_garbage(Garbage::Name(name, routes));
                }
            }
            AudioCommand::SetBusVolume {
                bus,
                volume,
                smoothing_ms,
            } => {
                let _ = self
                    .mixer
                    .set_bus_volume_smoothed(bus, volume, smoothing_ms);
            }
            AudioCommand::SetBusMute { bus, muted } => {
                let _ = self.mixer.set_bus_mute(bus, muted);
            }
            AudioCommand::SetBusSolo { bus, solo } => {
                let _ = self.mixer.set_bus_solo(bus, solo);
            }
            AudioCommand::AddBusEffect {
                bus,
                effect,
                routes,
            } => {
                if let Err(effect) = self.mixer.push_effect(bus, effect) {
                    self.push_garbage(Garbage::Effect(effect, routes));
                } else if let Some(mut routes) = routes {
                    self.mixer.apply_prepared_routing(&mut routes);
                    self.push_garbage(Garbage::Routes(routes));
                }
            }
            AudioCommand::SetBusSend {
                bus,
                target,
                gain,
                smoothing_ms,
            } => {
                let _ = self
                    .mixer
                    .set_bus_send_smoothed(bus, target, gain, smoothing_ms);
            }
            AudioCommand::AddVoiceEffect { handle, effect } => {
                let bytes = effect.resident_bytes();
                if let Some(index) = self.find_voice(handle) {
                    if let Err(effect) = self.voices[index].add_effect(effect) {
                        self.push_garbage(Garbage::VoiceEffect { effect, bytes });
                        self.events.notify_voice(
                            &self.voices[index],
                            VoiceEventKind::EffectRejected,
                            Some(VoiceRejectReason::EffectCapacity),
                            None,
                        );
                    } else {
                        self.events
                            .notify(&self.voices[index], VoiceEventKind::EffectAdded);
                    }
                } else {
                    self.push_garbage(Garbage::VoiceEffect { effect, bytes });
                    self.events.emit(
                        handle,
                        None,
                        None,
                        VoiceEventKind::EffectRejected,
                        Some(VoiceRejectReason::UnknownVoice),
                        None,
                    );
                }
            }
            AudioCommand::SeekStream {
                handle,
                target_frame,
                stream,
            } => {
                if let Some(index) = self.find_voice(handle) {
                    stream.set_paused(self.voices[index].paused);
                    if let Some(old) = self.voices[index].stream.replace(stream) {
                        if old.failed.load(Ordering::Acquire) {
                            self.events
                                .notify(&self.voices[index], VoiceEventKind::StreamFailed);
                        }
                        self.push_garbage(Garbage::Stream(old));
                    }
                    // Loop wrapping and filter history use the decoder's absolute cursor.
                    self.voices[index].seek_stream(target_frame);
                } else {
                    self.push_garbage(Garbage::Stream(stream));
                }
            }
            AudioCommand::SeekManaged(handle, frame) => {
                if let Some(i) = self.find_voice(handle)
                    && !self.voices[i].stopping
                {
                    self.detach_stream(i);
                    self.voices[i].seek_stream(frame);
                    self.voices[i].explicit_seek = true;
                }
            }
            AudioCommand::RestoreStream {
                handle,
                generation,
                target_frame,
                stream,
            } => {
                let index = self.find_voice(handle);
                let basic = index.filter(|&index| {
                    self.voices[index].stream.is_none()
                        && self.voices[index].stream_generation == generation
                        && self.voices[index].stream_restore_pending
                });
                if let Some(index) = basic {
                    // Stage only. Later commands in this batch can still invalidate it.
                    self.voices[index].restore_buffer_start = target_frame;
                    self.voices[index].stream = Some(stream);
                } else {
                    self.push_garbage(Garbage::Stream(stream));
                }
            }
            AudioCommand::SetParameter {
                name,
                value,
                updates,
            } => {
                if let Some(value) = value {
                    set_parameter(&mut self.parameters, name, value);
                } else if let Some(slot) = self
                    .parameters
                    .iter_mut()
                    .find(|s| s.active && s.name == name)
                {
                    slot.active = false;
                }
                if !updates.is_empty() {
                    let extra = updates.apply(&mut self.mixer);
                    if !extra.is_empty() {
                        self.push_garbage(Garbage::BusUpdates(extra));
                    }
                }
            }
            AudioCommand::SetMotionConfig(config) => self.scene.motion = config,
            AudioCommand::ProbeMotion(voice) => {
                self.motion_voice = voice;
                self.shared.motion.publish(None);
            }
            AudioCommand::SetListener { listener, velocity } => {
                self.scene.listeners = Listeners::new(&[SpatialListener {
                    camera: listener,
                    velocity,
                    attenuation_position: self.scene.listeners.views[0].attenuation_position,
                    ..SpatialListener::default()
                }]);
                self.scene.refresh_listeners();
            }
            AudioCommand::SetEmitterPosition {
                emitter,
                position,
                velocity,
            } => {
                self.scene.set_motion(emitter, position, velocity);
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
        let origin = TraceSource {
            clip: preselected_clip,
            bus: options.bus.unwrap_or(event.bus),
            requested_sample: scheduled_at.map(|(at, _)| at),
        };
        // Validate the new source before stopping any existing voice.
        let Some(clip_index) = preselected_clip.filter(|index| *index < event.clips.len()) else {
            self.reject_play(
                handle,
                event,
                stream,
                instance,
                origin,
                VoiceRejectReason::Conditions,
            );
            return;
        };
        let preparing = instance.is_some() && stream.as_ref().is_some_and(StreamHandle::preparing);
        let pending = scheduled_at.is_some() || preparing;
        let available = match &event.clips[clip_index].asset.source {
            kokoro_assets::AssetSource::Decoded(buffer) => !buffer.is_empty(),
            kokoro_assets::AssetSource::Streaming(_) => {
                (stream.is_none()
                    && self.shared.management.is_some()
                    && event.loop_mode == LoopMode::Loop)
                    || preparing
                    || stream.as_ref().is_some_and(|s| {
                        !s.failed.load(Ordering::Acquire) && s.consumer.slots() > 0
                    })
            }
        };
        if !available && instance.as_ref().is_none_or(|ctx| ctx.music.is_none()) {
            self.reject_play(
                handle,
                event,
                stream,
                instance,
                origin,
                VoiceRejectReason::SourceUnavailable,
            );
            return;
        }
        let real = self.staging_start;
        let slot = if pending || self.shared.management.is_some() {
            if pending && self.shared.management.is_some() && self.logical_full() {
                return self.reject_play(
                    handle,
                    event,
                    stream,
                    instance,
                    origin,
                    VoiceRejectReason::LogicalCapacity,
                );
            }
            let Some(i) = self.voices[real..].iter().position(|v| !v.active) else {
                return self.reject_play(
                    handle,
                    event,
                    stream,
                    instance,
                    origin,
                    if self.shared.management.is_some() {
                        VoiceRejectReason::LogicalCapacity
                    } else {
                        VoiceRejectReason::ScheduleCapacity
                    },
                );
            };
            real + i
        } else {
            match self.legacy_admission(&event, priority, now) {
                Ok(plan) => self.commit_slot(plan),
                Err(reason) => {
                    return self.reject_play(handle, event, stream, instance, origin, reason);
                }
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
        let (parameter_gain, parameter_pitch, parameter_pan, _) =
            eval_parameter_mappings(&event, &self.parameters, instance.as_deref());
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
                let total = clip.asset.frames() as u64;
                let end = clip.loop_end_frames.unwrap_or(total);
                (clip.loop_start_frames, end)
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
            parameter_gain,
            parameter_pitch,
            parameter_pan,
            looping: event.loop_mode == LoopMode::Loop,
            bus,
            priority,
            spatial_enabled,
            spatial_profile: options.spatial_profile.unwrap_or(event.spatial_profile),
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
        self.voices[slot].requested_sample = origin.requested_sample;
        self.voices[slot].late = scheduled_at.map(|(_, policy)| policy);
        if pending {
            if let Some(ctx) = &self.voices[slot].instance {
                ctx.ticket.transition(InstanceState::Scheduled);
            }
            self.pending_count += 1;
            self.events
                .notify(&self.voices[slot], VoiceEventKind::Scheduled);
        } else if self.shared.management.is_some() {
            // Score immediate starts against preceding scene commands only.
            self.scene.environment.update(&self.scene.listeners);
            self.pending_count += 1;
            self.activate_scheduled(slot, now);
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
            >= self.logical_limit
    }

    fn voice_radius_position(&self, voice: &Voice) -> Option<[f32; 3]> {
        match voice.spatial_position {
            SpatialPosition::Fixed(position) => Some(position),
            SpatialPosition::Emitter(id) => Some(self.scene.position(id)),
            SpatialPosition::None => None,
        }
    }

    fn radius_limit_for_group(&self, group: u32) -> Option<(usize, MaxWithinRadius)> {
        let (index, budget) = self
            .shared
            .management
            .as_ref()?
            .groups
            .iter()
            .enumerate()
            .find(|(_, budget)| budget.id == group)?;
        Some((index, budget.max_within_radius?))
    }

    fn begin_radius_pass(&mut self, group: u32) -> (usize, MaxWithinRadius) {
        let (index, limit) = self.radius_limit_for_group(group).expect("indexed group");
        self.radius_index.begin();
        self.radius_index.max_checks = self.radius_remaining[index];
        (index, limit)
    }

    fn voice_radius_info(&self, index: usize) -> Option<(u32, [f32; 3])> {
        let voice = &self.voices[index];
        if !voice.active {
            return None;
        }
        let group = voice.event.as_ref()?.voice_group?;
        self.radius_limit_for_group(group)?;
        let position = self.voice_radius_position(voice)?;
        Some((group, position))
    }

    fn record_radius_work(&mut self, group_index: usize) {
        let checks = self.radius_index.checks;
        self.radius_remaining[group_index] -= checks;
        if checks > 0 {
            self.shared
                .radius_checks
                .fetch_add(checks as u64, Ordering::Relaxed);
            self.radius_index.checks = 0;
        }
        if self.radius_index.overflowed || self.radius_index.fixed_spill {
            self.shared
                .radius_bucket_overflows
                .fetch_add(1, Ordering::Relaxed);
            self.radius_index.overflowed = false;
            self.radius_index.fixed_spill = false;
        }
        let deferred = self.radius_index.deferred;
        if deferred > 0 {
            self.shared
                .radius_deferred
                .fetch_add(deferred, Ordering::Relaxed);
            self.radius_index.deferred = 0;
        }
    }

    /// Returns `Ok(true)` when adding the candidate preserves every affected
    /// neighborhood, `Ok(false)` when it violates the limit, and `Err(())`
    /// when the bounded bucket work could not complete.
    fn radius_allows_candidate(
        &mut self,
        position: [f32; 3],
        group: u32,
        limit: MaxWithinRadius,
        omit: Option<usize>,
    ) -> Result<bool, ()> {
        self.radius_neighbors.clear();
        let neighbors = &mut self.radius_neighbors;
        let ok = self
            .radius_index
            .visit_neighbors(position, group, limit.radius, |entry| {
                if Some(entry.slot) != omit {
                    neighbors.push(entry.position);
                }
                true
            });
        if !ok || self.radius_index.overflowed {
            return Err(());
        }
        if neighbors.len() + 1 > limit.max_count {
            return Ok(false);
        }
        let index = &mut self.radius_index;
        for neighbor in neighbors.iter() {
            let mut count = 0usize;
            let complete = index.visit_neighbors(*neighbor, group, limit.radius, |entry| {
                count += usize::from(Some(entry.slot) != omit);
                true
            });
            if !complete || index.overflowed {
                return Err(());
            }
            if count + 1 > limit.max_count {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn free_virtual_slot(&self, replace: Option<usize>) -> Option<usize> {
        let real = self.config.max_voices;
        replace.or_else(|| (real..self.staging_start).find(|&i| !self.voices[i].active))
    }

    fn same_group_real_count(&self, id: u32, replace: Option<usize>) -> usize {
        self.voices
            .iter()
            .enumerate()
            .take(if self.music_reserved == 0 {
                self.config.max_voices
            } else {
                self.voices.len()
            })
            .filter(|(index, voice)| {
                (*index < self.config.max_voices
                    || (*index >= self.staging_start && voice.music().is_some()))
                    && Some(*index) != replace
                    && voice.active
                    && voice
                        .event
                        .as_ref()
                        .is_some_and(|e| e.voice_group == Some(id))
            })
            .count()
    }

    fn group_reserved_real(&self, id: u32) -> usize {
        self.shared
            .management
            .as_ref()
            .and_then(|management| management.groups.iter().find(|group| group.id == id))
            .map_or(0, |group| group.reserved_real_voices)
    }

    fn unused_reserved_real(&self, replace: Option<usize>) -> usize {
        let Some(management) = self.shared.management.as_ref() else {
            return 0;
        };
        management
            .groups
            .iter()
            .map(|group| {
                if group.reserved_real_voices == 0 {
                    0
                } else {
                    group
                        .reserved_real_voices
                        .saturating_sub(self.same_group_real_count(group.id, replace))
                }
            })
            .sum()
    }

    fn free_real_slots(&self) -> usize {
        self.voices[..self.config.max_voices]
            .iter()
            .filter(|voice| !voice.active)
            .count()
            - self.music_reserved
    }

    fn voice_group_needs_reserved(&self, voice: &Voice) -> bool {
        let Some(group) = voice.event.as_ref().and_then(|event| event.voice_group) else {
            return false;
        };
        let reserved = self.group_reserved_real(group);
        reserved > 0 && self.same_group_real_count(group, None) < reserved
    }

    fn legacy_admission(
        &self,
        event: &RegisteredEvent,
        priority: u8,
        now: u64,
    ) -> Result<Admission, VoiceRejectReason> {
        let real = &self.voices[..self.config.max_voices];
        let replace = logic::replacement(real, event, now, self.audio.sample_rate)?;
        let slot = replace
            .or_else(|| {
                (self.music_reserved == 0 || self.free_real_slots() > 0)
                    .then(|| real.iter().position(|v| !v.active))
                    .flatten()
            })
            .or_else(|| {
                real.iter()
                    .enumerate()
                    .filter(|(_, v)| v.active && v.music().is_none())
                    .min_by_key(|(_, v)| (v.priority, v.start_sample, v.handle))
                    .filter(|(_, v)| v.priority <= priority)
                    .map(|(i, _)| i)
            })
            .ok_or(VoiceRejectReason::Priority)?;
        Ok(Admission {
            slot,
            replace,
            park: None,
        })
    }

    // A group at its cap can only exchange one of its own slots. Protect
    // occupied reservations as well as those currently lent to other groups.
    fn choose_slot(
        &mut self,
        candidate: usize,
        replace: Option<usize>,
        waiting: usize,
    ) -> Result<(usize, VoiceTransitionCause), VoiceTransitionCause> {
        use VoiceTransitionCause::{OverLimit, Radius};
        let incoming = &self.voices[candidate];
        let group = incoming
            .event
            .as_ref()
            .expect("active candidate")
            .voice_group;
        let budget = group.and_then(|id| {
            self.shared
                .management
                .as_ref()?
                .groups
                .iter()
                .find(|g| g.id == id)
        });
        let count = budget.map_or(0, |g| self.same_group_real_count(g.id, replace));
        let full = budget.is_some_and(|g| count >= g.max_real_voices);
        let reserved = budget.is_some_and(|g| count < g.reserved_real_voices);
        let real = &self.voices[..self.config.max_voices];
        let free = replace.filter(|&i| i < real.len());
        let strict = !incoming.can_virtualize_for(PolicyTrigger::OverLimit);
        let unused = self.unused_reserved_real(replace);
        let must_preserve_loan = strict
            && !reserved
            && unused > 0
            && self.free_real_slots() + usize::from(free.is_some()) <= unused;
        // A spare render slot is not a decoder permit. Compete with the
        // lowest ranked loanable stream when every permit has a live owner.
        let needs_stream = incoming.stream.is_none() && incoming.streaming();
        let reclaim_stream = if needs_stream {
            let limit = self.shared.stream_limit.load(Ordering::Acquire);
            if waiting >= limit {
                return Err(OverLimit);
            }
            waiting
                + real
                    .iter()
                    .enumerate()
                    .filter(|(i, v)| Some(*i) != replace && v.active && v.streaming())
                    .count()
                >= limit
        } else {
            false
        };
        let rules = SlotRules {
            candidate,
            replace,
            group,
            full,
            reserved,
            must_preserve_loan,
            stream_only: reclaim_stream || (needs_stream && candidate >= self.staging_start),
        };
        let available = if full
            || must_preserve_loan
            || reclaim_stream
            || (free.is_none() && self.music_reserved > 0 && self.free_real_slots() == 0)
        {
            None
        } else {
            free.or_else(|| real.iter().position(|v| !v.active))
        };
        let slot = available
            .or_else(|| {
                (0..real.len())
                    .filter(|&i| self.can_displace(&rules, i))
                    .max_by(|&a, &b| self.compare_voices(&real[a], &real[b]))
            })
            .ok_or(OverLimit)?;
        let Some((group, position)) = self.voice_radius_info(candidate) else {
            return Ok((slot, OverLimit));
        };
        let (group_index, limit) = self.begin_radius_pass(group);
        // Try the ordinary choice first. A local cap can require displacing
        // a neighbor instead, even when an unrelated slot is free. All trials
        // share one index and one neighbor-check budget.
        for i in 0..self.config.max_voices {
            if Some(i) != replace
                && let Some((id, pos)) = self.voice_radius_info(i)
                && id == group
                && !self.radius_index.insert(
                    i,
                    id,
                    pos,
                    self.voices[i].paused || !self.voices[i].can_virtualize(),
                )
            {
                break;
            }
        }
        let result = match self.radius_allows_candidate(position, group, limit, Some(slot)) {
            Ok(true) => Ok((slot, OverLimit)),
            Ok(false) => self
                .radius_replacement(&rules, position, group, limit, slot)
                .map(|index| (index, Radius))
                .ok_or(Radius),
            Err(()) => Err(Radius),
        };
        let exhausted = self.radius_index.overflowed;
        if exhausted {
            self.radius_index.deferred += 1;
        }
        self.record_radius_work(group_index);
        if exhausted {
            Err(VoiceTransitionCause::RadiusBudget)
        } else {
            result
        }
    }

    fn can_displace(&self, rules: &SlotRules, index: usize) -> bool {
        let v = &self.voices[index];
        if !v.active
            || Some(index) == rules.replace
            || v.paused
            || !v.can_virtualize()
            || v.virtualizing
        {
            return false;
        }
        let other = v.event.as_ref().and_then(|e| e.voice_group);
        let loanable = v.can_virtualize_for(PolicyTrigger::OverLimit);
        if (rules.full && other != rules.group)
            || (rules.must_preserve_loan && loanable)
            || (rules.stream_only && !(loanable && v.streaming()))
        {
            return false;
        }
        let incoming = &self.voices[rules.candidate];
        let outranks = (incoming.priority, incoming.score_gain) > (v.priority, v.score_gain);
        let reclaims_reservation = rules.reserved && loanable && other != rules.group;
        if !outranks && !reclaims_reservation {
            return false;
        }
        if other != rules.group
            && let Some(id) = other
        {
            let protected = self.group_reserved_real(id);
            if protected != 0 && self.same_group_real_count(id, rules.replace) <= protected {
                return false;
            }
        }
        true
    }

    fn radius_replacement(
        &mut self,
        rules: &SlotRules,
        position: [f32; 3],
        group: u32,
        limit: MaxWithinRadius,
        tried: usize,
    ) -> Option<usize> {
        // Check the weakest eligible owner first. Once a replacement has
        // passed, no further trial can improve it or exhaust its budget.
        let mut trials = std::mem::take(&mut self.radius_trials);
        trials.clear();
        for entry in &self.radius_index.entries[..self.radius_index.entry_count] {
            if entry.slot != tried && self.can_displace(rules, entry.slot) {
                trials.push(entry.slot);
            }
        }
        trials.sort_unstable_by(|&a, &b| self.compare_voices(&self.voices[b], &self.voices[a]));
        self.radius_trials = trials;
        for n in 0..self.radius_trials.len() {
            let i = self.radius_trials[n];
            if self
                .radius_allows_candidate(position, group, limit, Some(i))
                .ok()?
            {
                return Some(i);
            }
        }
        None
    }

    fn admission(
        &mut self,
        candidate: usize,
        event: &RegisteredEvent,
        now: u64,
    ) -> Result<Admission, VoiceRejectReason> {
        let real = self.config.max_voices;
        let replace = logic::replacement(
            &self.voices[..self.staging_start],
            event,
            now,
            self.audio.sample_rate,
        )?;
        // The candidate already occupies a staging slot, including immediate plays.
        if replace.is_none()
            && self.pending_count + self.virtual_count + real
                - self.free_real_slots()
                - self.music_reserved
                > self.logical_limit
        {
            return Err(VoiceRejectReason::LogicalCapacity);
        }
        self.refresh_scores();
        let gain = self.estimated_gain(&self.voices[candidate]);
        self.voices[candidate].score_gain = gain;
        if self.events.detailed {
            self.report_route(candidate, false);
        }
        let v = &self.voices[candidate];
        let quiet =
            gain <= 10f32.powf(self.shared.management.as_ref().unwrap().virtualize_below_db / 20.0);
        let below = v.action(PolicyTrigger::BelowThreshold);
        if quiet && below == VoicePolicy::Kill {
            return Err(VoiceRejectReason::BelowThreshold);
        }
        let direct = (quiet && below == VoicePolicy::Virtualize) || v.forced_virtual;
        let can_wait = direct || v.can_virtualize_for(PolicyTrigger::OverLimit);
        let virtual_slot = self.free_virtual_slot(replace.filter(|&i| i >= real));
        let mut cause = if v.forced_virtual {
            VoiceTransitionCause::HostControl
        } else if direct {
            VoiceTransitionCause::BelowThreshold
        } else {
            VoiceTransitionCause::OverLimit
        };
        if !direct {
            match self.choose_slot(candidate, replace, 0) {
                Err(reason) => cause = reason,
                Ok((slot, reason)) => {
                    let park = Some(slot) != replace
                        && self.voices[slot].active
                        && self.voices[slot].can_virtualize_for(PolicyTrigger::OverLimit);
                    if !park || self.virtualize_fade_frames() == 0 {
                        let park = if park {
                            Some((
                                virtual_slot.ok_or(VoiceRejectReason::LogicalCapacity)?,
                                reason,
                            ))
                        } else {
                            None
                        };
                        return Ok(Admission {
                            slot,
                            replace,
                            park,
                        });
                    }
                    if can_wait && virtual_slot.is_some() {
                        self.virtualize_voice_index(slot, reason);
                        self.voices[slot].handoff_to = Some(self.voices[candidate].handle);
                    }
                }
            }
        }
        if !can_wait {
            return Err(if cause == VoiceTransitionCause::RadiusBudget {
                VoiceRejectReason::RadiusBudget
            } else {
                VoiceRejectReason::Priority
            });
        }
        self.voices[candidate].virtualize_cause = cause;
        Ok(Admission {
            slot: virtual_slot.ok_or(VoiceRejectReason::LogicalCapacity)?,
            replace,
            park: None,
        })
    }

    fn virtualize_fade_frames(&self) -> u32 {
        self.shared.management.as_ref().map_or(0, |management| {
            ms_to_frames(self.audio.sample_rate, management.virtualize_fade_ms)
                .min(u32::MAX as usize) as u32
        })
    }

    fn virtualize_voice_index(&mut self, index: usize, cause: VoiceTransitionCause) -> bool {
        let real = self.config.max_voices;
        if index >= real || !self.voices[index].active || !self.voices[index].can_virtualize() {
            return false;
        }
        let fade = self.virtualize_fade_frames();
        if fade > 0 {
            if !self.voices[index].virtualizing {
                self.voices[index].start_virtualizing(fade, cause);
            }
            return true;
        }
        let Some(destination) = (real..self.staging_start).find(|&i| !self.voices[i].active) else {
            return false;
        };
        self.voices.swap(index, destination);
        self.park(destination, cause);
        true
    }

    fn finish_virtualizing_voices(&mut self) {
        if !self.voices[..self.config.max_voices]
            .iter()
            .any(|voice| voice.active && voice.virtualizing && voice.virtualize_remaining == 0)
        {
            return;
        }
        let real = self.config.max_voices;
        for index in 0..real {
            if !self.voices[index].active
                || !self.voices[index].virtualizing
                || !self.voices[index].can_virtualize()
                || self.voices[index].virtualize_remaining != 0
            {
                continue;
            }
            let Some(destination) = (real..self.staging_start).find(|&i| !self.voices[i].active)
            else {
                break;
            };
            let cause = self.voices[index].virtualize_cause;
            self.voices[index].virtualizing = false;
            self.voices.swap(index, destination);
            self.park(destination, cause);
        }
    }

    fn recover_virtualizing_voices(&mut self, mut frames: usize) -> usize {
        let Some(management) = self.shared.management.as_ref() else {
            return frames;
        };
        let realize_db = management.realize_above_db;
        let fade_in = ms_to_frames(self.audio.sample_rate, management.realize_fade_ms)
            .min(u32::MAX as usize) as u32;
        let mut refreshed = false;
        for index in 0..self.config.max_voices {
            if !self.voices[index].active
                || !self.voices[index].virtualizing
                || self.voices[index].forced_virtual
                || self.voices[index].paused
            {
                continue;
            }
            let owner = &self.voices[index];
            let recover = if let Some(handle) = owner.handoff_to {
                // Recheck the original competition before detaching a live
                // reader. A cancelled or demoted challenger no longer needs it.
                let challenger = (self.config.max_voices..self.staging_start).find(|&i| {
                    let v = &self.voices[i];
                    v.active && v.handle == handle && !v.paused && !v.forced_virtual
                });
                if let Some(i) = challenger {
                    if !refreshed {
                        self.refresh_scores();
                        refreshed = true;
                    }
                    let v = &self.voices[i];
                    self.voices[i].score_gain = self.gain_before_volume(v) * v.volume.target();
                    // Reuse admission rules (including reservations and radius),
                    // making just this fading owner eligible for replacement.
                    self.voices[index].virtualizing = false;
                    let needed = self.eligible_to_realize(&self.voices[i])
                        && self
                            .choose_slot(i, None, 0)
                            .is_ok_and(|(slot, _)| slot == index);
                    self.voices[index].virtualizing = true;
                    if needed {
                        frames = self.voices[i].virtual_span(frames, &self.parameters, &self.scene);
                    }
                    !needed
                } else {
                    true
                }
            } else {
                let gain = self.estimated_gain(owner);
                owner.virtualize_cause == VoiceTransitionCause::BelowThreshold
                    && gain > 0.
                    && 20. * gain.log10() >= realize_db
            };
            if recover {
                self.voices[index].cancel_virtualizing(fade_in);
            }
        }
        frames
    }

    fn enforce_radius_limits(&mut self) {
        self.refresh_scores();
        let mut candidates = std::mem::take(&mut self.radius_candidates);
        candidates.clear();
        candidates
            .extend((0..self.config.max_voices).filter(|&i| self.voice_radius_info(i).is_some()));
        let key = |i: usize| {
            let v = &self.voices[i];
            (
                v.event.as_ref().unwrap().voice_group.unwrap(),
                !v.paused && v.can_virtualize(),
            )
        };
        candidates.sort_unstable_by(|&a, &b| {
            key(a)
                .cmp(&key(b))
                .then_with(|| self.compare_voices(&self.voices[a], &self.voices[b]))
        });
        // Commit each independent group before recycling the scratch index.
        // A dense bucket must not discard decisions for unrelated groups.
        let mut remaining = candidates.as_slice();
        while let Some(&first) = remaining.first() {
            let group = self.voices[first]
                .event
                .as_ref()
                .unwrap()
                .voice_group
                .unwrap();
            let count = remaining.partition_point(|&i| {
                self.voices[i].event.as_ref().unwrap().voice_group == Some(group)
            });
            let (current, rest) = remaining.split_at(count);
            self.enforce_radius_group(group, current);
            remaining = rest;
        }
        self.radius_candidates = candidates;
    }

    fn enforce_radius_group(&mut self, group: u32, candidates: &[usize]) {
        let (group_index, limit) = self.begin_radius_pass(group);
        self.radius_demotions.clear();
        self.radius_kills.clear();
        for (offset, &index) in candidates.iter().enumerate() {
            let v = &self.voices[index];
            let position = self.voice_radius_position(v).expect("indexed position");
            let fixed = v.paused || !v.can_virtualize();
            let accepted = if fixed {
                Ok(true)
            } else {
                self.radius_allows_candidate(position, group, limit, None)
            };
            match accepted {
                Ok(true) if self.radius_index.insert(index, group, position, fixed) => (),
                Ok(false) => match self.voices[index].action(PolicyTrigger::OverLimit) {
                    VoicePolicy::Virtualize => self.radius_demotions.push(index),
                    VoicePolicy::Kill => self.radius_kills.push(index),
                    _ => unreachable!("registration validates the over-limit policy"),
                },
                _ => {
                    self.radius_index.deferred += (candidates.len() - offset) as u64;
                    self.record_radius_work(group_index);
                    return;
                }
            }
        }
        let kills = std::mem::take(&mut self.radius_kills);
        for &index in &kills {
            if self.voices[index].active {
                self.deactivate_voice(index, false);
            }
        }
        self.radius_kills = kills;
        // A movement-driven fade is reversible when the owner is selected
        // again. Keep admission handoffs separate from movement decisions.
        for &index in candidates {
            let v = &self.voices[index];
            if v.active
                && !v.paused
                && v.virtualizing
                && v.virtualize_cause == VoiceTransitionCause::Radius
                && v.handoff_to.is_none()
                && !v.forced_virtual
                && !self.radius_demotions.contains(&index)
            {
                let fade = ms_to_frames(
                    self.audio.sample_rate,
                    self.shared.management.as_ref().unwrap().realize_fade_ms,
                );
                self.voices[index].cancel_virtualizing(fade.min(u32::MAX as usize) as u32);
            }
        }
        let demotions = std::mem::take(&mut self.radius_demotions);
        for &index in &demotions {
            let _ = self.virtualize_voice_index(index, VoiceTransitionCause::Radius);
        }
        self.radius_demotions = demotions;
        self.record_radius_work(group_index);
    }

    fn commit_slot(&mut self, plan: Admission) -> usize {
        if let Some(index) = plan.replace {
            self.deactivate_voice(index, true);
        }
        if let Some((dest, cause)) = plan.park {
            self.voices.swap(plan.slot, dest);
            self.park(dest, cause);
        } else if self.voices[plan.slot].active {
            self.deactivate_voice(plan.slot, true);
        }
        plan.slot
    }

    fn detach_stream(&mut self, index: usize) {
        let v = &mut self.voices[index];
        self.events.stream(
            v,
            VoiceEventKind::StreamWaitCancelled,
            self.events.sample_position,
        );
        if v.stream_restore_pending {
            v.stream_restore_pending = false;
            let cancel = Garbage::RestoreStream {
                handle: v.handle,
                generation: v.stream_generation,
                target_frame: None,
            };
            self.push_garbage(cancel);
        }
        if let Some(stream) = self.voices[index].stream.take() {
            self.push_garbage(Garbage::Stream(stream));
        }
    }

    fn park(&mut self, index: usize, cause: VoiceTransitionCause) {
        self.detach_stream(index);
        self.virtual_count += 1;
        self.shared.virtualizations.fetch_add(1, Ordering::Relaxed);
        self.shared
            .peak_virtual_voices
            .fetch_max(self.virtual_count as u32, Ordering::Relaxed);
        self.events
            .notify_transition(&self.voices[index], VoiceEventKind::Virtualized, cause);
    }

    fn request_restore(&mut self, index: usize) {
        let v = &mut self.voices[index];
        // Keep room for a cancellation and all outstanding retirements.
        if v.stream_restore_pending
            || self.garbage.slots() <= self.retirement_reserve + self.logical_limit
        {
            return;
        }
        v.prepare_stream_restore();
        v.stream_generation = v.stream_generation.wrapping_add(1);
        v.stream_restore_pending = true;
        if index < self.staging_start {
            self.events.stream(
                v,
                VoiceEventKind::StreamWaiting,
                self.events.sample_position,
            );
        }
        let request = Garbage::RestoreStream {
            handle: v.handle,
            generation: v.stream_generation,
            target_frame: Some(v.source_cursor_frames()),
        };
        self.push_garbage(request);
    }

    fn finish_restore(&mut self, index: usize) -> bool {
        let v = &mut self.voices[index];
        v.stream_restore_pending = false;
        let stream = v.stream.as_ref().expect("staged stream");
        if stream.failed.load(Ordering::Acquire) || stream.consumer.slots() == 0 {
            self.events.notify(v, VoiceEventKind::StreamFailed);
            let stream = v.stream.take().unwrap();
            self.push_garbage(Garbage::Stream(stream));
            self.deactivate_voice(index, false);
            return false;
        }
        stream.set_paused(v.paused);
        v.resume_stream();
        v.explicit_seek = false;
        self.events
            .stream(v, VoiceEventKind::StreamReady, self.events.sample_position);
        true
    }

    fn advance_virtual_voices(&mut self, frames: usize) {
        let real = self.config.max_voices;
        for index in real..self.staging_start {
            if !self.voices[index].active || self.voices[index].paused {
                continue;
            }
            if self.events.detailed {
                self.report_route(index, true);
                let v = &mut self.voices[index];
                if v.stream_restore_pending && v.stream.is_none() {
                    self.events.stream(
                        v,
                        VoiceEventKind::StreamWaiting,
                        self.events.sample_position,
                    );
                }
            }
            let outcome =
                self.voices[index].advance_virtual_time(frames, &self.parameters, &self.scene);
            if let VirtualAdvance::Finished(elapsed) = outcome {
                let start = self.events.sample_position;
                self.events.sample_position += elapsed as u64;
                self.deactivate_voice(index, false);
                self.events.sample_position = start;
            }
        }
    }

    fn refresh_scores(&mut self) {
        if self.scores_valid {
            return;
        }
        for i in 0..self.config.max_voices {
            if self.voices[i].active {
                self.voices[i].score_gain = self.estimated_gain(&self.voices[i]);
            }
        }
        self.scores_valid = true;
    }

    fn restore_loops(&mut self, evaluate: bool, frames: &mut usize) {
        let real = self.config.max_voices;
        let virtuals = &self.voices[real..self.staging_start];
        let compete = evaluate
            || virtuals
                .iter()
                .any(|v| v.active && (v.realize_requested || v.stream_restore_pending));
        if !compete && self.free_real_slots() == 0 {
            return;
        }
        self.refresh_scores();
        let mut candidates = std::mem::take(&mut self.radius_candidates);
        candidates.clear();
        for offset in 0..self.staging_start.saturating_sub(real) {
            let index = real + offset;
            self.voices[index].selected = false;
            if self.voices[index].active && !self.voices[index].forced_virtual {
                // Virtual voices do not run the PCM volume ramp. A stale current
                // value must not defeat a mute or start an unnecessary prefill.
                let v = &self.voices[index];
                self.voices[index].score_gain = self.gain_before_volume(v) * v.volume.target();
            }
            let voice = &self.voices[index];
            if !voice.active
                || voice.paused
                || voice.forced_virtual
                || !self.eligible_to_realize(voice)
            {
                continue;
            }
            candidates.push(index);
        }
        candidates.sort_unstable_by(|&a, &b| {
            let a_reserved = self.voice_group_needs_reserved(&self.voices[a]);
            let b_reserved = self.voice_group_needs_reserved(&self.voices[b]);
            b_reserved
                .cmp(&a_reserved)
                .then_with(|| self.compare_voices(&self.voices[a], &self.voices[b]))
        });

        let pending_handoff = self.voices[..real]
            .iter()
            .any(|v| v.active && v.virtualizing && v.handoff_to.is_some());
        let mut waiting = 0usize;
        let mut weakest = None;
        for i in candidates.iter().copied() {
            // Do not fade out a live owner on the strength of an expired
            // prefill. Only the generation checked in RestoreStream can bind.
            if self.voices[i].stream_restore_pending
                && self.voices[i]
                    .stream
                    .as_ref()
                    .is_some_and(|s| !s.failed.load(Ordering::Acquire))
                && !self.voices[i].align_restore()
            {
                self.voices[i].stream_restore_pending = false;
                let stale = self.voices[i].stream.take().expect("staged reader");
                self.push_garbage(Garbage::Stream(stale));
            }
            // One challenger must never start fading a second owner while
            // waiting for its original slot. Keep any prefetched stream alive.
            if pending_handoff
                && self.voices[..real].iter().any(|v| {
                    v.active && v.virtualizing && v.handoff_to == Some(self.voices[i].handle)
                })
            {
                self.voices[i].selected = true;
                continue;
            }
            let free = self.free_real_slots();
            if waiting > 0 && free <= waiting && self.voices[i].streaming() {
                continue;
            }
            if free == 0 {
                if !compete {
                    break;
                }
                let (priority, gain) = *weakest.get_or_insert_with(|| {
                    let v = self.voices[..real]
                        .iter()
                        .max_by(|a, b| self.compare_voices(a, b))
                        .unwrap();
                    (v.priority, v.score_gain)
                });
                let v = &self.voices[i];
                if (v.priority, v.score_gain) <= (priority, gain)
                    && !self.voice_group_needs_reserved(v)
                {
                    continue;
                }
            }
            let Ok((slot, cause)) = self.choose_slot(i, None, waiting) else {
                continue;
            };
            if self.voices[slot].active && !compete {
                continue;
            }
            // Wait for a decoder before displacing PCM or a non-loanable
            // stream. A loanable stream may need to release the only permit.
            if self.voices[i].streaming() && self.voices[slot].active {
                let victim = &self.voices[slot];
                if self.voices[i].stream.is_none()
                    && !(victim.streaming() && victim.can_virtualize_for(PolicyTrigger::OverLimit))
                {
                    self.voices[i].selected = true;
                    self.request_restore(i);
                    waiting += 1;
                    continue;
                }
                if self.voices[i]
                    .stream
                    .as_ref()
                    .is_some_and(|s| s.failed.load(Ordering::Acquire) || s.consumer.slots() == 0)
                {
                    self.finish_restore(i);
                    continue;
                }
            }
            if self.voices[slot].active {
                if self.voices[slot].can_virtualize_for(PolicyTrigger::OverLimit) {
                    self.virtualize_voice_index(slot, cause);
                    if self.voices[slot].active {
                        self.voices[slot].handoff_to = Some(self.voices[i].handle);
                        self.voices[i].selected = true;
                        *frames =
                            self.voices[i].virtual_span(*frames, &self.parameters, &self.scene);
                        break;
                    }
                } else {
                    self.deactivate_voice(slot, true);
                }
            }
            if self.voices[i].streaming() {
                if self.voices[i].stream.is_none() {
                    self.voices[i].selected = true;
                    self.request_restore(i);
                    waiting += 1;
                    continue;
                }
                if !self.finish_restore(i) {
                    continue;
                }
            }
            weakest = None;
            self.voices.swap(slot, i);
            self.voices[slot].realize_requested = false;
            self.virtual_count -= 1;
            let realize_fade = self
                .shared
                .management
                .as_ref()
                .map_or(5.0, |management| management.realize_fade_ms);
            self.voices[slot].restart(ms_to_frames(self.audio.sample_rate, realize_fade) as u32);
            self.shared.realizations.fetch_add(1, Ordering::Relaxed);
            self.events.notify_transition(
                &self.voices[slot],
                VoiceEventKind::Realized,
                VoiceTransitionCause::Recovered,
            );
        }
        for i in real..self.staging_start {
            self.voices[i].realize_requested = false;
            let v = &self.voices[i];
            if v.active && !v.selected && (v.stream_restore_pending || v.stream.is_some()) {
                self.detach_stream(i);
            }
        }
        self.radius_candidates = candidates;
    }

    fn estimated_gain(&self, voice: &Voice) -> f32 {
        let (base, target) = self.source_gains(voice);
        let gains = self.scene.gains(voice, false);
        base * voice.gain_ramp(target).upper_bound_after(0)
            * (gains.direct.upper_bound_after(0)
                * gains.route(&self.mixer, voice.bus, self.scene.wet_bus(voice), 0)
                + gains.reflected(&self.scene, &self.mixer, 0))
            * Self::estimated_volume(voice)
    }

    fn report_route(&mut self, index: usize, virtualized: bool) {
        let voice = &mut self.voices[index];
        let gains = self.scene.gains(voice, virtualized);
        let route = gains.route(&self.mixer, voice.bus, self.scene.wet_bus(voice), 0);
        self.events.route(
            voice,
            route == 0. && gains.reflected(&self.scene, &self.mixer, 0) == 0.,
        );
    }

    fn estimated_volume(voice: &Voice) -> f32 {
        if voice.streaming() && (voice.stream.is_none() || voice.stream_restore_pending) {
            voice.volume.target()
        } else {
            voice.volume.current().max(voice.volume.target())
        }
    }

    fn gain_before_volume(&self, voice: &Voice) -> f32 {
        let (base, target) = self.source_gains(voice);
        let gains = self.scene.gains(voice, true);
        (base
            * target.0
            * (gains.direct.target()
                * gains.route(&self.mixer, voice.bus, self.scene.wet_bus(voice), 0)
                + gains.reflected(&self.scene, &self.mixer, 0)))
        .max(0.)
    }

    fn source_gains(&self, voice: &Voice) -> (f32, (f32, Option<f32>)) {
        let Some(event) = &voice.event else {
            return (0.0, (0.0, None));
        };
        let (parameter_gain, _, _, ms) =
            eval_parameter_mappings(event, &self.parameters, voice.instance.as_deref());
        (voice.base_gain.max(0.0), (parameter_gain, ms[0]))
    }

    fn eligible_to_realize(&self, voice: &Voice) -> bool {
        let Some(management) = &self.shared.management else {
            return true;
        };
        if voice.forced_virtual {
            return false;
        }
        let gain = voice.score_gain;
        let policy_leaves_play =
            voice.action(PolicyTrigger::BelowThreshold) != VoicePolicy::ContinueToPlay;
        let quiet = gain <= 0.0 || 20.0 * gain.log10() < management.realize_above_db;
        // A host request advances the evaluation time, never the audibility threshold.
        !(policy_leaves_play && quiet)
    }

    fn compare_voices(&self, a: &Voice, b: &Voice) -> std::cmp::Ordering {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.score_gain.total_cmp(&a.score_gain))
            .then_with(|| a.handle.cmp(&b.handle))
    }

    /// Apply the current threshold decision and split at the next crossing.
    fn virtualize_quiet_loops(&mut self, mut frames: usize, restore_due: &mut bool) -> usize {
        let Some(management) = &self.shared.management else {
            return frames;
        };
        let threshold = 10f32.powf(management.virtualize_below_db / 20.0);
        for index in 0..self.config.max_voices {
            let v = &self.voices[index];
            if !v.active || v.paused || v.virtualizing || !v.can_virtualize() {
                continue;
            }
            let action = v.action(PolicyTrigger::BelowThreshold);
            if action == VoicePolicy::ContinueToPlay {
                continue;
            }
            let (base, target) = self.source_gains(v);
            let gain_ramp = v.gain_ramp(target);
            let gains = self.scene.gains(v, false);
            // Finish the last send ramp before reclaiming a reflected-only loop.
            if self.scene.environment.fading_out()
                && gains.reflected(&self.scene, &self.mixer, 0) > 0.
            {
                continue;
            }
            let wet = self.scene.wet_bus(v);
            let route = gains.route(&self.mixer, v.bus, wet, 0);
            let gain = base
                * gain_ramp.upper_bound_after(0)
                * (gains.direct.upper_bound_after(0) * route
                    + gains.reflected(&self.scene, &self.mixer, 0));
            if gain * Self::estimated_volume(v) > threshold {
                // The route estimate and max(current, target) are monotone
                // until the next command. Search only if a crossing is due.
                let quiet_at = |offset: usize| {
                    let route = gains.route(&self.mixer, v.bus, wet, offset);
                    if base
                        * target.0
                        * (gains.direct.target() * route
                            + gains.reflected(&self.scene, &self.mixer, offset))
                        * v.volume.target()
                        > threshold
                    {
                        return false;
                    }
                    let volume = if Self::estimated_volume(v) == v.volume.target() {
                        v.volume.target()
                    } else {
                        v.volume.upper_bound_after(offset)
                    };
                    base * gain_ramp.upper_bound_after(offset)
                        * (gains.direct.upper_bound_after(offset) * route
                            + gains.reflected(&self.scene, &self.mixer, offset))
                        * volume
                        <= threshold
                };
                // No need to split if the crossing coincides with the end
                // of the current span (including a previously found split).
                if frames > 1 && quiet_at(frames - 1) {
                    let mut first = 1;
                    while first < frames {
                        let mid = first + (frames - first) / 2;
                        if quiet_at(mid) {
                            frames = mid;
                        } else {
                            first = mid + 1;
                        }
                    }
                }
                self.voices[index].quiet_tail_remaining = None;
                continue;
            }
            // The gain ramp precedes the FIR and low-pass. Give the last
            // audible input time to reach the ears before retiring the slot.
            // A muted downstream route already gates the delayed output.
            if route > 0. && v.spatial_enabled && v.has_started {
                let remaining = v.quiet_tail_remaining.unwrap_or_else(|| {
                    let ears = self
                        .binaural
                        .as_ref()
                        .and_then(|b| b.convolver_for(index, v.handle));
                    v.acoustic_tail_frames(ears)
                });
                if remaining > 0 {
                    self.voices[index].quiet_tail_remaining = Some(remaining);
                    frames = frames.min(remaining);
                    continue;
                }
            }
            *restore_due = true;
            if self.events.detailed {
                self.report_route(index, false);
            }
            match action {
                VoicePolicy::Kill => self.deactivate_voice(index, false),
                VoicePolicy::Virtualize => {
                    self.virtualize_voice_index(index, VoiceTransitionCause::BelowThreshold);
                }
                _ => {}
            }
        }
        frames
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
        if index >= self.config.max_voices && index < self.staging_start {
            self.park(index, self.voices[index].virtualize_cause);
        } else if voice.streaming() && voice.stream.is_none() {
            if let Some(dest) =
                (self.config.max_voices..self.staging_start).find(|&i| !self.voices[i].active)
            {
                self.voices.swap(index, dest);
                self.park(dest, VoiceTransitionCause::OverLimit);
            } else {
                self.request_restore(index);
            }
        }
        self.shared.total_plays.fetch_add(1, Ordering::Relaxed);
    }

    fn activate_scheduled(&mut self, index: usize, now: u64) {
        let event = self.voices[index].event.clone().expect("pending event");
        // Assess lateness when the source can actually start, including after
        // Pause/Resume or asynchronous prefill. Check EOF before any steal.
        let elapsed = now.saturating_sub(self.voices[index].start_sample);
        let mut cursor = None;
        if elapsed > 0
            && let Some(policy) = self.voices[index].late
        {
            self.shared.late_plays.fetch_add(1, Ordering::Relaxed);
            if policy == LatePolicy::CatchUp {
                let (_, pitch, _, _) = eval_parameter_mappings(
                    &event,
                    &self.parameters,
                    self.voices[index].instance.as_deref(),
                );
                let v = &self.voices[index];
                cursor = Some(elapsed as f64 * v.pitch_rate(pitch, self.scene.target(v).mix.pitch));
            }
        }
        let unavailable = self.voices[index].stream.as_ref().is_some_and(|s| {
            s.failed.load(Ordering::Acquire)
                || (s.finished.load(Ordering::Acquire) && s.consumer.slots() == 0)
        });
        // Skip rechecks readiness at admission. Prefill may have completed
        // since the pending-start scan, especially for a late segment.
        let skip_unready = !unavailable
            && self.voices[index].late == Some(LatePolicy::Skip)
            && self.voices[index]
                .stream
                .as_ref()
                .map_or_else(|| self.voices[index].streaming(), StreamHandle::preparing);
        if skip_unready {
            self.events
                .stream(&mut self.voices[index], VoiceEventKind::StreamWaiting, now);
        }
        let missed = !unavailable
            && (cursor.is_some_and(|pos| {
                event.loop_mode == LoopMode::Once
                    && pos >= event.clips[self.voices[index].clip_index].asset.frames() as f64
            }) || self.voices[index].late == Some(LatePolicy::Skip)
                && now > self.voices[index].start_sample
                || skip_unready);
        let admission = if unavailable {
            Err(VoiceRejectReason::SourceUnavailable)
        } else if missed {
            Err(VoiceRejectReason::MissedStart)
        } else {
            if self.shared.management.is_some() {
                self.admission(index, &event, now)
            } else {
                self.legacy_admission(&event, self.voices[index].priority, now)
            }
        };
        drop(event);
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
                self.events.notify_voice(
                    &self.voices[index],
                    VoiceEventKind::Rejected,
                    Some(reason),
                    None,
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
        origin: TraceSource,
        reason: VoiceRejectReason,
    ) {
        if let Some(ctx) = &instance {
            ctx.ticket.reject_with(reason);
        }
        self.events.emit(
            handle,
            instance.as_deref(),
            Some((&event, origin)),
            VoiceEventKind::Rejected,
            Some(reason),
            None,
        );
        if let Some(ctx) = instance {
            self.push_garbage(Garbage::Instance(ctx));
        }
        self.shared.rejected_plays.fetch_add(1, Ordering::Relaxed);
        if let Some(stream) = stream {
            self.push_garbage(Garbage::Stream(stream));
        }
        self.push_garbage(Garbage::Event(handle, event));
    }

    fn deactivate_voice(&mut self, index: usize, stolen: bool) {
        let voice = &self.voices[index];
        if !voice.active {
            return;
        }
        if index >= self.staging_start {
            if let Some(ctx) = &voice.instance {
                ctx.ticket.transition(InstanceState::Cancelled);
            }
            self.events.notify_voice(
                voice,
                VoiceEventKind::Cancelled,
                voice.music().map(|_| VoiceRejectReason::Stopped),
                None,
            );
            self.retire(index);
            return;
        }
        if !voice.stream_restore_pending
            && voice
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
        if index >= self.staging_start {
            self.pending_count -= 1;
            self.music_reserved -= usize::from(self.voices[index].music().is_some());
        } else if index >= self.config.max_voices {
            self.virtual_count -= 1;
        }
        let voice = &mut self.voices[index];
        voice.active = false;
        let handle = voice.handle;
        let stream = voice.stream.take();
        let event = voice.event.take();
        if let Some(ctx) = voice.instance.take() {
            self.push_garbage(Garbage::Instance(ctx));
        }
        if let Some(stream) = stream {
            self.push_garbage(Garbage::Stream(stream));
        }
        if let Some(event) = event {
            self.push_garbage(Garbage::Event(handle, event));
        }
        loop {
            let effect = self.voices[index].effects.pop();
            match effect {
                Some(effect) => {
                    let bytes = effect.resident_bytes();
                    self.push_garbage(Garbage::VoiceEffect { effect, bytes });
                }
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
            || (self.voices[index].streaming()
                && (self.voices[index].stream.is_none()
                    || self.voices[index].stream_restore_pending))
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
        if voice.virtualizing {
            voice.cancel_virtualizing(fade_frames);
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

    fn render_voices<const OFFLINE: bool>(
        &mut self,
        frames: usize,
        block_start: u64,
        virtual_at_start: usize,
    ) -> bool {
        let mut active_count = (self.pending_count + self.virtual_count) as u32;

        let mut finished_count = (virtual_at_start - self.virtual_count) as u32;
        if let Some(pool) = &mut self.binaural {
            pool.select(&self.voices, frames, !OFFLINE);
        }
        let mut motion_sample = None;
        let mut real_used = 0u32;
        for index in 0..self.config.max_voices {
            let voice = &mut self.voices[index];
            if !voice.active {
                continue;
            }
            real_used += 1;
            let reflect = self.scene.environment.active && voice.spatial_enabled;
            let probe = (self.motion_voice == Some(voice.handle) && voice.spatial_enabled)
                .then(std::time::Instant::now);
            let finished = render_voice::<OFFLINE>(
                voice,
                frames,
                &self.audio,
                &self.scene,
                self.binaural.as_mut().map(|pool| (pool, index)),
                &mut self.pitch_filters,
                &self.parameters,
                block_start,
                &mut self.voice_scratch,
                reflect.then_some(&mut self.room[..frames]),
            );
            if let Some(start) = probe
                && voice.source_frames > 0
            {
                let ns = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
                motion_sample = Some(crate::MotionSample::capture(
                    voice,
                    &self.scene,
                    self.binaural.as_ref(),
                    index,
                    block_start,
                    ns,
                ));
            }
            let bus = voice.bus;
            if self.events.detailed && !voice.paused {
                self.events.sample_position = block_start;
                let route =
                    voice
                        .spatial_gains
                        .route(&self.mixer, bus, self.scene.wet_bus(voice), 0);
                self.events.route(
                    voice,
                    route == 0. && voice.spatial_gains.reflected(&self.scene, &self.mixer, 0) == 0.,
                );
                if voice.source_frames > 0 && voice.stream_wait.is_some() {
                    self.events
                        .stream(voice, VoiceEventKind::StreamReady, block_start);
                }
                if voice.underrun {
                    self.events.stream(
                        voice,
                        VoiceEventKind::StreamStarved,
                        block_start + u64::from(voice.source_frames),
                    );
                } else if voice.stream.is_none() && voice.streaming() {
                    self.events
                        .stream(voice, VoiceEventKind::StreamWaiting, block_start);
                }
            }
            if voice.rendered_frames > 0 {
                self.shared
                    .source_frames_read
                    .fetch_add(voice.source_frames as u64, Ordering::Relaxed);
                self.shared
                    .rendered_voice_blocks
                    .fetch_add(1, Ordering::Relaxed);
            }
            if voice.dsp_calls > 0 {
                self.shared
                    .dsp_calls
                    .fetch_add(voice.dsp_calls as u64, Ordering::Relaxed);
            }
            if voice.underrun {
                self.shared.stream_underruns.fetch_add(1, Ordering::Relaxed);
            }
            self.mixer.add_to_bus(bus, &self.voice_scratch, frames);
            if voice.rendered_frames > 0
                && let Some(wet) = self.scene.wet_bus(voice)
            {
                voice
                    .spatial_gains
                    .send(&mut self.voice_scratch, frames, &mut self.mixer, wet);
            }
            if finished {
                self.events.sample_position = block_start + u64::from(voice.rendered_frames);
                finished_count += 1;
                self.deactivate_voice(index, false);
            } else {
                active_count += 1;
            }
        }
        if self.motion_voice.is_some() {
            self.shared.motion.publish(motion_sample);
        }
        self.shared
            .active_voices
            .store(active_count, Ordering::Relaxed);
        self.shared
            .peak_voices
            .fetch_max(active_count + finished_count, Ordering::Relaxed);
        self.shared
            .peak_real_voices
            .fetch_max(real_used, Ordering::Relaxed);
        finished_count != 0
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
    park: Option<(usize, VoiceTransitionCause)>,
}

struct SlotRules {
    candidate: usize,
    replace: Option<usize>,
    group: Option<u32>,
    full: bool,
    reserved: bool,
    must_preserve_loan: bool,
    stream_only: bool,
}

impl Drop for EngineRenderer {
    fn drop(&mut self) {
        self.shutdown.close();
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
    fn both_pose_commands_count_only_changes_in_this_block() {
        let (c, mut r) = crate::create_engine(EngineConfig::default()).unwrap();
        let id = c
            .load_asset_bytes("tone", kokoro_testdata::TONE_WAV, Some("wav"))
            .unwrap();
        c.register_event(
            crate::EventDefinition::new("tone", BusId::MASTER)
                .with_clip(crate::ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
        let first = [1., 0., 0.];
        let h = c
            .play_event_with("tone", crate::PlayOptions::new().at_position(first))
            .unwrap();
        let emitter = c.create_emitter().unwrap();
        c.set_emitter_position(emitter, first).unwrap();
        r.render_block(1);
        for (position, expected) in [(first, 0), ([0., 0., 1.], 2), ([0., 0., 1.], 0)] {
            c.set_voice_position(h, position).unwrap();
            c.set_emitter_position(emitter, position).unwrap();
            r.render_block(1);
            assert_eq!(r.scene.moved, expected);
        }
    }

    #[test]
    fn resume_refills_a_parked_decoder_before_the_next_callback() {
        use std::time::{Duration, Instant};
        let (c, mut r) =
            crate::create_engine(EngineConfig::default().with_max_commands(1)).unwrap();
        let id = c
            .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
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
            .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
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
        assert_eq!(c.read_logs(1)[0].code, crate::LogCode::StreamFailed);
    }

    // Feed only an interpolation pair. The decoder neither refills the ring
    // nor publishes EOF until the test explicitly does so.
    fn start_stalled_stream(
        control: &crate::EngineControl,
        renderer: &mut EngineRenderer,
    ) -> VoiceHandle {
        use crate::stream::StreamFrame;
        use std::sync::atomic::AtomicBool;
        let id = control
            .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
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
            history: Box::new([[0.; 2]; crate::source::HISTORY]),
            id: 1,
            consumer,
            flags: Default::default(),
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
        };
        let voice = VoiceHandle(999);
        renderer.handle_play(
            voice,
            control.registered_event(event).unwrap(),
            PlayOptions::default(),
            Some(stream),
            Some(0),
            None,
            None,
        );
        voice
    }

    #[test]
    fn stalled_one_shot_does_not_split_the_graph_per_sample_while_a_loop_waits() {
        let (control, mut renderer) = crate::create_engine_with_voice_management(
            EngineConfig::default().with_max_voices(1),
            crate::VoiceManagementConfig::new(2),
        )
        .unwrap();
        let stream = start_stalled_stream(&control, &mut renderer);
        let asset = control
            .register_asset_buffer(None, AudioBuffer::new(1, 32), 48000)
            .unwrap();
        control
            .register_event(
                crate::EventDefinition::new("loop", BusId::MASTER)
                    .with_clip(crate::ClipDefinition::new(control.asset(asset).unwrap()))
                    .with_loop_mode(LoopMode::Loop)
                    .with_priority(0),
            )
            .unwrap();
        let waiting = control.play_event("loop").unwrap();
        renderer.render_block(512);
        assert_eq!(control.stats().virtual_voices, 1);
        let stats = control.voice_management_diagnostics();
        assert_eq!(stats.source_frames_read, 1);
        assert!(stats.rendered_voice_blocks <= 2);
        assert!((1..=2).contains(&control.stats().stream_underruns));

        // The final sample is now known to be the last. Release the slot and
        // realize the waiting loop immediately after that sample.
        renderer.voices[0]
            .stream
            .as_ref()
            .unwrap()
            .finished
            .store(true, Ordering::Release);
        renderer.render_block(64);
        let changes: Vec<_> = std::iter::from_fn(|| control.poll_voice_event())
            .filter(|e| matches!(e.kind, VoiceEventKind::Finished | VoiceEventKind::Realized))
            .map(|e| (e.handle, e.kind, e.sample_position))
            .collect();
        assert_eq!(
            changes,
            [
                (stream, VoiceEventKind::Finished, 513),
                (waiting, VoiceEventKind::Realized, 513),
            ]
        );
    }

    #[test]
    fn stalled_stream_cannot_hold_a_stopping_voice() {
        let (control, mut renderer) = crate::create_engine(EngineConfig::default()).unwrap();
        control.set_playback_diagnostics(true);
        let voice = start_stalled_stream(&control, &mut renderer);
        renderer.render_block(1);
        control.stop_with_fade(voice, 1.0).unwrap();
        renderer.render_block(47);
        assert_eq!(control.stats().active_voices, 1);
        renderer.render_block(1);
        assert_eq!(control.stats().active_voices, 0);
        assert_eq!(control.stats().stream_underruns, 2);
        let logs = control.read_logs(10);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].code, crate::LogCode::StreamUnderrun);
        assert_eq!(logs[0].count, 2);
        assert!(control.read_logs(10).is_empty());
        let waits: Vec<_> = std::iter::from_fn(|| control.poll_voice_trace())
            .filter(|row| row.event.kind == VoiceEventKind::StreamStarved)
            .map(|row| row.event.sample_position)
            .collect();
        assert_eq!(waits, [1]);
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
                smoothing_ms: 5.,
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
                    smoothing_ms: 5.,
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
                                        kokoro_testdata::TONE_WAV,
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
                                        kokoro_testdata::TONE_WAV,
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
