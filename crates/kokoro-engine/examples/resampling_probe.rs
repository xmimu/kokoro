//! Offline reference sweep and host-side timing probe. No device or external files.
use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineControl, EventDefinition, LoopMode, ParameterMapping,
    ResamplingQuality, VoiceParameterTarget, create_engine,
};
use kokoro_types::{AudioBuffer, BusId};
use std::{f64::consts::TAU, time::Instant};

const RATES: [f32; 16] = [
    0.25, 0.5, 0.75, 1., 1.0625, 1.25, 1.5, 1.75, 2., 2.375, 3., 4., 6., 8., 12.125, 16.,
];
const MODES: [ResamplingQuality; 3] = [
    ResamplingQuality::Linear,
    ResamplingQuality::Balanced,
    ResamplingQuality::High,
];
const N: usize = 2048;
const GUARD: usize = 256;
const BLOCK: usize = 256;

fn register(c: &EngineControl, samples: Vec<f32>, channels: u16, mode: LoopMode) {
    let frames = samples.len() / channels as usize;
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(channels, frames, samples),
            48_000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("probe", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(mode)
            .with_fades(0., 0.),
    )
    .unwrap();
}

fn db(x: f64) -> f64 {
    20. * x.max(1e-9).log10()
}

// Integrate the energy not explained by the fundamental, including images.
// Each sinusoid completes an integer number of cycles in the output window.
fn tone<const LEN: usize>(
    rate: f32,
    mode: ResamplingQuality,
    bin: usize,
    stop: bool,
) -> (f64, f64) {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let omega = TAU * bin as f64 / LEN as f64;
    let step = omega / f64::from(rate);
    let len = ((LEN + GUARD * 2) as f64 * f64::from(rate)) as usize;
    let wave = (0..len)
        .map(|i| (i as f64 * step + 0.41).sin() as f32)
        .collect();
    register(&c, wave, 1, LoopMode::Once);
    c.set_resampling_quality(mode).unwrap();
    let h = c.play_event("probe").unwrap();
    c.set_voice_pitch(h, rate).unwrap();
    let mut out = AudioBuffer::new(2, LEN + GUARD * 2);
    r.render_planar_offline(&mut out);
    assert_eq!(c.stats().completed_voices, 1);
    let x = &out.channel(0)[GUARD..GUARD + LEN];
    let mut sin = 0.;
    let mut cos = 0.;
    for (i, &value) in x.iter().enumerate() {
        let (s, t) = (omega * i as f64).sin_cos();
        sin += s * f64::from(value);
        cos += t * f64::from(value);
    }
    sin *= 2. / LEN as f64;
    cos *= 2. / LEN as f64;
    let residual = x
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            let (s, t) = (omega * i as f64).sin_cos();
            let fitted = if stop { 0. } else { s * sin + t * cos };
            (f64::from(x) - fitted).powi(2)
        })
        .sum::<f64>();
    (db(sin.hypot(cos)), db((residual * 2. / LEN as f64).sqrt()))
}

