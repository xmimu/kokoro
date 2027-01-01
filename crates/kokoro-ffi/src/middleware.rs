//! Object, instance, mixing and voice management C entry points.
use super::*;
mod convolution;
pub use convolution::*;
mod motion;
mod scene;
use kokoro_engine::{
    AudioObjectId, EventInstanceId, EventParameters, LatePolicy, LoadMode, MixLayerId,
    VoiceManagementConfig,
};
pub use motion::*;
pub use scene::*;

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
pub unsafe extern "C" fn kokoro_engine_clear_object_parameter(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.clear_object_parameter(AudioObjectId(object), name)
        }),
        Err(err) => err,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_object_selector(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.clear_object_selector(AudioObjectId(object), name)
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
pub unsafe extern "C" fn kokoro_engine_set_object_selector(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
    value: *const c_char,
) -> i32 {
    match unsafe { (required_str(name), required_str(value)) } {
        (Ok(name), Ok(value)) => submit(engine, |c| {
            c.set_object_selector(AudioObjectId(object), name, value)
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
pub unsafe extern "C" fn kokoro_engine_set_object_parameter(
    engine: *mut KokoroEngine,
    object: u64,
    name: *const c_char,
    value: f32,
) -> i32 {
    match unsafe { required_str(name) } {
        Ok(name) => submit(engine, |c| {
            c.set_object_parameter(AudioObjectId(object), name, value)
        }),
        Err(err) => err,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KokoroSelectorValue {
    pub name: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KokoroParameterValue {
    pub name: *const c_char,
    pub value: f32,
}

/// Optional submission overrides. Borrowed only until the call returns.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KokoroEventParameters {
    pub selector_count: u32,
    pub selectors: *const KokoroSelectorValue,
    pub parameter_count: u32,
    pub parameters: *const KokoroParameterValue,
}

impl KokoroEventParameters {
    unsafe fn read(&self, config: &EngineConfig) -> Result<EventParameters, i32> {
        if self.selector_count as usize > config.max_selectors
            || self.parameter_count as usize > config.max_parameters
        {
            return Err(KOKORO_ERR_CAPACITY);
        }
        let mut result = EventParameters::default();
        for item in unsafe { input_slice(self.selectors, self.selector_count) }? {
            let key = unsafe { required_str(item.name) }?;
            let value = unsafe { required_str(item.value) }?;
            if result.selectors.insert(key.into(), value.into()).is_some() {
                return Err(KOKORO_ERR_INVALID);
            }
        }
        for item in unsafe { input_slice(self.parameters, self.parameter_count) }? {
            let key = unsafe { required_str(item.name) }?;
            if result.parameters.insert(key.into(), item.value).is_some() {
                return Err(KOKORO_ERR_INVALID);
            }
        }
        Ok(result)
    }
}

/// Returns an instance ID. A non-null out_voice receives the underlying voice ID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_post_event(
    engine: *mut KokoroEngine,
    name: *const c_char,
    object: u64,
    emitter: u32,
    inputs: *const KokoroEventParameters,
    out_voice: *mut u64,
) -> u64 {
    unsafe { submit_instance(engine, name, object, emitter, None, inputs, out_voice) }
}

/// Schedule an object-scoped instance with an optional emitter and return a
/// queryable instance ID. The legacy scheduler still returns a voice handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_schedule_instance(
    engine: *mut KokoroEngine,
    name: *const c_char,
    object: u64,
    emitter: u32,
    at: u64,
    policy: u32,
    grid: u64,
    inputs: *const KokoroEventParameters,
    out_voice: *mut u64,
) -> u64 {
    unsafe {
        submit_instance(
            engine,
            name,
            object,
            emitter,
            Some((at, policy, grid)),
            inputs,
            out_voice,
        )
    }
}

unsafe fn submit_instance(
    engine: *mut KokoroEngine,
    name: *const c_char,
    object: u64,
    emitter: u32,
    schedule: Option<(u64, u32, u64)>,
    inputs: *const KokoroEventParameters,
    out_voice: *mut u64,
) -> u64 {
    submit_handle(|| {
        let c = &unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control;
        let mut params = if inputs.is_null() {
            EventParameters::default()
        } else if !inputs.is_aligned() {
            return Err(KOKORO_ERR_INVALID);
        } else {
            unsafe { (*inputs).read(c.config()) }?
        };
        if emitter != 0 {
            params.options = params.options.on_emitter(EmitterId(emitter));
        }
        let name = unsafe { required_str(name) }?;
        let ticket = if let Some((at, policy, grid)) = schedule {
            let late = LatePolicy::from_code(policy, grid).ok_or(KOKORO_ERR_INVALID)?;
            c.schedule_instance(name, AudioObjectId(object), params, at, late)
        } else {
            c.post_event(name, AudioObjectId(object), params)
        }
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
pub unsafe extern "C" fn kokoro_engine_push_mix_layer(
    engine: *mut KokoroEngine,
    bus: u32,
    db: f32,
    fade_ms: f32,
) -> u64 {
    submit_handle(|| {
        unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control
            .push_mix_layer(&[(BusId(bus), db)], fade_ms)
            .map(|id| id.0)
            .map_err(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_mix_layer_weight(
    engine: *mut KokoroEngine,
    id: u64,
    weight: f32,
    fade_ms: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_mix_layer_weight(MixLayerId(id), weight, fade_ms)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_pop_mix_layer(
    engine: *mut KokoroEngine,
    id: u64,
    fade_ms: f32,
) -> i32 {
    submit(engine, |c| c.pop_mix_layer(MixLayerId(id), fade_ms))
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
        if !valid_byte_len(len) {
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

pub const KOKORO_VOICE_MANAGEMENT_VERSION: u32 = 1;

/// Per-group voice-management budget (C ABI). `max_within_radius == 0`
/// disables the spatial neighborhood rule for this group.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KokoroVoiceGroupBudget {
    pub id: u32,
    pub max_real_voices: u32,
    pub radius: f32,
    pub max_within_radius: u32,
    pub reserved_real_voices: u32,
}

/// Versioned voice-management configuration (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KokoroVoiceManagementConfig {
    pub version: u32,
    pub size: u32,
    pub max_logical_voices: u32,
    pub virtualize_below_db: f32,
    pub realize_above_db: f32,
    pub group_count: u32,
    pub groups: *const KokoroVoiceGroupBudget,
    pub radius_buckets: u32,
    pub radius_bucket_capacity: u32,
    pub max_radius_checks: u32,
    pub virtualize_fade_ms: f32,
    pub realize_fade_ms: f32,
    pub evaluation_interval_ms: f32,
    pub max_effect_memory_bytes: u32,
}

/// Returns default voice-management fields for `max_logical_voices`.
#[unsafe(no_mangle)]
pub extern "C" fn kokoro_voice_management_config_default(
    max_logical_voices: u32,
) -> KokoroVoiceManagementConfig {
    let defaults = VoiceManagementConfig::new(max_logical_voices as usize);
    KokoroVoiceManagementConfig {
        version: KOKORO_VOICE_MANAGEMENT_VERSION,
        size: std::mem::size_of::<KokoroVoiceManagementConfig>() as u32,
        max_logical_voices,
        virtualize_below_db: defaults.virtualize_below_db,
        realize_above_db: defaults.realize_above_db,
        group_count: 0,
        groups: ptr::null(),
        radius_buckets: defaults.radius_buckets.min(u32::MAX as usize) as u32,
        radius_bucket_capacity: defaults.radius_bucket_capacity.min(u32::MAX as usize) as u32,
        max_radius_checks: defaults.max_radius_checks.min(u32::MAX as usize) as u32,
        virtualize_fade_ms: defaults.virtualize_fade_ms,
        realize_fade_ms: defaults.realize_fade_ms,
        evaluation_interval_ms: defaults.evaluation_interval_ms,
        max_effect_memory_bytes: 16 * 1024 * 1024,
    }
}

/// Creates an engine with opt-in Voice management configured through a
/// separate versioned structure so legacy config layouts stay compatible.
///
/// # Safety
///
/// Lazy-initialized C pointers must be valid for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_create_with_voice_management(
    config: *const KokoroEngineConfig,
    management: *const KokoroVoiceManagementConfig,
) -> *mut KokoroEngine {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if management.is_null() {
            return ptr::null_mut();
        }
        let cfg = if config.is_null() {
            KokoroEngineConfig::default()
        } else {
            unsafe { *config }
        };
        let vm = unsafe { *management };
        if vm.version != KOKORO_VOICE_MANAGEMENT_VERSION
            || vm.size as usize != std::mem::size_of::<KokoroVoiceManagementConfig>()
            || (vm.group_count > 0 && vm.groups.is_null())
        {
            return ptr::null_mut();
        }
        if !valid_slice_len::<KokoroVoiceGroupBudget>(vm.group_count as usize) {
            return ptr::null_mut();
        }
        let mut groups = Vec::with_capacity(vm.group_count as usize);
        if vm.group_count > 0 {
            let raw = unsafe { std::slice::from_raw_parts(vm.groups, vm.group_count as usize) };
            for group in raw {
                let mut budget =
                    kokoro_engine::VoiceGroupBudget::new(group.id, group.max_real_voices as usize)
                        .with_reserved_real_voices(group.reserved_real_voices as usize);
                if group.max_within_radius > 0 {
                    budget = budget
                        .with_max_within_radius(group.radius, group.max_within_radius as usize);
                }
                groups.push(budget);
            }
        }
        let defaults = VoiceManagementConfig::new(vm.max_logical_voices as usize);
        let management = VoiceManagementConfig {
            max_logical_voices: vm.max_logical_voices as usize,
            virtualize_below_db: vm.virtualize_below_db,
            realize_above_db: vm.realize_above_db,
            virtualize_fade_ms: if vm.virtualize_fade_ms.is_nan() {
                defaults.virtualize_fade_ms
            } else {
                vm.virtualize_fade_ms
            },
            realize_fade_ms: if vm.realize_fade_ms.is_nan() {
                defaults.realize_fade_ms
            } else {
                vm.realize_fade_ms
            },
            evaluation_interval_ms: if !vm.evaluation_interval_ms.is_finite()
                || vm.evaluation_interval_ms <= 0.0
            {
                defaults.evaluation_interval_ms
            } else {
                vm.evaluation_interval_ms
            },
            groups,
            radius_buckets: if vm.radius_buckets == 0 {
                defaults.radius_buckets
            } else {
                vm.radius_buckets as usize
            },
            radius_bucket_capacity: if vm.radius_bucket_capacity == 0 {
                defaults.radius_bucket_capacity
            } else {
                vm.radius_bucket_capacity as usize
            },
            max_radius_checks: if vm.max_radius_checks == 0 {
                defaults.max_radius_checks
            } else {
                vm.max_radius_checks as usize
            },
        };
        let audio = AudioConfig {
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            max_block_size: cfg.max_block_size as usize,
        };
        let mut engine_config = EngineConfig::new(audio);
        engine_config.max_voices = cfg.max_voices as usize;
        engine_config.max_buses = cfg.max_buses as usize;
        engine_config.max_emitters = cfg.max_emitters as usize;
        engine_config.max_commands = cfg.max_commands as usize;
        engine_config.max_sends_per_bus = cfg.max_sends_per_bus as usize;
        engine_config.max_parameters = cfg.max_parameters as usize;
        engine_config.max_selectors = cfg.max_selectors as usize;
        engine_config.max_event_states = cfg.max_event_states as usize;
        let Some(filter) = kokoro_engine::LogFilter::new(cfg.log_level, cfg.log_categories) else {
            return ptr::null_mut();
        };
        engine_config.log_filter = filter;
        if vm.max_effect_memory_bytes > 0 {
            engine_config.max_effect_memory_bytes = vm.max_effect_memory_bytes as usize;
        }
        match kokoro_engine::create_engine_with_voice_management(engine_config, management) {
            Ok((control, renderer)) => Box::into_raw(Box::new(KokoroEngine {
                control,
                renderer: UnsafeCell::new(renderer),
                rendering: AtomicBool::new(false),
                logs: Default::default(),
                audio,
            })),
            Err(_) => ptr::null_mut(),
        }
    }));
    result.unwrap_or(ptr::null_mut())
}

/// Voice-management diagnostics (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct KokoroVoiceManagementStats {
    pub version: u32,
    pub size: u32,
    pub real_voices: u32,
    pub virtual_voices: u32,
    pub scheduled_voices: u32,
    pub peak_real_voices: u32,
    pub peak_virtual_voices: u32,
    pub virtualizations: u64,
    pub realizations: u64,
    pub radius_checks: u64,
    pub radius_deferred: u64,
    pub radius_bucket_overflows: u64,
    pub source_frames_read: u64,
    pub rendered_voice_blocks: u64,
    pub dsp_calls: u64,
    pub resident_effect_bytes: u64,
    pub paused_voices: u32,
    pub draining_voices: u32,
    pub preparing_streams: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_voice_management_stats(
    engine: *mut KokoroEngine,
    out_stats: *mut KokoroVoiceManagementStats,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_stats.is_null() {
            return KOKORO_ERR_NULL;
        }
        let d = engine.control.voice_management_diagnostics();
        unsafe {
            *out_stats = KokoroVoiceManagementStats {
                version: KOKORO_VOICE_MANAGEMENT_VERSION,
                size: std::mem::size_of::<KokoroVoiceManagementStats>() as u32,
                real_voices: d.real_voices,
                virtual_voices: d.virtual_voices,
                scheduled_voices: d.scheduled_voices,
                peak_real_voices: d.peak_real_voices,
                peak_virtual_voices: d.peak_virtual_voices,
                virtualizations: d.virtualizations,
                realizations: d.realizations,
                radius_checks: d.radius_checks,
                radius_deferred: d.radius_deferred,
                radius_bucket_overflows: d.radius_bucket_overflows,
                source_frames_read: d.source_frames_read,
                rendered_voice_blocks: d.rendered_voice_blocks,
                dsp_calls: d.dsp_calls,
                resident_effect_bytes: d.resident_effect_bytes,
                paused_voices: d.paused_voices,
                draining_voices: d.draining_voices,
                preparing_streams: d.preparing_streams,
            };
        }
        KOKORO_OK
    })
}

/// Forces a voice virtual or clears forced virtualization.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_voice_virtual(
    engine: *mut KokoroEngine,
    voice: u64,
    virtualized: bool,
) -> i32 {
    submit(engine, |c| {
        c.set_voice_virtual(kokoro_types::VoiceHandle(voice), virtualized)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_virtualize_voice(
    engine: *mut KokoroEngine,
    voice: u64,
) -> i32 {
    unsafe { kokoro_engine_set_voice_virtual(engine, voice, true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_realize_voice(engine: *mut KokoroEngine, voice: u64) -> i32 {
    unsafe { kokoro_engine_set_voice_virtual(engine, voice, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_voice_management_enabled(engine: *mut KokoroEngine) -> bool {
    catch_unwind(AssertUnwindSafe(|| {
        unsafe { engine_ref(engine) }
            .is_some_and(|engine| engine.control.voice_management_config().is_some())
    }))
    .unwrap_or(false)
}

/// Registers an event and assigns an optional Voice management group id.
/// Passing `has_voice_group == false` clears the group.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_register_event_with_voice_group(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    voice_group: u32,
    has_voice_group: bool,
    out_event_id: *mut u64,
) -> i32 {
    unsafe {
        register_event(
            engine,
            desc,
            out_event_id,
            false,
            has_voice_group.then_some(voice_group),
            None,
            None,
        )
    }
}

pub const KOKORO_EVENT_VOICE_POLICY_VERSION: u32 = 1;

/// Versioned per-event Voice policy (C ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct KokoroEventVoicePolicy {
    pub version: u32,
    pub size: u32,
    /// 0 ContinueToPlay, 1 Kill, 2 Virtualize, 3 KillIfFiniteElseVirtual.
    pub below_threshold: u32,
    /// 0 ContinueToPlay (invalid), 1 Kill, 2 Virtualize, 3 KillIfFiniteElseVirtual.
    pub over_limit: u32,
    /// 0 Restart, 1 Resume, 2 PlayFromElapsedTime, 3 Auto.
    pub on_realize: u32,
    pub has_max_virtual_ms: u32,
    pub max_virtual_ms: f32,
}

impl Default for KokoroEventVoicePolicy {
    fn default() -> Self {
        Self {
            version: KOKORO_EVENT_VOICE_POLICY_VERSION,
            size: std::mem::size_of::<KokoroEventVoicePolicy>() as u32,
            below_threshold: 3,
            over_limit: 3,
            on_realize: 3,
            has_max_virtual_ms: 0,
            max_virtual_ms: 0.0,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kokoro_event_voice_policy_default() -> KokoroEventVoicePolicy {
    KokoroEventVoicePolicy::default()
}

fn parse_event_voice_policy(
    policy: &KokoroEventVoicePolicy,
) -> Result<
    (
        kokoro_engine::VoicePolicy,
        kokoro_engine::VoicePolicy,
        Option<kokoro_engine::RealizePolicy>,
        Option<f32>,
    ),
    i32,
> {
    use kokoro_engine::{RealizePolicy, VoicePolicy};
    if policy.version != KOKORO_EVENT_VOICE_POLICY_VERSION
        || policy.size as usize != std::mem::size_of::<KokoroEventVoicePolicy>()
    {
        return Err(KOKORO_ERR_INVALID);
    }
    let action = |code| match code {
        0 => Some(VoicePolicy::ContinueToPlay),
        1 => Some(VoicePolicy::Kill),
        2 => Some(VoicePolicy::Virtualize),
        3 => Some(VoicePolicy::KillIfFiniteElseVirtual),
        _ => None,
    };
    let below = action(policy.below_threshold).ok_or(KOKORO_ERR_INVALID)?;
    let over = action(policy.over_limit).ok_or(KOKORO_ERR_INVALID)?;
    let on_realize = match policy.on_realize {
        0 => Some(Some(RealizePolicy::Restart)),
        1 => Some(Some(RealizePolicy::Resume)),
        2 => Some(Some(RealizePolicy::PlayFromElapsedTime)),
        3 => Some(None),
        _ => None,
    }
    .ok_or(KOKORO_ERR_INVALID)?;
    let max_virtual_ms = if policy.has_max_virtual_ms != 0 {
        Some(policy.max_virtual_ms)
    } else {
        None
    };
    Ok((below, over, on_realize, max_virtual_ms))
}

/// Registers an event with group and per-event virtualization policy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_register_event_with_voice_group_and_policy(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    voice_group: u32,
    has_voice_group: bool,
    policy: *const KokoroEventVoicePolicy,
    out_event_id: *mut u64,
) -> i32 {
    unsafe {
        register_event_with_policy(
            engine,
            desc,
            out_event_id,
            false,
            has_voice_group.then_some(voice_group),
            policy,
        )
    }
}

/// Replaces an event with group and per-event virtualization policy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_replace_event_with_voice_group_and_policy(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    voice_group: u32,
    has_voice_group: bool,
    policy: *const KokoroEventVoicePolicy,
    out_event_id: *mut u64,
) -> i32 {
    unsafe {
        register_event_with_policy(
            engine,
            desc,
            out_event_id,
            true,
            has_voice_group.then_some(voice_group),
            policy,
        )
    }
}

unsafe fn register_event_with_policy(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    out_event_id: *mut u64,
    replace: bool,
    voice_group: Option<u32>,
    policy: *const KokoroEventVoicePolicy,
) -> i32 {
    let Some(policy) = (unsafe { policy.as_ref() }) else {
        return KOKORO_ERR_NULL;
    };
    let parsed = match parse_event_voice_policy(policy) {
        Ok(parsed) => parsed,
        Err(err) => return err,
    };
    unsafe {
        register_event(
            engine,
            desc,
            out_event_id,
            replace,
            voice_group,
            Some(parsed),
            None,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_push_snapshot(
    engine: *mut KokoroEngine,
    name: *const c_char,
    priority: i32,
    weight: f32,
    fade_ms: f32,
) -> u64 {
    submit_handle(|| {
        unsafe { engine_ref(engine) }
            .ok_or(KOKORO_ERR_NULL)?
            .control
            .push_snapshot(unsafe { required_str(name) }?, priority, weight, fade_ms)
            .map(|id| id.0)
            .map_err(map_audio_error)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_master_levels(
    engine: *mut KokoroEngine,
    lufs: *mut f32,
    peak: *mut f32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if lufs.is_null() || peak.is_null() {
            return KOKORO_ERR_NULL;
        }
        let (l, p) = e.control.master_levels();
        unsafe {
            *lufs = l;
            *peak = p;
        }
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_lookahead_limiter(
    engine: *mut KokoroEngine,
    bus: u32,
    threshold: f32,
    frames: u16,
) -> i32 {
    add_bus_effect(engine, bus, || {
        Box::new(Limiter::with_lookahead(threshold, frames))
    })
}

/// Installs a fixed-latency intersample limiter, returning its bypass slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_true_peak_limiter(
    engine: *mut KokoroEngine,
    bus: u32,
    ceiling: f32,
    frames: u16,
    out_index: *mut u32,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out_index.is_null() {
            return KOKORO_ERR_NULL;
        }
        let Some(effect) = kokoro_dsp::TruePeakLimiter::new(ceiling, frames) else {
            return KOKORO_ERR_INVALID;
        };
        match engine
            .control
            .add_bus_effect_with_id(BusId(bus), Box::new(effect))
        {
            Ok(index) => {
                unsafe {
                    *out_index = index as u32;
                }
                KOKORO_OK
            }
            Err(e) => map_audio_error(e),
        }
    })
}
