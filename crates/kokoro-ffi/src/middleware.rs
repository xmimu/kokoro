//! Additive C entry points. Preserve the layout of all legacy config and stats types.
use super::*;
use kokoro_engine::{
    AudioObjectId, EventInstanceId, EventParameters, LatePolicy, LoadMode, MixStateId,
};

#[repr(C)]
pub struct KokoroBlockStats {
    pub stats: KokoroStats,
    pub block_number: u64,
    pub late_plays: u64,
    pub scheduled_voices: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_block_stats(
    engine: *mut KokoroEngine,
    out_stats: *mut KokoroBlockStats,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_stats.is_null() {
            return KOKORO_ERR_NULL;
        }
        let s = e.control.stats();
        unsafe {
            *out_stats = KokoroBlockStats {
                stats: s.into(),
                block_number: s.block_number,
                late_plays: s.late_plays,
                scheduled_voices: s.scheduled_voices,
            };
        }
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_object_rtpc(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| c.clear_object_rtpc(AudioObjectId(object), name)),
        Err(err) => err,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_object_switch(
    engine: *mut KokoroEngine,
    object: u64,
    group: *const c_char,
) -> i32 {
    match unsafe { required_str(group) } {
        Ok(group) => submit(engine, |c| {
            c.clear_object_switch(AudioObjectId(object), group)
        }),
        Err(err) => err,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_instance_parameter(
    engine: *mut KokoroEngine,
    id: u64,
    name: *const c_char,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.clear_instance_parameter(EventInstanceId(id), name)
        }),
        Err(err) => err,
    }
}
fn submit(
    engine: *mut KokoroEngine,
    f: impl FnOnce(&EngineControl) -> Result<(), kokoro_engine::EngineError>,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        f(&engine.control)
            .map(|_| KOKORO_OK)
            .unwrap_or_else(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create_audio_object(engine: *mut KokoroEngine) -> u64 {
    submit_handle(|| {
        unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control
            .create_audio_object()
            .map(|id| id.0)
            .map_err(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_destroy_audio_object(
    engine: *mut KokoroEngine,
    object: u64,
) -> i32 {
    submit(engine, |c| c.destroy_audio_object(AudioObjectId(object)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_object_switch(
    engine: *mut KokoroEngine,
    object: u64,
    group: *const c_char,
    value: *const c_char,
) -> i32 {
    match unsafe { (required_str(group), required_str(value)) } {
        (Ok(group), Ok(value)) => submit(engine, |c| {
            c.set_object_switch(AudioObjectId(object), group, value)
        }),
        (Err(err), _) | (_, Err(err)) => err,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_object_importance(
    engine: *mut KokoroEngine,
    object: u64,
    bias: i16,
) -> i32 {
    submit(engine, |c| {
        c.set_object_importance(AudioObjectId(object), bias)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_object_rtpc(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
    value: f32,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.set_object_rtpc(AudioObjectId(object), name, value)
        }),
        Err(err) => err,
    }
}

/// Returns an instance ID. A non-null out_voice receives the underlying voice ID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_post_event(
    engine: *mut KokoroEngine,
    name: *const c_char,
    object: u64,
    emitter: u32,
    out_voice: *mut u64,
) -> u64 {
    submit_handle(|| {
        let c = &unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control;
        let mut params = EventParameters::default();
        if emitter != 0 {
            params.options = params.options.on_emitter(EmitterId(emitter));
        }
        let ticket = c
            .post_event(
                unsafe { required_str(name) }?,
                AudioObjectId(object),
                params,
            )
            .map_err(map_audio_error)?;
        if !out_voice.is_null() {
            unsafe {
                *out_voice = ticket.voice.raw();
            }
        }
        Ok(ticket.id.0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_instance_parameter(
    engine: *mut KokoroEngine,
    id: u64,
    name: *const c_char,
    value: f32,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.set_instance_parameter(EventInstanceId(id), name, value)
        }),
        Err(err) => err,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_stop_instance(engine: *mut KokoroEngine, id: u64) -> i32 {
    submit(engine, |c| c.stop_instance(EventInstanceId(id)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_instance_status(
    engine: *mut KokoroEngine,
    instance: u64,
    out_state: *mut u32,
    out_reason: *mut u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_state.is_null() {
            return KOKORO_ERR_NULL;
        }
        let id = EventInstanceId(instance);
        let Some((state, reason)) = e.control.instance_status(id) else {
            return KOKORO_ERR_INVALID;
        };
        let reason = reason.map_or(0, |r| r as u32);
        unsafe {
            *out_state = state as u32;
            if !out_reason.is_null() {
                *out_reason = reason;
            }
        }
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_schedule_event_with_policy(
    engine: *mut KokoroEngine,
    name: *const c_char,
    at: u64,
    policy: u32,
    grid: u64,
) -> u64 {
    submit_handle(|| {
        let c = &unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control;
        let policy = LatePolicy::from_code(policy, grid).ok_or(KOKORO_ERR_INVALID)?;
        c.schedule_event_with_policy(
            unsafe { required_str(name) }?,
            at,
            PlayOptions::default(),
            policy,
        )
        .map(|h| h.raw())
        .map_err(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_user_volume(
    engine: *mut KokoroEngine,
    bus: u32,
    gain: f32,
) -> i32 {
    submit(engine, |c| c.set_user_volume(BusId(bus), gain))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_push_mix_state(
    engine: *mut KokoroEngine,
    bus: u32,
    db: f32,
    fade_ms: f32,
) -> u64 {
    submit_handle(|| {
        unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control
            .push_mix_state(&[(BusId(bus), db)], fade_ms)
            .map(|id| id.0)
            .map_err(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_mix_weight(
    engine: *mut KokoroEngine,
    id: u64,
    weight: f32,
    fade_ms: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_mix_weight(MixStateId(id), weight, fade_ms)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_pop_mix_state(
    engine: *mut KokoroEngine,
    id: u64,
    fade_ms: f32,
) -> i32 {
    submit(engine, |c| c.pop_mix_state(MixStateId(id), fade_ms))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_bus_meter(
    engine: *mut KokoroEngine,
    bus: u32,
    peak: *mut f32,
    rms: *mut f32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if peak.is_null() || rms.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(m) = e.control.bus_meter(BusId(bus)) else {
            return KOKORO_ERR_INVALID;
        };
        unsafe {
            *peak = m.peak;
            *rms = m.rms;
        }
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_attenuation_position(
    engine: *mut KokoroEngine,
    enabled: bool,
    x: f32,
    y: f32,
    z: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_attenuation_position(enabled.then_some([x, y, z]))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_reload_asset_bytes(
    engine: *mut KokoroEngine,
    key: *const c_char,
    data: *const u8,
    len: usize,
    extension: *const c_char,
    streaming: bool,
) -> u64 {
    submit_handle(|| {
        let c = &unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control;
        if data.is_null() {
            return Err(KOKORO_ERR_NULL);
        }
        if len > isize::MAX as usize {
            return Err(KOKORO_ERR_INVALID);
        }
        let extension = if extension.is_null() {
            None
        } else {
            Some(unsafe { required_str(extension) }?)
        };
        let mode = if streaming {
            LoadMode::Streaming
        } else {
            LoadMode::DecompressOnLoad
        };
        c.reload_asset_bytes(
            unsafe { required_str(key) }?,
            unsafe { std::slice::from_raw_parts(data, len) },
            extension,
            mode,
        )
        .map(|id| id.0)
        .map_err(map_audio_error)
    })
}
