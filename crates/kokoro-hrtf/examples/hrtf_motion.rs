//! Short callback timing probe. This does not open an audio device.
//! FILE --bilinear 128 128 25 adds pressure/recovery at a 25% target.
//! Use the filename parametric:96000 to exercise other rates without a bank.
//! Append --four-listeners to mix four viewpoints. --profile=low/medium/high
//! controls motion refresh. Other choices are auto, pan and parametric.
//! --smooth-pause fades the pause group on a dedicated bus before pausing.
use kokoro_engine::{
    ClipDefinition, EngineConfig, EventDefinition, LoopMode, PlayOptions, SpatialProfile,
    create_engine,
};
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, Listener, SpatialListener};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use serde_json::json;
use std::f32::consts::TAU;
use std::time::Instant;

const BLOCK: usize = 256;
const SAMPLES: usize = 1024;
const WARMUP: usize = 64;

fn pose(voices: usize, voice: usize, seconds: f32) -> [f32; 3] {
    let phase = TAU * voice as f32 / voices as f32;
    let (x, z) = (phase + 2. * TAU * seconds).sin_cos();
    let (y, r) = (1.2 * (phase + TAU * seconds).sin()).sin_cos();
    [r * x, y, -r * z]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().ok_or("expected a .khrtf file")?;
    let synthetic = file.to_str().and_then(|s| s.strip_prefix("parametric:"));
    let mode = args.next().unwrap_or_else(|| "--nearest".into());
    let voices = args
        .next()
        .map_or(Ok(32), |s| s.to_string_lossy().parse::<usize>())?;
    if !(1..=128).contains(&voices) {
        return Err("expected 1..128 voices".into());
    }
    let limit = args
        .next()
        .map_or(Ok(voices), |s| s.to_string_lossy().parse::<usize>())?;
    let mut target = None;
    let mut listeners = 1;
    let mut smooth_pause = false;
    let mut profile = None;
    let usage = "usage: hrtf_motion (FILE [--nearest|--bilinear|--spherical] | parametric:RATE --parametric) [voices] [limit] [target_percent] [--four-listeners] [--smooth-pause] [--profile=auto|pan|parametric|low|medium|high]";
    for arg in args {
        let arg = arg.to_str().ok_or(usage)?;
        if let Some(name) = arg.strip_prefix("--profile=") {
            if profile.is_some() {
                return Err(usage.into());
            }
            profile = Some(match name {
                "auto" => SpatialProfile::Auto,
                "pan" => SpatialProfile::Pan,
                "parametric" => SpatialProfile::Parametric,
                "low" => SpatialProfile::HrtfLow,
                "medium" => SpatialProfile::HrtfMedium,
                "high" => SpatialProfile::HrtfHigh,
                _ => return Err(usage.into()),
            });
        } else if arg == "--four-listeners" && listeners == 1 {
            listeners = 4;
        } else if arg == "--smooth-pause" && !smooth_pause {
            smooth_pause = true;
        } else if target.is_none() {
            target = Some(arg.parse::<u8>().map_err(|_| usage)?);
        } else {
            return Err(usage.into());
        }
    }
    let profile = profile.unwrap_or_default();
    if smooth_pause && (target.is_none() || voices <= 8) {
        return Err("--smooth-pause needs an adaptive target and more than eight voices".into());
    }
    let (model, rate, directions, bank_bytes) = if let Some(rate) = synthetic {
        if mode != "--parametric" {
            return Err(usage.into());
        }
        (BinauralMode::Parametric, rate.parse::<u32>()?, 0, 0)
    } else {
        let mut bank = CompiledHrtf::load(&file)?.bank;
        match mode.to_str() {
            Some("--nearest") => {}
            Some("--bilinear") => bank.enable_bilinear_interpolation()?,
            Some("--spherical") => bank.enable_spherical_interpolation()?,
            _ => return Err(usage.into()),
        }
        let stats = (bank.sample_rate(), bank.directions(), bank.resident_bytes());
        (BinauralMode::Hrir(bank), stats.0, stats.1, stats.2)
    };
    let config = EngineConfig::new(AudioConfig {
        sample_rate: rate,
        max_block_size: BLOCK,
        ..Default::default()
    })
    .with_max_voices(voices);
    let (control, mut renderer) = create_engine(config)?;
    if listeners == 4 {
        let views = [[0., -1.], [1., 0.], [0., 1.], [-1., 0.]].map(|[x, z]| SpatialListener {
            camera: Listener {
                position: [x * 0.25, 0., z * 0.25],
                forward: [x, 0., z],
                ..Default::default()
            },
            ..Default::default()
        });
        control.set_listeners(&views)?;
    }
    let period = BLOCK as f64 / rate as f64;
    let info = json!({
        "mode": mode.to_str(), "profile": format!("{profile:?}"), "rate": rate, "directions":directions, "target_percent":target,
        "taps":model.max_taps(rate)?, "bank_bytes":bank_bytes,
        "voices": voices, "limit":limit, "listeners":listeners, "block_frames": BLOCK, "blocks": SAMPLES,
        "smooth_pause":smooth_pause
    });
    let budget = kokoro_engine::DEFAULT_BINAURAL_TAP_BUDGET;
    if let Some(target) = target {
        control.set_adaptive_binaural(model, budget, limit.min(8), limit, target)?;
    } else {
        control.set_binaural_with_voice_limit(model, budget, limit)?;
    }
    let signal = (0..4096)
        .map(|i| (TAU * 37. * i as f32 / 4096.).sin() / 1024.)
        .collect();
    let asset =
        control.register_asset_buffer(None, AudioBuffer::from_planar(1, 4096, signal), rate)?;
    let event = |name: &str, bus| {
        EventDefinition::new(name, bus)
            .with_spatial_profile(profile)
            .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0., 0.)
    };
    control.register_event(event("probe", BusId::MASTER))?;
    let pause_group = if smooth_pause {
        let bus = control.create_bus("Background", Some(BusId::MASTER))?;
        control.register_event(event("background", bus))?;
        Some(bus)
    } else {
        None
    };
    let fade_blocks = (rate as usize).div_ceil(200 * BLOCK);
    let mut handles = Vec::new();
    for i in 0..voices {
        let name = if smooth_pause && i >= 8 {
            "background"
        } else {
            "probe"
        };
        handles.push(
            control.play_event_with(name, PlayOptions::new().at_position(pose(voices, i, 0.)))?,
        );
    }
    let mut out = [0.; BLOCK * 2];
    let mut last_limit = limit as u32;
    let mut elapsed_blocks = 0;
    let mut last = [0.; 2];
    for phase in ["static", "motion", "recovery", "resume"] {
        let moving = phase != "static";
        if phase == "recovery" && target.is_none() {
            break;
        }
        let active = if phase == "recovery" {
            voices.min(8)
        } else {
            voices
        };
        if phase == "recovery" || phase == "resume" {
            for &h in handles.iter().skip(8) {
                if phase == "recovery" {
                    control.pause(h)?;
                } else {
                    control.resume(h)?;
                }
            }
        }
        let mut limits = Vec::with_capacity(SAMPLES + WARMUP);
        let (mut drops, mut rises) = (0, 0);
        let mut warm_over = 0;
        let mut times = Vec::with_capacity(SAMPLES + WARMUP);
        let mut delta = [0f32; 2];
        let mut silent = 0;
        let mut peak = 0_f32;
        let budget = target.unwrap_or(100) as f64 * period / 100.;
        for block in 0..SAMPLES + WARMUP {
            // Pause freezes the cursor immediately. Fade the group while
            // still playing and count all of those frames in the trace.
            if let Some(bus) = pause_group {
                if phase == "motion" && block + fade_blocks == SAMPLES + WARMUP {
                    control.set_bus_volume(bus, 0.)?;
                } else if phase == "resume" && block == 0 {
                    control.set_bus_volume(bus, 1.)?;
                }
            }
            if moving {
                for (i, &handle) in handles.iter().take(active).enumerate() {
                    control.set_voice_position(
                        handle,
                        pose(voices, i, (elapsed_blocks as f64 * period) as f32),
                    )?;
                }
            }
            let start = Instant::now();
            renderer.render_interleaved(&mut out);
            let elapsed = start.elapsed().as_secs_f64();
            elapsed_blocks += 1;
            let next = control.binaural_stats().voice_limit;
            limits.push(next);
            drops += usize::from(next < last_limit);
            rises += usize::from(next > last_limit);
            last_limit = next;
            if block < WARMUP && elapsed > period {
                warm_over += 1;
            }
            times.push(elapsed);
            let stats = control.voice_management_diagnostics();
            if stats.real_voices as usize != voices
                || stats.paused_voices as usize != voices - active
                || !out.iter().all(|x| x.is_finite())
            {
                return Err("unexpected voice count or non-finite output".into());
            }
            let mut block_peak = 0f32;
            for (i, frame) in out.as_chunks::<2>().0.iter().enumerate() {
                for ch in 0..2 {
                    block_peak = block_peak.max(frame[ch].abs());
                    if i != 0 || elapsed_blocks > 1 {
                        let d = &mut delta[usize::from(i == 0)];
                        *d = d.max((frame[ch] - last[ch]).abs());
                    }
                    last[ch] = frame[ch];
                }
            }
            silent += usize::from(block_peak == 0.);
            peak = peak.max(block_peak);
            control.maintain();
        }
        if peak == 0. {
            return Err("silent output".into());
        }
        // Preserve the steady-state series for comparisons. Also publish
        // full phases including the very first static, motion and resume blocks.
        let early = times[..WARMUP].iter().filter(|&&s| s > budget).count();
        let steady = &mut times[WARMUP..];
        steady.sort_unstable_by(f64::total_cmp);
        let p99 = steady[(99 * SAMPLES).div_ceil(100) - 1];
        limits.sort_unstable();
        let mut report = json!({
            "config": info, "moving": moving, "phase":phase, "playing":active,
            "min_limit":limits[0],"end_limit":last_limit,"drops":drops,"rises":rises,
            "warmup_over_period":warm_over, "median_us":steady[SAMPLES / 2] * 1e6, "p99_us": p99 * 1e6,
            "max_us": steady[SAMPLES - 1] * 1e6, "p99_percent": 100. * p99 / period,
            "over_period": steady.iter().filter(|&&s| s > period).count(), "peak": peak
        });
        times.sort_unstable_by(f64::total_cmp);
        let pct = |p: usize| 100. * times[(p * times.len()).div_ceil(100) - 1] / period;
        report["full_phase"] = json!({
            "blocks": times.len(), "p95_percent": pct(95), "p99_percent": pct(99),
            "max_percent": pct(100), "over_period": times.iter().filter(|&&s| s > period).count(),
            "over_target": times.iter().filter(|&&s| s > budget).count(), "first_64_over_target": early,
            "silent_blocks": silent, "within_delta": delta[0], "boundary_delta": delta[1],
            "next_limit_min": limits[0], "next_limit_median": limits[(limits.len()-1)/2],
            "next_limit_max": limits[limits.len()-1]
        });
        println!("{report}");
    }
    Ok(())
}
