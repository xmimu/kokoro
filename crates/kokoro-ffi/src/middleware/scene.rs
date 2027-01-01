//! Additive control calls. All host arrays are borrowed only for the call.
use super::*;
use kokoro_engine::{
    BusParameterMapping, BusParameterTarget, BusSendState, MAX_REVERB_ZONES, Occlusion,
    ParameterCurve, ParameterOperation,
};
use kokoro_spatial::{
    AttenuationCurve, BinauralMode, HrirBank, HrirDirection, MAX_HRIR_DIRECTIONS, MAX_HRIR_TAPS,
    MAX_LISTENERS, ReverbZone, SpatialListener,
};

// The caller provides initialized elements in a single, aligned allocation.
unsafe fn input<'a, T>(data: *const T, count: u32, limit: usize) -> Result<&'a [T], i32> {
    if count as usize > limit {
        return Err(KOKORO_ERR_INVALID);
    }
    unsafe { input_slice(data, count) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KokoroBusParameterTarget {
    pub kind: u32,
    pub bus: u32,
    pub index_or_target: u32,
}

/// One mapping for an atomic batch. Only the selected curve's arguments are read.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct KokoroBusParameterMapping {
    pub parameter: *const c_char,
    pub target: KokoroBusParameterTarget,
    pub input_min: f32,
    pub input_max: f32,
    pub output_min: f32,
    pub output_max: f32,
    pub curve: u32,
    pub steps: u32,
    pub exponent: f32,
    pub start_slope: f32,
    pub end_slope: f32,
    pub mode: u32,
    pub smoothing_ms: f32,
    pub priority: i16,
}

impl KokoroBusParameterMapping {
    unsafe fn parse(&self) -> Result<BusParameterMapping, i32> {
        let (curve, mode) = self.shape()?;
        Ok(BusParameterMapping::new(
            unsafe { required_str(self.parameter) }?,
            self.target.parse()?,
            self.input_min,
            self.input_max,
            self.output_min,
            self.output_max,
        )
        .with_curve(curve)
        .with_mode(mode)
        .with_smoothing_ms(self.smoothing_ms)
        .with_priority(self.priority))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_latency_compensation(
    engine: *mut KokoroEngine,
    bus: u32,
    max_frames: u32,
) -> i32 {
    submit(engine, |c| {
        c.set_bus_latency_compensation(BusId(bus), max_frames as usize)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_resampling_quality(
    engine: *mut KokoroEngine,
    quality: u32,
) -> i32 {
    use kokoro_engine::ResamplingQuality;
    let mode = match quality {
        0 => ResamplingQuality::Linear,
        1 => ResamplingQuality::Balanced,
        2 => ResamplingQuality::High,
        _ => return KOKORO_ERR_INVALID,
    };
    submit(engine, |c| c.set_resampling_quality(mode))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_binaural(
    engine: *mut KokoroEngine,
    enabled: bool,
    tap_budget: u32,
) -> i32 {
    let mode = if enabled {
        BinauralMode::Parametric
    } else {
        BinauralMode::Off
    };
    submit(engine, |c| {
        c.set_binaural_with_budget(mode, tap_budget as usize)
    })
}

/// Change the profile of a single voice. -1 restores its event setting.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_voice_spatial_profile(
    engine: *mut KokoroEngine,
    handle: u64,
    profile: i32,
) -> i32 {
    if handle == 0 {
        return KOKORO_ERR_INVALID;
    }
    let profile = ffi_try!(voice_profile(profile));
    submit(engine, |c| {
        c.set_voice_spatial_profile(VoiceHandle(handle), profile)
    })
}

#[repr(C)]
pub struct KokoroHrirDirection {
    pub direction: [f32; 3],
    pub taps: u32,
    pub left: *const f32,
    pub right: *const f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_hrir(
    engine: *mut KokoroEngine,
    sample_rate: u32,
    points: *const KokoroHrirDirection,
    count: u32,
    tap_budget: u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if sample_rate != e.control.audio_config().sample_rate {
            return KOKORO_ERR_INVALID;
        }
        let points = ffi_try!(unsafe { input(points, count, MAX_HRIR_DIRECTIONS) });
        let mut measurements = Vec::with_capacity(points.len());
        for p in points {
            measurements.push(HrirDirection {
                direction: p.direction,
                left: ffi_try!(unsafe { input(p.left, p.taps, MAX_HRIR_TAPS) }),
                right: ffi_try!(unsafe { input(p.right, p.taps, MAX_HRIR_TAPS) }),
            });
        }
        let Ok(bank) = HrirBank::new(sample_rate, &measurements) else {
            return KOKORO_ERR_INVALID;
        };
        e.control
            .set_binaural_with_budget(BinauralMode::Hrir(bank), tap_budget as usize)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_hrtf_bank(
    engine: *mut KokoroEngine,
    data: *const u8,
    len: usize,
    tap_budget: u32,
) -> i32 {
    unsafe { kokoro_engine_set_hrtf_bank_ex(engine, data, len, tap_budget, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_hrtf_bank_ex(
    engine: *mut KokoroEngine,
    data: *const u8,
    len: usize,
    tap_budget: u32,
    interpolation: u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let Ok(count) = u32::try_from(len) else {
            return KOKORO_ERR_INVALID;
        };
        let bytes = ffi_try!(unsafe { input(data, count, kokoro_hrtf::MAX_BYTES) });
        let Ok(mut compiled) = kokoro_hrtf::CompiledHrtf::from_bytes(bytes) else {
            return KOKORO_ERR_INVALID;
        };
        match interpolation {
            0 => {}
            1 if compiled.bank.enable_bilinear_interpolation().is_ok() => {}
            2 if compiled.bank.enable_spherical_interpolation().is_ok() => {}
            _ => return KOKORO_ERR_INVALID,
        }
        e.control
            .set_binaural_with_budget(BinauralMode::Hrir(compiled.bank), tap_budget as usize)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_occlusion_filtered(
    engine: *mut KokoroEngine,
    id: u32,
    slot: u32,
    sample_frame: u64,
    amount: f32,
    cutoff_hz: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_emitter_occlusion_filtered(
            EmitterId(id),
            slot as usize,
            Occlusion {
                sample_frame,
                amount,
            },
            Some(cutoff_hz),
        )
    })
}

impl KokoroBusParameterTarget {
    fn parse(self) -> Result<BusParameterTarget, i32> {
        let bus = BusId(self.bus);
        let index = self.index_or_target as usize;
        match self.kind {
            0 => Ok(BusParameterTarget::FilterFrequency { bus, index }),
            1 => Ok(BusParameterTarget::FilterQ { bus, index }),
            2 => Ok(BusParameterTarget::SendGain {
                source: bus,
                target: BusId(self.index_or_target),
            }),
            3 if self.index_or_target == 0 => Ok(BusParameterTarget::Volume { bus }),
            _ => Err(KOKORO_ERR_INVALID),
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_bind_bus_parameter(
    engine: *mut KokoroEngine,
    name: *const c_char,
    target: KokoroBusParameterTarget,
    input_min: f32,
    input_max: f32,
    output_min: f32,
    output_max: f32,
    priority: i16,
) -> i32 {
    let name = ffi_try!(unsafe { required_str(name) });
    let target = ffi_try!(target.parse());
    submit(engine, |c| {
        c.bind_bus_parameter(
            BusParameterMapping::new(name, target, input_min, input_max, output_min, output_max)
                .with_priority(priority),
        )
    })
}

/// Parse all descriptors before submitting one command. Empty batches are no-ops.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_bind_bus_parameters(
    engine: *mut KokoroEngine,
    bindings: *const KokoroBusParameterMapping,
    count: u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        // Bound the host array by the maximum number of distinct bindings.
        let cfg = e.control.config();
        let per_bus = cfg
            .max_effects_per_bus
            .saturating_mul(2)
            .saturating_add(cfg.max_sends_per_bus)
            .saturating_add(1);
        let limit = cfg
            .max_buses
            .saturating_mul(per_bus)
            .saturating_mul(cfg.max_parameters);
        let bindings = ffi_try!(unsafe { input(bindings, count, limit) });
        let mut parsed = Vec::with_capacity(bindings.len());
        for binding in bindings {
            parsed.push(ffi_try!(unsafe { binding.parse() }));
        }
        e.control
            .bind_bus_parameters(&parsed)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_unbind_bus_parameter(
    engine: *mut KokoroEngine,
    name: *const c_char,
    target: KokoroBusParameterTarget,
) -> i32 {
    let name = ffi_try!(unsafe { required_str(name) });
    let target = ffi_try!(target.parse());
    submit(engine, |c| c.unbind_bus_parameter(name, target))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_clear_parameter(
    engine: *mut KokoroEngine,
    name: *const c_char,
) -> i32 {
    let name = ffi_try!(unsafe { required_str(name) });
    submit(engine, |c| c.clear_parameter(name))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_bus_effect_bypass(
    engine: *mut KokoroEngine,
    bus: u32,
    index: u32,
    bypass: bool,
    fade_ms: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_bus_effect_bypass(BusId(bus), index as usize, bypass, fade_ms)
    })
}

#[repr(C)]
pub struct KokoroBusSend {
    pub source: u32,
    pub target: u32,
    pub gain: f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_replace_bus_sends(
    engine: *mut KokoroEngine,
    sends: *const KokoroBusSend,
    count: u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let cfg = e.control.config();
        let limit = (cfg.max_buses - 1).saturating_mul(cfg.max_sends_per_bus);
        let sends = ffi_try!(unsafe { input(sends, count, limit) });
        let edges: Vec<_> = sends
            .iter()
            .map(|s| BusSendState {
                source: BusId(s.source),
                target: BusId(s.target),
                gain: s.gain,
            })
            .collect();
        e.control
            .replace_bus_sends(&edges)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[repr(C)]
pub struct KokoroSpatialListener {
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub velocity: [f32; 3],
    pub weight: f32,
    pub has_anchor: u32,
    pub anchor: [f32; 3],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_listeners(
    engine: *mut KokoroEngine,
    views: *const KokoroSpatialListener,
    count: u32,
) -> i32 {
    let views = ffi_try!(unsafe { input(views, count, MAX_LISTENERS) });
    let mut listeners = [SpatialListener::default(); MAX_LISTENERS];
    for (dst, v) in listeners.iter_mut().zip(views) {
        if v.has_anchor > 1 {
            return KOKORO_ERR_INVALID;
        }
        *dst = SpatialListener {
            camera: Listener {
                position: v.position,
                forward: v.forward,
                up: v.up,
            },
            velocity: v.velocity,
            weight: v.weight,
            attenuation_position: (v.has_anchor != 0).then_some(v.anchor),
        };
    }
    submit(engine, |c| c.set_listeners(&listeners[..views.len()]))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_motion(
    engine: *mut KokoroEngine,
    id: u32,
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_emitter_motion(EmitterId(id), [x, y, z], [vx, vy, vz])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_occlusion(
    engine: *mut KokoroEngine,
    id: u32,
    slot: u32,
    sample_frame: u64,
    amount: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_emitter_occlusion(
            EmitterId(id),
            slot as usize,
            Occlusion {
                sample_frame,
                amount,
            },
        )
    })
}

#[repr(C)]
pub struct KokoroReverbZone {
    pub center: [f32; 3],
    pub inner_radius: f32,
    pub outer_radius: f32,
    pub send: f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_reverb_zones(
    engine: *mut KokoroEngine,
    bus: u32,
    zones: *const KokoroReverbZone,
    count: u32,
) -> i32 {
    let zones = ffi_try!(unsafe { input(zones, count, MAX_REVERB_ZONES) });
    submit(engine, |c| {
        let zones: Vec<_> = zones
            .iter()
            .map(|z| ReverbZone {
                center: z.center,
                inner_radius: z.inner_radius,
                outer_radius: z.outer_radius,
                send: z.send,
            })
            .collect();
        c.set_reverb_zones(BusId(bus), &zones)
    })
}

#[repr(C)]
pub struct KokoroAttenuationPoint {
    pub distance: f32,
    pub gain: f32,
}

#[repr(C)]
pub struct KokoroSpatialEvent {
    pub min_distance: f32,
    pub max_distance: f32,
    pub gain: f32,
    pub point_count: u32,
    pub points: *const KokoroAttenuationPoint,
    pub has_voice_group: u32,
    pub voice_group: u32,
    pub policy: *const KokoroEventVoicePolicy,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_register_spatial_event(
    engine: *mut KokoroEngine,
    desc: *const KokoroEventDesc,
    spatial: *const KokoroSpatialEvent,
    replace: bool,
    out_event_id: *mut u64,
) -> i32 {
    let Some(s) = (unsafe { spatial.as_ref() }) else {
        return KOKORO_ERR_NULL;
    };
    if s.has_voice_group > 1 {
        return KOKORO_ERR_INVALID;
    }
    let points = ffi_try!(unsafe { input(s.points, s.point_count, 6) });
    let mut knots = [(0., 0.); 6];
    for (k, p) in knots.iter_mut().zip(points) {
        *k = (p.distance, p.gain);
    }
    let Some(curve) = AttenuationCurve::new(&knots[..points.len()]) else {
        return KOKORO_ERR_INVALID;
    };
    let config = SpatialConfig {
        min_distance: s.min_distance,
        max_distance: s.max_distance,
        gain: s.gain,
        attenuation: AttenuationModel::Curve(curve),
    };
    let policy = ffi_try!(
        unsafe { s.policy.as_ref() }
            .map(parse_event_voice_policy)
            .transpose()
    );
    unsafe {
        register_event(
            engine,
            desc,
            out_event_id,
            replace,
            (s.has_voice_group != 0).then_some(s.voice_group),
            policy,
            Some(config),
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_enable_builtin_hrtf(
    engine: *mut KokoroEngine,
    tap_budget: u32,
) -> i32 {
    unsafe { kokoro_engine_enable_builtin_hrtf_limited(engine, tap_budget, u32::MAX) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_enable_builtin_hrtf_limited(
    engine: *mut KokoroEngine,
    tap_budget: u32,
    limit: u32,
) -> i32 {
    unsafe { install_builtin_hrtf(engine, tap_budget, limit, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_enable_builtin_hrtf_adaptive(
    engine: *mut KokoroEngine,
    tap_budget: u32,
    min_voices: u32,
    max_voices: u32,
    target_percent: u32,
) -> i32 {
    let Ok(target) = u8::try_from(target_percent) else {
        return KOKORO_ERR_INVALID;
    };
    unsafe { install_builtin_hrtf(engine, tap_budget, max_voices, Some((min_voices, target))) }
}

unsafe fn install_builtin_hrtf(
    engine: *mut KokoroEngine,
    tap_budget: u32,
    limit: u32,
    adaptive: Option<(u32, u8)>,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if limit == 0 {
            return KOKORO_ERR_INVALID;
        }
        #[cfg(not(feature = "builtin-hrtf"))]
        {
            let _ = (e, tap_budget, adaptive);
            KOKORO_ERR_INVALID
        }
        #[cfg(feature = "builtin-hrtf")]
        {
            let Ok(mode) = kokoro_hrtf::builtin_mode(e.control.audio_config().sample_rate) else {
                return KOKORO_ERR_INVALID;
            };
            let result = if let Some((floor, target)) = adaptive {
                e.control.set_adaptive_binaural(
                    mode,
                    tap_budget as usize,
                    floor as usize,
                    limit as usize,
                    target,
                )
            } else {
                e.control
                    .set_binaural_with_voice_limit(mode, tap_budget as usize, limit as usize)
            };
            result.map_or_else(map_audio_error, |_| KOKORO_OK)
        }
    })
}

#[repr(C)]
#[derive(Default)]
pub struct KokoroBinauralStats {
    pub voice_limit: u32,
    pub target_percent: u32,
    pub render_permille: u32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_binaural_stats(
    engine: *mut KokoroEngine,
    out: *mut KokoroBinauralStats,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        if out.is_null() {
            return KOKORO_ERR_NULL;
        }
        let stats = e.control.binaural_stats();
        unsafe {
            *out = KokoroBinauralStats {
                voice_limit: stats.voice_limit,
                target_percent: stats.target_percent.into(),
                render_permille: stats.render_permille.into(),
            };
        }
        KOKORO_OK
    })
}

impl KokoroBusParameterMapping {
    pub(crate) fn shape(&self) -> Result<(ParameterCurve, ParameterOperation), i32> {
        let curve = match self.curve {
            0 => ParameterCurve::Linear,
            1 => ParameterCurve::Decibels,
            2 => ParameterCurve::Logarithmic,
            3 => ParameterCurve::Stepped {
                steps: u16::try_from(self.steps).map_err(|_| KOKORO_ERR_INVALID)?,
            },
            4 => ParameterCurve::Power {
                exponent: self.exponent,
            },
            5 => ParameterCurve::Hermite {
                start_slope: self.start_slope,
                end_slope: self.end_slope,
            },
            _ => return Err(KOKORO_ERR_INVALID),
        };
        let mode = match self.mode {
            0 => ParameterOperation::Override,
            1 => ParameterOperation::Add,
            2 => ParameterOperation::Multiply,
            _ => return Err(KOKORO_ERR_INVALID),
        };
        Ok((curve, mode))
    }
}
#[repr(C)]
pub struct KokoroParameterChange {
    pub name: *const c_char,
    pub value: f32,
    pub clear: bool,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_parameters(
    engine: *mut KokoroEngine,
    scope: u32,
    id: u64,
    values: *const KokoroParameterChange,
    count: u32,
) -> i32 {
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        use kokoro_engine::ParameterScope::*;
        let scope = match scope {
            0 => Event(kokoro_types::EventId(id)),
            1 => Object(AudioObjectId(id)),
            2 => Instance(EventInstanceId(id)),
            _ => return KOKORO_ERR_INVALID,
        };
        let mut changes = Vec::new();
        for v in ffi_try!(unsafe { input(values, count, e.control.config().max_parameters) }) {
            changes.push((
                ffi_try!(unsafe { required_str(v.name) }),
                (!v.clear).then_some(v.value),
            ));
        }
        e.control
            .set_parameters(scope, &changes)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[repr(C)]
pub struct KokoroSidechain {
    pub source: u32,
    pub detector: u32,
    pub window_ms: f32,
    pub mode: u32,
    pub ratio_or_depth_db: f32,
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_sidechain(
    engine: *mut KokoroEngine,
    target: u32,
    key: *const KokoroSidechain,
) -> i32 {
    use kokoro_engine::{Detector, Dynamics, Sidechain};
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let key = if let Some(k) = unsafe { key.as_ref() } {
            let detector = match k.detector {
                0 => Detector::Peak,
                1 => Detector::Rms {
                    window_ms: k.window_ms,
                },
                _ => return KOKORO_ERR_INVALID,
            };
            let dynamics = match k.mode {
                0 => Dynamics::Compress {
                    ratio: k.ratio_or_depth_db,
                },
                1 => Dynamics::Duck {
                    depth_db: k.ratio_or_depth_db,
                },
                _ => return KOKORO_ERR_INVALID,
            };
            Some(Sidechain {
                source: BusId(k.source),
                detector,
                dynamics,
                threshold_db: k.threshold_db,
                attack_ms: k.attack_ms,
                hold_ms: k.hold_ms,
                release_ms: k.release_ms,
            })
        } else {
            None
        };
        e.control
            .set_sidechain(BusId(target), key)
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[repr(C)]
pub struct KokoroPropagation {
    pub sample_frame: u64,
    pub valid_frames: u32,
    pub blocked: f32,
    pub transmission: [f32; 3],
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_propagation(
    engine: *mut KokoroEngine,
    id: u32,
    slot: u32,
    value: KokoroPropagation,
) -> i32 {
    submit(engine, |c| {
        c.set_emitter_propagation(
            EmitterId(id),
            slot as usize,
            kokoro_engine::Propagation {
                sample_frame: value.sample_frame,
                valid_frames: value.valid_frames,
                blocked: value.blocked,
                transmission: value.transmission,
            },
        )
    })
}

#[repr(C)]
pub struct KokoroEqBand {
    pub kind: u32,
    pub frequency: f32,
    pub q: f32,
    pub gain_db: f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_eq_effect(
    engine: *mut KokoroEngine,
    bus: u32,
    bands: *const KokoroEqBand,
    count: u32,
) -> i32 {
    use kokoro_dsp::{EqBand, EqKind, MAX_EQ_BANDS, ParametricEq};
    guard(|| {
        let Some(e) = (unsafe { engine_ref(engine) }) else {
            return KOKORO_ERR_NULL;
        };
        let rows = match unsafe { input(bands, count, MAX_EQ_BANDS) } {
            Ok(rows) => rows,
            Err(code) => return code,
        };
        let mut parsed = Vec::with_capacity(rows.len());
        for row in rows {
            let kind = match row.kind {
                0 => EqKind::Peak,
                1 => EqKind::LowShelf,
                2 => EqKind::HighShelf,
                _ => return KOKORO_ERR_INVALID,
            };
            parsed.push(EqBand {
                kind,
                frequency: row.frequency,
                q: row.q,
                gain_db: row.gain_db,
            });
        }
        let Some(eq) = ParametricEq::new(&parsed) else {
            return KOKORO_ERR_INVALID;
        };
        e.control
            .add_bus_effect(BusId(bus), Box::new(eq))
            .map_or_else(map_audio_error, |_| KOKORO_OK)
    })
}

#[repr(C)]
pub struct KokoroDirectivity {
    pub forward: [f32; 3],
    pub inner_degrees: f32,
    pub outer_degrees: f32,
    pub outer_gain: f32,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_directivity(
    engine: *mut KokoroEngine,
    id: u32,
    cone: *const KokoroDirectivity,
) -> i32 {
    submit(engine, |c| {
        let model = unsafe { cone.as_ref() }.map(|d| kokoro_engine::Directivity {
            forward: d.forward,
            inner_degrees: d.inner_degrees,
            outer_degrees: d.outer_degrees,
            outer_gain: d.outer_gain,
        });
        c.set_emitter_directivity(EmitterId(id), model)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_emitter_air_absorption(
    engine: *mut KokoroEngine,
    id: u32,
    low: f32,
    mid: f32,
    high: f32,
) -> i32 {
    submit(engine, |c| {
        c.set_emitter_air_absorption(EmitterId(id), [low, mid, high])
    })
}

#[repr(C)]
pub struct KokoroEnvironmentZone {
    pub bus: u32,
    pub center: [f32; 3],
    pub extent: [f32; 3],
    pub blend: f32,
    pub send: f32,
    pub priority: i32,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_environments(
    engine: *mut KokoroEngine,
    zones: *const KokoroEnvironmentZone,
    count: u32,
) -> i32 {
    let zones = ffi_try!(unsafe { input(zones, count, MAX_REVERB_ZONES) });
    submit(engine, |c| {
        let plan: Vec<_> = zones
            .iter()
            .map(|z| kokoro_engine::EnvironmentZone {
                bus: BusId(z.bus),
                center: z.center,
                extent: z.extent,
                blend: z.blend,
                send: z.send,
                priority: z.priority,
            })
            .collect();
        c.set_environments(&plan)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_room_reverb(
    engine: *mut KokoroEngine,
    bus: u32,
    first_ms: f32,
    rt60: f32,
    damping: f32,
    early: f32,
    late: f32,
) -> i32 {
    let Some(room) = kokoro_dsp::RoomReverb::new(first_ms, rt60, damping, early, late) else {
        return KOKORO_ERR_INVALID;
    };
    add_bus_effect(engine, bus, || Box::new(room))
}
