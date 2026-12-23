use std::sync::Arc;
use std::sync::atomic::Ordering;

use kokoro_assets::AssetSource;
use kokoro_dsp::{EffectChain, SmoothedValue};
use kokoro_spatial::{Listener, SpatialConfig, spatialize};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle};

use crate::EventDefinition;
use crate::parameters::{RtpcSlot, eval_rtpc_bindings};
use crate::stream::{StreamFrame, StreamHandle};

/// Position source for a spatially enabled voice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SpatialPosition {
    None,
    Fixed([f32; 3]),
    Emitter(EmitterId),
}

/// A slot in the renderer's emitter table.
pub(crate) struct EmitterSlot {
    pub(crate) active: bool,
    pub(crate) id: EmitterId,
    pub(crate) position: [f32; 3],
}

impl EmitterSlot {
    pub(crate) fn new() -> Self {
        Self {
            active: false,
            id: EmitterId(0),
            position: [0.0, 0.0, 0.0],
        }
    }
}

/// Parameters copied into a voice when a play command is accepted.
pub(crate) struct VoiceInit {
    pub(crate) handle: VoiceHandle,
    pub(crate) event: Arc<EventDefinition>,
    pub(crate) clip_index: usize,
    pub(crate) base_gain: f32,
    pub(crate) initial_volume: f32,
    pub(crate) base_pitch: f32,
    pub(crate) pitch_factor: f32,
    pub(crate) rtpc_gain: f32,
    pub(crate) rtpc_pitch: f32,
    pub(crate) rtpc_pan: f32,
    pub(crate) looping: bool,
    pub(crate) bus: BusId,
    pub(crate) priority: u8,
    pub(crate) spatial_enabled: bool,
    pub(crate) spatial_config: SpatialConfig,
    pub(crate) spatial_position: SpatialPosition,
    pub(crate) fade_in_frames: u32,
    pub(crate) default_fade_out_frames: u32,
    pub(crate) sample_rate: u32,
    pub(crate) loop_start: u64,
    pub(crate) loop_end: u64,
    pub(crate) start_sample: u64,
    pub(crate) stream: Option<StreamHandle>,
}

/// State of one voice slot on the audio thread.
pub(crate) struct Voice {
    pub(crate) active: bool,
    pub(crate) handle: VoiceHandle,
    pub(crate) event: Option<Arc<EventDefinition>>,
    pub(crate) event_id: EventId,
    pub(crate) clip_index: usize,
    pub(crate) cursor: f64,
    pub(crate) base_gain: f32,
    pub(crate) volume: SmoothedValue,
    pub(crate) base_pitch: f32,
    pub(crate) pitch_factor: f32,
    pub(crate) rtpc_gain: SmoothedValue,
    pub(crate) rtpc_pitch: SmoothedValue,
    pub(crate) rtpc_pan: SmoothedValue,
    pub(crate) looping: bool,
    pub(crate) bus: BusId,
    pub(crate) priority: u8,
    pub(crate) paused: bool,
    pub(crate) stopping: bool,
    pub(crate) spatial_enabled: bool,
    pub(crate) spatial_config: SpatialConfig,
    pub(crate) spatial_position: SpatialPosition,
    pub(crate) spatial_left: SmoothedValue,
    pub(crate) spatial_right: SmoothedValue,
    pub(crate) fade_in_frames: u32,
    pub(crate) fade_in_pos: u32,
    pub(crate) fade_out_frames: u32,
    pub(crate) fade_out_remaining: u32,
    pub(crate) default_fade_out_frames: u32,
    pub(crate) loop_start: u64,
    pub(crate) loop_end: u64,
    pub(crate) start_sample: u64,
    pub(crate) tail_remaining: u32,
    pub(crate) effects: EffectChain,
    pub(crate) stream: Option<StreamHandle>,
    pub(crate) stream_cur: [f32; 2],
    pub(crate) stream_next: [f32; 2],
    pub(crate) stream_frac: f64,
    pub(crate) stream_has_cur: bool,
    pub(crate) stream_has_next: bool,
    pub(crate) stream_last: bool,
}

