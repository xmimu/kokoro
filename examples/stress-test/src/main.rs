use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::VecDeque;
use std::hint::black_box;
#[cfg(not(windows))]
use std::process::Command;
use std::time::{Duration, Instant};

use kokoro::prelude::*;

thread_local! {
    static TRACK_RENDER_ALLOCS: Cell<bool> = const { Cell::new(false) };
    static RENDER_ALLOC_OPS: Cell<u64> = const { Cell::new(0) };
}

struct TrackingAllocator;

fn count_render_alloc() {
    if TRACK_RENDER_ALLOCS.try_with(Cell::get).unwrap_or(false) {
        let _ = RENDER_ALLOC_OPS.try_with(|ops| ops.set(ops.get() + 1));
    }
}

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_render_alloc();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_render_alloc();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        count_render_alloc();
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_render_alloc();
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: TrackingAllocator = TrackingAllocator;

fn render_tracked(renderer: &mut EngineRenderer, scratch: &mut [f32]) -> u64 {
    RENDER_ALLOC_OPS.set(0);
    TRACK_RENDER_ALLOCS.set(true);
    renderer.render_interleaved(scratch);
    TRACK_RENDER_ALLOCS.set(false);
    black_box(&scratch[..]);
    RENDER_ALLOC_OPS.get()
}

const CHANNELS: u16 = 2;
const EVENT_NAME: &str = "Bench.Tone";
const SCHEDULED_EVENT_NAME: &str = "Bench.Scheduled";
const DRAIN_BLOCKS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Steady,
    Churn,
    Long,
    Matrix,
    Logic,
    Streaming,
    Virtual,
    Managed,
}

#[derive(Clone, Debug)]
struct Options {
    mode: Mode,
    voices: usize,
    block_size: usize,
    sample_rate: u32,
    seconds: Option<f64>,
    minutes: f64,
    churn_per_block: usize,
    churn_lifetime_blocks: usize,
    objects: usize,
    schedule_burst: usize,
    stream_bandwidth: Option<u64>,
    real_voices: Option<usize>,
    cycle_seconds: f64,
    radius: f32,
    max_within_radius: usize,
    warmup_seconds: f64,
    pitch: Option<f32>,
    quality: Option<ResamplingQuality>,
    binaural: bool,
    spatial: bool,
    effects: bool,
    extended_features: bool,
    markdown: bool,
    no_assert: bool,
    max_rss_growth_mb: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Steady,
            voices: 256,
            block_size: 256,
            sample_rate: 48_000,
            seconds: None,
            minutes: 10.0,
            churn_per_block: 8,
            churn_lifetime_blocks: 16,
            objects: 64,
            schedule_burst: 64,
            stream_bandwidth: None,
            real_voices: None,
            cycle_seconds: 6.0,
            radius: 12.0,
            max_within_radius: 2,
            warmup_seconds: 0.25,
            pitch: None,
            quality: None,
            binaural: false,
            spatial: false,
            effects: false,
            extended_features: false,
            markdown: false,
            no_assert: false,
            max_rss_growth_mb: 32.0,
        }
    }
}

impl Options {
    fn resolved_seconds(&self) -> f64 {
        self.seconds.unwrap_or(match self.mode {
            Mode::Steady => 5.0,
            Mode::Churn => 60.0,
            Mode::Long => self.minutes * 60.0,
            Mode::Matrix => 2.0,
            Mode::Logic => 5.0,
            Mode::Streaming => 5.0,
            Mode::Virtual => 30.0,
            Mode::Managed => 5.0,
        })
    }

    fn budget_us(&self) -> f64 {
        self.block_size as f64 / self.sample_rate as f64 * 1_000_000.0
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return;
    }

    let options = match parse_args_from(args) {
        Ok(options) => options,
        Err(err) => {
            eprintln!("error: {err}");
            println!();
            print_help();
            std::process::exit(2);
        }
    };

    match run(&options) {
        Ok(passed) => {
            if !passed && !options.no_assert {
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    }
}

fn print_help() {
    println!(
        "Kokoro stress test

Usage:
  cargo run --release -p stress-test -- [options]

Options:
  --mode <steady|churn|long|matrix|logic|stream|virtual|managed>
                                     Workload mode (default: steady)
  --voices <n>                       Active voices / logical voice capacity (default: 256)
  --real-voices <n>                  Real render slots for virtual/managed modes
  --block-size <n>                   Internal block size in frames (default: 256)
  --sample-rate <hz>                 Sample rate (default: 48000)
  --seconds <s>                      Audio seconds for steady/churn/matrix/logic
                                     (defaults: steady 5, churn 60, matrix 2, logic 5)
  --minutes <m>                      Audio minutes for long mode (default: 10)
  --churn-per-block <n>              Play batch size per block in churn mode (default: 8)
  --churn-lifetime-blocks <n>        Blocks before a churn voice is stopped (default: 16)
  --objects <n>                      Audio objects updated every block in logic mode (default: 64)
  --schedule-burst <n>               Burst size for logic and managed --features (default: 64)
  --stream-bandwidth <frames/s>      Aggregate decode cap for stream/virtual (default: sample-rate x voices)
  --cycle-seconds <s>                Virtualization cycle duration for virtual mode (default: 6)
  --radius <n>                       Max-within-radius distance for managed mode (default: 12; 0 disables)
  --max-within-radius <n>            Same-group neighbors allowed within radius (default: 2; 0 disables)
  --warmup-seconds <s>               Warmup audio seconds excluded from metrics (default: 0.25)
  --pitch <rate>                     Steady PCM playback rate (0.01..16, default: 1)
  --quality <linear|balanced|high>   Steady PCM pitch quality (default: balanced)
  --binaural                         Enable parametric headphones (steady, implies --spatial)
  --spatial                          Play events at fixed 3D positions
  --effects                          Add Gain + Lowpass on the SFX bus
  --features                         Add 0.2 effects (Compressor/Reverb/Chorus), send/return,
                                     parameter mapping and periodically update parameter/selector/snapshot
                                     In managed mode also measure a finite Gain parameter voice
                                      with group-limited loops and spare global slots, plus
                                      synchronized starts at both ends of the emitter table
  --max-rss-growth-mb <mb>           Allowed RSS growth (default: 32)
  --markdown                         Print matrix as a Markdown table
  --no-assert                        Print invariant failures but exit 0
  --help                             Show this help

Examples:
  cargo run --release -p stress-test -- --mode matrix
  cargo run --release -p stress-test -- --mode churn --seconds 60
  cargo run --release -p stress-test -- --mode long --minutes 10
  cargo run --release -p stress-test -- --mode logic --objects 64 --schedule-burst 64
  cargo run --release -p stress-test -- --mode virtual --voices 32 --real-voices 8 --seconds 600
  cargo run --release -p stress-test -- --mode managed --voices 1024 --real-voices 128 --seconds 5
  cargo run --release -p stress-test -- --mode steady --voices 512 --block-size 64 --sample-rate 192000
"
    );
}

fn parse_args_from(args: Vec<String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--mode" => {
                let value = next_value(&mut iter, "--mode")?;
                options.mode = match value.as_str() {
                    "steady" => Mode::Steady,
                    "churn" => Mode::Churn,
                    "long" => Mode::Long,
                    "matrix" => Mode::Matrix,
                    "logic" => Mode::Logic,
                    "stream" => Mode::Streaming,
                    "virtual" | "stream-virtual" => Mode::Virtual,
                    "managed" | "voice" | "virtualization" => Mode::Managed,
                    other => {
                        return Err(format!(
                            "unknown mode '{other}' (expected steady|churn|long|matrix|logic|stream|virtual|managed)"
                        ));
                    }
                };
            }
            "--voices" => {
                options.voices =
                    parse_positive_usize(&next_value(&mut iter, "--voices")?, "--voices")?;
            }
            "--block-size" => {
                options.block_size =
                    parse_positive_usize(&next_value(&mut iter, "--block-size")?, "--block-size")?;
            }
            "--sample-rate" => {
                let raw = next_value(&mut iter, "--sample-rate")?;
                options.sample_rate = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --sample-rate '{raw}'"))?;
                if options.sample_rate < 8_000 {
                    return Err("--sample-rate must be >= 8000".to_string());
                }
            }
            "--seconds" => {
                let raw = next_value(&mut iter, "--seconds")?;
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --seconds '{raw}'"))?;
                if !value.is_finite() || value <= 0.0 {
                    return Err("--seconds must be finite and > 0".to_string());
                }
                options.seconds = Some(value);
            }
            "--minutes" => {
                let raw = next_value(&mut iter, "--minutes")?;
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --minutes '{raw}'"))?;
                if !value.is_finite() || value <= 0.0 {
                    return Err("--minutes must be finite and > 0".to_string());
                }
                options.minutes = value;
            }
            "--churn-per-block" => {
                options.churn_per_block = parse_positive_usize(
                    &next_value(&mut iter, "--churn-per-block")?,
                    "--churn-per-block",
                )?;
            }
            "--churn-lifetime-blocks" => {
                options.churn_lifetime_blocks = parse_positive_usize(
                    &next_value(&mut iter, "--churn-lifetime-blocks")?,
                    "--churn-lifetime-blocks",
                )?;
            }
            "--objects" => {
                options.objects =
                    parse_positive_usize(&next_value(&mut iter, "--objects")?, "--objects")?;
            }
            "--schedule-burst" => {
                options.schedule_burst = parse_positive_usize(
                    &next_value(&mut iter, "--schedule-burst")?,
                    "--schedule-burst",
                )?;
            }
            "--stream-bandwidth" => {
                let raw = next_value(&mut iter, "--stream-bandwidth")?;
                let value = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --stream-bandwidth '{raw}'"))?;
                if value == 0 {
                    return Err("--stream-bandwidth must be > 0".to_string());
                }
                options.stream_bandwidth = Some(value);
            }
            "--real-voices" => {
                options.real_voices = Some(parse_positive_usize(
                    &next_value(&mut iter, "--real-voices")?,
                    "--real-voices",
                )?);
            }
            "--cycle-seconds" => {
                let raw = next_value(&mut iter, "--cycle-seconds")?;
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --cycle-seconds '{raw}'"))?;
                if !value.is_finite() || value <= 0.0 {
                    return Err("--cycle-seconds must be finite and > 0".to_string());
                }
                options.cycle_seconds = value;
            }
            "--radius" => {
                let raw = next_value(&mut iter, "--radius")?;
                let value = raw
                    .parse::<f32>()
                    .map_err(|_| format!("invalid --radius '{raw}'"))?;
                if !value.is_finite() || value < 0.0 {
                    return Err("--radius must be finite and >= 0".to_string());
                }
                options.radius = value;
            }
            "--max-within-radius" => {
                let raw = next_value(&mut iter, "--max-within-radius")?;
                options.max_within_radius = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-within-radius '{raw}'"))?;
            }
            "--warmup-seconds" => {
                let raw = next_value(&mut iter, "--warmup-seconds")?;
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --warmup-seconds '{raw}'"))?;
                if !value.is_finite() || value < 0.0 {
                    return Err("--warmup-seconds must be finite and >= 0".to_string());
                }
                options.warmup_seconds = value;
            }
            "--max-rss-growth-mb" => {
                let raw = next_value(&mut iter, "--max-rss-growth-mb")?;
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --max-rss-growth-mb '{raw}'"))?;
                if !value.is_finite() || value < 0.0 {
                    return Err("--max-rss-growth-mb must be finite and >= 0".to_string());
                }
                options.max_rss_growth_mb = value;
            }
            "--quality" => {
                options.quality = Some(match next_value(&mut iter, "--quality")?.as_str() {
                    "linear" => ResamplingQuality::Linear,
                    "balanced" => ResamplingQuality::Balanced,
                    "high" => ResamplingQuality::High,
                    _ => return Err("--quality requires linear, balanced or high".into()),
                });
            }
            "--pitch" => {
                let raw = next_value(&mut iter, "--pitch")?;
                let rate = raw
                    .parse::<f32>()
                    .map_err(|_| format!("invalid --pitch '{raw}'"))?;
                if !(0.01..=16.).contains(&rate) {
                    return Err("--pitch must be in 0.01..=16".into());
                }
                options.pitch = Some(rate);
            }
            "--binaural" => {
                options.binaural = true;
                options.spatial = true;
            }
            "--spatial" => options.spatial = true,
            "--effects" => options.effects = true,
            "--features" => options.extended_features = true,
            "--markdown" => options.markdown = true,
            "--no-assert" => options.no_assert = true,
            other => return Err(format!("unknown argument '{other}'")),
        }
    }
    if options.pitch.is_some() && options.mode != Mode::Steady {
        return Err("--pitch requires --mode steady".into());
    }
    if options.quality.is_some() && options.mode != Mode::Steady {
        return Err("--quality requires --mode steady".into());
    }
    if options.binaural && options.mode != Mode::Steady {
        return Err("--binaural requires --mode steady".into());
    }
    Ok(options)
}

