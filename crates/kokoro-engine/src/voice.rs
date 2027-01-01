use crate::binaural::{Convolver, FIR_GROUP, OcclusionFilter, PreparedBinaural};
use crate::parameters::{ParameterSlot, eval_parameter_mappings};
use crate::source::{ReadResult, SourceReader};
use crate::stream::StreamHandle;
use crate::{
    event::{RealizePolicy, RegisteredEvent, VoicePolicy},
    instance::InstanceData,
    shared::VoiceTransitionCause,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PolicyTrigger {
    BelowThreshold,
    OverLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VirtualAdvance {
    Continue,
    Finished(usize),
}
use crate::spatial::{SpatialGains, SpatialScene};
use kokoro_dsp::{AudioEffect, EffectChain, SmoothedValue};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SpatialPosition {
    None,
    Fixed([f32; 3]),
    Emitter(EmitterId),
}

pub(crate) struct VoiceInit {
    pub(crate) handle: VoiceHandle,
    pub(crate) event: Arc<RegisteredEvent>,
    pub(crate) instance: Option<Box<InstanceData>>,
    pub(crate) base_priority: u8,
    pub(crate) clip_index: usize,
    pub(crate) base_gain: f32,
    pub(crate) initial_volume: f32,
    pub(crate) base_pitch: f32,
    pub(crate) pitch_factor: f32,
    pub(crate) parameter_gain: f32,
    pub(crate) parameter_pitch: f32,
    pub(crate) parameter_pan: f32,
    pub(crate) looping: bool,
    pub(crate) bus: BusId,
    pub(crate) priority: u8,
    pub(crate) spatial_enabled: bool,
    pub(crate) spatial_profile: crate::SpatialProfile,
    pub(crate) spatial_position: SpatialPosition,
    pub(crate) fade_in_frames: u32,
    pub(crate) default_fade_out_frames: u32,
    pub(crate) sample_rate: u32,
    pub(crate) loop_start: u64,
    pub(crate) loop_end: u64,
    pub(crate) start_sample: u64,
    pub(crate) stream: Option<StreamHandle>,
}

/// Source playback and effect draining are separate lifecycle states.
pub(crate) struct Voice {
    pub(crate) late: Option<crate::LatePolicy>,
    pub(crate) requested_sample: Option<u64>,
    pub(crate) has_started: bool,
    pub(crate) underrun: bool,
    pub(crate) route_muted: bool,
    pub(crate) stream_wait: Option<crate::VoiceEventKind>,
    pub(crate) active: bool,
    pub(crate) handle: VoiceHandle,
    pub(crate) event: Option<Arc<RegisteredEvent>>,
    pub(crate) instance: Option<Box<InstanceData>>,
    pub(crate) base_priority: u8,
    pub(crate) event_id: EventId,
    pub(crate) clip_index: usize,
    pub(crate) base_gain: f32,
    pub(crate) volume: SmoothedValue,
    pub(crate) base_pitch: f32,
    pub(crate) pitch_factor: f32,
    parameter_gain: SmoothedValue,
    parameter_pitch: SmoothedValue,
    pitch_initialized: bool,
    parameter_pan: SmoothedValue,
    looping: bool,
    pub(crate) bus: BusId,
    pub(crate) priority: u8,
    pub(crate) paused: bool,
    pub(crate) stopping: bool,
    pub(crate) spatial_enabled: bool,
    pub(crate) spatial_profile: crate::SpatialProfile,
    pub(crate) spatial_gains: SpatialGains,
    doppler: SmoothedValue,
    doppler_initialized: bool,
    pub(crate) spatial_position: SpatialPosition,
    spatial_left: SmoothedValue,
    spatial_right: SmoothedValue,
    spatial_initialized: bool,
    reset_acoustics: bool,
    occlusion_filter: OcclusionFilter,
    /// None while audible, Some(0) once the pre-threshold samples have cleared.
    pub(crate) quiet_tail_remaining: Option<usize>,
    pub(crate) fade_in_frames: u32,
    fade_in_pos: u32,
    fade_in_from: f32,
    pub(crate) fade_out_frames: u32,
    pub(crate) fade_out_remaining: u32,
    pub(crate) default_fade_out_frames: u32,
    loop_start: u64,
    loop_end: u64,
    pub(crate) start_sample: u64,
    tail_remaining: usize,
    source_finished: bool,
    source: SourceReader,
    pub(crate) effects: EffectChain,
    pub(crate) stream: Option<StreamHandle>,
    pub(crate) stream_generation: u64,
    pub(crate) explicit_seek: bool,
    pub(crate) stream_restore_pending: bool,
    pub(crate) restore_buffer_start: u64,
    pub(crate) selected: bool,
    pub(crate) score_gain: f32,
    pub(crate) forced_virtual: bool,
    pub(crate) realize_requested: bool,
    pub(crate) rendered_frames: u32,
    pub(crate) source_frames: u32,
    pub(crate) dsp_calls: u32,
    sample_rate: u32,
    pub(crate) virtual_elapsed_frames: u64,
    pub(crate) virtualizing: bool,
    pub(crate) virtualize_remaining: u32,
    virtualize_total: u32,
    /// Candidate which needs this slot, if the fade was caused by contention.
    pub(crate) handoff_to: Option<VoiceHandle>,
    pub(crate) virtualize_cause: VoiceTransitionCause,
}

fn automate(ramp: &mut SmoothedValue, target: f32, ms: Option<f32>) {
    if let Some(duration) = ms {
        ramp.set_smoothing_ms(duration);
        if duration == 0. {
            ramp.set_immediate(target);
            return;
        }
    }
    ramp.set_target(target);
}
impl Voice {
    /// Mirror the target the next render call will use, without advancing it.
    pub(crate) fn gain_ramp(&self, (target, ms): (f32, Option<f32>)) -> SmoothedValue {
        let mut ramp = self.parameter_gain;
        if self.has_started {
            automate(&mut ramp, target, ms);
        } else {
            ramp.set_immediate(target);
        }
        ramp
    }

    pub(crate) fn music(&self) -> Option<&crate::music::MusicPart> {
        self.instance.as_ref()?.music.as_ref()
    }

    pub(crate) fn can_virtualize(&self) -> bool {
        self.music().is_none() && !self.stopping && !self.source_finished
    }

    pub(crate) fn action(&self, trigger: PolicyTrigger) -> VoicePolicy {
        let Some(event) = self.event.as_ref() else {
            return VoicePolicy::Kill;
        };
        let action = match trigger {
            PolicyTrigger::BelowThreshold => event.below_threshold,
            PolicyTrigger::OverLimit => event.over_limit,
        };
        action.resolve(self.looping)
    }

    pub(crate) fn can_virtualize_for(&self, trigger: PolicyTrigger) -> bool {
        self.can_virtualize() && self.action(trigger) == VoicePolicy::Virtualize
    }

    pub(crate) fn realize_policy(&self) -> RealizePolicy {
        let policy = self
            .event
            .as_ref()
            .map_or(RealizePolicy::Restart, |event| event.on_realize);
        match policy {
            RealizePolicy::Auto if self.streaming() => RealizePolicy::Resume,
            RealizePolicy::Auto => RealizePolicy::Restart,
            explicit => explicit,
        }
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.source_finished
    }

    pub(crate) fn ready_to_render(&self) -> bool {
        !self.paused && (self.stream.is_some() || !self.streaming())
    }

    pub(crate) fn streaming(&self) -> bool {
        self.event
            .as_ref()
            .is_some_and(|e| e.clips[self.clip_index].asset.is_streaming())
    }

    pub(crate) fn seek_stream(&mut self, frame: u64) {
        self.reset_stream_state();
        self.source.set_stream_cursor(frame as f64);
    }

    /// A stream handoff only repositions the reader. The actual bind resets
    /// eligible effects once, in `restart`.
    pub(crate) fn prepare_stream_restore(&mut self) {
        if !self.explicit_seek && self.realize_policy() == RealizePolicy::Restart {
            self.source.set_stream_cursor(0.0);
        }
    }

    pub(crate) fn resume_stream(&mut self) {
        self.source.set_stream_cursor(self.source.cursor());
    }

    pub(crate) fn source_cursor_frames(&self) -> u64 {
        self.source.cursor().max(0.0).floor() as u64
    }

    /// Align a prefilled reader with the live elapsed-time cursor, including
    /// the time spent waiting for a permit or for a previous owner's fade.
    /// A complete loop is interchangeable with any later iteration.
    pub(crate) fn align_restore(&mut self) -> bool {
        let now = self.source_cursor_frames();
        let start = self.restore_buffer_start;
        if start == now {
            return true;
        }
        let skip = if now >= start {
            now - start
        } else if self.looping && self.loop_end > start && now >= self.loop_start {
            self.loop_end - start + (now - self.loop_start)
        } else {
            return false;
        };
        let stream = self.stream.as_mut().expect("staged reader");
        if skip >= stream.consumer.slots() as u64 {
            return false;
        }
        // StreamFrame is Copy: consuming a chunk advances the ring in one step.
        stream
            .consumer
            .read_chunk(skip as usize)
            .expect("checked buffered frames")
            .commit_all();
        self.restore_buffer_start = now;
        true
    }

    pub(crate) fn restart(&mut self, transition_frames: u32) {
        if !self.streaming() && self.realize_policy() == RealizePolicy::Restart {
            self.source.reset();
        }
        self.effects.reset_handoff();
        self.fade_in_frames = self.fade_in_frames.max(transition_frames);
        self.fade_in_pos = 0;
        self.fade_in_from = 0.0;
        self.spatial_initialized = false;
        self.reset_acoustics = true;
        self.quiet_tail_remaining = None;
        self.has_started = false;
        // An elapsed timeline keeps its live pitch ramp across rebinds. Other
        // parameters still initialize from the current scene on the first frame.
        self.pitch_initialized = self.realize_policy() == RealizePolicy::PlayFromElapsedTime;
        self.doppler_initialized &= self.pitch_initialized;
        self.virtual_elapsed_frames = 0;
    }

    pub(crate) fn start_virtualizing(&mut self, frames: u32, cause: VoiceTransitionCause) {
        if frames == 0 {
            return;
        }
        self.virtualizing = true;
        self.virtualize_remaining = frames;
        self.virtualize_total = frames;
        self.handoff_to = None;
        self.virtualize_cause = cause;
    }

    pub(crate) fn cancel_virtualizing(&mut self, fade_in_frames: u32) {
        if !self.virtualizing {
            return;
        }
        let fade_in = self.fade_in_gain();
        let virtual_fade = self.virtualize_remaining as f32 / self.virtualize_total.max(1) as f32;
        self.virtualizing = false;
        self.virtualize_remaining = 0;
        self.virtualize_total = 0;
        self.handoff_to = None;
        self.virtualize_cause = VoiceTransitionCause::OverLimit;
        self.fade_in_frames = fade_in_frames;
        self.fade_in_pos = 0;
        self.fade_in_from = (fade_in * virtual_fade).clamp(0.0, 1.0);
    }

    fn fade_in_gain(&self) -> f32 {
        if self.fade_in_pos < self.fade_in_frames {
            let progress = self.fade_in_pos as f32 / self.fade_in_frames as f32;
            self.fade_in_from + (1.0 - self.fade_in_from) * progress
        } else {
            1.0
        }
    }

    pub(crate) fn pitch_rate(&self, parameter_pitch: f32, doppler: f32) -> f64 {
        (self.base_pitch * self.pitch_factor * parameter_pitch * doppler).clamp(0.01, 16.0) as f64
    }

    fn set_doppler(&mut self, factor: f32) {
        if self.doppler_initialized {
            self.doppler.set_target(factor);
        } else {
            self.doppler.set_immediate(factor);
            self.doppler_initialized = true;
        }
    }

    pub(crate) fn advance_virtual_time(
        &mut self,
        frames: usize,
        parameters: &[ParameterSlot],
        scene: &SpatialScene,
    ) -> VirtualAdvance {
        let Some(event) = self.event.clone() else {
            return VirtualAdvance::Continue;
        };
        let mut outcome = VirtualAdvance::Continue;
        let mut frames = frames;
        if let Some(max_ms) = event.max_virtual_ms {
            let timeout = self.timeout_frames(max_ms);
            let remaining = timeout.saturating_sub(self.virtual_elapsed_frames);
            if remaining <= frames as u64 {
                frames = remaining as usize;
                outcome = VirtualAdvance::Finished(frames);
            }
            self.virtual_elapsed_frames = self.virtual_elapsed_frames.saturating_add(frames as u64);
        }
        if event.on_realize != RealizePolicy::PlayFromElapsedTime {
            return outcome;
        }
        if self.source_finished {
            return VirtualAdvance::Finished(0);
        }
        let total = self.virtual_source_end();
        let (_, parameter_pitch, _, ms) =
            eval_parameter_mappings(&event, parameters, self.instance.as_deref());
        automate(&mut self.parameter_pitch, parameter_pitch, ms[1]);
        self.set_doppler(scene.target(self).mix.pitch);
        let mut cursor = self.source.cursor();
        if self.parameter_pitch.is_smoothing() || self.doppler.is_smoothing() {
            for frame in 0..frames {
                let rate = self.pitch_rate(self.parameter_pitch.current(), self.doppler.current());
                cursor += rate;
                self.parameter_pitch.next();
                self.doppler.next();
                if !self.wrap_or_finish_cursor(cursor, total) {
                    self.source.set_decoded_cursor(cursor);
                    return VirtualAdvance::Finished(frame + 1);
                }
                if self.looping && self.loop_end > self.loop_start && cursor >= self.loop_end as f64
                {
                    cursor = self.source.wrap(cursor, self.loop_start, self.loop_end);
                }
            }
        } else {
            let rate = self.pitch_rate(self.parameter_pitch.current(), self.doppler.current());
            cursor += rate * frames as f64;
            if self.looping && self.loop_end > self.loop_start && cursor >= self.loop_end as f64 {
                cursor = self.source.wrap(cursor, self.loop_start, self.loop_end);
            } else if !self.wrap_or_finish_cursor(cursor, total) {
                let elapsed = ((total - self.source.cursor()) / rate).ceil() as usize;
                return VirtualAdvance::Finished(elapsed.min(frames));
            }
        }
        self.source.set_decoded_cursor(cursor);
        outcome
    }

    fn wrap_or_finish_cursor(&self, cursor: f64, total: f64) -> bool {
        self.looping || cursor < total
    }

    fn virtual_source_end(&self) -> f64 {
        let asset = &self.event.as_ref().expect("active voice").clips[self.clip_index].asset;
        if asset.is_streaming() && asset.frames() == 0 {
            f64::INFINITY
        } else {
            asset.frames() as f64
        }
    }

    /// A virtual challenger can expire before the real owner's fade completes.
    pub(crate) fn virtual_span(
        &self,
        mut frames: usize,
        parameters: &[ParameterSlot],
        scene: &SpatialScene,
    ) -> usize {
        let event = self.event.as_ref().expect("active challenger");
        if let Some(ms) = event.max_virtual_ms {
            let timeout = self.timeout_frames(ms);
            let remaining = timeout.saturating_sub(self.virtual_elapsed_frames).max(1);
            frames = frames.min(usize::try_from(remaining).unwrap_or(usize::MAX));
        }
        if !self.looping && self.realize_policy() == RealizePolicy::PlayFromElapsedTime {
            let end = self.virtual_source_end();
            frames = frames.min(
                self.source
                    .decoded_span(end, self.max_rate(parameters, scene)),
            );
        }
        frames
    }

    fn timeout_frames(&self, ms: f32) -> u64 {
        ((ms as f64 / 1000. * self.sample_rate as f64).ceil() as u64).max(1)
    }

    fn max_rate(&self, parameters: &[ParameterSlot], scene: &SpatialScene) -> f64 {
        let event = self.event.as_ref().expect("active voice");
        // Only pitch changes source time. A linear ramp is bounded by its
        // faster endpoint, including a parameter target queued this block.
        let (_, target, _, _) =
            eval_parameter_mappings(event, parameters, self.instance.as_deref());
        self.pitch_rate(
            self.parameter_pitch.current().max(target),
            self.doppler.current().max(scene.target(self).mix.pitch),
        )
    }

    /// Conservative distance to a possible slot release while a loop waits.
    pub(crate) fn render_span<const OFFLINE: bool>(
        &self,
        frames: usize,
        parameters: &[ParameterSlot],
        scene: &SpatialScene,
    ) -> usize {
        if !self.active || self.paused {
            return frames;
        }
        if self.source_finished {
            return frames.min(self.tail_remaining.max(1));
        }
        let mut frames = frames;
        if self.stopping {
            frames = frames.min((self.fade_out_remaining as usize).max(1));
        }
        if self.virtualizing {
            frames = frames.min((self.virtualize_remaining as usize).max(1));
        }
        if self.looping
            && self
                .stream
                .as_ref()
                .is_none_or(|s| !s.finished.load(std::sync::atomic::Ordering::Acquire))
        {
            return frames;
        }
        let event = self.event.as_ref().expect("active voice");
        let rate = self.max_rate(parameters, scene);
        if let Some(stream) = &self.stream {
            return self.source.stream_span::<OFFLINE>(stream, rate, frames);
        }
        if self.streaming() {
            return frames;
        }
        let end = event.clips[self.clip_index].asset.frames() as f64;
        frames.min(self.source.decoded_span(end, rate))
    }

    pub(crate) fn catch_up(&mut self, cursor: f64, frames: u64) {
        self.source.set_decoded_cursor(cursor);
        self.fade_in_pos = frames.min(self.fade_in_frames as u64) as u32;
        if self.fade_in_pos >= self.fade_in_frames {
            self.fade_in_from = 0.0;
        }
    }
    pub(crate) fn inactive(sample_rate: u32, max_effects: usize) -> Self {
        let smooth = |value| SmoothedValue::new(value, sample_rate, 5.0);
        Self {
            underrun: false,
            route_muted: false,
            stream_wait: None,
            late: None,
            requested_sample: None,
            has_started: false,
            active: false,
            handle: VoiceHandle(0),
            event: None,
            instance: None,
            base_priority: 0,
            event_id: EventId(0),
            clip_index: 0,
            base_gain: 1.0,
            volume: smooth(1.0),
            base_pitch: 1.0,
            pitch_factor: 1.0,
            parameter_gain: smooth(1.0),
            parameter_pitch: smooth(1.0),
            pitch_initialized: false,
            parameter_pan: smooth(0.0),
            looping: false,
            bus: BusId::MASTER,
            priority: 0,
            paused: false,
            stopping: false,
            spatial_enabled: false,
            spatial_profile: crate::SpatialProfile::Auto,
            spatial_gains: SpatialGains::new(sample_rate),
            doppler: smooth(1.),
            doppler_initialized: false,
            spatial_position: SpatialPosition::None,
            spatial_left: smooth(1.0),
            spatial_right: smooth(1.0),
            spatial_initialized: false,
            reset_acoustics: true,
            occlusion_filter: OcclusionFilter::new(sample_rate),
            quiet_tail_remaining: None,
            fade_in_frames: 0,
            fade_in_pos: 0,
            fade_in_from: 0.0,
            fade_out_frames: 0,
            fade_out_remaining: 0,
            default_fade_out_frames: 0,
            loop_start: 0,
            loop_end: 0,
            start_sample: 0,
            tail_remaining: 0,
            source_finished: false,
            source: SourceReader::default(),
            effects: EffectChain::new(max_effects),
            stream: None,
            stream_generation: 0,
            explicit_seek: false,
            stream_restore_pending: false,
            restore_buffer_start: 0,
            selected: false,
            score_gain: 0.0,
            forced_virtual: false,
            realize_requested: false,
            rendered_frames: 0,
            source_frames: 0,
            dsp_calls: 0,
            sample_rate,
            virtual_elapsed_frames: 0,
            virtualizing: false,
            virtualize_remaining: 0,
            virtualize_total: 0,
            handoff_to: None,
            virtualize_cause: VoiceTransitionCause::OverLimit,
        }
    }

    pub(crate) fn activate(&mut self, init: VoiceInit) {
        let smooth = |value| SmoothedValue::new(value, init.sample_rate, 5.0);
        self.active = true;
        self.route_muted = false;
        self.stream_wait = None;
        self.has_started = false;
        self.handle = init.handle;
        self.event_id = init.event.id;
        self.event = Some(init.event);
        self.instance = init.instance;
        self.base_priority = init.base_priority;
        self.clip_index = init.clip_index;
        self.base_gain = init.base_gain;
        self.volume = smooth(init.initial_volume);
        self.base_pitch = init.base_pitch;
        self.pitch_factor = init.pitch_factor;
        self.parameter_gain = smooth(init.parameter_gain);
        self.parameter_pitch = smooth(init.parameter_pitch);
        self.pitch_initialized = false;
        self.parameter_pan = smooth(init.parameter_pan);
        self.looping = init.looping;
        self.bus = init.bus;
        self.priority = init.priority;
        self.paused = false;
        self.stopping = false;
        self.spatial_enabled = init.spatial_enabled;
        self.spatial_profile = init.spatial_profile;
        self.spatial_gains = SpatialGains::new(init.sample_rate);
        self.doppler = smooth(1.);
        self.doppler_initialized = false;
        self.spatial_position = init.spatial_position;
        self.spatial_left = smooth(1.0);
        self.spatial_right = smooth(1.0);
        self.spatial_initialized = false;
        self.fade_in_frames = init.fade_in_frames;
        self.fade_in_pos = 0;
        self.fade_in_from = 0.0;
        self.fade_out_frames = 0;
        self.fade_out_remaining = 0;
        self.default_fade_out_frames = init.default_fade_out_frames;
        self.loop_start = init.loop_start;
        self.loop_end = init.loop_end;
        self.start_sample = init.start_sample;
        self.stream = init.stream;
        self.sample_rate = init.sample_rate;
        self.virtual_elapsed_frames = 0;
        self.virtualizing = false;
        self.virtualize_remaining = 0;
        self.virtualize_total = 0;
        self.handoff_to = None;
        self.virtualize_cause = VoiceTransitionCause::OverLimit;
        self.stream_generation = 1;
        self.explicit_seek = false;
        self.stream_restore_pending = false;
        self.restore_buffer_start = 0;
        self.selected = false;
        self.forced_virtual = false;
        self.realize_requested = false;
        self.reset_stream_state();
    }

    pub(crate) fn reset_stream_state(&mut self) {
        self.source.reset();
        self.reset_acoustics = true;
        self.quiet_tail_remaining = None;
        self.source_finished = false;
        self.tail_remaining = 0;
        self.effects.reset();
    }

    pub(crate) fn acoustic_tail_frames(&self, ears: Option<&Convolver>) -> usize {
        if self.reset_acoustics {
            return 0;
        }
        ears.map_or(0, Convolver::tail_frames)
            .saturating_add(self.occlusion_filter.tail_frames())
    }

    fn finish_source(&mut self, ears: Option<&Convolver>) {
        self.source_finished = true;
        self.tail_remaining = self
            .effects
            .tail_frames()
            .saturating_add(self.acoustic_tail_frames(ears));
    }

    pub(crate) fn add_effect(
        &mut self,
        effect: Box<dyn AudioEffect>,
    ) -> Result<(), Box<dyn AudioEffect>> {
        let extra = if self.source_finished {
            effect.tail_frames()
        } else {
            0
        };
        self.effects.push(effect)?;
        self.tail_remaining = self.tail_remaining.saturating_add(extra);
        Ok(())
    }
}

/// Renders only the active range, then shifts it to its scheduled block offset.
/// DSP sees exact source/zero-input tail frames, independent of host block size.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_voice<const OFFLINE: bool>(
    voice: &mut Voice,
    frames: usize,
    audio: &AudioConfig,
    scene: &SpatialScene,
    binaural: Option<(&mut PreparedBinaural, usize)>,
    filters: &mut crate::source::PitchFilters,
    parameters: &[ParameterSlot],
    block_start: u64,
    out: &mut AudioBuffer,
    mut room: Option<&mut [f32]>,
) -> bool {
    let frames = frames.min(audio.max_block_size).min(out.frames());
    out.clear_prefix(frames);
    voice.underrun = false;
    voice.rendered_frames = 0;
    voice.source_frames = 0;
    voice.dsp_calls = 0;
    if !voice.ready_to_render() {
        return false;
    }
    let start = voice
        .start_sample
        .saturating_sub(block_start)
        .min(frames as u64) as usize;
    if start == frames {
        return false;
    }
    let Some(event) = voice.event.clone() else {
        return true;
    };
    let Some(clip) = event.clips.get(voice.clip_index) else {
        return true;
    };
    let first_frame = !voice.has_started;
    voice.has_started = true;
    let available = frames - start;
    if !voice.source_finished
        && !voice.stopping
        && voice.fade_in_pos == voice.fade_in_frames
        && !voice.spatial_enabled
        && event.parameter_mappings.is_empty()
        && voice.music().is_none_or(|m| m.blend.is_none())
        && voice.effects.is_empty()
        && !voice.virtualizing
        && !voice.volume.is_smoothing()
        && voice.base_pitch * voice.pitch_factor == 1.0
        && voice.source.copy_contiguous(
            &clip.asset.source,
            out,
            start,
            available,
            voice.loop_end,
            voice.base_gain * voice.volume.current(),
        )
    {
        voice.rendered_frames = available as u32;
        voice.source_frames = available as u32;
        voice.spatial_initialized = true;
        // Match the scalar path on slot reuse. Later positioning must blend
        // from this already audible dry signal, even after a direct copy.
        if voice.reset_acoustics {
            voice.occlusion_filter.prepare([0.; 2], [[1.; 3]; 2], true);
            voice.reset_acoustics = false;
        }
        return false;
    }
    let stereo = out.channels() >= 2;
    let paths = scene.acoustic_paths(
        voice,
        stereo,
        binaural
            .as_ref()
            .is_some_and(|(pool, index)| pool.enabled(*index, voice.spatial_profile)),
    );
    let mut ears = binaural.and_then(|(pool, index)| {
        pool.prepare(
            index,
            voice,
            paths.directions,
            voice.reset_acoustics,
            first_frame,
            block_start.saturating_add(start as u64),
        )
    });
    if !voice.source_finished {
        voice
            .occlusion_filter
            .prepare(paths.poles, paths.bands, voice.reset_acoustics);
        voice.reset_acoustics = false;
    }
    let target = scene.target(voice);
    voice.set_doppler(target.mix.pitch);
    voice.spatial_gains = voice
        .spatial_gains
        .retarget(target, !voice.spatial_initialized);
    let (left, right) = if stereo {
        (target.mix.left_gain, target.mix.right_gain)
    } else {
        (target.mix.gain, target.mix.gain)
    };
    if !voice.spatial_initialized {
        voice.spatial_left.set_immediate(left);
        voice.spatial_right.set_immediate(right);
        voice.spatial_initialized = true;
    } else {
        voice.spatial_left.set_target(left);
        voice.spatial_right.set_target(right);
    }
    let (gain, pitch, pan, ms) =
        eval_parameter_mappings(&event, parameters, voice.instance.as_deref());
    if first_frame {
        voice.parameter_gain.set_immediate(gain);
        if !voice.pitch_initialized {
            voice.parameter_pitch.set_immediate(pitch);
            voice.pitch_initialized = true;
        }
        voice.parameter_pan.set_immediate(pan);
    }
    automate(&mut voice.parameter_gain, gain, ms[0]);
    automate(&mut voice.parameter_pitch, pitch, ms[1]);
    automate(&mut voice.parameter_pan, pan, ms[2]);

    // A unit-rate decoded span needs neither per-sample loop checks nor
    // resampling. Keep the scalar path for pitch changes, EOF and DSP tails.
    if stereo
        && voice.spatial_enabled
        && !voice.source_finished
        && !voice.stopping
        && !voice.virtualizing
        && voice.quiet_tail_remaining.is_none()
        && voice.fade_in_pos == voice.fade_in_frames
        && !voice.volume.is_smoothing()
        && !voice.doppler.is_smoothing()
        && voice.pitch_rate(1., voice.doppler.current()) == 1.
        && event.parameter_mappings.is_empty()
        && voice.music().is_none_or(|m| m.blend.is_none())
        && voice.effects.is_empty()
        && voice.occlusion_filter.bypassed()
        && let kokoro_assets::AssetSource::Decoded(buffer) = &clip.asset.source
        && voice.source.cursor().fract() == 0.
    {
        let limit = if voice.looping {
            voice.loop_end as usize
        } else {
            buffer.frames()
        };
        if (voice.looping && limit > voice.loop_start as usize)
            || (voice.source.cursor() as usize).saturating_add(available) < limit
        {
            let mut offset = start;
            while offset < frames {
                let mut from = voice.source.cursor() as usize;
                if from >= limit {
                    from =
                        voice
                            .source
                            .wrap(voice.source.cursor(), voice.loop_start, voice.loop_end)
                            as usize;
                }
                let count = (frames - offset).min(limit - from);
                let end = from + count;
                let left = &buffer.channel(0)[from..end];
                let right = &buffer.channel(usize::from(buffer.channels() > 1))[from..end];
                let gain = voice.base_gain * voice.volume.current();
                if let Some(stem) = room.as_deref_mut() {
                    let ramp = &mut voice.spatial_gains.reflection;
                    let n = count.min(ramp.frames_remaining() as usize);
                    let dst = &mut stem[offset..offset + count];
                    for i in 0..n {
                        dst[i] += (left[i] + right[i]) * 0.5 * gain * ramp.next();
                    }
                    let scale = 0.5 * gain * ramp.current();
                    for ((v, l), r) in dst[n..].iter_mut().zip(&left[n..]).zip(&right[n..]) {
                        *v += (l + r) * scale;
                    }
                }
                let direct = &mut voice.spatial_gains.direct;
                // Both ears read the same contiguous source span. Clock the
                // dry ramps even during full FIR playback for later pan fades.
                if let Some(fir) = ears.as_deref_mut().filter(|f| !f.fully_panned()) {
                    let stride = out.frames();
                    let (a, b) = out.samples_mut().split_at_mut(stride);
                    let (a, b) = (
                        &mut a[offset..offset + count],
                        &mut b[offset..offset + count],
                    );
                    let mut done = 0;
                    if fir.can_group() {
                        while done + FIR_GROUP <= count {
                            let mono = std::array::from_fn(|i| {
                                voice.spatial_left.next();
                                voice.spatial_right.next();
                                (left[done + i] + right[done + i]) * 0.5 * gain * direct.next()
                            });
                            fir.group(mono, &mut a[done..], &mut b[done..]);
                            done += FIR_GROUP;
                        }
                    }
                    for i in done..count {
                        let dry = [
                            left[i] * gain * voice.spatial_left.next(),
                            right[i] * gain * voice.spatial_right.next(),
                        ];
                        let mono = (left[i] + right[i]) * 0.5 * gain * direct.next();
                        [a[i], b[i]] = fir.sample(mono, dry);
                    }
                    voice.source.set_decoded_cursor(end as f64);
                    offset += count;
                    continue;
                }
                if let Some(fir) = ears.as_deref_mut() {
                    fir.remember_pan(left, right, gain, direct);
                } else {
                    for _ in 0..count.min(direct.frames_remaining() as usize) {
                        direct.next();
                    }
                }
                for (ch, (src, ramp)) in [
                    (left, &mut voice.spatial_left),
                    (right, &mut voice.spatial_right),
                ]
                .into_iter()
                .enumerate()
                {
                    let dst = &mut out.channel_mut(ch)[offset..offset + count];
                    let moving = count.min(ramp.frames_remaining() as usize);
                    for i in 0..moving {
                        dst[i] = src[i] * gain * ramp.next();
                    }
                    let fixed = ramp.current();
                    for i in moving..count {
                        dst[i] = src[i] * gain * fixed;
                    }
                }
                voice.source.set_decoded_cursor(end as f64);
                offset += count;
            }
            voice
                .occlusion_filter
                .remember_dry([out.sample(0, frames - 1), out.sample(1, frames - 1)]);
            voice.rendered_frames = available as u32;
            voice.source_frames = available as u32;
            return false;
        }
    }
    let mut processed = 0;
    for frame in 0..available {
        if voice.source_finished {
            if voice.tail_remaining == 0 {
                break;
            }
            voice.tail_remaining -= 1;
            processed = frame + 1;
            continue;
        }
        let rate = voice.pitch_rate(voice.parameter_pitch.current(), voice.doppler.current());
        let region = voice.looping.then_some((voice.loop_start, voice.loop_end));
        if OFFLINE && let Some(stream) = &voice.stream {
            voice.source.wait_for_stream_input(stream, rate);
        }
        let sample = voice.source.read(
            &clip.asset.source,
            voice.stream.as_mut(),
            rate,
            region,
            filters,
        );
        let (sample, ended) = match sample {
            ReadResult::Sample { stereo, ended } => (stereo, ended),
            ReadResult::Underrun => {
                voice.underrun = true;
                // The source cursor stalls during starvation, but stop and
                // virtualization fades are timed against the output clock,
                // including silent frames.
                let remaining = available - frame;
                let mut elapsed = remaining;
                if voice.stopping {
                    elapsed = elapsed.min(voice.fade_out_remaining as usize);
                }
                if voice.virtualizing {
                    elapsed = elapsed.min(voice.virtualize_remaining as usize);
                }
                if voice.stopping {
                    voice.fade_out_remaining -= elapsed as u32;
                }
                if voice.virtualizing {
                    voice.virtualize_remaining -= elapsed as u32;
                }
                if voice.stopping && voice.fade_out_remaining == 0 {
                    voice.finish_source(ears.as_deref());
                    let tail = (remaining - elapsed).min(voice.tail_remaining);
                    voice.tail_remaining -= tail;
                    processed = frame + elapsed + tail;
                    break;
                }
                if voice.virtualizing && voice.virtualize_remaining == 0 {
                    processed = frame + elapsed;
                    break;
                }
                processed = available;
                break;
            }
            ReadResult::End => {
                voice.finish_source(ears.as_deref());
                if voice.tail_remaining == 0 {
                    break;
                }
                voice.tail_remaining -= 1;
                processed = frame + 1;
                continue;
            }
        };
        voice.source_frames += 1;
        let fade_in = if voice.fade_in_pos < voice.fade_in_frames {
            voice.fade_in_pos += 1;
            voice.fade_in_from
                + (1.0 - voice.fade_in_from)
                    * (voice.fade_in_pos as f32 / voice.fade_in_frames as f32)
        } else {
            1.0
        };
        let fade_out = if voice.stopping {
            let remaining = voice
                .fade_out_remaining
                .saturating_sub(u32::from(voice.music().is_some()));
            let value = remaining as f32 / voice.fade_out_frames.max(1) as f32;
            voice.fade_out_remaining = voice.fade_out_remaining.saturating_sub(1);
            value
        } else {
            1.0
        };
        let virtual_fade = if voice.virtualizing {
            let value = voice.virtualize_remaining as f32 / voice.virtualize_total.max(1) as f32;
            voice.virtualize_remaining = voice.virtualize_remaining.saturating_sub(1);
            value
        } else {
            1.0
        };
        let gain = voice.base_gain
            * voice.volume.next()
            * voice.parameter_gain.next()
            * fade_in
            * fade_out
            * virtual_fade;
        voice.parameter_pitch.next();
        voice.doppler.next();
        if let Some(stem) = room.as_deref_mut() {
            stem[start + frame] +=
                (sample[0] + sample[1]) * 0.5 * gain * voice.spatial_gains.reflection.next();
        }
        let direct = voice.spatial_gains.direct.next();
        let pan = voice.parameter_pan.next();
        let left = voice.spatial_left.next();
        let right = voice.spatial_right.next();
        let dry = if stereo {
            [sample[0] * gain * left, sample[1] * gain * right]
        } else {
            [(sample[0] + sample[1]) * 0.5 * gain * left; 2]
        };
        let spatial = if let Some(ears) = ears.as_deref_mut() {
            ears.sample((sample[0] + sample[1]) * 0.5 * gain * direct, dry)
        } else {
            dry
        };
        let filtered = voice.occlusion_filter.sample(spatial);
        write_frame(out, frame, filtered, pan);
        processed = frame + 1;
        if ended || (voice.stopping && voice.fade_out_remaining == 0) {
            voice.finish_source(ears.as_deref());
        }
    }
    // A decoded prefix can be followed only by zero input (EOF, a stop fade
    // or starvation). Delayed energy must reach the voice effect chain too.
    for frame in voice.source_frames as usize..processed {
        let delayed = ears
            .as_deref_mut()
            .map_or([0.; 2], |ears| ears.sample(0., [0.; 2]));
        let filtered = voice.occlusion_filter.sample(delayed);
        write_frame(out, frame, filtered, voice.parameter_pan.current());
    }
    voice.rendered_frames = processed as u32;
    if let Some(remaining) = &mut voice.quiet_tail_remaining {
        *remaining = remaining.saturating_sub(processed);
    }
    if processed > 0 && !voice.effects.is_empty() {
        voice.dsp_calls = voice.effects.len() as u32;
    }
    voice.effects.process(out, processed);
    if start > 0 {
        for channel in 0..out.channels() as usize {
            let plane = out.channel_mut(channel);
            plane.copy_within(0..processed, start);
            plane[..start].fill(0.0);
        }
    }
    voice.source_finished && voice.tail_remaining == 0
}

fn write_frame(out: &mut AudioBuffer, frame: usize, sample: [f32; 2], pan: f32) {
    if out.channels() == 2 {
        *out.sample_mut(0, frame) = sample[0] * (1.0 - pan.max(0.0));
        *out.sample_mut(1, frame) = sample[1] * (1.0 + pan.min(0.0));
    } else {
        *out.sample_mut(0, frame) = sample[0];
    }
}
