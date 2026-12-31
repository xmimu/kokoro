//! Short offline callback timing probe. This does not open an audio device.
use kokoro_engine::{
    ClipDefinition, EngineConfig, EventDefinition, LoopMode, PlayOptions, create_engine,
};
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::BinauralMode;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use serde_json::json;
use std::f32::consts::TAU;
use std::time::Instant;

const BLOCK: usize = 256;
const SAMPLES: usize = 1024;

fn pose(voices: usize, voice: usize, seconds: f32) -> [f32; 3] {
    let phase = TAU * voice as f32 / voices as f32;
    let (x, z) = (phase + 2. * TAU * seconds).sin_cos();
    let (y, r) = (1.2 * (phase + TAU * seconds).sin()).sin_cos();
    [r * x, y, -r * z]
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().ok_or("expected a .khrtf file")?;
    let mut bank = CompiledHrtf::load(file)?.bank;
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
    match (mode.to_str(), args.next()) {
        (Some("--nearest"), None) => {}
        (Some("--bilinear"), None) => bank.enable_bilinear_interpolation()?,
        (Some("--spherical"), None) => bank.enable_spherical_interpolation()?,
        _ => {
            return Err(
                "usage: hrtf_motion FILE [--nearest|--bilinear|--spherical] [voices] [limit]"
                    .into(),
            );
        }
    }
    let rate = bank.sample_rate();
    let config = EngineConfig::new(AudioConfig {
        sample_rate: rate,
        max_block_size: BLOCK,
        ..Default::default()
    })
    .with_max_voices(voices);
    let (control, mut renderer) = create_engine(config)?;
    let period = BLOCK as f64 / rate as f64;
    let info = json!({
        "mode": mode.to_str(), "rate": rate, "directions": bank.directions(),
        "taps": bank.max_taps(), "bank_bytes": bank.resident_bytes(),
        "voices": voices, "limit":limit, "block_frames": BLOCK, "blocks": SAMPLES
    });
    control.set_binaural_with_voice_limit(
        BinauralMode::Hrir(bank),
        kokoro_engine::DEFAULT_BINAURAL_TAP_BUDGET,
        limit,
    )?;
    let signal = (0..4096)
        .map(|i| (TAU * 37. * i as f32 / 4096.).sin() / 1024.)
        .collect();
    let asset =
        control.register_asset_buffer(None, AudioBuffer::from_planar(1, 4096, signal), rate)?;
    control.register_event(
        EventDefinition::new("probe", BusId::MASTER)
            .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0., 0.),
    )?;
    let mut handles = Vec::new();
    for i in 0..voices {
        handles.push(
            control
                .play_event_with("probe", PlayOptions::new().at_position(pose(voices, i, 0.)))?,
        );
    }
    let mut out = [0.; BLOCK * 2];
    for moving in [false, true] {
        let mut times = Vec::with_capacity(SAMPLES);
        let mut peak = 0_f32;
        for block in 0..SAMPLES + 64 {
            if moving {
                for (i, &handle) in handles.iter().enumerate() {
                    control.set_voice_position(
                        handle,
                        pose(voices, i, (block as f64 * period) as f32),
                    )?;
                }
            }
            let start = Instant::now();
            renderer.render_interleaved(&mut out);
            let elapsed = start.elapsed().as_secs_f64();
            if block >= 64 {
                times.push(elapsed);
            }
            if control.voice_management_diagnostics().real_voices as usize != voices
                || !out.iter().all(|x| x.is_finite())
            {
                return Err("unexpected voice count or non-finite output".into());
            }
            peak = out.iter().fold(peak, |p, x| p.max(x.abs()));
            control.maintain();
        }
        if peak == 0. {
            return Err("silent output".into());
        }
        times.sort_unstable_by(f64::total_cmp);
        let p99 = times[(99 * SAMPLES).div_ceil(100) - 1];
        let report = json!({
            "config": info, "moving": moving, "p99_us": p99 * 1e6,
            "max_us": times[SAMPLES - 1] * 1e6, "p99_percent": 100. * p99 / period,
            "over_period": times.iter().filter(|&&s| s > period).count(), "peak": peak
        });
        println!("{report}");
    }
    Ok(())
}