fn next_value(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_positive_usize(raw: &str, flag: &str) -> Result<usize, String> {
    let value = raw
        .parse::<usize>()
        .map_err(|_| format!("invalid {flag} '{raw}'"))?;
    if value == 0 {
        return Err(format!("{flag} must be > 0"));
    }
    Ok(value)
}

fn run(options: &Options) -> Result<bool, String> {
    print_environment(options)?;

    match options.mode {
        Mode::Steady => {
            let seconds = options.resolved_seconds();
            let mut summary = run_steady(options, seconds)?;
            print_steady_summary(options, &mut summary, "steady");
            Ok(summary.checks.passed() || options.no_assert)
        }
        Mode::Churn => {
            let seconds = options.resolved_seconds();
            let mut summary = run_churn(options, seconds)?;
            print_churn_summary(options, &mut summary);
            Ok(summary.checks.passed() || options.no_assert)
        }
        Mode::Long => {
            let mut summary = run_long(options, options.minutes)?;
            print_long_summary(options, &mut summary);
            Ok(summary.checks.passed() || options.no_assert)
        }
        Mode::Matrix => run_matrix(options),
        Mode::Logic => {
            let seconds = options.resolved_seconds();
            let mut summary = run_logic(options, seconds)?;
            print_logic_summary(options, &mut summary);
            Ok(summary.summary.checks.passed() || options.no_assert)
        }
        Mode::Streaming => run_streaming(options, options.resolved_seconds()),
        Mode::Virtual => run_virtual(options, options.resolved_seconds()),
        Mode::Managed => {
            let seconds = options.resolved_seconds();
            let mut summary = run_managed(options, seconds)?;
            print_managed_summary(options, &mut summary);
            let mixed = !options.extended_features || check_managed_parameter(options, seconds)?;
            Ok((summary.summary.checks.passed() && mixed) || options.no_assert)
        }
    }
}

fn print_environment(options: &Options) -> Result<(), String> {
    println!("Kokoro stress test");
    println!(
        "  platform: {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if let Some(cpu) = cpu_name() {
        println!("  cpu: {cpu}");
    }
    println!(
        "  build: {}",
        if cfg!(debug_assertions) {
            "debug (run with --release for meaningful numbers)"
        } else {
            "release"
        }
    );
    println!(
        "  defaults: {} Hz / {} ch, block {}, warmup {:.2}s",
        options.sample_rate, CHANNELS, options.block_size, options.warmup_seconds
    );
    if cfg!(debug_assertions) {
        eprintln!("warning: debug build detected; use `cargo run --release -p stress-test -- ...`");
    }
    Ok(())
}

fn cpu_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()?;
        if output.status.success() {
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in cpuinfo.lines() {
        if let Some(rest) = line.strip_prefix("model name")
            && let Some((_, value)) = rest.split_once(':')
        {
            let value = value.trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn setup_engine(
    options: &Options,
    max_voices: usize,
) -> Result<(EngineControl, EngineRenderer), String> {
    let audio = AudioConfig {
        sample_rate: options.sample_rate,
        channels: CHANNELS,
        max_block_size: options.block_size,
    };
    audio.validate().map_err(|err| err.to_string())?;

    let max_commands = 1024usize
        .max(max_voices.saturating_mul(4))
        .max(options.churn_per_block.saturating_mul(4) + 64)
        .max(
            options
                .objects
                .saturating_mul(4)
                .saturating_add(options.schedule_burst.saturating_mul(2))
                .saturating_add(64),
        );
    let mut config = EngineConfig::new(audio)
        .with_max_voices(max_voices)
        .with_max_buses(8)
        .with_max_commands(max_commands);
    if options.mode == Mode::Logic {
        config.max_emitters = config.max_emitters.max(options.objects);
    }
    let (control, renderer) = create_engine(config).map_err(|err| err.to_string())?;

    let sfx = if options.extended_features {
        let reverb = control
            .create_bus("Reverb", None)
            .map_err(|err| format!("create Reverb bus: {err}"))?;
        let sfx = control
            .create_bus("SFX", None)
            .map_err(|err| format!("create SFX bus: {err}"))?;
        control
            .set_bus_send(sfx, reverb, 0.25)
            .map_err(|err| format!("set send: {err}"))?;
        control
            .add_bus_effect(
                BusId::MASTER,
                Box::new(Compressor::new(-14.0, 3.0, 8.0, 150.0)),
            )
            .map_err(|err| format!("add Compressor: {err}"))?;
        control
            .add_bus_effect(reverb, Box::new(Reverb::new(0.45, 0.5, 0.15)))
            .map_err(|err| format!("add Reverb: {err}"))?;
        control
            .add_bus_effect(sfx, Box::new(Chorus::new(0.4, 2.0, 10.0, 0.2)))
            .map_err(|err| format!("add Chorus: {err}"))?;
        control
            .set_selector("Surface", "Metal")
            .map_err(|err| format!("set selector: {err}"))?;
        control
            .set_selector("Gameplay", "Active")
            .map_err(|err| format!("set selector: {err}"))?;
        control
            .set_parameter("BenchEnergy", 0.5)
            .map_err(|err| format!("set parameter: {err}"))?;
        sfx
    } else {
        control
            .create_bus("SFX", None)
            .map_err(|err| format!("create SFX bus: {err}"))?
    };
    if options.effects {
        control
            .add_bus_effect(sfx, Box::new(Gain::new(0.9)))
            .map_err(|err| format!("add Gain: {err}"))?;
        control
            .add_bus_effect(sfx, Box::new(Biquad::low_pass(6_000.0, 0.7)))
            .map_err(|err| format!("add Lowpass: {err}"))?;
    }

    // Synthesize a 1-second stereo asset in memory at the target sample rate.
    let frames = options.sample_rate as usize;
    let sample_rate = options.sample_rate as f32;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for frame in 0..frames {
        let t = frame as f32 / sample_rate;
        left.push(0.02 * (std::f32::consts::TAU * 220.0 * t).sin());
        right.push(0.02 * (std::f32::consts::TAU * 330.0 * t).sin());
    }
    let mut data = Vec::with_capacity(frames * CHANNELS as usize);
    data.extend_from_slice(&left);
    data.extend_from_slice(&right);
    let buffer = AudioBuffer::from_planar(CHANNELS, frames, data);
    let asset_id = control
        .register_asset_buffer(Some("stress_tone".into()), buffer, options.sample_rate)
        .map_err(|err| format!("register asset: {err}"))?;
    let asset = control
        .asset(asset_id)
        .ok_or_else(|| "registered asset missing".to_string())?;

    let mut event = EventDefinition::new(EVENT_NAME, sfx)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0)
        .with_priority(128);
    if options.spatial {
        event = event.with_spatial(SpatialConfig {
            min_distance: 0.5,
            max_distance: 50.0,
            attenuation: AttenuationModel::Linear,
            gain: 1.0,
        });
    }
    if options.extended_features {
        event = event.with_parameter_mapping(ParameterMapping::new(
            "BenchEnergy",
            VoiceParameterTarget::Gain,
            0.0,
            1.0,
            0.8,
            1.0,
        ));
    }
    control
        .register_event(event)
        .map_err(|err| format!("register event: {err}"))?;

    Ok((control, renderer))
}

fn exercise_features(options: &Options, control: &EngineControl, block: usize) -> usize {
    if !options.extended_features {
        return 0;
    }
    let mut errors = 0usize;
    if block.is_multiple_of(8) {
        let value = 0.5 + 0.5 * ((block / 8) as f32 * 0.1).sin();
        if control.set_parameter("BenchEnergy", value).is_err() {
            errors += 1;
        }
    }
    if block.is_multiple_of(32) {
        let surface = if (block / 32).is_multiple_of(2) {
            "Metal"
        } else {
            "Wood"
        };
        if control.set_selector("Surface", surface).is_err() {
            errors += 1;
        }
    }
    if block.is_multiple_of(64) {
        let mode = if (block / 64).is_multiple_of(2) {
            "Active"
        } else {
            "Idle"
        };
        if control.set_selector("Gameplay", mode).is_err() {
            errors += 1;
        }
    }
    if block.is_multiple_of(128) {
        let gain = if (block / 128).is_multiple_of(2) {
            0.25
        } else {
            0.0
        };
        if let (Some(sfx), Some(reverb)) = (control.bus_id("SFX"), control.bus_id("Reverb")) {
            if control.set_bus_send(sfx, reverb, gain).is_err() {
                errors += 1;
            }
        } else {
            errors += 1;
        }
    }
    if block.is_multiple_of(512) {
        if control.save_snapshot("bench").is_err() {
            errors += 1;
        }
        if control.apply_snapshot("bench").is_err() {
            errors += 1;
        }
    }
    errors
}

fn play_options(options: &Options, index: usize) -> PlayOptions {
    if !options.spatial {
        return PlayOptions::new();
    }
    let angle = (index % 128) as f32 * 0.618_034;
    PlayOptions::new().at_position([angle.cos() * 4.0, 0.0, -3.0 + angle.sin() * 2.0])
}

fn blocks_for_seconds(seconds: f64, sample_rate: u32, block_size: usize) -> usize {
    if seconds <= 0.0 {
        return 0;
    }
    ((seconds * sample_rate as f64) / block_size as f64).ceil() as usize
}

fn audio_seconds(blocks: usize, block_size: usize, sample_rate: u32) -> f64 {
    blocks as f64 * block_size as f64 / sample_rate as f64
}

struct TimingStats {
    samples: Option<Vec<u64>>,
    count: u64,
    total_ns: u64,
    min_ns: u64,
    max_ns: u64,
    deadline_ns: u64,
    deadline_misses: u64,
}

impl TimingStats {
    fn realtime(options: &Options) -> Self {
        let mut timing = Self::new(false, 0);
        timing.deadline_ns = (options.budget_us() * 1000.0) as u64;
        timing
    }

    fn new(collect_samples: bool, capacity: usize) -> Self {
        Self {
            samples: if collect_samples {
                Some(Vec::with_capacity(capacity))
            } else {
                None
            },
            count: 0,
            total_ns: 0,
            min_ns: u64::MAX,
            max_ns: 0,
            deadline_ns: u64::MAX,
            deadline_misses: 0,
        }
    }

    fn record(&mut self, ns: u64) {
        if ns > self.deadline_ns {
            self.deadline_misses += 1;
        }
        self.count += 1;
        self.total_ns += ns;
        self.min_ns = self.min_ns.min(ns);
        self.max_ns = self.max_ns.max(ns);
        if let Some(samples) = &mut self.samples {
            samples.push(ns);
        }
    }

    fn render_seconds(&self) -> f64 {
        self.total_ns as f64 / 1_000_000_000.0
    }

    fn avg_us(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.total_ns as f64 / self.count as f64 / 1_000.0
        }
    }

    fn min_us(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.min_ns as f64 / 1_000.0
        }
    }

    fn max_us(&self) -> f64 {
        self.max_ns as f64 / 1_000.0
    }

    fn percentiles_us(&mut self) -> Option<(f64, f64, f64)> {
        let samples = self.samples.as_mut()?;
        if samples.is_empty() {
            return Some((0.0, 0.0, 0.0));
        }
        samples.sort_unstable();
        let percentile = |q: f64| -> f64 {
            let index = ((samples.len() as f64 - 1.0) * q).round() as usize;
            samples[index] as f64 / 1_000.0
        };
        Some((percentile(0.50), percentile(0.95), percentile(0.99)))
    }
}

struct MemoryTracker {
    missing_sample: bool,
    start_kb: Option<u64>,
    end_kb: Option<u64>,
    min_kb: Option<u64>,
    max_kb: Option<u64>,
    samples_kb: Vec<u64>,
}

impl MemoryTracker {
    fn new() -> Self {
        Self {
            missing_sample: false,
            start_kb: None,
            end_kb: None,
            min_kb: None,
            max_kb: None,
            samples_kb: Vec::new(),
        }
    }

    fn start(&mut self) {
        *self = Self::new();
        self.start_kb = current_rss_kb();
        let rss = self.start_kb;
        self.record(rss);
    }

    fn record(&mut self, rss_kb: Option<u64>) {
        if let Some(kb) = rss_kb {
            self.samples_kb.push(kb);
            self.min_kb = Some(self.min_kb.map_or(kb, |min| min.min(kb)));
            self.max_kb = Some(self.max_kb.map_or(kb, |max| max.max(kb)));
        } else {
            self.missing_sample = true;
        }
    }

    fn sample(&mut self) {
        let rss = current_rss_kb();
        self.record(rss);
    }

    fn finish(&mut self) {
        self.end_kb = current_rss_kb();
        let rss = self.end_kb;
        self.record(rss);
    }

    fn growth_kb(&self) -> Option<i64> {
        if self.missing_sample {
            return None;
        }
        Some(self.end_kb? as i64 - self.start_kb? as i64)
    }

    fn half_avg_growth_kb(&self) -> Option<f64> {
        if self.missing_sample || self.samples_kb.len() < 4 {
            return None;
        }
        let mid = self.samples_kb.len() / 2;
        let first: f64 = self.samples_kb[..mid].iter().sum::<u64>() as f64 / mid as f64;
        let second_len = self.samples_kb.len() - mid;
        let second: f64 = self.samples_kb[mid..].iter().sum::<u64>() as f64 / second_len as f64;
        Some(second - first)
    }

    fn report(&self) -> String {
        format!(
            "RSS: start {}, min {}, max {}, end {}, growth {}",
            format_rss(self.start_kb),
            format_rss(self.min_kb),
            format_rss(self.max_kb),
            format_rss(self.end_kb),
            self.growth_kb()
                .map(format_signed_kb)
                .unwrap_or_else(|| "n/a".to_string())
        )
    }
}

#[cfg(windows)]
fn current_rss_kb() -> Option<u64> {
    use windows::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of_val(&counters) as u32;
    // SAFETY: this pseudo-handle is valid for this process and needs no close.
    // The writable structure has exactly the byte size supplied to Windows.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }.ok()?;
    Some(counters.WorkingSetSize as u64 / 1024)
}

#[cfg(not(windows))]
fn current_rss_kb() -> Option<u64> {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().next()?.parse::<u64>().ok()
}

fn format_rss(kb: Option<u64>) -> String {
    match kb {
        Some(kb) => format!("{:.1} MB", kb as f64 / 1024.0),
        None => "n/a".to_string(),
    }
}

fn format_signed_kb(kb: i64) -> String {
    let mb = kb as f64 / 1024.0;
    format!("{mb:+.1} MB")
}

#[derive(Default)]
struct Checks {
    errors: Vec<String>,
}

impl Checks {
    fn new() -> Self {
        Self::default()
    }

    fn check(&mut self, condition: bool, message: impl Into<String>) {
        if !condition {
            self.errors.push(message.into());
        }
    }

    fn passed(&self) -> bool {
        self.errors.is_empty()
    }

    fn print(&self, no_assert: bool) {
        for error in &self.errors {
            eprintln!("  FAIL: {error}");
        }
        if self.errors.is_empty() {
            println!("Assertions: PASS");
        } else if no_assert {
            println!("Assertions: FAIL (ignored by --no-assert)");
        } else {
            println!("Assertions: FAIL");
        }
    }
}

struct RunSummary {
    timing: TimingStats,
    stats_before_stop: EngineStats,
    stats_after_stop: EngineStats,
    memory: MemoryTracker,
    audio_seconds: f64,
    warmup_blocks: usize,
    blocks: usize,
    block_size: usize,
    sample_rate: u32,
    checks: Checks,
}

impl RunSummary {
    fn rtf(&self) -> f64 {
        let render = self.timing.render_seconds();
        if render <= 0.0 {
            0.0
        } else {
            self.audio_seconds / render
        }
    }

    fn load_percent(&self) -> f64 {
        let budget = self.block_size as f64 / self.sample_rate as f64 * 1_000_000.0;
        if budget <= 0.0 {
            0.0
        } else {
            self.timing.avg_us() / budget * 100.0
        }
    }
}

fn run_streaming(options: &Options, seconds: f64) -> Result<bool, String> {
    let audio = AudioConfig {
        sample_rate: options.sample_rate,
        channels: CHANNELS,
        max_block_size: options.block_size,
    };
    audio.validate().map_err(|err| err.to_string())?;
    let config = EngineConfig::new(audio)
        .with_max_voices(options.voices)
        .with_max_commands(options.voices.saturating_mul(4).max(1024));
    let (control, mut renderer) = create_engine(config).map_err(|err| err.to_string())?;
    let bandwidth = options
        .stream_bandwidth
        .unwrap_or_else(|| u64::from(options.sample_rate).saturating_mul(options.voices as u64));
    control
        .configure_streams_with_bandwidth(options.voices, bandwidth)
        .map_err(|err| format!("configure stream sessions: {err}"))?;
    let asset = control
        .load_asset_bytes_streaming(
            "stress_stream.wav",
            include_bytes!("../../../testdata/tone_440_1s.wav"),
            Some("wav"),
        )
        .map_err(|err| format!("load streaming fixture: {err}"))?;
    let event = EventDefinition::new("Bench.Stream", BusId::MASTER)
        .with_clip(ClipDefinition::new(
            control
                .asset(asset)
                .ok_or_else(|| "streaming asset missing".to_string())?,
        ))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    control
        .register_event(event)
        .map_err(|err| format!("register streaming event: {err}"))?;

    let mut handles = Vec::with_capacity(options.voices);
    for _ in 0..options.voices {
        handles.push(
            control
                .play_event("Bench.Stream")
                .map_err(|err| format!("start streaming voice: {err}"))?,
        );
    }
    let initial_usage = control.stream_usage();
    let frames = options.block_size * CHANNELS as usize;
    let mut scratch = vec![0.0_f32; frames];
    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let interval = options.block_size as f64 / options.sample_rate as f64;
    let mut timing = TimingStats::realtime(options);
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);
    let mut memory = MemoryTracker::new();
    memory.start();
    let started = Instant::now();
    let mut peak = 0.0_f32;
    for block in 0..blocks {
        let start = Instant::now();
        renderer.render_interleaved(&mut scratch);
        timing.record(start.elapsed().as_nanos() as u64);
        peak = peak.max(scratch.iter().fold(0.0_f32, |p, value| p.max(value.abs())));
        control.maintain();
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
        }
        let target = Duration::from_secs_f64(interval * (block + 1) as f64);
        let elapsed = started.elapsed();
        if target > elapsed {
            std::thread::sleep(target - elapsed);
        }
    }
    let wall_seconds = started.elapsed().as_secs_f64();
    let before_stop = control.stats();
    for handle in handles {
        control
            .stop_immediately(handle)
            .map_err(|err| format!("stop streaming voice: {err}"))?;
    }
    renderer.render_block(1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while control.stream_usage().0 != 0 {
        control.maintain();
        if Instant::now() >= deadline {
            return Err("stream sessions did not retire within five seconds".into());
        }
        std::thread::yield_now();
    }
    let after_stop = control.stats();
    let usage_after = control.stream_usage();
    memory.finish();
    println!(
        "=== stream ===\n  sample_rate={} Hz, block={}, voices={}, decode_cap={} frames/s\n  wall={:.3}s, peak={:.4}\n  sessions={} ring_payload={} bytes, underruns={}\n  after stop: active={}, sessions={}, ring_payload={} bytes",
        options.sample_rate,
        options.block_size,
        options.voices,
        bandwidth,
        wall_seconds,
        peak,
        initial_usage.0,
        initial_usage.1,
        before_stop.stream_underruns,
        after_stop.active_voices,
        usage_after.0,
        usage_after.1,
    );
    let passed = initial_usage.0 == options.voices
        && initial_usage.1 > 0
        && peak > 0.01
        && before_stop.stream_underruns == 0
        && before_stop.active_voices == options.voices as u32
        && wall_seconds >= seconds * 0.95
        && after_stop.active_voices == 0
        && usage_after == (0, 0);
    let mut checks = Checks::new();
    checks.check(
        passed,
        "streaming budget, underrun, pacing, output, or retirement invariant failed",
    );
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    print_timing(
        "render",
        &mut timing,
        audio_seconds(blocks, options.block_size, options.sample_rate),
        options.budget_us(),
    );
    println!("{}", memory.report());
    checks.print(options.no_assert);
    Ok(checks.passed() || options.no_assert)
}

