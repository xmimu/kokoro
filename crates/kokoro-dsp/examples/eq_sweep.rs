//! Stepped sine sweep through real PCM, with an independent analog prototype
//! reference evaluated at the bilinear-transform frequency.
use kokoro_dsp::{AudioEffect, EqBand, EqKind, ParametricEq};
use kokoro_types::{AudioBuffer, AudioConfig};
use std::f64::consts::{PI, TAU};

fn expected_db(b: EqBand, hz: f64, rate: f64) -> f64 {
    let w = (PI * hz / rate).tan() / (PI * f64::from(b.frequency) / rate).tan();
    let a = 10f64.powf(f64::from(b.gain_db) / 40.);
    let q = f64::from(b.q);
    let norm = |c2: f64, c1: f64, c0: f64| (c0 - c2 * w * w).hypot(c1 * w);
    let low = a * norm(1., a.sqrt() / q, a) / norm(a, a.sqrt() / q, 1.);
    let gain = match b.kind {
        EqKind::Peak => norm(1., a / q, 1.) / norm(1., 1. / (a * q), 1.),
        EqKind::LowShelf => low,
        EqKind::HighShelf => a * a / low,
    };
    20. * gain.log10()
}

fn main() {
    let bands = [
        EqBand {
            kind: EqKind::LowShelf,
            frequency: 160.,
            q: std::f32::consts::FRAC_1_SQRT_2,
            gain_db: 6.,
        },
        EqBand {
            kind: EqKind::Peak,
            frequency: 1200.,
            q: 2.,
            gain_db: -9.,
        },
        EqBand {
            kind: EqKind::HighShelf,
            frequency: 6500.,
            q: std::f32::consts::FRAC_1_SQRT_2,
            gain_db: 4.,
        },
    ];
    println!("rate,hz,observed_db,expected_db");
    for rate in [44_100u32, 48_000, 96_000, 192_000] {
        let mut eq = ParametricEq::new(&bands).unwrap();
        eq.prepare(&AudioConfig {
            sample_rate: rate,
            channels: 1,
            max_block_size: 256,
        });
        let mut block = AudioBuffer::new(1, 256);
        let mut worst = 0f64;
        let n = rate as usize / 5;
        for hz in [
            20, 25, 30, 40, 50, 65, 80, 100, 125, 160, 200, 250, 315, 400, 500, 630, 800, 1000,
            1200, 1250, 1600, 2000, 2500, 3150, 4000, 5000, 6300, 6500, 8000, 10000, 12500, 16000,
            19000,
        ] {
            eq.reset();
            let mut power = 0.;
            for start in (0..2 * n).step_by(256) {
                let len = 256.min(2 * n - start);
                for (i, x) in block.channel_prefix_mut(0, len).iter_mut().enumerate() {
                    *x = (TAU * hz as f64 * (start + i) as f64 / rate as f64).sin() as f32;
                }
                eq.process(&mut block, len);
                for (i, &y) in block.channel_prefix(0, len).iter().enumerate() {
                    if start + i >= n {
                        power += f64::from(y).powi(2);
                    }
                }
            }
            let actual = 10. * (power * 2. / n as f64).log10();
            let expected: f64 = bands
                .iter()
                .map(|&b| expected_db(b, hz as f64, rate as f64))
                .sum();
            assert!(actual.is_finite());
            worst = worst.max((actual - expected).abs());
            println!("{rate},{hz},{actual:.7},{expected:.7}");
        }
        eprintln!("{rate} Hz: max error {worst:.8} dB");
        assert!(worst < 0.001);
    }
}

#[test]
fn check_sweep() {
    main();
}
