//! Silent device soak. The CPAL callback renders moving sources into scratch,
//! never into the device buffer. No volume, device buffer or rate changes.
//! cargo run --release -p stress-test --features device-probe --example hrtf_device -- 1800 32 32
//! Add a target percent to exercise adaptive rendering, e.g. 60 128 128 25.
//! --list only queries the host. --device=N --rate=44100 requires a matching
//! current configuration. --four-listeners --phases adds two motion onsets.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use kokoro::prelude::*;
use std::f32::consts::TAU;
use std::io::{BufWriter, Write};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

const BLOCK: usize = 256;
enum Measurement {
    Block(Block),
    Callback(Sample),
}

const PHASES: [&str; 4] = ["static", "motion", "rest", "resume"];

struct Block {
    frame: u64,
    frames: usize,
    elapsed: Duration,
    next_limit: u32,
    profile: Option<SpatialProfile>,
    peak: f32,
    boundary: f32,
    internal: f32,
}

#[derive(Default)]
struct Group {
    blocks: Vec<f32>,
    callbacks: Vec<f32>,
    limits: Vec<usize>,
    profiles: [usize; 6],
    changed: usize,
    switched: usize,
    boundary: f32,
    internal: f32,
    switch_jump: f32,
    peak: f32,
    silent: usize,
    late: usize,
}

fn load_stats(label: &str, values: &mut [f32], target: f32) {
    if values.is_empty() {
        return;
    }
    values.sort_unstable_by(f32::total_cmp);
    let pct = |p: usize| values[(p * values.len()).div_ceil(100) - 1];
    let over = |threshold: f32| values.iter().filter(|&&v| v > threshold).count();
    println!(
        "{label}_n={} {label}_pct_p95={:.3} {label}_pct_p99={:.3} {label}_pct_max={:.3} {label}_over_target={} {label}_over_period={}",
        values.len(),
        pct(95),
        pct(99),
        pct(100),
        over(target),
        over(100.)
    );
}