fn run_virtual(options: &Options, seconds: f64) -> Result<bool, String> {
    let logical = options.voices;
    let real = options
        .real_voices
        .unwrap_or_else(|| (logical / 4).max(1))
        .min(logical);
    if real == 0 || real > logical {
        return Err("virtual mode requires 1 <= real voices <= logical voices".into());
    }
    let audio = AudioConfig {
        sample_rate: options.sample_rate,
        channels: CHANNELS,
        max_block_size: options.block_size,
    };
    audio.validate().map_err(|err| err.to_string())?;
    let mut management = VoiceManagementConfig::new(logical);
    management.groups.push(VoiceGroupBudget::new(7, real));
    let config = EngineConfig::new(audio)
        .with_max_voices(real)
        .with_max_commands(logical.saturating_mul(4).max(2048));
    let (control, mut renderer) =
        create_engine_with_voice_management(config, management).map_err(|err| err.to_string())?;
    let bandwidth = options
        .stream_bandwidth
        .unwrap_or_else(|| u64::from(options.sample_rate).saturating_mul(logical as u64));
    control
        .configure_streams_with_bandwidth(real, bandwidth)
        .map_err(|err| format!("configure stream sessions: {err}"))?;
    let asset = control
        .load_asset_bytes_streaming(
            "stress_virtual.wav",
            include_bytes!("../../../testdata/tone_440_1s.wav"),
            Some("wav"),
        )
        .map_err(|err| format!("load streaming fixture: {err}"))?;
    control
        .register_event(
            EventDefinition::new("Bench.Virtual", BusId::MASTER)
                .with_clip(ClipDefinition::new(
                    control
                        .asset(asset)
                        .ok_or_else(|| "virtual streaming asset missing".to_string())?,
                ))
                .with_selection(SelectionMode::Single)
                .with_loop_mode(LoopMode::Loop)
                .with_fades(0.0, 0.0)
                .with_priority(128)
                .with_voice_group(7),
        )
        .map_err(|err| format!("register virtual event: {err}"))?;

    let mut handles = Vec::with_capacity(logical);
    for index in 0..logical {
        let volume = if index < real { 1.0 } else { 0.0 };
        let handle = control
            .play_event_with("Bench.Virtual", PlayOptions::new().with_volume(volume))
            .map_err(|err| format!("start virtual voice {index}: {err}"))?;
        handles.push(handle);
    }
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    // Warm up initial prefilled sessions and let the deferred virtual voices settle.
    for _ in 0..4 {
        let _ = render_tracked(&mut renderer, &mut scratch);
        control.maintain();
        while control.poll_voice_event().is_some() {}
    }
    let mut command_errors = 0usize;
    for &handle in &handles {
        if control.set_voice_volume(handle, 1.0).is_err() {
            command_errors += 1;
        }
    }
    let _ = render_tracked(&mut renderer, &mut scratch);
    control.maintain();
    while control.poll_voice_event().is_some() {}

    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let cycle_blocks = blocks_for_seconds(
        options.cycle_seconds,
        options.sample_rate,
        options.block_size,
    )
    .max(16);
    let quarter = (cycle_blocks / 4).max(4);
    let interval = options.block_size as f64 / options.sample_rate as f64;
    let mut timing = TimingStats::realtime(options);
    let mut memory = MemoryTracker::new();
    memory.start();
    let mut peak_sessions = 0usize;
    let mut peak_ring_bytes = 0usize;
    let mut callback_allocs = 0u64;
    let mut max_callback_allocs = 0u64;
    let mut recoveries = Vec::new();
    let complete_cycles = blocks / cycle_blocks;
    let mut cycle_recovered = vec![false; blocks.div_ceil(cycle_blocks).max(1)];
    let mut demote_misses = 0usize;
    let mut cycle = 0usize;
    let mut last_phase = 0usize;
    let mut restore_start: Option<Instant> = None;
    let mut restore_recorded = false;
    let mut seek_done = false;
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);
    let started = Instant::now();

    for block in 0..blocks {
        let pos = block % cycle_blocks;
        if pos == 0 && block > 0 {
            cycle += 1;
        }
        let phase = (pos / quarter).min(3);
        if phase != last_phase {
            match phase {
                1 => {
                    for &handle in &handles {
                        if control.set_voice_volume(handle, 0.0).is_err() {
                            command_errors += 1;
                        }
                    }
                }
                2 => {
                    let d = control.voice_management_diagnostics();
                    let usage = control.stream_usage();
                    if d.virtual_voices != logical as u32 || usage.0 != 0 {
                        demote_misses += 1;
                    }
                    let stop_index = cycle % handles.len();
                    let old = handles[stop_index];
                    if control.stop_immediately(old).is_err() {
                        command_errors += 1;
                    }
                    match control
                        .play_event_with("Bench.Virtual", PlayOptions::new().with_volume(0.0))
                    {
                        Ok(handle) => handles[stop_index] = handle,
                        Err(_) => command_errors += 1,
                    }
                    for &handle in &handles {
                        if control.set_voice_volume(handle, 1.0).is_err() {
                            command_errors += 1;
                        }
                    }
                    restore_start = Some(Instant::now());
                    restore_recorded = false;
                    seek_done = false;
                }
                _ => {}
            }
            last_phase = phase;
        }

        let start = Instant::now();
        let allocs = render_tracked(&mut renderer, &mut scratch);
        timing.record(start.elapsed().as_nanos() as u64);
        callback_allocs = callback_allocs.saturating_add(allocs);
        max_callback_allocs = max_callback_allocs.max(allocs);
        control.maintain();
        while control.poll_voice_event().is_some() {}

        let usage = control.stream_usage();
        peak_sessions = peak_sessions.max(usage.0);
        peak_ring_bytes = peak_ring_bytes.max(usage.1);

        if phase == 2
            && !restore_recorded
            && let Some(start) = restore_start
        {
            let d = control.voice_management_diagnostics();
            let stats = control.stats();
            if d.real_voices == real as u32
                && d.virtual_voices == (logical - real) as u32
                && stats.active_voices == logical as u32
                && usage.0 == real
            {
                recoveries.push(start.elapsed().as_secs_f64() * 1000.0);
                if let Some(recovered) = cycle_recovered.get_mut(cycle) {
                    *recovered = true;
                }
                restore_recorded = true;
            }
        }
        if phase == 2 && restore_recorded && !seek_done {
            let first_index = cycle % handles.len();
            let second_index = (cycle + real) % handles.len();
            let position = 0.05 + ((cycle % 11) as f32) * 0.07;
            for index in [first_index, second_index] {
                if control.seek_voice(handles[index], position).is_err() {
                    command_errors += 1;
                }
            }
            seek_done = true;
        }
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
        }
        let target = Duration::from_secs_f64(interval * (block + 1) as f64);
        let elapsed = started.elapsed();
        if target > elapsed {
            std::thread::sleep(target - elapsed);
        }
    }
    let wall_seconds = started.elapsed().as_secs_f64();
    let stats_before_stop = control.stats();
    let diagnostics = control.voice_management_diagnostics();
    for &handle in &handles {
        if control.stop_immediately(handle).is_err() {
            command_errors += 1;
        }
    }
    for _ in 0..4 {
        let _ = render_tracked(&mut renderer, &mut scratch);
        control.maintain();
        while control.poll_voice_event().is_some() {}
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while control.stream_usage().0 != 0 {
        control.maintain();
        if Instant::now() >= deadline {
            return Err("virtual stream sessions did not retire within five seconds".into());
        }
        std::thread::yield_now();
    }
    let stats_after_stop = control.stats();
    let usage_after_stop = control.stream_usage();
    memory.finish();
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        wall_seconds >= seconds * 0.95,
        format!("wall={wall_seconds:.3}s"),
    );
    checks.check(
        command_errors == 0,
        format!("virtual command errors = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!("dropped_commands = {}", stats_before_stop.dropped_commands),
    );
    checks.check(
        stats_before_stop.dropped_notifications == 0,
        format!(
            "dropped_notifications = {}",
            stats_before_stop.dropped_notifications
        ),
    );
    checks.check(
        stats_before_stop.stream_underruns == 0,
        format!("stream_underruns = {}", stats_before_stop.stream_underruns),
    );
    checks.check(
        stats_before_stop.rejected_plays == 0,
        format!("rejected_plays = {}", stats_before_stop.rejected_plays),
    );
    checks.check(
        stats_before_stop.stolen_voices == 0,
        format!("stolen_voices = {}", stats_before_stop.stolen_voices),
    );
    checks.check(
        stats_before_stop.active_voices == logical as u32,
        format!(
            "active_voices before stop = {}, expected {logical}",
            stats_before_stop.active_voices
        ),
    );
    checks.check(
        callback_allocs == 0,
        format!("render callback allocator operations = {callback_allocs}"),
    );
    checks.check(
        peak_sessions <= real,
        format!("peak sessions = {peak_sessions}, real limit = {real}"),
    );
    checks.check(
        diagnostics.peak_real_voices <= real as u32,
        format!(
            "peak real voices = {}, real limit = {real}",
            diagnostics.peak_real_voices
        ),
    );
    let missing_complete_cycles = cycle_recovered[..complete_cycles]
        .iter()
        .filter(|&&recovered| !recovered)
        .count();
    checks.check(
        complete_cycles > 0,
        format!(
            "no complete virtualization cycles in {blocks} blocks (cycle={cycle_blocks} blocks)"
        ),
    );
    checks.check(
        missing_complete_cycles == 0,
        format!(
            "virtual recoveries missing for {missing_complete_cycles} of {complete_cycles} complete cycles"
        ),
    );
    checks.check(
        demote_misses == 0,
        format!("virtual demote phases incomplete = {demote_misses}"),
    );
    checks.check(
        stats_after_stop.active_voices == 0,
        format!(
            "active_voices after stop = {}",
            stats_after_stop.active_voices
        ),
    );
    checks.check(
        usage_after_stop == (0, 0),
        format!("stream usage after stop = {usage_after_stop:?}"),
    );

    let mut latencies = recoveries.clone();
    latencies.sort_by(|a, b| a.total_cmp(b));
    let avg_latency = if latencies.is_empty() {
        0.0
    } else {
        latencies.iter().sum::<f64>() / latencies.len() as f64
    };
    let p95_latency = latencies
        .get(((latencies.len() as f64 - 1.0) * 0.95).round() as usize)
        .copied()
        .unwrap_or(0.0);
    let max_latency = latencies.last().copied().unwrap_or(0.0);
    println!();
    println!(
        "=== virtual ===\n  sample_rate={} Hz, block={}, logical={}, real={}, decode_cap={} frames/s\n  audio={:.3}s ({} blocks), wall={:.3}s, cycles={}\n  underruns={}, peak_sessions={}, peak_ring_payload={} bytes\n  recovery latency ms: samples={}, avg={:.2}, p95={:.2}, max={:.2}\n  callback allocator ops={} (max/callback={}), demote_misses={}, command_errors={}\n  diagnostics: peak_real={}, peak_virtual={}, virtualizations={}, realizations={}\n  after stop: active={}, sessions={}, ring_payload={} bytes",
        options.sample_rate,
        options.block_size,
        logical,
        real,
        bandwidth,
        audio_seconds(blocks, options.block_size, options.sample_rate),
        blocks,
        wall_seconds,
        cycle + 1,
        stats_before_stop.stream_underruns,
        peak_sessions,
        peak_ring_bytes,
        recoveries.len(),
        avg_latency,
        p95_latency,
        max_latency,
        callback_allocs,
        max_callback_allocs,
        demote_misses,
        command_errors,
        diagnostics.peak_real_voices,
        diagnostics.peak_virtual_voices,
        diagnostics.virtualizations,
        diagnostics.realizations,
        stats_after_stop.active_voices,
        usage_after_stop.0,
        usage_after_stop.1,
    );
    print_timing(
        "render",
        &mut timing,
        audio_seconds(blocks, options.block_size, options.sample_rate),
        options.budget_us(),
    );
    println!("{}", memory.report());
    checks.print(options.no_assert);
    Ok(checks.passed() || options.no_assert)
}

