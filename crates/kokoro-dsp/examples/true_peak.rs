//! Offline A/B and per-block cost. No audio device or external media needed.
use kokoro_dsp::{AudioEffect, Limiter, TruePeakLimiter, analyze_programme};
use kokoro_types::{AudioBuffer, AudioConfig};
use std::{hint::black_box, time::Instant};

const BLOCK: usize = 256;
const CEILING: f32 = 0.8;

fn compare(rate: u32) {
    let cfg = AudioConfig {
        sample_rate: rate,
        max_block_size: BLOCK,
        ..AudioConfig::stereo_48k()
    };
    let delay = (rate as f64 * 0.005).round() as u16;
    let mut sample = Limiter::with_lookahead(CEILING, delay);
    let mut tp = TruePeakLimiter::new(CEILING, delay).unwrap();
    for fx in [&mut sample as &mut dyn AudioEffect, &mut tp] {
        fx.prepare(&cfg);
        let mut input = AudioBuffer::new(2, BLOCK);
        for i in 0..BLOCK {
            // Quarter-rate carrier, phase offset pi/4. No samples over 0.8.
            input.channel_mut(0)[i] = if i % 4 < 2 { 0.78 } else { -0.78 };
            input.channel_mut(1)[i] = 0.15 * (i as f32 * std::f32::consts::TAU / 32.).sin();
        }
        let mut buf = AudioBuffer::new(2, BLOCK);
        let mut out = Vec::new();
        for block in 0..128 + fx.tail_frames().div_ceil(BLOCK) {
            if block < 128 {
                buf.samples_mut().copy_from_slice(input.samples());
            } else {
                buf.samples_mut().fill(0.);
            }
            fx.process(&mut buf, BLOCK);
            for i in 0..BLOCK {
                out.extend([buf.channel(0)[i], buf.channel(1)[i]]);
            }
        }
        let level = analyze_programme(&out, rate, 2).unwrap();
        let peak = out.iter().map(|v| v.abs()).fold(0., f32::max);
        assert!(out[..2 * delay as usize].iter().all(|&v| v == 0.));
        assert!(peak <= CEILING);
        if fx.name() == "true_peak_limiter" {
            assert!((0.79..=CEILING).contains(&level.true_peak));
        } else {
            assert!(level.true_peak > 1.1);
        }
        println!(
            "{rate} {} latency={delay} sample={peak:.6} tp4={:.6} dBTP={:.4} bytes={}",
            fx.name(),
            level.true_peak,
            level.true_peak_dbtp,
            fx.resident_bytes()
        );
        for mode in ["hot", "quiet"] {
            if mode == "quiet" {
                for x in input.samples_mut() {
                    *x *= 0.1;
                }
            }
            let mut times = Vec::with_capacity(4096);
            for i in 0..4160 {
                buf.samples_mut().copy_from_slice(input.samples());
                let t = Instant::now();
                fx.process(black_box(&mut buf), BLOCK);
                let us = t.elapsed().as_secs_f64() * 1e6;
                black_box(buf.samples());
                if i >= 64 {
                    times.push(us);
                }
            }
            times.sort_by(f64::total_cmp);
            let budget = BLOCK as f64 * 1e6 / rate as f64;
            let overruns = times.iter().filter(|&&x| x > budget).count();
            println!(
                "{rate} {} {mode} us p50={:.3} p95={:.3} p99={:.3} max={:.3} over={overruns}/4096",
                fx.name(),
                times[2047],
                times[3891],
                times[4055],
                times[4095]
            );
        }
    }
}

fn main() {
    for rate in [44100, 48000, 96000, 192000] {
        compare(rate);
    }
}
