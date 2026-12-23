use std::sync::Arc;

use kokoro_dsp::SmoothedValue;
use kokoro_spatial::{Listener, SpatialConfig, spatialize};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle};

use crate::EventDefinition;
use crate::parameters::{RtpcSlot, eval_rtpc_bindings};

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
}

impl Voice {
    pub(crate) fn inactive(sample_rate: u32) -> Self {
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
    }
}

/// Renders one voice into `out` for `frames` frames.
///
/// Returns `true` when the voice finished (naturally or because its fade-out
/// completed). The rendered samples are still present in `out` up to the point
/// where the voice stopped and must be mixed before deactivating the voice.
pub(crate) fn render_voice(
    voice: &mut Voice,
    frames: usize,
    audio: &AudioConfig,
    listener: &Listener,
    emitters: &[EmitterSlot],
    rtpcs: &[RtpcSlot],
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
    let buffer = &asset.buffer;
    let src_frames = buffer.frames();
    if src_frames == 0 {
        return true;
    }

    let src_channels = buffer.channels() as usize;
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

    let src_left = buffer.channel(0);
    let src_right = if src_channels >= 2 {
        Some(buffer.channel(1))
    } else {
        None
    };
    let src_frames_f = src_frames as f64;
    let mut finished = false;

    for frame in 0..frames {
        if voice.cursor < 0.0 {
            voice.cursor = 0.0;
        }
        if voice.cursor >= src_frames_f {
            if voice.looping {
                voice.cursor %= src_frames_f;
            } else {
                finished = true;
                break;
            }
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

        let user_gain = voice.volume.next();
        let fade_in = if voice.fade_in_pos < voice.fade_in_frames {
            voice.fade_in_pos += 1;
            voice.fade_in_pos as f32 / voice.fade_in_frames as f32
        } else {
            1.0
        };
        let fade_out = if voice.stopping {
            let denom = voice.fade_out_frames.max(1) as f32;
            let gain = voice.fade_out_remaining as f32 / denom;
            voice.fade_out_remaining = voice.fade_out_remaining.saturating_sub(1);
            gain
        } else {
            1.0
        };
        let (rtpc_gain, rtpc_pitch, rtpc_pan) = if has_rtpc {
            (
                voice.rtpc_gain.next(),
                voice.rtpc_pitch.next(),
                voice.rtpc_pan.next(),
            )
        } else {
            (1.0, 1.0, 0.0)
        };
        let gain = voice.base_gain * user_gain * fade_in * fade_out * rtpc_gain;
        let gl = voice.spatial_left.next();
        let gr = voice.spatial_right.next();
        let (pan_left, pan_right) = if rtpc_pan > 0.0 {
            (1.0 - rtpc_pan, 1.0)
        } else {
            (1.0, 1.0 + rtpc_pan)
        };

        if stereo_out {
            *out.sample_mut(0, frame) = s_left * gain * gl * pan_left;
            *out.sample_mut(1, frame) = s_right * gain * gr * pan_right;
        } else {
            *out.sample_mut(0, frame) = (s_left + s_right) * 0.5 * gain * gl;
        }

        voice.cursor +=
            (voice.base_pitch * voice.pitch_factor * rtpc_pitch).clamp(0.01, 16.0) as f64;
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