struct ManagedSummary {
    summary: RunSummary,
    startup_us: f64,
    diagnostics: VoiceManagementDiagnostics,
    timeout_rate: f64,
    peak_sessions: usize,
    peak_ring_bytes: usize,
    move_batches: u64,
    move_noops: u64,
    restore_batches: u64,
    restore_misses: u64,
    radius_demotions: u64,
    callback_allocs: u64,
    max_callback_allocs: u64,
    command_errors: usize,
}

fn managed_move_plan(step: usize, batch: usize, logical: usize) -> (usize, bool) {
    let offset = (step / 2).saturating_mul(batch) % logical;
    (offset, step.is_multiple_of(2))
}

/// Time the block in which the starts actually fall. Submission, pre-roll,
/// maintenance and draining are excluded, and all emitters are already placed.
fn check_managed_onsets(
    options: &Options,
    c: &EngineControl,
    r: &mut EngineRenderer,
    emitters: &[EmitterId],
    scratch: &mut [f32],
    checks: &mut Checks,
) -> Result<(), String> {
    let n = emitters.len();
    let burst = options.schedule_burst.min(n);
    c.set_emitter_positions(
        emitters
            .iter()
            .enumerate()
            .map(|(i, e)| (*e, [(i % burst) as f32 * 30., 0., 0.])),
    )
    .map_err(|e| e.to_string())?;
    r.render_interleaved(scratch);
    c.maintain();
    while c.poll_voice_event().is_some() {}
    let mut ranges = vec![(0, burst)];
    if burst < n {
        ranges.extend([(n - burst, burst), (0, n)]);
    }
    for (base, count) in ranges {
        if count == n {
            c.set_emitter_positions(
                emitters
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (*e, [i as f32 * 30., 0., 0.])),
            )
            .map_err(|e| e.to_string())?;
            r.render_interleaved(scratch);
            c.maintain();
        }
        let mut timing = TimingStats::new(true, 15);
        timing.deadline_ns = (options.budget_us() * 1000.) as u64;
        let mut allocs = 0;
        for _ in 0..15 {
            let plays = c.stats().total_plays;
            let target = c.sample_position() + 4 * options.block_size as u64;
            for &emitter in &emitters[base..base + count] {
                c.schedule_event_with(
                    "Bench.Managed",
                    target,
                    PlayOptions::new().on_emitter(emitter),
                )
                .map_err(|e| e.to_string())?;
            }
            for _ in 0..4 {
                allocs += render_tracked(r, scratch);
                c.maintain();
            }
            if c.sample_position() != target || c.stats().scheduled_voices as usize != count {
                return Err("managed burst did not reach the expected reservation point".into());
            }
            let start = Instant::now();
            allocs += render_tracked(r, scratch);
            timing.record(start.elapsed().as_nanos() as u64);
            checks.check(
                c.stats().total_plays == plays + count as u64,
                "managed burst lost a start",
            );
            c.maintain();
            drain_voices(c, r, scratch)?;
            while c.poll_voice_event().is_some() {}
        }
        let (p50, _, p99) = timing.percentiles_us().unwrap();
        println!(
            "managed scheduled starts: count={count} first_slot={base} p50={p50:.1} us p99={p99:.1} us misses={}/15 allocator_ops={allocs}",
            timing.deadline_misses
        );
        checks.check(allocs == 0, "managed burst allocated on the render thread");
        checks.check(
            p50 <= options.budget_us(),
            format!("managed burst median {p50:.1} us exceeds block budget"),
        );
    }
    Ok(())
}

/// A finite foreground voice must not force every virtual candidate to be
/// rescored for every sample when a group cannot fill a spare real slot.
fn check_managed_parameter(options: &Options, seconds: f64) -> Result<bool, String> {
    let logical = options.voices;
    let real = options.real_voices.unwrap_or(logical.min(128));
    if real < 3 || logical <= real {
        return Err("managed --features requires 3 <= real voices < logical voices".into());
    }
    let audio = AudioConfig {
        channels: CHANNELS,
        sample_rate: options.sample_rate,
        max_block_size: options.block_size,
    };
    let blocks = blocks_for_seconds(seconds, audio.sample_rate, audio.max_block_size);
    let mut checks = Checks::new();
    for (group_limit, bind) in [
        (real - 1, false),
        (real - 1, true),
        (real - 2, false),
        (real - 2, true),
    ] {
        let mut m = VoiceManagementConfig::new(logical);
        m.groups.push(VoiceGroupBudget::new(7, group_limit));
        let config = EngineConfig::new(audio)
            .with_max_voices(real)
            .with_max_commands(logical)
            .with_max_buses(8);
        let (c, mut r) =
            create_engine_with_voice_management(config, m).map_err(|e| e.to_string())?;
        // Repost the one-second foreground clip at EOF to keep memory bounded.
        let frames =
            (audio.sample_rate as usize).div_ceil(audio.max_block_size) * audio.max_block_size;
        let data = AudioBuffer::from_planar(1, frames, vec![0.25 / real as f32; frames]);
        let id = c
            .register_asset_buffer(None, data, audio.sample_rate)
            .map_err(|e| e.to_string())?;
        let clip = ClipDefinition::new(c.asset(id).unwrap());
        let mut hit = EventDefinition::new("hit", BusId::MASTER).with_clip(clip.clone());
        if bind {
            hit = hit.with_parameter_mapping(ParameterMapping::new(
                "level",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                1.,
                2.,
            ));
        }
        c.register_event(hit).map_err(|e| e.to_string())?;
        c.register_event(
            EventDefinition::new("loop", BusId::MASTER)
                .with_clip(clip)
                .with_voice_group(7)
                .with_loop_mode(LoopMode::Loop),
        )
        .map_err(|e| e.to_string())?;
        for _ in 1..logical {
            c.play_event("loop").map_err(|e| e.to_string())?;
        }
        r.render_block(audio.max_block_size);
        c.maintain();
        let mut scratch = vec![0.; audio.max_block_size * CHANNELS as usize];
        let mut timing = TimingStats::new(true, blocks);
        timing.deadline_ns = (options.budget_us() * 1000.) as u64;
        let mut memory = MemoryTracker::new();
        memory.start();
        let mut allocations = 0;
        let mut bad_blocks = 0;
        let expected = 0.25 * (group_limit + 1) as f32 / real as f32;
        for block in 0..blocks {
            if block % (frames / audio.max_block_size) == 0 {
                c.play_event("hit").map_err(|e| e.to_string())?;
            }
            let start = Instant::now();
            allocations += render_tracked(&mut r, &mut scratch);
            timing.record(start.elapsed().as_nanos() as u64);
            if scratch
                .iter()
                .any(|&x| !x.is_finite() || (x - expected).abs() > 1e-4)
            {
                bad_blocks += 1;
            }
            c.maintain();
            while c.poll_voice_event().is_some() {}
            if block == blocks / 2 {
                memory.sample();
            }
        }
        let stats = c.stats();
        drain_voices(&c, &mut r, &mut scratch)?;
        memory.finish();
        println!(
            "managed parameter: group={group_limit} binding={bind} deadline misses={}/{} allocator ops={allocations}",
            timing.deadline_misses, timing.count
        );
        print_timing(
            "render",
            &mut timing,
            audio_seconds(blocks, audio.max_block_size, audio.sample_rate),
            options.budget_us(),
        );
        check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
        checks.check(allocations==0 && bad_blocks==0 && stats.rejected_plays==0 && c.stats().active_voices==0,
            format!("group {group_limit}, binding {bind}: {bad_blocks} unexpected PCM blocks, {allocations} allocator operations, {} rejected, {} remaining",stats.rejected_plays,c.stats().active_voices));
    }
    checks.print(options.no_assert);
    Ok(checks.passed())
}

