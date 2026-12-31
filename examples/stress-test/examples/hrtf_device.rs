//! Silent device soak. The CPAL callback renders moving sources into scratch,
//! never into the device buffer. No volume, device buffer or rate changes.
//! cargo run --release -p stress-test --features device-probe --example hrtf_device -- 1800 32 32
//! Add a target percent to exercise adaptive rendering, e.g. 60 128 128 25.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use kokoro::prelude::*;
use std::f32::consts::TAU;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

const BLOCK: usize = 256;
enum Measurement {
    FullBlock(Duration),
    Callback(Sample),
}

struct Sample {
    playback: cpal::StreamInstant,
    frames: usize,
    interval: Option<Duration>,
    elapsed: Duration,
    peak: f32,
    invalid: bool,
}

fn pose(i: usize, voices: usize, t: f32) -> [f32; 3] {
    let phase = TAU * i as f32 / voices as f32;
    let (x, z) = (phase + 2. * TAU * t).sin_cos();
    let (y, r) = (1.2 * (phase + TAU * t).sin()).sin_cos();
    [x * r, y, -z * r]
}

fn summarize(label: &str, mut values: Vec<Duration>) {
    values.sort_unstable();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    if let Some(&max) = values.last() {
        let p99 = values[(99 * values.len()).div_ceil(100) - 1];
        println!(
            "{label}_p99_us={:.3} {label}_max_us={:.3}",
            us(p99),
            us(max)
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds = args.next().map_or(Ok(60), |s| s.parse::<u64>())?;
    let voices = args.next().map_or(Ok(32), |s| s.parse::<usize>())?;
    let limit = args.next().map_or(Ok(voices), |s| s.parse::<usize>())?;
    let target = args.next().map(|s| s.parse::<u8>()).transpose()?;
    if args.next().is_some()
        || !(1..=86400).contains(&seconds)
        || !(1..=128).contains(&voices)
        || !(1..=voices).contains(&limit)
        || target.is_some_and(|t| !(10..=90).contains(&t))
    {
        return Err(
            "usage: hrtf_device [seconds 1..86400] [voices 1..128] [limit 1..voices] [target_percent 10..90]".into(),
        );
    }
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no output device")?;
    let default = device.default_output_config()?;
    let rate = default.sample_rate();
    if default.channels() != 2
        || default.sample_format() != cpal::SampleFormat::F32
        || !matches!(rate, 44100 | 48000)
    {
        return Err("expected stereo f32 default output at 44100 or 48000 Hz".into());
    }
    println!(
        "host={} rate={rate} seconds={seconds} voices={voices} limit={limit} block={BLOCK} device_output=silent",
        host.id().name()
    );
    let cfg = EngineConfig::new(AudioConfig {
        sample_rate: rate,
        channels: 2,
        max_block_size: BLOCK,
    })
    .with_max_voices(voices);
    let (control, mut renderer) = create_engine(cfg)?;
    let mode = kokoro_hrtf::builtin_mode(rate)?;
    if let Some(target) = target {
        println!("adaptive_floor={} target_percent={target}", limit.min(8));
        control.set_adaptive_binaural(
            mode,
            DEFAULT_BINAURAL_TAP_BUDGET,
            limit.min(8),
            limit,
            target,
        )?;
    } else {
        control.set_binaural_with_voice_limit(mode, DEFAULT_BINAURAL_TAP_BUDGET, limit)?;
    }
    let tone = (0..4096)
        .map(|i| (TAU * 37. * i as f32 / 4096.).sin() / 1024.)
        .collect();
    let asset =
        control.register_asset_buffer(None, AudioBuffer::from_planar(1, 4096, tone), rate)?;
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
                .play_event_with("probe", PlayOptions::new().at_position(pose(i, voices, 0.)))?,
        );
    }
    let (mut tx, mut rx) = rtrb::RingBuffer::new(4096);
    let errors = Arc::new(AtomicU64::new(0));
    let lost = Arc::new(AtomicU64::new(0));
    let xruns = Arc::new(AtomicU64::new(0));
    let x = xruns.clone();
    let (e, l) = (errors.clone(), lost.clone());
    let mut previous = None;
    let mut scratch = [0.; BLOCK * 2];
    let stream = device.build_output_stream(
        default.config(),
        move |data: &mut [f32], info| {
            let now = Instant::now();
            data.fill(0.);
            let frames = data.len() / 2;
            let interval = previous.replace(now).map(|p| now.duration_since(p));
            let mut peak = 0f32;
            let mut invalid = frames == 0 || !data.len().is_multiple_of(2);
            for block in data.chunks(BLOCK * 2) {
                let out = &mut scratch[..block.len()];
                let begin = Instant::now();
                renderer.render_interleaved(out);
                if out.len() == BLOCK * 2
                    && tx.push(Measurement::FullBlock(begin.elapsed())).is_err()
                {
                    l.fetch_add(1, Ordering::Relaxed);
                }
                for &x in out.iter() {
                    invalid |= !x.is_finite();
                    peak = peak.max(x.abs());
                }
            }
            if tx
                .push(Measurement::Callback(Sample {
                    playback: info.timestamp().playback,
                    frames,
                    interval,
                    elapsed: now.elapsed(),
                    peak,
                    invalid,
                }))
                .is_err()
            {
                l.fetch_add(1, Ordering::Relaxed);
            }
        },
        move |err| {
            if err.kind() == cpal::ErrorKind::Xrun {
                x.fetch_add(1, Ordering::Relaxed);
            }
            e.fetch_add(1, Ordering::Relaxed);
        },
        None,
    )?;
    stream.play()?;
    let mut running = Some(stream);
    let start = Instant::now();
    let mut last = start;
    let mut blocks = Vec::new();
    let mut first_playback = None;
    let mut expected_frames = 0u64;
    let mut progress = 60;
    let mut times = Vec::new();
    let mut gaps = Vec::new();
    let (mut min, mut max) = (usize::MAX, 0);
    let (mut over, mut late, mut invalid, mut frames, mut updates) =
        (0usize, 0usize, 0usize, 0u64, 0u64);
    let mut peak = 0f32;
    let mut prior_period = Duration::ZERO;
    let mut min_limit = limit as u32;
    loop {
        // Stop the producer before the final drain. Don't post another
        // batch of poses after the device stream has been destroyed.
        if start.elapsed() >= Duration::from_secs(seconds) {
            drop(running.take());
        }
        let before = times.len();
        while let Ok(measurement) = rx.pop() {
            let s = match measurement {
                Measurement::FullBlock(cost) => {
                    blocks.push(cost);
                    continue;
                }
                Measurement::Callback(s) => s,
            };
            let span = s
                .playback
                .duration_since(*first_playback.get_or_insert(s.playback));
            expected_frames = (span.as_secs_f64() * rate as f64).round() as u64 + s.frames as u64;
            if let Some(gap) = s.interval {
                late += usize::from(gap > prior_period.mul_f64(1.5));
                gaps.push(gap);
            }
            prior_period = Duration::from_secs_f64(s.frames as f64 / rate as f64);
            min = min.min(s.frames);
            max = max.max(s.frames);
            over += usize::from(s.elapsed > prior_period);
            invalid += usize::from(s.invalid);
            peak = peak.max(s.peak);
            frames += s.frames as u64;
            times.push(s.elapsed);
        }
        if running.is_none() {
            break;
        }
        if times.len() > before {
            min_limit = min_limit.min(control.binaural_stats().voice_limit);
            last = Instant::now();
            control.maintain();
            for (i, &h) in handles.iter().enumerate() {
                control.set_voice_position(h, pose(i, voices, frames as f32 / rate as f32))?;
            }
            updates += 1;
        } else if last.elapsed() > Duration::from_secs(3) {
            return Err("device callbacks stalled".into());
        }
        if start.elapsed().as_secs() >= progress {
            println!(
                "elapsed_s={} callbacks={} frames={frames} expected_frames={expected_frames} over_period={over} gap_over_1.5_period={late} errors={}",
                start.elapsed().as_secs(),
                times.len(),
                errors.load(Ordering::Relaxed)
            );
            progress += 60;
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    let stats = control.stats();
    let end_limit = control.binaural_stats().voice_limit;
    println!("min_observed_limit={min_limit} end_limit={end_limit}");
    let real = control.voice_management_diagnostics().real_voices as usize;
    let errors = errors.load(Ordering::Relaxed);
    let lost = lost.load(Ordering::Relaxed);
    println!(
        "callbacks={} frames={frames} min_frames={min} max_frames={max} pose_batches={updates} real={real} peak={peak} over_period={over} gap_over_1.5_period={late} invalid={invalid} lost={lost} errors={errors} dropped_commands={}",
        times.len(),
        stats.dropped_commands
    );
    let budget = Duration::from_secs_f64(BLOCK as f64 / rate as f64);
    println!(
        "expected_frames={expected_frames} full_blocks={} full_blocks_over_period={} xruns_reported={}",
        blocks.len(),
        blocks.iter().filter(|&&d| d > budget).count(),
        xruns.load(Ordering::Relaxed)
    );
    summarize("block", blocks);
    summarize("callback", times);
    summarize("gap", gaps);
    if real != voices
        || updates == 0
        || min_limit == 0
        || end_limit == 0
        || peak <= 0.
        || invalid != 0
        || lost != 0
        || errors != 0
        || stats.dropped_commands != 0
    {
        return Err("incomplete or invalid device run".into());
    }
    Ok(())
}