impl Group {
    fn show(&mut self, phase: &str, target: f32) {
        if self.blocks.is_empty() {
            return;
        }
        let mut n = 0;
        let mut median = 0;
        let mut min = usize::MAX;
        let mut max = 0;
        for (i, &count) in self.limits.iter().enumerate() {
            if count > 0 {
                if n <= self.blocks.len() / 2 {
                    median = i;
                }
                n += count;
                min = min.min(i);
                max = i;
            }
        }
        println!(
            "phase={phase} target_pct={target} next_limit_min={min} next_limit_median={median} next_limit_max={max} limit_changes={} low={} medium={} high={} profile_changes={} peak={:.7} within_delta={:.7} boundary_delta={:.7} switch_delta={:.7} silent_blocks={} late_gaps={}",
            self.changed,
            self.profiles[3],
            self.profiles[4],
            self.profiles[5],
            self.switched,
            self.peak,
            self.internal,
            self.boundary,
            self.switch_jump,
            self.silent,
            self.late
        );
        load_stats("render", &mut self.blocks, target);
        load_stats("device", &mut self.callbacks, target);
    }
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
        let p95 = values[(95 * values.len()).div_ceil(100) - 1];
        let p99 = values[(99 * values.len()).div_ceil(100) - 1];
        println!(
            "{label}_p99_us={:.3} {label}_max_us={:.3} {label}_p95_us={:.3}",
            us(p99),
            us(max),
            us(p95)
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    let mut device_index = None;
    let mut name_filter = None;
    let mut required_rate = None;
    let mut views = 1;
    let mut phases = false;
    let mut trace = None;
    let mut positional = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg == "--list" {
            let default = host.default_output_device().and_then(|d| d.id().ok());
            println!("host={} enumeration_only=true", host.id().name());
            for (index, device) in host.output_devices()?.enumerate() {
                let selected = default.is_some() && device.id().ok() == default;
                let desc = device.description()?;
                let name = desc.name();
                let interface = desc.interface_type();
                let current = match device.default_output_config() {
                    Ok(cfg) => format!(
                        "current_hz={} channels={} format={}",
                        cfg.sample_rate(),
                        cfg.channels(),
                        cfg.sample_format()
                    ),
                    Err(err) => format!("config_error={err:?}"),
                };
                let advertised = match device.supported_output_configs() {
                    Ok(configs) => configs
                        .map(|c| match (c.min_sample_rate(), c.max_sample_rate()) {
                            (a, b) if a == b => a.to_string(),
                            (a, b) => format!("{a}..{b}"),
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    Err(e) => format!("{e:?}"),
                };
                println!(
                    "index={index} default={selected} name={name:?} interface={interface:?} {current} advertised_hz={advertised}"
                );
            }
            return Ok(());
        } else if let Some(x) = arg.strip_prefix("--device-name=") {
            if name_filter.replace(x.to_owned()).is_some() {
                return Err("only one device name allowed".into());
            }
        } else if let Some(x) = arg.strip_prefix("--device=") {
            device_index = Some(x.parse::<usize>()?);
        } else if let Some(x) = arg.strip_prefix("--rate=") {
            required_rate = Some(x.parse::<u32>()?);
        } else if arg == "--four-listeners" {
            views = 4;
        } else if arg == "--phases" {
            phases = true;
        } else if let Some(x) = arg.strip_prefix("--trace=") {
            trace = Some(x.to_owned());
        } else {
            positional.push(arg);
        }
    }
    let mut args = positional.into_iter();
    let seconds = args.next().map_or(Ok(60), |s| s.parse::<u64>())?;
    let voices = args.next().map_or(Ok(32), |s| s.parse::<usize>())?;
    let limit = args.next().map_or(Ok(voices), |s| s.parse::<usize>())?;
    let target = args.next().map(|s| s.parse::<u8>()).transpose()?;
    if args.next().is_some()
        || (name_filter.is_some() && device_index.is_some())
        || (phases && seconds < 4)
        || !(1..=86400).contains(&seconds)
        || !(1..=128).contains(&voices)
        || !(1..=voices).contains(&limit)
        || target.is_some_and(|t| !(10..=90).contains(&t))
    {
        return Err(
            "usage: hrtf_device [seconds 1..86400] [voices 1..128] [limit 1..voices] [target_percent 10..90] [--list] [--device=N|--device-name=NAME] [--rate=HZ] [--four-listeners] [--phases] [--trace=FILE]".into(),
        );
    }
    let device = if let Some(name) = name_filter {
        let mut matches = host
            .output_devices()?
            .filter(|d| d.description().is_ok_and(|desc| desc.name() == name));
        let output = matches.next();
        if matches.next().is_some() {
            return Err("ambiguous device name".into());
        }
        output
    } else {
        match device_index {
            Some(index) => host.output_devices()?.nth(index),
            None => host.default_output_device(),
        }
    }
    .ok_or("no matching output device")?;
    let desc = device.description()?;
    if matches!(
        desc.interface_type(),
        cpal::InterfaceType::Aggregate | cpal::InterfaceType::Virtual
    ) {
        return Err("use a physical output".into());
    }
    let default = device.default_output_config()?;
    let rate = default.sample_rate();
    if required_rate.is_some_and(|r| r != rate) {
        return Err(format!("current output rate is {rate} Hz, requested {required_rate:?}; refusing conversion or a device rate change").into());
    }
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
    println!(
        "device={:?} views={views} phases={phases} trace={trace:?}",
        desc.name()
    );
    let cfg = EngineConfig::new(AudioConfig {
        sample_rate: rate,
        channels: 2,
        max_block_size: BLOCK,
    })
    .with_max_voices(voices);
    let (control, mut renderer) = create_engine(cfg)?;
    if views == 4 {
        let cameras = [[0., -1.], [1., 0.], [0., 1.], [-1., 0.]].map(|[x, z]| SpatialListener {
            camera: Listener {
                position: [x * 0.25, 0., z * 0.25],
                forward: [x, 0., z],
                ..Default::default()
            },
            ..Default::default()
        });
        control.set_listeners(&cameras)?;
    }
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
    let mut emitters = Vec::new();
    let mut witness = None;
    for i in 0..voices {
        let emitter = control.create_emitter()?;
        control.set_emitter_position(emitter, pose(i, voices, 0.))?;
        emitters.push(emitter);
        let voice = control.play_event_with("probe", PlayOptions::new().on_emitter(emitter))?;
        if i == 0 {
            witness = Some(voice);
        }
    }
    control.probe_motion(witness)?;
    // Only the two atomic getters are used through this clone in the callback.
    let probe = control.clone();
    let mut trace = trace
        .map(std::fs::File::create)
        .transpose()?
        .map(BufWriter::new);
    if let Some(file) = &mut trace {
        writeln!(
            file,
            "kind,phase,frame,frames,elapsed_ns,load_pct,next_limit,profile,peak,within_delta,boundary_delta,gap_ns"
        )?;
    }
    let quarter = seconds * u64::from(rate) / 4;
    let phase_at = |frame: u64| {
        if phases {
            (frame / quarter).min(3) as usize
        } else {
            1
        }
    };
    let (mut tx, mut rx) = rtrb::RingBuffer::new(4096);
    let errors = Arc::new(AtomicU64::new(0));
    let lost = Arc::new(AtomicU64::new(0));
    let xruns = Arc::new(AtomicU64::new(0));
    let x = xruns.clone();
    let (e, l) = (errors.clone(), lost.clone());
    let mut previous = None;
    let mut scratch = [0.; BLOCK * 2];
    let mut frame = 0u64;
    let mut prior_sample = [0.; 2];
    if device.default_output_config()?.config() != default.config() {
        return Err("output changed before startup".into());
    }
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
                let elapsed = begin.elapsed();
                let mut block_peak = 0f32;
                let mut boundary = 0f32;
                let mut internal = 0f32;
                for (i, pair) in out.as_chunks::<2>().0.iter().enumerate() {
                    for ch in 0..2 {
                        let x = pair[ch];
                        invalid |= !x.is_finite();
                        block_peak = block_peak.max(x.abs());
                        let delta = (x - prior_sample[ch]).abs();
                        if i != 0 {
                            internal = internal.max(delta);
                        } else if frame != 0 {
                            boundary = boundary.max(delta);
                        }
                        prior_sample[ch] = x;
                    }
                }
                peak = peak.max(block_peak);
                let length = out.len() / 2;
                let sample = Block {
                    frame,
                    frames: length,
                    elapsed,
                    peak: block_peak,
                    boundary,
                    internal,
                    next_limit: probe.binaural_stats().voice_limit,
                    profile: probe.motion_sample().map(|s| s.selected),
                };
                frame += length as u64;
                if tx.push(Measurement::Block(sample)).is_err() {
                    l.fetch_add(1, Ordering::Relaxed);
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
    let mut groups: [Group; 4] = std::array::from_fn(|_| Group {
        limits: vec![0; 129],
        ..Default::default()
    });
    let mut prior_limit = None;
    let mut prior_profile = None;
    let load = |elapsed: Duration, n: usize| {
        (elapsed.as_secs_f64() * 100. * f64::from(rate) / n.max(1) as f64) as f32
    };
    let mut previous_frame = 0u64;
    let mut motion_frames = 0u64;
    let mut full_silent = 0;
    loop {
        // Stop the producer before the final drain. Don't post another
        // batch of poses after the device stream has been destroyed.
        if start.elapsed() >= Duration::from_secs(seconds) {
            drop(running.take());
        }
        let before = times.len();
        while let Ok(measurement) = rx.pop() {
            let s = match measurement {
                Measurement::Block(b) => {
                    if b.frames == BLOCK {
                        blocks.push(b.elapsed);
                    }
                    let phase = phase_at(b.frame);
                    let g = &mut groups[phase];
                    let pct = load(b.elapsed, b.frames);
                    g.blocks.push(pct);
                    min_limit = min_limit.min(b.next_limit);
                    g.limits[b.next_limit as usize] += 1;
                    g.changed += usize::from(prior_limit.is_some_and(|v| v != b.next_limit));
                    prior_limit = Some(b.next_limit);
                    let profile = b.profile.ok_or("probe was not rendered")?;
                    if !matches!(
                        profile,
                        SpatialProfile::HrtfLow
                            | SpatialProfile::HrtfMedium
                            | SpatialProfile::HrtfHigh
                    ) {
                        return Err("unexpected non-HRTF witness".into());
                    }
                    g.profiles[profile as usize] += 1;
                    if prior_profile.is_some_and(|p| p != profile) {
                        g.switched += 1;
                        g.switch_jump = g.switch_jump.max(b.boundary);
                    }
                    prior_profile = Some(profile);
                    g.peak = g.peak.max(b.peak);
                    g.internal = g.internal.max(b.internal);
                    g.boundary = g.boundary.max(b.boundary);
                    g.silent += usize::from(b.peak == 0.);
                    full_silent += usize::from(b.peak == 0.);
                    if let Some(file) = &mut trace {
                        writeln!(
                            file,
                            "render,{},{},{},{},{pct:.5},{},{profile:?},{:.7},{:.7},{:.7},",
                            PHASES[phase],
                            b.frame,
                            b.frames,
                            b.elapsed.as_nanos(),
                            b.next_limit,
                            b.peak,
                            b.internal,
                            b.boundary
                        )?;
                    }
                    continue;
                }
                Measurement::Callback(s) => s,
            };
            let span = s
                .playback
                .duration_since(*first_playback.get_or_insert(s.playback));
            expected_frames = (span.as_secs_f64() * rate as f64).round() as u64 + s.frames as u64;
            let phase = phase_at(frames);
            let pct = load(s.elapsed, s.frames);
            groups[phase].callbacks.push(pct);
            if let Some(file) = &mut trace {
                writeln!(
                    file,
                    "device,{},{frames},{},{},{pct:.5},,,{:.7},,,{}",
                    PHASES[phase],
                    s.frames,
                    s.elapsed.as_nanos(),
                    s.peak,
                    s.interval.unwrap_or_default().as_nanos()
                )?;
            }
            if let Some(gap) = s.interval {
                groups[phase].late += usize::from(gap > prior_period.mul_f64(1.5));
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
            last = Instant::now();
            control.maintain();
            if matches!(phase_at(frames), 1 | 3) {
                motion_frames += frames - previous_frame;
                let t = motion_frames as f32 / rate as f32;
                control.set_emitter_positions(
                    emitters
                        .iter()
                        .enumerate()
                        .map(|(i, &id)| (id, pose(i, voices, t))),
                )?;
                updates += 1;
            }
            previous_frame = frames;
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
    if let Some(file) = &mut trace {
        file.flush()?;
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
    let missing = phases
        && groups
            .iter()
            .any(|g| g.blocks.is_empty() || g.callbacks.is_empty());
    for (group, name) in groups.iter_mut().zip(PHASES) {
        group.show(name, target.unwrap_or(100) as f32);
    }
    println!(
        "silent_blocks={full_silent} stream_underruns={}",
        stats.stream_underruns
    );
    if real != voices
        || missing
        || full_silent != 0
        || stats.stream_underruns != 0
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