fn run_managed(options: &Options, seconds: f64) -> Result<ManagedSummary, String> {
    let logical = options.voices;
    let real = options
        .real_voices
        .unwrap_or_else(|| logical.min(128))
        .max(1);
    if real > logical {
        return Err(format!(
            "managed mode requires real voices ({real}) <= logical voices ({logical})"
        ));
    }
    let audio = AudioConfig {
        sample_rate: options.sample_rate,
        channels: CHANNELS,
        max_block_size: options.block_size,
    };
    audio.validate().map_err(|err| err.to_string())?;
    let use_radius = options.radius > 0.0 && options.max_within_radius > 0;
    let mut management = VoiceManagementConfig::new(logical);
    let mut group = VoiceGroupBudget::new(7, real);
    if use_radius {
        group = group.with_max_within_radius(options.radius, options.max_within_radius);
    }
    management.groups.push(group);
    let mut config = EngineConfig::new(audio)
        .with_max_voices(real)
        .with_max_commands(logical.saturating_mul(4).max(4096))
        .with_max_buses(8);
    config.max_emitters = config.max_emitters.max(logical);
    let (control, mut renderer) =
        create_engine_with_voice_management(config, management).map_err(|err| err.to_string())?;

    let clip_frames = (options.block_size * 2).max(1);
    let asset = control
        .register_asset_buffer(
            Some("managed_tone".into()),
            AudioBuffer::from_planar(
                CHANNELS,
                clip_frames,
                vec![0.01_f32; clip_frames * CHANNELS as usize],
            ),
            options.sample_rate,
        )
        .map_err(|err| format!("register managed asset: {err}"))?;
    control
        .register_event(
            EventDefinition::new("Bench.Managed", BusId::MASTER)
                .with_clip(ClipDefinition::new(
                    control
                        .asset(asset)
                        .ok_or_else(|| "managed asset missing".to_string())?,
                ))
                .with_selection(SelectionMode::Single)
                .with_loop_mode(LoopMode::Loop)
                .with_fades(0.0, 0.0)
                .with_priority(128)
                .with_voice_group(7)
                .with_spatial(SpatialConfig {
                    min_distance: 1.0,
                    max_distance: 100_000.0,
                    attenuation: AttenuationModel::None,
                    gain: 1.0,
                }),
        )
        .map_err(|err| format!("register managed event: {err}"))?;

    let mut emitters = Vec::with_capacity(logical);
    for index in 0..logical {
        emitters.push(
            control
                .create_emitter()
                .map_err(|err| format!("create emitter {index}: {err}"))?,
        );
    }
    let original: Vec<[f32; 3]> = (0..logical)
        .map(|index| [index as f32 * 30.0, 0.0, 0.0])
        .collect();
    control
        .set_emitter_positions(emitters.iter().copied().zip(original.iter().copied()))
        .map_err(|err| format!("set initial emitter positions: {err}"))?;
    let mut handles = Vec::with_capacity(logical);
    for emitter in &emitters {
        handles.push(
            control
                .play_event_with("Bench.Managed", PlayOptions::new().on_emitter(*emitter))
                .map_err(|err| format!("start managed voice: {err}"))?,
        );
    }
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    let warmup_blocks = 4usize;
    let mut startup_us = 0.;
    let mut callback_allocs = 0u64;
    let mut max_callback_allocs = 0u64;
    for warmup in 0..warmup_blocks {
        let start = Instant::now();
        let allocs = render_tracked(&mut renderer, &mut scratch);
        if warmup == 0 {
            startup_us = start.elapsed().as_secs_f64() * 1e6;
        }
        callback_allocs += allocs;
        max_callback_allocs = max_callback_allocs.max(allocs);
        control.maintain();
        while control.poll_voice_event().is_some() {}
    }

    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let move_interval = blocks_for_seconds(0.25, options.sample_rate, options.block_size).max(1);
    let move_offset = move_interval / 2;
    let restore_interval = blocks_for_seconds(1.0, options.sample_rate, options.block_size).max(8);
    let restore_half = restore_interval / 2;
    let move_batch = (logical / 64).max(4).min(logical);
    let cluster_extent = 0.1_f32 * move_batch.saturating_sub(1) as f32;
    let mut updates: Vec<(EmitterId, [f32; 3])> = Vec::with_capacity(move_batch);
    let mut memory = MemoryTracker::new();
    memory.start();
    let mut timing = TimingStats::new(true, blocks);
    timing.deadline_ns = (options.budget_us() * 1000.0) as u64;
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);
    let mut command_errors = 0usize;
    let mut move_attempts = 0u64;
    let mut move_batches = 0u64;
    let mut move_noops = 0u64;
    let mut restore_batches = 0u64;
    let mut restore_attempts = 0u64;
    let mut restore_misses = 0u64;
    let mut restore_check: Option<(u64, Option<u32>)> = None;
    let mut radius_demotions = 0u64;
    let mut peak_sessions = 0usize;
    let mut peak_ring_bytes = 0usize;
    let mut move_step = 0usize;
    let mut clustered_batch = false;

    for block in 0..blocks {
        if block % move_interval == move_offset {
            move_attempts += 1;
            updates.clear();
            let (offset, clustered) = managed_move_plan(move_step, move_batch, real);
            for j in 0..move_batch {
                let index = (offset + j) % logical;
                let position = if clustered {
                    [j as f32 * 0.1, 0.0, -5.0]
                } else {
                    original[index]
                };
                updates.push((emitters[index], position));
            }
            let pending_before = control.stats().pending_commands;
            match control.set_emitter_positions(updates.iter().copied()) {
                Ok(()) => {
                    if control.stats().pending_commands > pending_before {
                        move_batches += 1;
                    } else {
                        move_noops += 1;
                    }
                }
                Err(_) => command_errors += 1,
            }
            move_step += 1;
            clustered_batch = clustered;
        }
        if block % restore_interval == 0 {
            for &handle in &handles {
                if control.virtualize_voice(handle).is_err() {
                    command_errors += 1;
                }
            }
            restore_batches += 1;
        } else if block % restore_interval == restore_half {
            let realizations_before = control.voice_management_diagnostics().realizations;
            for &handle in &handles {
                if control.realize_voice(handle).is_err() {
                    command_errors += 1;
                }
            }
            restore_attempts += 1;
            let expected_real = if !use_radius || !clustered_batch {
                Some(real as u32)
            } else if options.radius >= cluster_extent {
                let within_cluster = options.max_within_radius.min(move_batch);
                let bound = logical
                    .saturating_sub(move_batch)
                    .saturating_add(within_cluster);
                Some(real.min(bound) as u32)
            } else {
                None
            };
            restore_check = Some((realizations_before, expected_real));
        }
        let start = Instant::now();
        let allocs = render_tracked(&mut renderer, &mut scratch);
        callback_allocs = callback_allocs.saturating_add(allocs);
        max_callback_allocs = max_callback_allocs.max(allocs);
        timing.record(start.elapsed().as_nanos() as u64);
        control.maintain();
        while let Some(event) = control.poll_voice_event() {
            if event.kind == VoiceEventKind::Virtualized
                && event.transition == Some(VoiceTransitionCause::Radius)
            {
                radius_demotions += 1;
            }
        }
        if let Some((realizations_before, expected_real)) = restore_check.take() {
            let diagnostics = control.voice_management_diagnostics();
            let stats = control.stats();
            let realized = diagnostics.realizations.saturating_sub(realizations_before);
            let expected_ok =
                expected_real.is_none_or(|expected| diagnostics.real_voices == expected);
            if realized == 0 || !expected_ok || stats.active_voices != logical as u32 {
                restore_misses += 1;
            }
        }
        let usage = control.stream_usage();
        peak_sessions = peak_sessions.max(usage.0);
        peak_ring_bytes = peak_ring_bytes.max(usage.1);
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
        }
    }

    let stats_before_stop = control.stats();
    let diagnostics = control.voice_management_diagnostics();
    drain_voices(&control, &mut renderer, &mut scratch)?;
    let stats_after_stop = control.stats();
    memory.finish();

    let audio = audio_seconds(blocks, options.block_size, options.sample_rate);
    let timeout_rate = if timing.count == 0 {
        0.0
    } else {
        timing.deadline_misses as f64 / timing.count as f64 * 100.0
    };
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        command_errors == 0,
        format!("managed command errors = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!("dropped_commands = {}", stats_before_stop.dropped_commands),
    );
    checks.check(
        stats_before_stop.rejected_plays == 0,
        format!("rejected_plays = {}", stats_before_stop.rejected_plays),
    );
    checks.check(
        stats_before_stop.stolen_voices == 0,
        format!("stolen_voices = {}", stats_before_stop.stolen_voices),
    );
    checks.check(
        stats_before_stop.active_voices == logical as u32,
        format!(
            "active_voices before stop = {}, expected {logical}",
            stats_before_stop.active_voices
        ),
    );
    checks.check(
        diagnostics.peak_real_voices <= real as u32,
        format!(
            "peak_real_voices = {}, real limit = {real}",
            diagnostics.peak_real_voices
        ),
    );
    checks.check(
        callback_allocs == 0,
        format!("managed render callback allocator operations = {callback_allocs}"),
    );
    checks.check(
        move_attempts > 0 && move_batches == move_attempts && move_noops == 0,
        format!(
            "move batches applied={}, attempts={}, noops={}",
            move_batches, move_attempts, move_noops
        ),
    );
    checks.check(
        restore_attempts > 0 && restore_misses == 0,
        format!(
            "batch restores succeeded={}, attempts={}, misses={}",
            restore_attempts.saturating_sub(restore_misses),
            restore_attempts,
            restore_misses
        ),
    );
    if use_radius
        && options.max_within_radius < move_batch.min(real)
        && options.radius >= cluster_extent
    {
        checks.check(
            radius_demotions > 0,
            format!("radius demotions from moving batches = {radius_demotions}"),
        );
    }
    checks.check(
        diagnostics.virtualizations > 0 && diagnostics.realizations > 0,
        format!(
            "virtualizations={}, realizations={}",
            diagnostics.virtualizations, diagnostics.realizations
        ),
    );
    checks.check(
        diagnostics.source_frames_read > 0 && diagnostics.rendered_voice_blocks > 0,
        format!(
            "source_frames_read={}, rendered_voice_blocks={}",
            diagnostics.source_frames_read, diagnostics.rendered_voice_blocks
        ),
    );
    if use_radius {
        checks.check(
            diagnostics.radius_checks > 0,
            "managed radius checks were not exercised",
        );
    }
    check_drain(
        &mut checks,
        &stats_before_stop,
        &stats_after_stop,
        warmup_blocks + blocks,
        options.block_size,
    );

    if options.extended_features {
        check_managed_onsets(
            options,
            &control,
            &mut renderer,
            &emitters,
            &mut scratch,
            &mut checks,
        )?;
    }
    Ok(ManagedSummary {
        startup_us,
        summary: RunSummary {
            timing,
            stats_before_stop,
            stats_after_stop,
            memory,
            audio_seconds: audio,
            warmup_blocks,
            blocks,
            block_size: options.block_size,
            sample_rate: options.sample_rate,
            checks,
        },
        diagnostics,
        timeout_rate,
        peak_sessions,
        peak_ring_bytes,
        move_batches,
        move_noops,
        restore_batches,
        restore_misses,
        radius_demotions,
        callback_allocs,
        max_callback_allocs,
        command_errors,
    })
}

fn print_managed_summary(options: &Options, managed: &mut ManagedSummary) {
    let summary = &mut managed.summary;
    println!(
        "managed first block: {:.1} us, budget {:.1} us",
        managed.startup_us,
        options.budget_us()
    );
    println!();
    println!(
        "=== managed ===\n  sample_rate={} Hz, block={} (budget {:.1} us), logical={}, real={}, radius={:.2}, max_within_radius={}\n  audio={:.3}s ({} blocks, warmup {} blocks), move_batches={}, restore_batches={}\n  radius_checks={}, radius_deferred={}, radius_bucket_overflows={}, command_errors={}",
        options.sample_rate,
        options.block_size,
        options.budget_us(),
        options.voices,
        options
            .real_voices
            .unwrap_or_else(|| options.voices.min(128))
            .max(1),
        options.radius,
        options.max_within_radius,
        summary.audio_seconds,
        summary.blocks,
        summary.warmup_blocks,
        managed.move_batches,
        managed.restore_batches,
        managed.diagnostics.radius_checks,
        managed.diagnostics.radius_deferred,
        managed.diagnostics.radius_bucket_overflows,
        managed.command_errors,
    );
    print_timing(
        "Timing",
        &mut summary.timing,
        summary.audio_seconds,
        options.budget_us(),
    );
    println!(
        "  timeout_rate={:.3}% ({}/{}), peak_real={}, peak_virtual={}, virtualizations={}, realizations={}",
        managed.timeout_rate,
        summary.timing.deadline_misses,
        summary.timing.count,
        managed.diagnostics.peak_real_voices,
        managed.diagnostics.peak_virtual_voices,
        managed.diagnostics.virtualizations,
        managed.diagnostics.realizations,
    );
    println!(
        "  source_frames_read={}, rendered_voice_blocks={}, dsp_calls={}, peak_sessions={}, peak_ring_payload={} bytes",
        managed.diagnostics.source_frames_read,
        managed.diagnostics.rendered_voice_blocks,
        managed.diagnostics.dsp_calls,
        managed.peak_sessions,
        managed.peak_ring_bytes,
    );
    println!(
        "  callback allocator ops={} (max/callback={}), radius_demotions={}, move_noops={}, restore_misses={}",
        managed.callback_allocs,
        managed.max_callback_allocs,
        managed.radius_demotions,
        managed.move_noops,
        managed.restore_misses,
    );
    println!("{}", summary.memory.report());
    println!(
        "Stats before stop: active={}, peak={}, plays={}, completed={}, stolen={}, rejected={}, dropped={}, clock={} frames",
        summary.stats_before_stop.active_voices,
        summary.stats_before_stop.peak_voices,
        summary.stats_before_stop.total_plays,
        summary.stats_before_stop.completed_voices,
        summary.stats_before_stop.stolen_voices,
        summary.stats_before_stop.rejected_plays,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.sample_position
    );
    println!(
        "Stats after drain: active={}, completed={}, stolen={}, plays={}, clock={} frames",
        summary.stats_after_stop.active_voices,
        summary.stats_after_stop.completed_voices,
        summary.stats_after_stop.stolen_voices,
        summary.stats_after_stop.total_plays,
        summary.stats_after_stop.sample_position
    );
    print_common_checks(summary, options);
}