impl Voice {
    pub(crate) fn inactive(sample_rate: u32, max_effects: usize) -> Self {
        Self {
            active: false,
            handle: VoiceHandle(0),
            event: None,
            event_id: EventId(0),
            clip_index: 0,
            cursor: 0.0,
            base_gain: 1.0,
            volume: SmoothedValue::new(1.0, sample_rate, 5.0),
            base_pitch: 1.0,
            pitch_factor: 1.0,
            rtpc_gain: SmoothedValue::new(1.0, sample_rate, 5.0),
            rtpc_pitch: SmoothedValue::new(1.0, sample_rate, 5.0),
            rtpc_pan: SmoothedValue::new(0.0, sample_rate, 5.0),
            looping: false,
            bus: BusId::MASTER,
            priority: 0,
            paused: false,
            stopping: false,
            spatial_enabled: false,
            spatial_config: SpatialConfig::default(),
            spatial_position: SpatialPosition::None,
            spatial_left: SmoothedValue::new(1.0, sample_rate, 5.0),
            spatial_right: SmoothedValue::new(1.0, sample_rate, 5.0),
            fade_in_frames: 0,
            fade_in_pos: 0,
            fade_out_frames: 0,
            fade_out_remaining: 0,
            default_fade_out_frames: 0,
            loop_start: 0,
            loop_end: 0,
            start_sample: 0,
            tail_remaining: 0,
            effects: EffectChain::new(max_effects),
            stream: None,
            stream_cur: [0.0, 0.0],
            stream_next: [0.0, 0.0],
            stream_frac: 0.0,
            stream_has_cur: false,
            stream_has_next: false,
            stream_last: false,
        }
    }

    pub(crate) fn activate(&mut self, init: VoiceInit) {
        let sample_rate = init.sample_rate;
        self.active = true;
        self.handle = init.handle;
        self.event_id = init.event.id;
        self.event = Some(init.event);
        self.clip_index = init.clip_index;
        self.cursor = 0.0;
        self.base_gain = init.base_gain;
        self.volume = SmoothedValue::new(init.initial_volume, sample_rate, 5.0);
        self.base_pitch = init.base_pitch;
        self.pitch_factor = init.pitch_factor;
        self.rtpc_gain = SmoothedValue::new(init.rtpc_gain, sample_rate, 5.0);
        self.rtpc_pitch = SmoothedValue::new(init.rtpc_pitch, sample_rate, 5.0);
        self.rtpc_pan = SmoothedValue::new(init.rtpc_pan, sample_rate, 5.0);
        self.looping = init.looping;
        self.bus = init.bus;
        self.priority = init.priority;
        self.paused = false;
        self.stopping = false;
        self.spatial_enabled = init.spatial_enabled;
        self.spatial_config = init.spatial_config;
        self.spatial_position = init.spatial_position;
        self.spatial_left = SmoothedValue::new(1.0, sample_rate, 5.0);
        self.spatial_right = SmoothedValue::new(1.0, sample_rate, 5.0);
        self.fade_in_frames = init.fade_in_frames;
        self.fade_in_pos = 0;
        self.fade_out_frames = 0;
        self.fade_out_remaining = 0;
        self.default_fade_out_frames = init.default_fade_out_frames;
        self.loop_start = init.loop_start;
        self.loop_end = init.loop_end;
        self.start_sample = init.start_sample;
        self.tail_remaining = 0;
        self.effects.reset();
        self.stream = init.stream;
        self.reset_stream_state();
    }

    pub(crate) fn reset_stream_state(&mut self) {
        self.stream_cur = [0.0; 2];
        self.stream_next = [0.0; 2];
        self.stream_frac = 0.0;
        self.stream_has_cur = false;
        self.stream_has_next = false;
        self.stream_last = false;
    }

    fn next_frame_params(&mut self, has_rtpc: bool) -> FrameParams {
        let user_gain = self.volume.next();
        let fade_in = if self.fade_in_pos < self.fade_in_frames {
            self.fade_in_pos += 1;
            self.fade_in_pos as f32 / self.fade_in_frames as f32
        } else {
            1.0
        };
        let fade_out = if self.stopping {
            let denom = self.fade_out_frames.max(1) as f32;
            let gain = self.fade_out_remaining as f32 / denom;
            self.fade_out_remaining = self.fade_out_remaining.saturating_sub(1);
            gain
        } else {
            1.0
        };
        let (rtpc_gain, rtpc_pitch, rtpc_pan) = if has_rtpc {
            (
                self.rtpc_gain.next(),
                self.rtpc_pitch.next(),
                self.rtpc_pan.next(),
            )
        } else {
            (1.0, 1.0, 0.0)
        };
        let gain = self.base_gain * user_gain * fade_in * fade_out * rtpc_gain;
        let gl = self.spatial_left.next();
        let gr = self.spatial_right.next();
        let (pan_left, pan_right) = if rtpc_pan > 0.0 {
            (1.0 - rtpc_pan, 1.0)
        } else {
            (1.0, 1.0 + rtpc_pan)
        };
        FrameParams {
            gain,
            gl,
            gr,
            pan_left,
            pan_right,
            rtpc_pitch,
        }
    }
}

struct FrameParams {
    gain: f32,
    gl: f32,
    gr: f32,
    pan_left: f32,
    pan_right: f32,
    rtpc_pitch: f32,
}

