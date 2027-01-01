use kokoro_dsp::{AudioEffect, Limiter, MIN_TRUE_PEAK_FRAMES, TruePeakLimiter, analyze_programme};
use kokoro_types::{AudioBuffer, AudioConfig};

fn render(fx: &mut dyn AudioEffect, pcm: &[f32], channels: usize, block: usize) -> Vec<f32> {
    let mut scratch = AudioBuffer::new(channels as u16, block);
    let frames = pcm.len() / channels + fx.tail_frames();
    let mut out = Vec::with_capacity(frames * channels);
    for start in (0..frames).step_by(block) {
        let n = block.min(frames - start);
        for c in 0..channels {
            for i in 0..n {
                scratch.channel_mut(c)[i] =
                    pcm.get((start + i) * channels + c).copied().unwrap_or(0.);
            }
            scratch.channel_mut(c)[n..].fill(f32::NAN);
        }
        fx.process(&mut scratch, n);
        for i in 0..n {
            for c in 0..channels {
                out.push(scratch.channel(c)[i]);
            }
        }
        assert!(scratch.channel(0)[n..].iter().all(|x| x.is_nan()));
    }
    out
}

// Reconstruct off-grid peaks independently in f64, with both zero-padded
// endpoints and a 4x finer grid than the limiter. No production FIR helpers.
fn dense_peak(pcm: &[f32], channels: usize) -> f64 {
    let mut peak = pcm.iter().map(|x| f64::from(x.abs())).fold(0., f64::max);
    for sub in 1..64 {
        let kernel: [f64; 24] = std::array::from_fn(|k| {
            let x = (k as f64 - 11. - sub as f64 / 64.) * std::f64::consts::PI;
            x.sin() / x * (0.42 + 0.5 * (x / 12.).cos() + 0.08 * (x / 6.).cos())
        });
        let norm = kernel.iter().sum::<f64>();
        for c in 0..channels {
            let mut padded = vec![0.; 23];
            padded.extend(pcm.chunks_exact(channels).map(|v| f64::from(v[c])));
            padded.resize(padded.len() + 23, 0.);
            for w in padded.windows(24) {
                let value: f64 = w.iter().zip(kernel).map(|(x, h)| x * h).sum();
                peak = peak.max((value / norm).abs());
            }
        }
    }
    peak
}

#[test]
fn intersample_overload_escapes_sample_limiter_but_not_true_peak() {
    let mut x = vec![0.; 200];
    x.extend((0..1600).map(|i| if i % 4 < 2 { 0.78 } else { -0.78 }));
    let mut ordinary = Limiter::with_lookahead(0.8, 240);
    let mono = AudioConfig {
        channels: 1,
        ..AudioConfig::default()
    };
    ordinary.prepare(&mono);
    let dry = render(&mut ordinary, &x, 1, 37);
    assert_eq!(&dry[240..], x);
    assert!(analyze_programme(&dry, 48000, 1).unwrap().true_peak > 1.1);
    for rate in [44100, 48000, 96000, 192000] {
        let mut fx = TruePeakLimiter::new(0.8, 240).unwrap();
        fx.prepare(&AudioConfig {
            sample_rate: rate,
            ..mono
        });
        let y = render(&mut fx, &x, 1, 37);
        let measured = analyze_programme(&y, rate, 1).unwrap().true_peak;
        assert!((0.79..=0.8).contains(&measured), "{measured}");
        assert!(dense_peak(&y, 1) <= 0.8);
    }
}