fn sweep() {
    println!("mode,rate,pass_min_db,pass_max_db,residual_db,folded_db,edge_db");
    for mode in MODES {
        for rate in RATES.into_iter().chain([
            171. / 512.,
            0.875,
            1.015625,
            1.03125,
            1.09375,
            2.03125,
            4.03125,
            8.03125,
            15.96875,
        ]) {
            let (mut min, mut max, mut residue) =
                (f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for i in 1..=12 {
                let bin = (i as f32 * N as f32 * rate.min(1.) / 32.) as usize;
                let (level, error) = tone::<N>(rate, mode, bin, false);
                min = min.min(level);
                max = max.max(level);
                residue = residue.max(error);
            }
            let mut alias = f64::NEG_INFINITY;
            for bin in [
                1056, 1088, 1152, 1280, 1536, 1792, 2304, 3328, 4736, 6784, 11520, 15616,
            ] {
                if (bin as f32) < rate * N as f32 * 0.5 {
                    alias = alias.max(tone::<N>(rate, mode, bin, true).1);
                }
            }
            // Also report a bin just 23.4 Hz above output Nyquist.
            let edge = if rate > 1. {
                tone::<N>(rate, mode, 1025, true).1
            } else {
                f64::NEG_INFINITY
            };
            println!("{mode:?},{rate},{min:.4},{max:.4},{residue:.2},{alias:.2},{edge:.2}");
        }
    }
}

// An affine signal gives a direct readout of the fractional cursor.
// Check every sample, including the first one after a quality or speed update.
fn cursor(block: usize) {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let n = 65536;
    register(
        &c,
        (0..n).map(|x| x as f32 / n as f32).collect(),
        1,
        LoopMode::Once,
    );
    let h = c.play_event("probe").unwrap();
    let mut expected = 0.;
    let mut worst = 0_f64;
    for i in 0..48 {
        let rate = RATES[i % RATES.len()];
        c.set_voice_pitch(h, rate).unwrap();
        c.set_resampling_quality(MODES[i % 3]).unwrap();
        let mut left = 193;
        while left > 0 {
            let len = left.min(block);
            let mut pcm = AudioBuffer::new(2, len);
            r.render_planar_offline(&mut pcm);
            for &sample in pcm.channel(0) {
                worst = worst.max((f64::from(sample) * n as f64 - expected).abs());
                expected += f64::from(rate);
            }
            left -= len;
        }
    }
    println!("cursor,chunk={block},frames={expected},max_abs_frame_error={worst:.6}");
    assert!(worst < 0.125);
}

fn timings() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(8)).unwrap();
    let t = Instant::now();
    c.set_resampling_quality(ResamplingQuality::High).unwrap();
    println!(
        "high_control_first_us={:.2}",
        t.elapsed().as_secs_f64() * 1e6
    );
    register(
        &c,
        (0..131072)
            .map(|i| 0.02 * (i as f32 * 0.131).sin())
            .collect(),
        2,
        LoopMode::Loop,
    );
    let voices: Vec<_> = (0..8).map(|_| c.play_event("probe").unwrap()).collect();
    r.render_block(BLOCK);
    for (name, fixed, change_mode) in [
        ("linear", Some(MODES[0]), false),
        ("balanced", Some(MODES[1]), false),
        ("high", Some(MODES[2]), false),
        ("quality", None, true),
        ("quality_and_pitch", None, false),
        ("high_sweep", Some(MODES[2]), false),
    ] {
        let mut times = Vec::with_capacity(960);
        let mut controls = Vec::with_capacity(960);
        for i in 0..960 {
            let mode = fixed.unwrap_or(MODES[i % 3]);
            let rate = if name == "high_sweep" {
                // Deliberately avoid quantized FIR nodes during a fast pitch glide.
                0.25 + 15.75 * (i % 96) as f32 / 95.
            } else if change_mode {
                1.5
            } else {
                RATES[i % RATES.len()]
            };
            let t = Instant::now();
            if fixed.is_none() || i == 0 {
                c.set_resampling_quality(mode).unwrap();
            }
            if !change_mode || i == 0 {
                for &h in &voices {
                    c.set_voice_pitch(h, rate).unwrap();
                }
            }
            controls.push(t.elapsed().as_secs_f64() * 1e6);
            let t = Instant::now();
            r.render_block(BLOCK);
            times.push(t.elapsed().as_secs_f64() * 1e6);
            c.maintain();
        }
        report(name, controls, times);
    }
    for (name, start, end) in [
        ("high_fixed_16", 16., 16.),
        ("high_fixed_fraction", 15.96875, 15.96875),
        ("high_per_frame", 0.25, 16.),
        ("high_per_frame_top", 14.75, 15.75),
    ] {
        // Alternate targets every 256 frames, reaching each endpoint on
        // the next block boundary. Equal endpoints exercise a steady rate.
        let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(8)).unwrap();
        c.set_resampling_quality(ResamplingQuality::High).unwrap();
        let samples = (0..131072)
            .map(|i| 0.02 * (i as f32 * 0.131).sin())
            .collect();
        let id = c
            .register_asset_buffer(None, AudioBuffer::from_planar(2, 65536, samples), 48000)
            .unwrap();
        let binding =
            ParameterMapping::new("speed", VoiceParameterTarget::Pitch, 0.25, 16., 0.25, 16.)
                .with_smoothing_ms(BLOCK as f32 / 48.);
        c.register_event(
            EventDefinition::new("glide", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_fades(0., 0.)
                .with_parameter_mapping(binding),
        )
        .unwrap();
        c.set_parameter("speed", start).unwrap();
        for _ in 0..8 {
            c.play_event("glide").unwrap();
        }
        r.render_block(BLOCK);
        let mut times = Vec::with_capacity(960);
        let mut controls = Vec::with_capacity(960);
        for i in 0..960 {
            let t = Instant::now();
            if start != end {
                let target = if i % 2 == 0 { end } else { start };
                c.set_parameter("speed", target).unwrap();
            }
            controls.push(t.elapsed().as_secs_f64() * 1e6);
            let t = Instant::now();
            r.render_block(BLOCK);
            times.push(t.elapsed().as_secs_f64() * 1e6);
            c.maintain();
        }
        report(name, controls, times);
    }
}