fn run_steady(options: &Options, seconds: f64) -> Result<RunSummary, String> {
    let (control, mut renderer) = setup_engine(options, options.voices)?;
    if options.binaural {
        control
            .set_binaural(BinauralMode::Parametric)
            .map_err(|e| e.to_string())?;
    }
    if let Some(quality) = options.quality {
        control
            .set_resampling_quality(quality)
            .map_err(|e| e.to_string())?;
    }
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let warmup_blocks = blocks_for_seconds(
        options.warmup_seconds,
        options.sample_rate,
        options.block_size,
    );

    for index in 0..options.voices {
        control
            .play_event_with(
                EVENT_NAME,
                play_options(options, index).with_pitch(options.pitch.unwrap_or(1.)),
            )
            .map_err(|err| format!("play voice {index}: {err}"))?;
    }

    for _ in 0..warmup_blocks {
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        control.maintain();
    }

    let mut memory = MemoryTracker::new();
    memory.start();
    let mut timing = TimingStats::new(true, blocks);
    timing.deadline_ns = (options.budget_us() * 1000.0) as u64;
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);
    let mut command_errors = 0usize;

    for block in 0..blocks {
        command_errors += exercise_features(options, &control, block);
        let start = Instant::now();
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        timing.record(start.elapsed().as_nanos() as u64);
        control.maintain();
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
        }
    }

    let stats_before_stop = control.stats();
    drain_voices(&control, &mut renderer, &mut scratch)?;
    let stats_after_stop = control.stats();
    memory.finish();

    let audio = audio_seconds(blocks, options.block_size, options.sample_rate);
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        command_errors == 0,
        format!("feature command errors = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!(
            "dropped_commands before stop = {}",
            stats_before_stop.dropped_commands
        ),
    );
    checks.check(
        stats_before_stop.active_voices as usize == options.voices,
        format!(
            "active_voices before stop = {}, expected {}",
            stats_before_stop.active_voices, options.voices
        ),
    );
    checks.check(
        stats_before_stop.peak_voices as usize == options.voices,
        format!(
            "peak_voices = {}, expected {}",
            stats_before_stop.peak_voices, options.voices
        ),
    );
    checks.check(
        stats_before_stop.total_plays == options.voices as u64,
        format!(
            "total_plays = {}, expected {}",
            stats_before_stop.total_plays, options.voices
        ),
    );
    checks.check(
        stats_before_stop.stolen_voices == 0,
        format!("stolen_voices = {}", stats_before_stop.stolen_voices),
    );
    checks.check(
        stats_before_stop.rejected_plays == 0,
        format!("rejected_plays = {}", stats_before_stop.rejected_plays),
    );
    check_drain(
        &mut checks,
        &stats_before_stop,
        &stats_after_stop,
        warmup_blocks + blocks,
        options.block_size,
    );

    Ok(RunSummary {
        timing,
        stats_before_stop,
        stats_after_stop,
        memory,
        audio_seconds: audio,
        warmup_blocks,
        blocks,
        block_size: options.block_size,
        sample_rate: options.sample_rate,
        checks,
    })
}

fn run_churn(options: &Options, seconds: f64) -> Result<RunSummary, String> {
    let per_block = options.churn_per_block;
    let lifetime = options.churn_lifetime_blocks.max(1);
    let max_concurrent = per_block.saturating_mul(lifetime);
    if max_concurrent > options.voices {
        return Err(format!(
            "churn requires churn_per_block * churn_lifetime_blocks ({max_concurrent}) <= --voices ({})",
            options.voices
        ));
    }

    let (control, mut renderer) = setup_engine(options, options.voices)?;
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let warmup_blocks = blocks_for_seconds(
        options.warmup_seconds,
        options.sample_rate,
        options.block_size,
    );

    for _ in 0..warmup_blocks {
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        control.maintain();
    }

    let mut memory = MemoryTracker::new();
    memory.start();
    let mut timing = TimingStats::new(true, blocks);
    timing.deadline_ns = (options.budget_us() * 1000.0) as u64;
    let mut pending: VecDeque<Vec<VoiceHandle>> = VecDeque::with_capacity(lifetime + 1);
    let mut expected_plays = 0u64;
    let mut command_errors = 0usize;
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);

    for block in 0..blocks {
        command_errors += exercise_features(options, &control, block);
        if pending.len() >= lifetime
            && let Some(handles) = pending.pop_front()
        {
            for handle in handles {
                if control.stop(handle).is_err() {
                    command_errors += 1;
                }
            }
        }
        let mut handles = Vec::with_capacity(per_block);
        for index in 0..per_block {
            let voice_index = block * per_block + index;
            match control.play_event_with(EVENT_NAME, play_options(options, voice_index)) {
                Ok(handle) => {
                    handles.push(handle);
                    expected_plays += 1;
                }
                Err(_) => command_errors += 1,
            }
        }
        pending.push_back(handles);

        let start = Instant::now();
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        timing.record(start.elapsed().as_nanos() as u64);
        control.maintain();
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
            let _ = control.stats();
        }
    }

    let stats_before_stop = control.stats();
    drain_voices(&control, &mut renderer, &mut scratch)?;
    let stats_after_stop = control.stats();
    memory.finish();

    let audio = audio_seconds(blocks, options.block_size, options.sample_rate);
    let expected_active = options.churn_per_block * blocks.min(lifetime);
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        command_errors == 0,
        format!("command errors during churn = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!(
            "dropped_commands before stop = {}",
            stats_before_stop.dropped_commands
        ),
    );
    checks.check(
        stats_before_stop.rejected_plays == 0,
        format!("rejected_plays = {}", stats_before_stop.rejected_plays),
    );
    checks.check(
        stats_before_stop.stolen_voices == 0,
        format!("stolen_voices = {}", stats_before_stop.stolen_voices),
    );
    checks.check(
        stats_before_stop.active_voices as usize == expected_active,
        format!(
            "active_voices before stop = {}, expected {}",
            stats_before_stop.active_voices, expected_active
        ),
    );
    checks.check(
        stats_before_stop.peak_voices as usize >= expected_active,
        format!(
            "peak_voices = {}, expected >= {}",
            stats_before_stop.peak_voices, expected_active
        ),
    );
    checks.check(
        stats_before_stop.peak_voices as usize <= options.voices,
        format!(
            "peak_voices = {}, expected <= {}",
            stats_before_stop.peak_voices, options.voices
        ),
    );
    checks.check(
        stats_before_stop.total_plays == expected_plays,
        format!(
            "total_plays = {}, expected {}",
            stats_before_stop.total_plays, expected_plays
        ),
    );
    check_drain(
        &mut checks,
        &stats_before_stop,
        &stats_after_stop,
        warmup_blocks + blocks,
        options.block_size,
    );

    Ok(RunSummary {
        timing,
        stats_before_stop,
        stats_after_stop,
        memory,
        audio_seconds: audio,
        warmup_blocks,
        blocks,
        block_size: options.block_size,
        sample_rate: options.sample_rate,
        checks,
    })
}

struct LogicSummary {
    summary: RunSummary,
    object_updates: TimingStats,
    schedule_burst: TimingStats,
    tick_logic: TimingStats,
    peak_pending_commands: u64,
    object_update_batches: u64,
    scheduled_instances: u64,
}

fn run_logic(options: &Options, seconds: f64) -> Result<LogicSummary, String> {
    let burst = options.schedule_burst;
    if burst.saturating_mul(4) > options.voices {
        return Err(format!(
            "logic mode requires schedule_burst * 4 ({}) <= --voices ({})",
            burst.saturating_mul(4),
            options.voices
        ));
    }

    let (control, mut renderer) = setup_engine(options, options.voices)?;
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let warmup_blocks = blocks_for_seconds(
        options.warmup_seconds,
        options.sample_rate,
        options.block_size,
    );

    let mut objects = Vec::with_capacity(options.objects);
    for index in 0..options.objects {
        let object = control
            .create_audio_object()
            .map_err(|err| format!("create audio object {index}: {err}"))?;
        objects.push(object);
    }

    let clip_frames = (options.block_size * 2).max(1);
    let buffer = AudioBuffer::from_planar(
        CHANNELS,
        clip_frames,
        vec![0.02_f32; clip_frames * CHANNELS as usize],
    );
    let scheduled_asset_id = control
        .register_asset_buffer(Some("logic_one_shot".into()), buffer, options.sample_rate)
        .map_err(|err| format!("register scheduled asset: {err}"))?;
    let scheduled_asset = control
        .asset(scheduled_asset_id)
        .ok_or_else(|| "registered scheduled asset missing".to_string())?;
    control
        .register_event(
            EventDefinition::new(SCHEDULED_EVENT_NAME, BusId::MASTER)
                .with_clip(ClipDefinition::new(scheduled_asset))
                .with_parameter_mapping(ParameterMapping::new(
                    "BenchDensity",
                    VoiceParameterTarget::Gain,
                    0.,
                    1.,
                    0.8,
                    1.,
                ))
                .with_fades(0.0, 0.0)
                .with_priority(128),
        )
        .map_err(|err| format!("register scheduled event: {err}"))?;

    let mut command_errors = 0usize;
    for block in 0..warmup_blocks {
        let value = (block % 16) as f32 / 15.0;
        if control
            .set_object_parameter(objects[0], "BenchDensity", value)
            .is_err()
        {
            command_errors += 1;
        }
        control.tick_logic();
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        control.maintain();
    }

    let mut memory = MemoryTracker::new();
    memory.start();
    let mut timing = TimingStats::new(true, blocks);
    timing.deadline_ns = (options.budget_us() * 1000.0) as u64;
    let mut object_updates = TimingStats::new(true, blocks);
    let mut schedule_burst = TimingStats::new(true, blocks);
    let mut tick_logic = TimingStats::new(true, blocks);
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);
    let mut peak_pending_commands = 0u64;
    let mut object_update_batches = 0u64;
    let mut scheduled_instances = 0u64;

    for block in 0..blocks {
        let start = Instant::now();
        for (index, object) in objects.iter().enumerate() {
            let value = ((block + index) % 16) as f32 / 15.0;
            if control
                .set_object_parameter(*object, "BenchDensity", value)
                .is_err()
            {
                command_errors += 1;
            }
            let surface = if (block + index) % 2 == 0 {
                "Metal"
            } else {
                "Wood"
            };
            if control
                .set_object_selector(*object, "BenchSurface", surface)
                .is_err()
            {
                command_errors += 1;
            }
            let bias = (((block + index) % 3) as i16 - 1) * 8;
            if control.set_object_importance(*object, bias).is_err() {
                command_errors += 1;
            }
        }
        object_updates.record(start.elapsed().as_nanos() as u64);
        object_update_batches += 1;

        let start = Instant::now();
        let at = control.sample_position() + (options.block_size as u64 * 2);
        for index in 0..burst {
            let object = objects[(block * burst + index) % objects.len()];
            let parameters = EventParameters::default()
                .with_parameter("BenchDensity", (index % 16) as f32 / 15.0);
            match control.schedule_instance(
                SCHEDULED_EVENT_NAME,
                object,
                parameters,
                at,
                LatePolicy::PlayImmediately,
            ) {
                Ok(_) => scheduled_instances += 1,
                Err(_) => command_errors += 1,
            }
        }
        schedule_burst.record(start.elapsed().as_nanos() as u64);
        peak_pending_commands = peak_pending_commands.max(control.stats().pending_commands);

        let start = Instant::now();
        control.tick_logic();
        tick_logic.record(start.elapsed().as_nanos() as u64);

        let start = Instant::now();
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        timing.record(start.elapsed().as_nanos() as u64);
        control.maintain();
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
        }
    }

    let stats_before_stop = control.stats();
    drain_voices(&control, &mut renderer, &mut scratch)?;
    let stats_after_stop = control.stats();
    memory.finish();

    let audio = audio_seconds(blocks, options.block_size, options.sample_rate);
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        command_errors == 0,
        format!("logic command errors = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!(
            "dropped_commands before stop = {}",
            stats_before_stop.dropped_commands
        ),
    );
    checks.check(
        stats_after_stop.pending_commands == 0,
        format!(
            "pending_commands after drain = {}",
            stats_after_stop.pending_commands
        ),
    );
    checks.check(
        scheduled_instances > 0 && stats_before_stop.total_plays > 0,
        format!(
            "scheduled_instances = {scheduled_instances}, total_plays = {}",
            stats_before_stop.total_plays
        ),
    );
    checks.check(
        peak_pending_commands > 0,
        "pending command backlog was never observed",
    );
    check_drain(
        &mut checks,
        &stats_before_stop,
        &stats_after_stop,
        warmup_blocks + blocks,
        options.block_size,
    );

    Ok(LogicSummary {
        summary: RunSummary {
            timing,
            stats_before_stop,
            stats_after_stop,
            memory,
            audio_seconds: audio,
            warmup_blocks,
            blocks,
            block_size: options.block_size,
            sample_rate: options.sample_rate,
            checks,
        },
        object_updates,
        schedule_burst,
        tick_logic,
        peak_pending_commands,
        object_update_batches,
        scheduled_instances,
    })
}