#[test]
fn linked_gain_is_continuous_across_splits_boundaries_and_end_of_input() {
    let mut seed = 42u32;
    let mut pcm = Vec::new();
    for i in 0..4096 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = seed as i32 as f32 / i32::MAX as f32;
        let amp = [0.06, 1.25, 0., 5., 0.4, 0.02][i / 53 % 6];
        let x = if i >= 4094 { 17. } else { amp * noise };
        pcm.extend([x * -0.25, x]);
    }
    for delay in [70, 71, 96, 221, 240, 961] {
        let mut fx = TruePeakLimiter::new(0.7, delay).unwrap();
        fx.prepare(&AudioConfig::stereo_48k());
        assert_eq!(fx.latency_frames(), delay as usize);
        assert_eq!(fx.tail_frames(), fx.latency_frames());
        let full = render(&mut fx, &pcm, 2, 512);
        assert!(full[..delay as usize * 2].iter().all(|x| *x == 0.));
        assert!(full.last().unwrap() > &0.45);
        assert!(full.as_chunks::<2>().0.iter().all(|v| v[0] == -0.25 * v[1]));
        let peak = dense_peak(&full, 2);
        assert!((0.67..=0.7).contains(&peak), "delay {delay} peak {peak}");
        for block in [1, 7, 37, 257] {
            fx.reset();
            assert_eq!(render(&mut fx, &pcm, 2, block), full);
        }
    }
}

#[test]
fn unity_delay_reset_and_configuration_bounds() {
    for threshold in [0., 0.009, 1.01, f32::INFINITY, f32::NAN] {
        assert!(TruePeakLimiter::new(threshold, 240).is_none());
    }
    assert!(TruePeakLimiter::new(1., MIN_TRUE_PEAK_FRAMES - 1).is_none());
    for delay in [MIN_TRUE_PEAK_FRAMES, 221, u16::MAX] {
        let mut fx = TruePeakLimiter::new(1., delay).unwrap();
        fx.prepare(&AudioConfig::stereo_44k());
        let x = [0.33, -0.02, 0.01, -0.45];
        let mut loud = AudioBuffer::from_planar(2, 40, vec![9.; 80]);
        fx.process(&mut loud, 40);
        fx.reset();
        let out = render(&mut fx, &x, 2, 17);
        assert_eq!(&out[delay as usize * 2..], x);
        assert!(out[..delay as usize * 2].iter().all(|x| *x == 0.));
    }
}

#[test]
fn gain_predicts_transients_then_releases_to_unity() {
    let mut fx = TruePeakLimiter::new(0.8, 240).unwrap();
    fx.prepare(&AudioConfig {
        channels: 1,
        ..AudioConfig::default()
    });
    let mut x = vec![0.12; 16000];
    x[512] = 4.;
    let y = render(&mut fx, &x, 1, 53);
    let y = &y[240..];
    assert_eq!(y[0], x[0]);
    assert!(y[511] < 0.03 && y[512] <= 0.8);
    assert!(y[513..].windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(y.last(), x.last());
    assert!(y[..512].windows(2).all(|w| (w[0] - w[1]).abs() < 0.001));
}

#[test]
fn catches_a_peak_between_the_fourfold_meter_phases() {
    // Fs/3, crests halfway between the monitor's quarter-sample instants.
    // Taper both ends so the window boundaries cannot dominate the result.
    let x: Vec<f32> = (0..3000)
        .map(|i| {
            let taper = (i.min(2999 - i) as f64 / 512.).min(1.);
            let phase = std::f64::consts::TAU * (i as f64 - 0.125) / 3.;
            (0.804 * phase.cos() * taper * taper * (3. - 2. * taper)) as f32
        })
        .collect();
    let four = analyze_programme(&x, 48000, 1).unwrap().true_peak;
    let reference = dense_peak(&x, 1);
    let mut fx = TruePeakLimiter::new(0.8, 240).unwrap();
    fx.prepare(&AudioConfig {
        channels: 1,
        ..AudioConfig::default()
    });
    let limited = dense_peak(&render(&mut fx, &x, 1, 37), 1);
    println!("off-grid input 4x={four:.7} 64x={reference:.7} output 64x={limited:.7}");
    assert!(four < 0.8 && reference > 0.8);
    assert!((0.79..=0.8).contains(&limited));
}
