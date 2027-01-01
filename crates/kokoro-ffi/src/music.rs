//! C music descriptors are borrowed only during the control call.
use super::*;
use kokoro_engine::{
    AudioObjectId, Blend, EventInstanceId, MusicCue, MusicGroup, MusicRole, MusicTrack,
    Quantization, TempoMap, TempoPoint,
};

#[repr(C)]
pub struct KokoroTempoPoint {
    pub beat: u64,
    pub bpm: f64,
    pub beats_per_bar: u32,
}

#[repr(C)]
pub struct KokoroMusicTrack {
    pub event: *const c_char,
    pub gain: f32,
    pub parameter: *const c_char,
    pub silent_at: f32,
    pub full_at: f32,
}

#[repr(C)]
pub struct KokoroMusicCue {
    pub tracks: *const KokoroMusicTrack,
    pub track_count: u32,
    pub role: u32,
    pub crossfade_frames: u32,
    pub grid: u32,
    pub retries: u32,
    pub at: u64,
}

#[repr(C)]
pub struct KokoroMusicGroup {
    pub parent: u64,
    pub sync_group: u64,
    pub target_sample: u64,
}

#[repr(C)]
pub struct KokoroMusicChild {
    pub instance: u64,
    pub voice: u64,
}

unsafe fn read_cue(cue: *const KokoroMusicCue, max: usize) -> Result<MusicCue, i32> {
    let c = &unsafe { input_slice(cue, 1) }?[0];
    if c.track_count as usize > max {
        return Err(KOKORO_ERR_INVALID);
    }
    let role = match c.role {
        0 if c.crossfade_frames == 0 => MusicRole::Layer,
        1 => MusicRole::Segment {
            crossfade_frames: c.crossfade_frames,
        },
        2 if c.crossfade_frames == 0 => MusicRole::Stinger,
        _ => return Err(KOKORO_ERR_INVALID),
    };
    let grid = match c.grid {
        0 => Quantization::Exact,
        1 => Quantization::Beat,
        2 => Quantization::Bar,
        _ => return Err(KOKORO_ERR_INVALID),
    };
    let mut tracks = Vec::new();
    for t in unsafe { input_slice(c.tracks, c.track_count) }? {
        let blend = if t.parameter.is_null() {
            None
        } else {
            Some(Blend {
                parameter: unsafe { required_str(t.parameter) }?.into(),
                silent_at: t.silent_at,
                full_at: t.full_at,
            })
        };
        tracks.push(MusicTrack {
            event: unsafe { required_str(t.event) }?.into(),
            gain: t.gain,
            blend,
        });
    }
    Ok(MusicCue {
        role,
        grid,
        at: c.at,
        retries: c.retries.try_into().map_err(|_| KOKORO_ERR_INVALID)?,
        tracks,
    })
}

unsafe fn submit_cue(
    engine: *mut KokoroEngine,
    cue: *const KokoroMusicCue,
    out: *mut KokoroMusicGroup,
    children: *mut KokoroMusicChild,
    submit: impl FnOnce(&EngineControl, MusicCue) -> Result<MusicGroup, i32>,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        let cue = ffi_try!(unsafe { read_cue(cue, engine.control.config().max_voices) });
        if !out.is_aligned()
            || (!children.is_null()
                && (!children.is_aligned()
                    || !valid_slice_len::<KokoroMusicChild>(cue.tracks.len())))
        {
            return KOKORO_ERR_INVALID;
        }
        let result = ffi_try!(submit(&engine.control, cue));
        unsafe {
            out.write(KokoroMusicGroup {
                parent: result.parent.0,
                sync_group: result.sync_group,
                target_sample: result.target_sample,
            });
            if !children.is_null() {
                for (i, t) in result.children.iter().enumerate() {
                    children.add(i).write(KokoroMusicChild {
                        instance: t.id.0,
                        voice: t.voice.raw(),
                    });
                }
            }
        }
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_post_music(
    engine: *mut KokoroEngine,
    object: u64,
    origin: u64,
    points: *const KokoroTempoPoint,
    count: u32,
    cue: *const KokoroMusicCue,
    out: *mut KokoroMusicGroup,
    children: *mut KokoroMusicChild,
) -> i32 {
    unsafe {
        submit_cue(engine, cue, out, children, |c, cue| {
            let points: Vec<_> = input_slice(points, count)?
                .iter()
                .map(|p| TempoPoint {
                    beat: p.beat,
                    bpm: p.bpm,
                    beats_per_bar: p.beats_per_bar,
                })
                .collect();
            let map = TempoMap::new(c.audio_config().sample_rate, origin, &points)
                .map_err(map_audio_error)?;
            c.post_music(AudioObjectId(object), map, cue)
                .map_err(map_audio_error)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_schedule_music(
    engine: *mut KokoroEngine,
    parent: u64,
    cue: *const KokoroMusicCue,
    out: *mut KokoroMusicGroup,
    children: *mut KokoroMusicChild,
) -> i32 {
    unsafe {
        submit_cue(engine, cue, out, children, |c, cue| {
            c.schedule_music(EventInstanceId(parent), cue)
                .map_err(map_audio_error)
        })
    }
}