fn run_long(options: &Options, minutes: f64) -> Result<RunSummary, String> {
    let seconds = minutes * 60.0;
    let (control, mut renderer) = setup_engine(options, options.voices)?;
    let mut scratch = vec![0.0_f32; options.block_size * CHANNELS as usize];
    let blocks = blocks_for_seconds(seconds, options.sample_rate, options.block_size);
    let warmup_blocks = blocks_for_seconds(
        options.warmup_seconds,
        options.sample_rate,
        options.block_size,
    );

    let mut handles: VecDeque<VoiceHandle> = VecDeque::with_capacity(options.voices);
    for index in 0..options.voices {
        let handle = control
            .play_event_with(EVENT_NAME, play_options(options, index))
            .map_err(|err| format!("play voice {index}: {err}"))?;
        handles.push_back(handle);
    }

    for _ in 0..warmup_blocks {
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        control.maintain();
    }

    let mut memory = MemoryTracker::new();
    memory.start();
    let mut timing = TimingStats::realtime(options);
    let mut expected_plays = options.voices as u64;
    let mut replacements = 0u64;
    let mut command_errors = 0usize;
    let replace_interval = blocks_for_seconds(1.0, options.sample_rate, options.block_size).max(1);
    let sample_interval = blocks_for_seconds(5.0, options.sample_rate, options.block_size).max(1);

    for block in 0..blocks {
        command_errors += exercise_features(options, &control, block);
        if block > 0 && block % replace_interval == 0 {
            if let Some(old) = handles.pop_front()
                && control.stop_immediately(old).is_err()
            {
                command_errors += 1;
            }
            let voice_index = (options.voices + replacements as usize) % 128;
            match control.play_event_with(EVENT_NAME, play_options(options, voice_index)) {
                Ok(handle) => {
                    handles.push_back(handle);
                    expected_plays += 1;
                    replacements += 1;
                }
                Err(_) => command_errors += 1,
            }
        }

        let start = Instant::now();
        renderer.render_interleaved(&mut scratch);
        black_box(&scratch[..]);
        timing.record(start.elapsed().as_nanos() as u64);
        control.maintain();
        if block > 0 && block % sample_interval == 0 {
            memory.sample();
            let _ = control.stats();
        }
    }

    let stats_before_stop = control.stats();
    drain_voices(&control, &mut renderer, &mut scratch)?;
    let stats_after_stop = control.stats();
    memory.finish();

    let audio = audio_seconds(blocks, options.block_size, options.sample_rate);
    let mut checks = Checks::new();
    check_runtime_budget(&mut checks, &timing, &memory, options.max_rss_growth_mb);
    checks.check(
        command_errors == 0,
        format!("command errors during long run = {command_errors}"),
    );
    checks.check(
        stats_before_stop.dropped_commands == 0,
        format!(
            "dropped_commands before stop = {}",
            stats_before_stop.dropped_commands
        ),
    );
    checks.check(
        stats_before_stop.rejected_plays == 0,
        format!("rejected_plays = {}", stats_before_stop.rejected_plays),
    );
    checks.check(
        stats_before_stop.stolen_voices == 0,
        format!("stolen_voices = {}", stats_before_stop.stolen_voices),
    );
    checks.check(
        stats_before_stop.active_voices as usize == options.voices,
        format!(
            "active_voices before stop = {}, expected {}",
            stats_before_stop.active_voices, options.voices
        ),
    );
    checks.check(
        stats_before_stop.peak_voices as usize == options.voices,
        format!(
            "peak_voices = {}, expected {}",
            stats_before_stop.peak_voices, options.voices
        ),
    );
    checks.check(
        stats_before_stop.total_plays == expected_plays,
        format!(
            "total_plays = {}, expected {}",
            stats_before_stop.total_plays, expected_plays
        ),
    );
    check_drain(
        &mut checks,
        &stats_before_stop,
        &stats_after_stop,
        warmup_blocks + blocks,
        options.block_size,
    );
    if let Some(half_growth) = memory.half_avg_growth_kb() {
        let limit = options.max_rss_growth_mb * 1024.0;
        checks.check(
            half_growth <= limit,
            format!(
                "RSS second-half average grew by {:.1} MB (limit {:.1} MB)",
                half_growth / 1024.0,
                options.max_rss_growth_mb
            ),
        );
    }

    Ok(RunSummary {
        timing,
        stats_before_stop,
        stats_after_stop,
        memory,
        audio_seconds: audio,
        warmup_blocks,
        blocks,
        block_size: options.block_size,
        sample_rate: options.sample_rate,
        checks,
    })
}

fn check_drain(
    checks: &mut Checks,
    stats_before_stop: &EngineStats,
    stats_after_stop: &EngineStats,
    rendered_blocks: usize,
    block_size: usize,
) {
    let expected_before = (rendered_blocks * block_size) as u64;
    let expected_plays = stats_before_stop.total_plays;
    checks.check(
        stats_before_stop.sample_position == expected_before,
        format!(
            "sample_position before stop = {}, expected {}",
            stats_before_stop.sample_position, expected_before
        ),
    );
    checks.check(
        stats_after_stop.active_voices == 0,
        format!(
            "active_voices after drain = {}",
            stats_after_stop.active_voices
        ),
    );
    checks.check(
        stats_after_stop.completed_voices + stats_after_stop.stolen_voices
            == stats_after_stop.total_plays,
        format!(
            "completed({}) + stolen({}) != total_plays({})",
            stats_after_stop.completed_voices,
            stats_after_stop.stolen_voices,
            stats_after_stop.total_plays
        ),
    );
    checks.check(
        stats_after_stop.total_plays == expected_plays,
        format!(
            "total_plays after drain = {}, expected {}",
            stats_after_stop.total_plays, expected_plays
        ),
    );
    let expected_after = expected_before + (DRAIN_BLOCKS * block_size) as u64;
    checks.check(
        stats_after_stop.sample_position == expected_after,
        format!(
            "sample_position after drain = {}, expected {}",
            stats_after_stop.sample_position, expected_after
        ),
    );
    checks.check(
        stats_after_stop.dropped_commands == 0,
        format!(
            "dropped_commands after drain = {}",
            stats_after_stop.dropped_commands
        ),
    );
}

fn drain_voices(
    control: &EngineControl,
    renderer: &mut EngineRenderer,
    scratch: &mut [f32],
) -> Result<(), String> {
    control
        .stop_all_with_fade(0.0)
        .map_err(|err| format!("stop_all_with_fade: {err}"))?;
    for _ in 0..DRAIN_BLOCKS {
        renderer.render_interleaved(scratch);
        black_box(&scratch[..]);
        control.maintain();
    }
    Ok(())
}

fn print_timing(label: &str, timing: &mut TimingStats, audio_seconds: f64, budget_us: f64) {
    println!(
        "Deadline misses: {}/{} (PASS allows at most 1% host scheduling outliers)",
        timing.deadline_misses, timing.count
    );
    let render_seconds = timing.render_seconds();
    let rtf = if render_seconds > 0.0 {
        audio_seconds / render_seconds
    } else {
        0.0
    };
    let avg = timing.avg_us();
    let load = if budget_us > 0.0 {
        avg / budget_us * 100.0
    } else {
        0.0
    };
    if let Some((p50, p95, p99)) = timing.percentiles_us() {
        println!("{label}:");
        println!(
            "  render: {:.2} ms total, RTF {:.2}x, block avg {:.1} us, p50 {:.1} us, p95 {:.1} us, p99 {:.1} us, max {:.1} us",
            render_seconds * 1000.0,
            rtf,
            avg,
            p50,
            p95,
            p99,
            timing.max_us()
        );
    } else {
        println!(
            "  render: {:.2} ms total, RTF {:.2}x, block avg {:.1} us, min {:.1} us, max {:.1} us",
            render_seconds * 1000.0,
            rtf,
            avg,
            timing.min_us(),
            timing.max_us()
        );
    }
    println!(
        "  budget: {:.1} us/block, average audio-thread load {:.1}% of one core",
        budget_us, load
    );
}

fn check_runtime_budget(
    checks: &mut Checks,
    timing: &TimingStats,
    memory: &MemoryTracker,
    max_rss_growth_mb: f64,
) {
    checks.check(
        timing.deadline_misses.saturating_mul(100) <= timing.count,
        format!(
            "deadline misses {}/{} exceed 1%",
            timing.deadline_misses, timing.count
        ),
    );
    if let Some(growth) = memory.growth_kb() {
        checks.check(
            growth <= (max_rss_growth_mb * 1024.) as i64,
            format!(
                "RSS growth {} exceeds limit {max_rss_growth_mb:.1} MB",
                format_signed_kb(growth)
            ),
        );
    } else {
        checks.check(
            false,
            "RSS measurement incomplete; memory validation failed",
        );
    }
}

fn print_common_checks(summary: &RunSummary, options: &Options) {
    summary.checks.print(options.no_assert);
}

fn print_steady_summary(options: &Options, summary: &mut RunSummary, label: &str) {
    println!();
    println!(
        "=== {label} ===\n  sample_rate={} Hz, block={} (budget {:.1} us), voices={}, pitch={}, quality={:?}, spatial={}, binaural={}, effects={}\n  audio={:.3}s ({} blocks, warmup {} blocks), start voices={}",
        options.sample_rate,
        options.block_size,
        options.budget_us(),
        options.voices,
        options.pitch.unwrap_or(1.),
        options.quality.unwrap_or_default(),
        options.spatial,
        options.binaural,
        options.effects,
        summary.audio_seconds,
        summary.blocks,
        summary.warmup_blocks,
        options.voices
    );
    print_timing(
        "Timing",
        &mut summary.timing,
        summary.audio_seconds,
        options.budget_us(),
    );
    println!("{}", summary.memory.report());
    println!(
        "Stats before stop: active={}, peak={}, plays={}, completed={}, stolen={}, rejected={}, dropped={}, clock={} frames",
        summary.stats_before_stop.active_voices,
        summary.stats_before_stop.peak_voices,
        summary.stats_before_stop.total_plays,
        summary.stats_before_stop.completed_voices,
        summary.stats_before_stop.stolen_voices,
        summary.stats_before_stop.rejected_plays,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.sample_position
    );
    println!(
        "Stats after drain: active={}, completed={}, stolen={}, plays={}, clock={} frames",
        summary.stats_after_stop.active_voices,
        summary.stats_after_stop.completed_voices,
        summary.stats_after_stop.stolen_voices,
        summary.stats_after_stop.total_plays,
        summary.stats_after_stop.sample_position
    );
    print_common_checks(summary, options);
}

fn print_churn_summary(options: &Options, summary: &mut RunSummary) {
    println!();
    println!(
        "=== churn ===\n  sample_rate={} Hz, block={} (budget {:.1} us), voices={}, spatial={}, effects={}\n  audio={:.3}s ({} blocks, warmup {} blocks), churn={} plays/block, lifetime={} blocks",
        options.sample_rate,
        options.block_size,
        options.budget_us(),
        options.voices,
        options.spatial,
        options.effects,
        summary.audio_seconds,
        summary.blocks,
        summary.warmup_blocks,
        options.churn_per_block,
        options.churn_lifetime_blocks
    );
    print_timing(
        "Timing",
        &mut summary.timing,
        summary.audio_seconds,
        options.budget_us(),
    );
    println!("{}", summary.memory.report());
    println!(
        "Stats before stop: active={}, peak={}, plays={}, completed={}, stolen={}, rejected={}, dropped={}, clock={} frames",
        summary.stats_before_stop.active_voices,
        summary.stats_before_stop.peak_voices,
        summary.stats_before_stop.total_plays,
        summary.stats_before_stop.completed_voices,
        summary.stats_before_stop.stolen_voices,
        summary.stats_before_stop.rejected_plays,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.sample_position
    );
    println!(
        "Stats after drain: active={}, completed={}, stolen={}, plays={}, clock={} frames",
        summary.stats_after_stop.active_voices,
        summary.stats_after_stop.completed_voices,
        summary.stats_after_stop.stolen_voices,
        summary.stats_after_stop.total_plays,
        summary.stats_after_stop.sample_position
    );
    print_common_checks(summary, options);
}

fn print_long_summary(options: &Options, summary: &mut RunSummary) {
    println!();
    println!(
        "=== long ===\n  sample_rate={} Hz, block={} (budget {:.1} us), voices={}, spatial={}, effects={}\n  audio={:.3}s ({:.3} min, {} blocks, warmup {} blocks), replace 1 voice per audio second",
        options.sample_rate,
        options.block_size,
        options.budget_us(),
        options.voices,
        options.spatial,
        options.effects,
        summary.audio_seconds,
        summary.audio_seconds / 60.0,
        summary.blocks,
        summary.warmup_blocks
    );
    println!(
        "  voice replacements: {}",
        summary
            .stats_before_stop
            .total_plays
            .saturating_sub(options.voices as u64)
    );
    print_timing(
        "Timing",
        &mut summary.timing,
        summary.audio_seconds,
        options.budget_us(),
    );
    println!("{}", summary.memory.report());
    if let Some(half) = summary.memory.half_avg_growth_kb() {
        println!("RSS half-average growth: {}", format_signed_kb(half as i64));
    }
    println!(
        "Stats before stop: active={}, peak={}, plays={}, completed={}, stolen={}, rejected={}, dropped={}, clock={} frames",
        summary.stats_before_stop.active_voices,
        summary.stats_before_stop.peak_voices,
        summary.stats_before_stop.total_plays,
        summary.stats_before_stop.completed_voices,
        summary.stats_before_stop.stolen_voices,
        summary.stats_before_stop.rejected_plays,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.sample_position
    );
    println!(
        "Stats after drain: active={}, completed={}, stolen={}, plays={}, clock={} frames",
        summary.stats_after_stop.active_voices,
        summary.stats_after_stop.completed_voices,
        summary.stats_after_stop.stolen_voices,
        summary.stats_after_stop.total_plays,
        summary.stats_after_stop.sample_position
    );
    print_common_checks(summary, options);
}

fn print_phase(label: &str, timing: &mut TimingStats, batches: u64) {
    let (p50, p95, p99) = timing.percentiles_us().unwrap_or((0.0, 0.0, 0.0));
    println!(
        "  {label}: {batches} batches, {:.2} ms total, avg {:.1} us, p50 {:.1} us, p95 {:.1} us, p99 {:.1} us, max {:.1} us",
        timing.render_seconds() * 1000.0,
        timing.avg_us(),
        p50,
        p95,
        p99,
        timing.max_us()
    );
}

