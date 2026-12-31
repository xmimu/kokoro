//! Dense synthetic impulse response. Include startup, full-history blocks and peaks.
use kokoro_dsp::{AudioEffect, ConvolutionReverb, MAX_CONVOLUTION_FRAMES};
use kokoro_types::{AudioBuffer, AudioConfig};
use std::time::Instant;

fn main() {
    println!(
        "input,ir_frames,channels,host_block,bytes,prepare_us,blocks,p50_us,p95_us,p99_us,max_us,over_period"
    );
    for (frames, width) in [(4096, 1), (48000, 2), (MAX_CONVOLUTION_FRAMES, 2)] {
        let ir: Vec<_> = (0..frames * width)
            .map(|i| {
                let decay = (-6.9 * (i / width) as f32 / frames as f32).exp();
                0.001 * decay * (i as f32 * 0.137).sin()
            })
            .collect();
        for (block, input) in [(64, "dense"), (256, "dense"), (256, "impulse")] {
            let config = AudioConfig {
                max_block_size: block,
                ..AudioConfig::stereo_48k()
            };
            let t = Instant::now();
            let mut fx = ConvolutionReverb::new(&ir, width as u16).unwrap();
            fx.prepare(&config);
            let prepare = t.elapsed().as_micros();
            let mut b = AudioBuffer::new(2, block);
            let mut times = Vec::with_capacity(1024 * 1024 / block);
            for j in 0..1024 * 1024 / block {
                b.samples_mut()
                    .fill(if j % 2 == 0 { 0.0125 } else { -0.025 });
                if input == "impulse" {
                    b.samples_mut().fill(0.);
                    if j % (frames.div_ceil(256) + 2) == 0 {
                        *b.sample_mut(0, 0) = 1.;
                    }
                }
                let start = Instant::now();
                fx.process(&mut b, block);
                times.push(start.elapsed().as_secs_f64() * 1e6);
                std::hint::black_box(b.samples());
            }
            times.sort_by(f64::total_cmp);
            let n = times.len();
            let period = block as f64 * 1e6 / config.sample_rate as f64;
            println!(
                "{input},{frames},{width},{block},{},{prepare},{n},{:.2},{:.2},{:.2},{:.2},{}",
                fx.resident_bytes(),
                times[n / 2 - 1],
                times[(n * 95).div_ceil(100) - 1],
                times[(n * 99).div_ceil(100) - 1],
                times[n - 1],
                times.iter().filter(|&&x| x > period).count()
            );
        }
    }
}