/// Renders one voice into `out` for `frames` frames.
///
/// Returns `true` when the voice finished (naturally or because its fade-out
/// completed). The rendered samples are still present in `out` up to the point
/// where the voice stopped and must be mixed before deactivating the voice.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_voice(
    voice: &mut Voice,
    frames: usize,
    audio: &AudioConfig,
    listener: &Listener,
    emitters: &[EmitterSlot],
    rtpcs: &[RtpcSlot],
    block_start: u64,
    out: &mut AudioBuffer,
) -> bool {
    let frames = frames.min(audio.max_block_size).min(out.frames());
    out.clear_prefix(frames);

    if voice.paused {
        return false;
    }
    if voice.stopping && voice.fade_out_remaining == 0 {
        return true;
    }

    let Some(event) = voice.event.clone() else {
        return true;
    };
    if voice.clip_index >= event.clips.len() {
        return true;
    }
    let asset = &event.clips[voice.clip_index].asset;

    let out_channels = out.channels() as usize;
    let stereo_out = out_channels >= 2;

    let (left_target, right_target) = if voice.spatial_enabled {
        let position = match voice.spatial_position {
            SpatialPosition::Fixed(position) => position,
            SpatialPosition::Emitter(id) => emitters
                .iter()
                .find(|slot| slot.active && slot.id == id)
                .map(|slot| slot.position)
                .unwrap_or(listener.position),
            SpatialPosition::None => listener.position,
        };
        let spatial = spatialize(listener, position, &voice.spatial_config);
        if stereo_out {
            (spatial.left_gain, spatial.right_gain)
        } else {
            (spatial.gain, spatial.gain)
        }
    } else {
        (1.0, 1.0)
    };
    voice.spatial_left.set_target(left_target);
    voice.spatial_right.set_target(right_target);

    let has_rtpc = !event.rtpc_bindings.is_empty();
    if has_rtpc {
        let (gain, pitch, pan) = eval_rtpc_bindings(&event.rtpc_bindings, rtpcs);
        voice.rtpc_gain.set_target(gain);
        voice.rtpc_pitch.set_target(pitch);
        voice.rtpc_pan.set_target(pan);
    }

    let start_frame = if voice.start_sample > block_start {
        (voice.start_sample - block_start).min(frames as u64) as usize
    } else {
        0
    };
    if start_frame >= frames {
        return false;
    }

    let source_finished = match &asset.source {
        AssetSource::Decoded(buffer) => render_decoded(
            voice,
            buffer,
            frames,
            start_frame,
            stereo_out,
            has_rtpc,
            out,
        ),
        AssetSource::Streaming(_) => {
            render_streaming(voice, frames, start_frame, stereo_out, has_rtpc, out)
        }
    };
    let tail_frames = voice.effects.tail_frames() as u32;
    voice.effects.process(out, frames);
    if !source_finished {
        return false;
    }
    if tail_frames == 0 {
        return true;
    }
    if voice.tail_remaining == 0 {
        voice.tail_remaining = tail_frames;
    }
    if voice.tail_remaining > frames as u32 {
        voice.tail_remaining -= frames as u32;
        false
    } else {
        voice.tail_remaining = 0;
        true
    }
}

fn render_decoded(
    voice: &mut Voice,
    buffer: &AudioBuffer,
    frames: usize,
    start_frame: usize,
    stereo_out: bool,
    has_rtpc: bool,
    out: &mut AudioBuffer,
) -> bool {
    let src_frames = buffer.frames();
    if src_frames == 0 {
        return true;
    }
    let src_channels = buffer.channels() as usize;
    let src_left = buffer.channel(0);
    let src_right = if src_channels >= 2 {
        Some(buffer.channel(1))
    } else {
        None
    };
    let src_frames_f = src_frames as f64;
    let mut finished = false;

    let loop_start_f = voice.loop_start as f64;
    let loop_end_f = if voice.loop_end > voice.loop_start {
        (voice.loop_end as f64).min(src_frames_f)
    } else {
        src_frames_f
    };
    for frame in start_frame..frames {
        if voice.cursor < 0.0 {
            voice.cursor = 0.0;
        }
        if voice.cursor >= src_frames_f {
            if voice.looping {
                voice.cursor = loop_start_f
                    + (voice.cursor - loop_start_f) % (loop_end_f - loop_start_f).max(1.0);
            } else {
                finished = true;
                break;
            }
        }
        if voice.looping && voice.cursor >= loop_end_f {
            let span = (loop_end_f - loop_start_f).max(1.0);
            voice.cursor = loop_start_f + (voice.cursor - loop_start_f) % span;
        }
        let i0 = voice.cursor.floor() as usize;
        if i0 >= src_frames {
            finished = true;
            break;
        }
        let frac = (voice.cursor - i0 as f64) as f32;
        let i1 = (i0 + 1).min(src_frames - 1);
        let s_left = src_left[i0] + (src_left[i1] - src_left[i0]) * frac;
        let s_right = match src_right {
            Some(right) => right[i0] + (right[i1] - right[i0]) * frac,
            None => s_left,
        };

        let params = voice.next_frame_params(has_rtpc);
        if stereo_out {
            *out.sample_mut(0, frame) = s_left * params.gain * params.gl * params.pan_left;
            *out.sample_mut(1, frame) = s_right * params.gain * params.gr * params.pan_right;
        } else {
            *out.sample_mut(0, frame) = (s_left + s_right) * 0.5 * params.gain * params.gl;
        }

        let rate =
            (voice.base_pitch * voice.pitch_factor * params.rtpc_pitch).clamp(0.01, 16.0) as f64;
        voice.cursor += rate;
        if voice.stopping && voice.fade_out_remaining == 0 {
            finished = true;
            break;
        }
        if !voice.looping && voice.cursor >= src_frames_f {
            finished = true;
            break;
        }
    }

    finished
}