fn print_logic_summary(options: &Options, logic: &mut LogicSummary) {
    let summary = &mut logic.summary;
    println!();
    println!(
        "=== logic ===\n  sample_rate={} Hz, block={} (budget {:.1} us), voices={}, objects={}, schedule_burst={}\n  audio={:.3}s ({} blocks, warmup {} blocks), scheduled instances={}",
        options.sample_rate,
        options.block_size,
        options.budget_us(),
        options.voices,
        options.objects,
        options.schedule_burst,
        summary.audio_seconds,
        summary.blocks,
        summary.warmup_blocks,
        logic.scheduled_instances
    );
    print_timing(
        "Timing",
        &mut summary.timing,
        summary.audio_seconds,
        options.budget_us(),
    );
    print_phase(
        "control object updates",
        &mut logic.object_updates,
        logic.object_update_batches,
    );
    print_phase(
        "control schedule bursts",
        &mut logic.schedule_burst,
        logic.object_update_batches,
    );
    print_phase(
        "tick_logic",
        &mut logic.tick_logic,
        logic.object_update_batches,
    );
    println!(
        "  command backlog: peak pending={}, dropped={}, processed={}",
        logic.peak_pending_commands,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.commands_processed
    );
    println!("{}", summary.memory.report());
    println!(
        "Stats before stop: active={}, peak={}, plays={}, completed={}, stolen={}, rejected={}, dropped={}, clock={} frames",
        summary.stats_before_stop.active_voices,
        summary.stats_before_stop.peak_voices,
        summary.stats_before_stop.total_plays,
        summary.stats_before_stop.completed_voices,
        summary.stats_before_stop.stolen_voices,
        summary.stats_before_stop.rejected_plays,
        summary.stats_before_stop.dropped_commands,
        summary.stats_before_stop.sample_position
    );
    println!(
        "Stats after drain: active={}, completed={}, stolen={}, plays={}, clock={} frames",
        summary.stats_after_stop.active_voices,
        summary.stats_after_stop.completed_voices,
        summary.stats_after_stop.stolen_voices,
        summary.stats_after_stop.total_plays,
        summary.stats_after_stop.sample_position
    );
    print_common_checks(summary, options);
}

struct MatrixRow {
    rate: u32,
    block: usize,
    voices: usize,
    rtf: f64,
    avg_us: f64,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    budget_us: f64,
    load_pct: f64,
    peak: u32,
    dropped: u64,
    status: String,
}

fn run_matrix(options: &Options) -> Result<bool, String> {
    let seconds = options.resolved_seconds();
    let rates = [44_100u32, 48_000, 192_000];
    let blocks = [64usize, 128, 256, 512];
    let voices = [100usize, 256, 512];
    let mut rows = Vec::new();
    let mut all_passed = true;

    for &rate in &rates {
        for &block in &blocks {
            for &voice_count in &voices {
                let mut cell = options.clone();
                cell.mode = Mode::Steady;
                cell.voices = voice_count;
                cell.block_size = block;
                cell.sample_rate = rate;
                cell.seconds = Some(seconds);
                match run_steady(&cell, seconds) {
                    Ok(mut summary) => {
                        let passed = summary.checks.passed();
                        if !passed {
                            all_passed = false;
                            eprintln!("FAIL rate={rate} block={block} voices={voice_count}:");
                            summary.checks.print(options.no_assert);
                        }
                        let (p50, p95, p99) =
                            summary.timing.percentiles_us().unwrap_or((0.0, 0.0, 0.0));
                        let budget_us = block as f64 / rate as f64 * 1_000_000.0;
                        rows.push(MatrixRow {
                            rate,
                            block,
                            voices: voice_count,
                            rtf: summary.rtf(),
                            avg_us: summary.timing.avg_us(),
                            p50_us: p50,
                            p95_us: p95,
                            p99_us: p99,
                            budget_us,
                            load_pct: summary.load_percent(),
                            peak: summary.stats_before_stop.peak_voices,
                            dropped: summary.stats_before_stop.dropped_commands,
                            status: if passed {
                                "PASS".to_string()
                            } else if options.no_assert {
                                "FAIL*".to_string()
                            } else {
                                "FAIL".to_string()
                            },
                        });
                    }
                    Err(err) => {
                        all_passed = false;
                        eprintln!("ERROR rate={rate} block={block} voices={voice_count}: {err}");
                        rows.push(MatrixRow {
                            rate,
                            block,
                            voices: voice_count,
                            rtf: 0.0,
                            avg_us: 0.0,
                            p50_us: 0.0,
                            p95_us: 0.0,
                            p99_us: 0.0,
                            budget_us: block as f64 / rate as f64 * 1_000_000.0,
                            load_pct: 0.0,
                            peak: 0,
                            dropped: 0,
                            status: "ERROR".to_string(),
                        });
                    }
                }
            }
        }
    }

    print_matrix_table(&rows, options.markdown, seconds);
    Ok(all_passed || options.no_assert)
}

fn print_matrix_table(rows: &[MatrixRow], markdown: bool, seconds: f64) {
    if markdown {
        println!(
            "| Rate (Hz) | Block | Voices | RTF | Avg (us) | p50 (us) | p95 (us) | p99 (us) | Budget (us) | Load % | Peak V | Dropped | Status |"
        );
        println!(
            "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |"
        );
        for row in rows {
            println!(
                "| {} | {} | {} | {:.2} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} | {} |",
                row.rate,
                row.block,
                row.voices,
                row.rtf,
                row.avg_us,
                row.p50_us,
                row.p95_us,
                row.p99_us,
                row.budget_us,
                row.load_pct,
                row.peak,
                row.dropped,
                row.status
            );
        }
    } else {
        println!();
        println!("=== matrix (audio seconds per cell: {seconds:.2}) ===");
        println!(
            "{:>9} {:>6} {:>6} {:>7} {:>9} {:>9} {:>9} {:>9} {:>10} {:>7} {:>6} {:>7} {:>7}",
            "Rate",
            "Block",
            "Voices",
            "RTF",
            "Avg(us)",
            "p50(us)",
            "p95(us)",
            "p99(us)",
            "Budget(us)",
            "Load%",
            "Peak",
            "Dropped",
            "Status"
        );
        for row in rows {
            println!(
                "{:>9} {:>6} {:>6} {:>7.2} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>10.1} {:>7.1} {:>6} {:>7} {:>7}",
                row.rate,
                row.block,
                row.voices,
                row.rtf,
                row.avg_us,
                row.p50_us,
                row.p95_us,
                row.p99_us,
                row.budget_us,
                row.load_pct,
                row.peak,
                row.dropped,
                row.status
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_budget_enforces_both_rss_and_deadline_limits() {
        let mut timing = TimingStats::realtime(&Options::default());
        let mut memory = MemoryTracker::new();
        memory.start_kb = Some(100);
        memory.end_kb = Some(1124);
        let passes = |stats: &TimingStats, max_mb| {
            let mut checks = Checks::new();
            check_runtime_budget(&mut checks, stats, &memory, max_mb);
            checks.passed()
        };
        for _ in 0..99 {
            timing.record(timing.deadline_ns);
        }
        timing.record(timing.deadline_ns + 1);
        assert!(passes(&timing, 1.0));
        assert!(!passes(&timing, 0.5));
        timing.record(timing.deadline_ns + 1);
        assert!(!passes(&timing, 1.0));
    }

    #[test]
    fn missing_intermediate_rss_sample_invalidates_measurement() {
        let mut memory = MemoryTracker::new();
        memory.start_kb = Some(100);
        memory.record(Some(100));
        memory.record(None);
        memory.record(Some(110));
        memory.end_kb = Some(110);
        assert_eq!(memory.growth_kb(), None);
    }

    #[test]
    fn timing_percentiles_and_summary() {
        let mut timing = TimingStats::new(true, 100);
        for i in 0..100u64 {
            timing.record(i * 1_000);
        }
        let (p50, p95, p99) = timing.percentiles_us().unwrap();
        assert_eq!(p50, 50.0);
        assert_eq!(p95, 94.0);
        assert_eq!(p99, 98.0);
        assert!((timing.avg_us() - 49.5).abs() < 1e-9);
        assert_eq!(timing.min_us(), 0.0);
        assert!((timing.max_us() - 99.0).abs() < 1e-9);
    }

    #[test]
    fn timing_without_samples_tracks_mean_and_extremes() {
        let mut timing = TimingStats::new(false, 0);
        timing.record(1_000);
        timing.record(3_000);
        assert!(timing.percentiles_us().is_none());
        assert!((timing.avg_us() - 2.0).abs() < 1e-9);
        assert!((timing.min_us() - 1.0).abs() < 1e-9);
        assert!((timing.max_us() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn parses_cli_options_and_defaults() {
        let defaults = Options::default();
        assert_eq!(defaults.mode, Mode::Steady);
        assert_eq!(defaults.voices, 256);
        assert_eq!(defaults.resolved_seconds(), 5.0);
        let headphones = parse_args_from(vec!["--binaural".into()]).unwrap();
        assert!(headphones.spatial && headphones.binaural);
        assert!(
            parse_args_from(vec!["--mode".into(), "stream".into(), "--binaural".into()]).is_err()
        );
        assert_eq!(
            parse_args_from(vec!["--quality".into(), "high".into()])
                .unwrap()
                .quality,
            Some(ResamplingQuality::High)
        );
        assert!(parse_args_from(vec!["--quality".into(), "invalid".into()]).is_err());
        assert!(
            parse_args_from(vec![
                "--quality".into(),
                "linear".into(),
                "--mode".into(),
                "stream".into()
            ])
            .is_err()
        );
        assert_eq!(
            parse_args_from(vec!["--pitch".into(), "1.25".into()])
                .unwrap()
                .pitch,
            Some(1.25)
        );
        for rate in ["0", "NaN", "inf", "16.1"] {
            assert!(parse_args_from(vec!["--pitch".into(), rate.into()]).is_err());
        }
        assert!(
            parse_args_from(vec![
                "--pitch".into(),
                "2".into(),
                "--mode".into(),
                "stream".into()
            ])
            .is_err()
        );

        let parsed = parse_args_from(vec![
            "--mode".into(),
            "churn".into(),
            "--voices".into(),
            "128".into(),
            "--block-size".into(),
            "64".into(),
            "--sample-rate".into(),
            "192000".into(),
            "--seconds".into(),
            "12.5".into(),
            "--spatial".into(),
            "--effects".into(),
        ])
        .unwrap();
        assert_eq!(parsed.mode, Mode::Churn);
        assert_eq!(parsed.voices, 128);
        assert_eq!(parsed.block_size, 64);
        assert_eq!(parsed.sample_rate, 192_000);
        assert_eq!(parsed.seconds, Some(12.5));
        assert!(parsed.spatial);
        assert!(parsed.effects);
    }

    #[test]
    fn logic_mode_options_and_seconds_default() {
        let options = Options {
            mode: Mode::Logic,
            ..Options::default()
        };
        assert_eq!(options.resolved_seconds(), 5.0);
        let parsed = parse_args_from(vec![
            "--mode".into(),
            "logic".into(),
            "--objects".into(),
            "32".into(),
            "--schedule-burst".into(),
            "16".into(),
        ])
        .unwrap();
        assert_eq!(parsed.mode, Mode::Logic);
        assert_eq!(parsed.objects, 32);
        assert_eq!(parsed.schedule_burst, 16);
    }

    #[test]
    fn virtual_and_managed_cli_options() {
        let parsed = parse_args_from(vec![
            "--mode".into(),
            "virtual".into(),
            "--voices".into(),
            "32".into(),
            "--real-voices".into(),
            "8".into(),
            "--cycle-seconds".into(),
            "4".into(),
            "--seconds".into(),
            "120".into(),
        ])
        .unwrap();
        assert_eq!(parsed.mode, Mode::Virtual);
        assert_eq!(parsed.real_voices, Some(8));
        assert_eq!(parsed.cycle_seconds, 4.0);
        let parsed = parse_args_from(vec![
            "--mode".into(),
            "managed".into(),
            "--radius".into(),
            "10".into(),
            "--max-within-radius".into(),
            "3".into(),
        ])
        .unwrap();
        assert_eq!(parsed.mode, Mode::Managed);
        assert_eq!(parsed.radius, 10.0);
        assert_eq!(parsed.max_within_radius, 3);
        assert!(parse_args_from(vec!["--cycle-seconds".into(), "0".into()]).is_err());
        assert!(parse_args_from(vec!["--radius".into(), "-1".into()]).is_err());
    }

    #[test]
    fn managed_move_batches_toggle_the_same_emitters() {
        assert_eq!(managed_move_plan(0, 16, 1024), (0, true));
        assert_eq!(managed_move_plan(1, 16, 1024), (0, false));
        assert_eq!(managed_move_plan(2, 16, 1024), (16, true));
        assert_eq!(managed_move_plan(3, 16, 1024), (16, false));
        assert_eq!(managed_move_plan(128, 16, 1024), (0, true));
        assert_eq!(managed_move_plan(129, 16, 1024), (0, false));
        assert_eq!(managed_move_plan(0, 4, 4), (0, true));
        assert_eq!(managed_move_plan(1, 4, 4), (0, false));
    }

    #[test]
    fn matrix_seconds_default_and_invalid_flags() {
        let options = Options {
            mode: Mode::Matrix,
            ..Options::default()
        };
        assert_eq!(options.resolved_seconds(), 2.0);
        assert!(parse_args_from(vec!["--voices".into(), "0".into()]).is_err());
        assert!(parse_args_from(vec!["--sample-rate".into(), "100".into()]).is_err());
        assert!(parse_args_from(vec!["--mode".into(), "nope".into()]).is_err());
    }
}
