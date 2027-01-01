//! Spatial source-clock controls and opt-in diagnostics.
use super::*;
use kokoro_spatial::MotionConfig;

#[repr(C)]
pub struct KokoroMotionSample {
    pub voice: u64,
    pub frame: u64,
    pub render_ns: u64,
    pub frames: u32,
    pub listener: i32,
    pub distance: f32,
    pub pitch: f32,
    pub requested: u8,
    pub selected: u8,
    pub reason: u8,
    pub flags: u8,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_motion_config(
    engine: *mut KokoroEngine,
    speed_of_sound: f32,
    near_radius: f32,
    dominant_only: u32,
) -> i32 {
    if dominant_only > 1 {
        return KOKORO_ERR_INVALID;
    }
    submit(engine, |c| {
        c.set_motion_config(MotionConfig {
            speed_of_sound,
            near_radius,
            dominant_only: dominant_only != 0,
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_probe_motion(engine: *mut KokoroEngine, voice: u64) -> i32 {
    submit(engine, |c| {
        c.probe_motion((voice != 0).then_some(VoiceHandle(voice)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_motion_sample(
    engine: *mut KokoroEngine,
    out: *mut KokoroMotionSample,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        if !out.is_aligned() {
            return KOKORO_ERR_INVALID;
        }
        let Some(s) = e.control.motion_sample() else {
            return 0;
        };
        unsafe {
            *out = KokoroMotionSample {
                voice: s.voice.0,
                frame: s.frame,
                render_ns: s.render_ns,
                frames: s.frames,
                listener: s.listener.map_or(-1, i32::from),
                distance: s.distance,
                pitch: s.pitch,
                requested: s.requested as u8,
                selected: s.selected as u8,
                reason: s.reason as u8,
                flags: s.flags,
            }
        };
        1
    })
}