fn pop_stream(voice: &mut Voice) -> Option<StreamFrame> {
    voice
        .stream
        .as_mut()
        .and_then(|stream| stream.consumer.pop().ok())
}

fn stream_finished(voice: &Voice) -> bool {
    voice
        .stream
        .as_ref()
        .map(|stream| stream.finished.load(Ordering::Acquire))
        .unwrap_or(true)
}

fn render_streaming(
    voice: &mut Voice,
    frames: usize,
    start_frame: usize,
    stereo_out: bool,
    has_rtpc: bool,
    out: &mut AudioBuffer,
) -> bool {
    if voice.stream.is_none() {
        return true;
    }
    let mut finished = false;

    for frame in start_frame..frames {
        if voice.stopping && voice.fade_out_remaining == 0 {
            finished = true;
            break;
        }
        if !voice.stream_has_cur {
            match pop_stream(voice) {
                Some(frame_data) => {
                    voice.stream_cur = [frame_data.left, frame_data.right];
                    voice.stream_has_cur = true;
                    voice.stream_last = false;
                }
                None => {
                    if stream_finished(voice) {
                        finished = true;
                    }
                    break;
                }
            }
        }
        if !voice.stream_has_next {
            match pop_stream(voice) {
                Some(frame_data) => {
                    voice.stream_next = [frame_data.left, frame_data.right];
                    voice.stream_has_next = true;
                }
                None => {
                    if stream_finished(voice) {
                        voice.stream_next = voice.stream_cur;
                        voice.stream_has_next = true;
                        voice.stream_last = true;
                    } else {
                        break;
                    }
                }
            }
        }

        let frac = voice.stream_frac as f32;
        let s_left = voice.stream_cur[0] + (voice.stream_next[0] - voice.stream_cur[0]) * frac;
        let s_right = voice.stream_cur[1] + (voice.stream_next[1] - voice.stream_cur[1]) * frac;
        let params = voice.next_frame_params(has_rtpc);
        if stereo_out {
            *out.sample_mut(0, frame) = s_left * params.gain * params.gl * params.pan_left;
            *out.sample_mut(1, frame) = s_right * params.gain * params.gr * params.pan_right;
        } else {
            *out.sample_mut(0, frame) = (s_left + s_right) * 0.5 * params.gain * params.gl;
        }

        if voice.stream_last {
            finished = true;
            break;
        }

        let rate =
            (voice.base_pitch * voice.pitch_factor * params.rtpc_pitch).clamp(0.01, 16.0) as f64;
        voice.stream_frac += rate;
        let mut next_frame = voice.stream_next;
        let mut underrun = false;
        while voice.stream_frac >= 1.0 {
            voice.stream_cur = next_frame;
            voice.stream_frac -= 1.0;
            match pop_stream(voice) {
                Some(frame_data) => {
                    next_frame = [frame_data.left, frame_data.right];
                    voice.stream_next = next_frame;
                    voice.stream_has_next = true;
                }
                None => {
                    if stream_finished(voice) {
                        next_frame = voice.stream_cur;
                        voice.stream_next = next_frame;
                        voice.stream_has_next = true;
                        voice.stream_last = true;
                        break;
                    } else {
                        voice.stream_next = next_frame;
                        voice.stream_has_next = false;
                        voice.stream_frac = voice.stream_frac.min(0.999_999);
                        underrun = true;
                        break;
                    }
                }
            }
        }
        if underrun {
            break;
        }
        if voice.stopping && voice.fade_out_remaining == 0 {
            finished = true;
            break;
        }
    }

    finished
}
