use kokoro_dsp::{AudioEffect, EqBand, EqKind, ParametricEq};
use kokoro_types::{AudioBuffer, AudioConfig};

const BAND: EqBand = EqBand {
    kind: EqKind::Peak,
    frequency: 1000.,
    q: 1.,
    gain_db: 6.,
};

#[test]
fn invalid_band_or_runtime_value_does_not_publish() {
    assert!(ParametricEq::new(&[]).is_none());
    assert!(ParametricEq::new(&[BAND; 9]).is_none());
    for bad in [
        EqBand {
            frequency: 19.,
            ..BAND
        },
        EqBand {
            gain_db: f32::NAN,
            ..BAND
        },
        EqBand { q: 0., ..BAND },
    ] {
        assert!(ParametricEq::new(&[BAND, bad]).is_none());
    }
    let mut eq = ParametricEq::new(&[BAND; 8]).unwrap();
    assert_eq!(eq.params().len(), 24);
    assert!(!eq.set_param("b9.frequency", 2000.));
    assert!(!eq.set_param("b1.q", f32::INFINITY));
    assert!(!eq.set_param("b8.gain_db", 25.));
    assert_eq!(eq.param_value("b8.gain_db"), Some(6.));
}

#[test]
fn impulse_has_no_added_delay_or_crosstalk_and_inverse_restores_it() {
    for rate in [8000, 44100, 48000, 96000, 192000] {
        for kind in [EqKind::Peak, EqKind::LowShelf, EqKind::HighShelf] {
            for (freq, q) in [(20., 12.), (1200., 0.7), (20000., 0.1)] {
                let b = EqBand {
                    kind,
                    frequency: freq,
                    q,
                    gain_db: 24.,
                };
                let mut eq = ParametricEq::new(&[b, EqBand { gain_db: -24., ..b }]).unwrap();
                eq.prepare(&AudioConfig {
                    sample_rate: rate,
                    ..Default::default()
                });
                assert_eq!(eq.latency_frames(), 0);
                assert!(eq.tail_frames() > 0);
                let mut x = AudioBuffer::new(2, 2049);
                x.channel_mut(0)[0] = 1.;
                x.channel_mut(1)[2048] = 0.25;
                eq.process(&mut x, 2048);
                assert!((x.channel(0)[0] - 1.).abs() < 1e-5);
                assert!(x.channel(0)[1..].iter().all(|v| v.abs() < 1e-5));
                assert!(x.channel(1)[..2048].iter().all(|&v| v == 0.));
                assert_eq!(x.channel(1)[2048], 0.25);
                eq.reset();
                x.samples_mut().fill(0.);
                eq.process(&mut x, 2048);
                assert!(x.samples().iter().all(|&x| x == 0.));
            }
        }
    }
}

fn changed(chunk: usize) -> Vec<f32> {
    let mut eq = ParametricEq::new(&[
        BAND,
        EqBand {
            kind: EqKind::HighShelf,
            ..BAND
        },
    ])
    .unwrap();
    eq.prepare(&AudioConfig {
        sample_rate: 48000,
        ..Default::default()
    });
    let mut y = Vec::new();
    for (gain, n) in [(-6., 57), (12., 90), (0., 1000)] {
        assert!(eq.set_param("b2.gain_db", gain));
        assert!(eq.set_param("b1.gain_db", gain));
        for start in (0..n).step_by(chunk) {
            let len = chunk.min(n - start);
            let mut x = AudioBuffer::from_planar(1, len, vec![0.25; len]);
            eq.process(&mut x, len);
            y.extend_from_slice(x.samples());
        }
    }
    assert!(y[57 + 240 + 240..].iter().all(|&v| v == 0.25));
    y
}

#[test]
fn retune_is_independent_of_callback_size() {
    let reference = changed(1);
    assert_eq!(reference, changed(37));
    assert_eq!(reference, changed(512));
}
