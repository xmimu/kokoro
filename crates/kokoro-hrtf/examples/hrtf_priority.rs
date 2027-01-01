//! Admission churn and four-view timing. Includes the first callback in every case.
use kokoro_engine::*;
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, Listener, SpatialListener};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use std::{f32::consts::TAU, path::Path, time::Instant};

// The offline probe samples thread CPU outside the renderer. A long
// wall-time block with little thread CPU is not necessarily expensive DSP.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn thread_seconds() -> Option<f64> {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes to the supplied live timespec only.
    let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) } == 0;
    ok.then_some(t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn thread_seconds() -> Option<f64> {
    None
}

const BLOCK: usize = 256;
const N: usize = 768;

fn run(rate: u32, views: usize, case: &str) -> Result<(), Box<dyn std::error::Error>> {
    let voices = if case.starts_with("large") { 128 } else { 32 };
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/viking-t-{rate}.khrtf"));
    let mut bank = CompiledHrtf::load(file)?.bank;
    assert_eq!(bank.directions(), 1513);
    assert_eq!(bank.sample_rate(), rate);
    bank.enable_bilinear_interpolation()?;
    let model = BinauralMode::Hrir(bank);
    let taps = model.max_taps(rate)?;
    let (c, mut r) = create_engine(
        EngineConfig::new(AudioConfig {
            sample_rate: rate,
            max_block_size: BLOCK,
            ..Default::default()
        })
        .with_max_voices(voices),
    )?;
    let cameras = [[0., -1.], [1., 0.], [0., 1.], [-1., 0.]].map(|[x, z]| SpatialListener {
        camera: Listener {
            position: [x * 0.25, 0., z * 0.25],
            forward: [x, 0., z],
            ..Default::default()
        },
        ..Default::default()
    });
    c.set_listeners(&cameras[..views])?;
    let target = match case {
        "auto25" | "large25" => 25,
        "auto60" | "large60" => 60,
        _ => 0,
    };
    let limit = if matches!(case, "tie" | "edge" | "rapid" | "hold" | "strong") {
        16
    } else {
        voices
    };
    if target == 0 {
        c.set_binaural_with_voice_limit(model, DEFAULT_BINAURAL_TAP_BUDGET, limit)?;
    } else {
        c.set_adaptive_binaural(model, DEFAULT_BINAURAL_TAP_BUDGET, 8, limit, target)?;
    }
    let signal = (0..4096)
        .map(|i| (TAU * 37. * i as f32 / 4096.).sin() * 0.1)
        .collect();
    let asset = c.register_asset_buffer(None, AudioBuffer::from_planar(1, 4096, signal), rate)?;
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0., 0.),
    )?;
    let object = c.create_audio_object()?;
    let mut ids = Vec::new();
    for i in 0..voices {
        let id = c.create_emitter()?;
        ids.push(id);
        let witness = i == 15;
        let priority = match i {
            15 if target != 0 => 255,
            0..=14 => 180,
            15 | 16 => 128,
            _ => 70,
        };
        let opts = PlayOptions::new()
            .on_emitter(id)
            .with_priority(priority)
            .with_volume(if witness { 1. } else { 0.003 });
        if witness {
            let v = c
                .post_event(
                    "tone",
                    object,
                    EventParameters::default().with_options(opts),
                )?
                .voice;
            c.probe_motion(Some(v))?;
        } else {
            c.play_event_with("tone", opts)?;
        }
    }
    let mut out = [0.; BLOCK * 2];
    let mut times = Vec::with_capacity(N);
    let mut previous = None;
    let mut flips = 0;
    let mut counts = [0; 6];
    let mut last = [0.; 2];
    let mut delta = [0f32; 3];
    let mut peak = 0f32;
    let mut limits = Vec::with_capacity(N);
    let mut silent = 0;
    let mut trace = Vec::with_capacity(N);
    for b in 0..N {
        let step = match case {
            "edge" | "strong" => 3,
            "hold" => 16,
            "rapid" => 1,
            _ => 0,
        };
        if step != 0 && b % step == 0 {
            let bias = if case == "strong" { 2 } else { 1 };
            c.set_object_importance(object, if (b / step) % 2 == 0 { bias } else { -bias })?;
        }
        let t = (b * BLOCK) as f32 / rate as f32;
        c.set_emitter_positions(ids.iter().enumerate().map(|(i, &id)| {
            let phase = TAU * i as f32 / voices as f32;
            let (x, z) = (phase + 2. * TAU * t).sin_cos();
            let (y, r) = (1.2 * (phase + TAU * t).sin()).sin_cos();
            (id, [r * x, y, -r * z])
        }))?;
        let thread = thread_seconds();
        let start = Instant::now();
        r.render_interleaved(&mut out);
        let load = start.elapsed().as_secs_f64() * 100. * rate as f64 / BLOCK as f64;
        let cpu = thread
            .zip(thread_seconds())
            .map(|(a, b)| (b - a) * 100. * rate as f64 / BLOCK as f64);
        times.push(load);
        let sample = c.motion_sample().ok_or("missing motion sample")?;
        assert_eq!(sample.frames, BLOCK as u32);
        counts[sample.selected as usize] += 1;
        let changed = previous.is_some_and(|p| p != sample.selected);
        flips += usize::from(changed);
        previous = Some(sample.selected);
        let next = c.binaural_stats().voice_limit;
        limits.push(next);
        let mut block_peak = 0f32;
        let mut boundary = 0f32;
        for (i, frame) in out.as_chunks::<2>().0.iter().enumerate() {
            for ch in 0..2 {
                assert!(frame[ch].is_finite());
                block_peak = block_peak.max(frame[ch].abs());
                let jump = (frame[ch] - last[ch]).abs();
                if i != 0 {
                    delta[0] = delta[0].max(jump);
                } else if b != 0 {
                    boundary = boundary.max(jump);
                    delta[1] = delta[1].max(jump);
                    if changed {
                        delta[2] = delta[2].max(jump);
                    }
                }
                last[ch] = frame[ch];
            }
        }
        silent += usize::from(block_peak == 0.);
        peak = peak.max(block_peak);
        trace.push((sample, load, next, block_peak, boundary, cpu));
        c.maintain();
    }
    if let Some(dir) = std::env::var_os("KOKORO_TRACE_DIR") {
        use std::io::Write;
        let path = Path::new(&dir).join(format!("{rate}-{views}-{case}.csv"));
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        writeln!(
            f,
            "frame,profile,reason,load_pct,next_limit,peak,boundary,thread_pct,probe_ns"
        )?;
        for (s, load, next, p, d, cpu) in trace {
            writeln!(
                f,
                "{},{:?},{:?},{load:.5},{next},{p:.7},{d:.7},{:.5},{}",
                s.frame,
                s.selected,
                s.reason,
                cpu.unwrap_or(f64::NAN),
                s.render_ns
            )?;
        }
        f.flush()?;
    }
    times.sort_unstable_by(f64::total_cmp);
    let pct = |p: usize| times[(N * p).div_ceil(100) - 1];
    let above = |p: f64| times.iter().filter(|&&x| x > p).count();
    assert_eq!(counts[1] + counts[3] + counts[4] + counts[5], N);
    match case {
        "tie" | "edge" | "rapid" => assert_eq!(flips, 0),
        "hold" => assert_eq!(flips, N / 16 - 1),
        "strong" => assert_eq!(flips, N / 3 - 1),
        _ => {}
    }
    let changes = limits.windows(2).filter(|pair| pair[0] != pair[1]).count();
    limits.sort_unstable();
    println!(
        "{rate},{taps},{views},{case},{N},{:.2},{:.2},{:.2},{},{},{},{},{},{},{},{},{},{},{},{flips},{:.2},{peak:.6},{:.6},{:.6},{:.6},{silent}",
        pct(95),
        pct(99),
        pct(100),
        above(25.),
        above(60.),
        above(100.),
        limits[0],
        limits[N / 2],
        limits[N - 1],
        changes,
        counts[1],
        counts[3],
        counts[4],
        counts[5],
        flips as f64 * rate as f64 / (N * BLOCK) as f64,
        delta[0],
        delta[1],
        delta[2]
    );
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "rate,taps,views,case,blocks,p95_pct,p99_pct,max_pct,over25,over60,over100,min_limit,median_limit,max_limit,limit_changes,pan,low,medium,high,switches,hz,peak,internal,boundary,switch_boundary,silent"
    );
    let filter = std::env::args().nth(1);
    if !matches!(filter.as_deref(), None | Some("--large-four")) {
        return Err("usage: hrtf_priority [--large-four]".into());
    }
    for rate in [44100, 48000] {
        for views in [1, 4] {
            for case in [
                "tie", "edge", "rapid", "hold", "strong", "full", "auto25", "auto60", "large",
                "large25", "large60",
            ] {
                if filter.is_none() || (views == 4 && case.starts_with("large")) {
                    run(rate, views, case)?;
                }
            }
        }
    }
    Ok(())
}