fn report(name: &str, mut controls: Vec<f64>, mut times: Vec<f64>) {
    controls.sort_by(f64::total_cmp);
    times.sort_by(f64::total_cmp);
    println!(
        "cost_us,{name},control_p99={:.2},p50={:.2},p95={:.2},p99={:.2},max={:.2},over_period={}",
        controls[950],
        times[479],
        times[911],
        times[950],
        times[959],
        times
            .iter()
            .filter(|&&x| x > BLOCK as f64 * 1e6 / 48000.)
            .count()
    );
}

// Resolve the narrow region immediately above unity. The short sweep's
// first out-of-band bin would be above input Nyquist here.
fn near_unity() {
    const LONG: usize = 131072;
    for mode in [ResamplingQuality::Balanced, ResamplingQuality::High] {
        for step in [2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048] {
            let rate = 1. + step as f32 / (LONG / 2) as f32;
            let edge = tone::<LONG>(rate, mode, LONG / 2 + 1, true).1;
            let pass = tone::<LONG>(rate, mode, LONG * 3 / 8, false).0;
            println!("unity,{mode:?},{rate:.9},pass_db={pass:.4},edge_db={edge:.2}");
        }
    }
}

// Compare against the exact sine at the advancing source position.
// The two opposite 8 ms steps return to the same phase every cycle.
fn unity_jitter() {
    const SPAN: usize = 384;
    for mode in [ResamplingQuality::Balanced, ResamplingQuality::High] {
        for delta in [1. / 16384., 1. / 8192., 1. / 1024., 1. / 64.] {
            for freq in [18000., 20000., 22000.] {
                let omega = TAU * freq / 48000.;
                let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
                let wave = (0..SPAN * 12)
                    .map(|i| (omega * i as f64 + 0.41).sin() as f32)
                    .collect();
                register(&c, wave, 1, LoopMode::Once);
                c.set_resampling_quality(mode).unwrap();
                let h = c.play_event("probe").unwrap();
                let mut pcm = AudioBuffer::new(2, SPAN);
                let mut pos = 0.;
                let mut gains = [0.; 2];
                let mut prev = 0.;
                let mut jump = 0f64;
                for i in 0..10 {
                    let rate = if i % 2 == 0 { 1. - delta } else { 1. + delta };
                    c.set_voice_pitch(h, rate).unwrap();
                    r.render_planar_offline(&mut pcm);
                    let (mut signal, mut reference) = (0., 0.);
                    for (j, &v) in pcm.channel(0).iter().enumerate() {
                        let ideal = (omega * pos + 0.41).sin();
                        let err = f64::from(v) - ideal;
                        if i >= 2 && j == 0 {
                            jump = jump.max((err - prev).abs());
                        }
                        prev = err;
                        signal += f64::from(v).powi(2);
                        reference += ideal * ideal;
                        pos += f64::from(rate);
                    }
                    gains[i % 2] = db((signal / reference).sqrt());
                }
                println!(
                    "jitter,{mode:?},delta={delta:.9},hz={freq},gain_diff_db={:.4},boundary_error_step={jump:.6}",
                    gains[1] - gains[0]
                );
            }
        }
    }
}

fn main() {
    timings();
    cursor(1);
    cursor(257);
    sweep();
    near_unity();
    unity_jitter();
}
