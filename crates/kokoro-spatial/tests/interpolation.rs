use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS, Vec3};

const RATE: u32 = 48000;
type Kernel = [[f32; 2]; MAX_HRIR_TAPS];

fn direction(az: f32, el: f32) -> Vec3 {
    let (sin, cos) = az.to_radians().sin_cos();
    let (height, radius) = el.to_radians().sin_cos();
    [sin * radius, height, -cos * radius]
}

fn point(az: f32, el: f32, gain: &'static [f32]) -> HrirDirection<'static> {
    HrirDirection {
        direction: direction(az, el),
        left: gain,
        right: gain,
    }
}

fn bilinear(points: &[HrirDirection<'_>]) -> BinauralMode {
    let mut bank = HrirBank::new(RATE, points).unwrap();
    let before = bank.resident_bytes();
    bank.enable_bilinear_interpolation().unwrap();
    let after = bank.resident_bytes();
    assert!(after > before);
    bank.enable_bilinear_interpolation().unwrap();
    assert_eq!(after, bank.resident_bytes());
    BinauralMode::Hrir(bank)
}

fn response(mode: &BinauralMode, az: f32, el: f32) -> Kernel {
    let mut kernel = [[0.; 2]; MAX_HRIR_TAPS];
    let n = mode.add_response(RATE, direction(az, el), 1., &mut kernel);
    assert_eq!(n, mode.max_taps(RATE).unwrap());
    assert!(kernel.as_flattened().iter().all(|x| x.is_finite()));
    kernel
}

#[test]
fn interpolates_across_staggered_rings_seam_and_poles() {
    // Shuffled, different ring spacings. At 45° the lower ring contributes
    // (1 + 3)/2 and the upper ring contributes (3 + 5)/2.
    let points = [
        point(0., 0., &[1.]),
        point(-90., 0., &[2.]),
        point(-135., 60., &[1.]),
        point(90., 0., &[3.]),
        point(105., 60., &[5.]),
        point(180., 0., &[2.]),
        point(-15., 60., &[3.]),
        point(0., 90., &[0.5]),
        point(0., -90., &[0.75]),
    ];
    let mode = bilinear(&points);
    let BinauralMode::Hrir(bank) = &mode else {
        unreachable!()
    };
    for p in points {
        let mut k = [[0.; 2]; MAX_HRIR_TAPS];
        mode.add_response(RATE, p.direction, 1., &mut k);
        assert_eq!(&k[..1], bank.nearest(p.direction));
    }
    assert!((response(&mode, 45., 30.)[0][0] - 3.).abs() < 1e-5);
    for az in [-170., -90., 0., 39., 178.] {
        assert_eq!(response(&mode, az, 90.)[0], [0.5; 2]);
        assert_eq!(response(&mode, az, -90.)[0], [0.75; 2]);
    }
    let a = response(&mode, -179.999, 30.)[0][0];
    let b = response(&mode, 179.999, 30.)[0][0];
    assert!((a - b).abs() < 1e-4);
}

#[test]
fn arrival_alignment_moves_one_impulse_per_ear_and_preserves_weighted_gain() {
    let early = &[1., 0., 0., 0.];
    let late = &[0., 0., 0., 1.];
    let mut a = point(0., 0., early);
    a.right = late;
    let mut b = point(90., 0., late);
    b.right = early;
    let mode = bilinear(&[a, b, point(-90., 0., early), point(180., 0., late)]);
    let middle = response(&mode, 45., 0.);
    assert_eq!(&middle[..4], &[[0.; 2], [0.5; 2], [0.5; 2], [0.; 2]]);
    let mut mixed = [[0.; 2]; MAX_HRIR_TAPS];
    mode.add_response(RATE, a.direction, 0.75, &mut mixed);
    mode.add_response(RATE, b.direction, 0.25, &mut mixed);
    assert_eq!(mixed[0], [0.75, 0.25]);
    assert_eq!(mixed[3], [0.25, 0.75]);
    for step in 0..=90 {
        let k = response(&mode, step as f32, 0.);
        for ear in 0..2 {
            let expected = if ear == 0 { step } else { 90 - step };
            let delay: f32 = k.iter().enumerate().map(|(i, h)| i as f32 * h[ear]).sum();
            assert!((delay - expected as f32 / 30.).abs() < 1e-5);
        }
    }
}

#[test]
fn neighboring_onsets_disagree_but_the_main_waveform_stays_aligned() {
    // Only the first neighbor's precursor crosses the detection threshold.
    let a = &[0., 0., 0.13, 0., 1., 0., 0.];
    let b = &[0., 0., 0.07, 0., 1., 0., 0.];
    let mode = bilinear(&[
        point(0., 0., a),
        point(90., 0., b),
        point(180., 0., b),
        point(-90., 0., a),
    ]);
    let k = response(&mode, 45., 0.);
    assert!((k[4][0] - 1.).abs() < 1e-5);
    assert!((k[2][0] - 0.1).abs() < 1e-5);
}

#[test]
fn silent_ear_and_short_ir_do_not_distort_the_other_arrival() {
    let mut a = point(0., 0., &[0., 0., -1.]);
    a.left = &[0., 0., 0.];
    let mut b = point(90., 0., &[0.5]);
    b.right = &[0.];
    let mode = bilinear(&[a, b, point(-90., 0., &[0.25]), point(180., 0., &[0.25])]);
    let k = response(&mode, 45., -30.);
    assert_eq!(&k[..3], &[[0.25, 0.], [0., 0.], [0., -0.5]]);
}

#[test]
fn invalid_grid_keeps_nearest_and_original_memory_budget() {
    for points in [
        vec![point(0., 0., &[1.]), point(90., 0., &[1.])],
        vec![
            point(-15., 0., &[1.]),
            point(0., 0., &[1.]),
            point(30., 0., &[1.]),
        ],
        vec![point(0., 90., &[1.]), point(0., -90., &[1.])],
    ] {
        let mut bank = HrirBank::new(RATE, &points).unwrap();
        let before = bank.resident_bytes();
        assert!(bank.enable_bilinear_interpolation().is_err());
        assert_eq!(bank.resident_bytes(), before);
        assert_eq!(response(&BinauralMode::Hrir(bank), 10., 0.)[0], [1.; 2]);
    }
}

#[test]
fn vertical_alignment_rejects_an_isolated_high_frequency_precursor() {
    // Each ear has an alternating precursor in only one ring. The
    // main wavefront is identical even though threshold crossings differ.
    let a = &[0., 0.12, -0.12, 0., 0., 0., 1., 0., 0.];
    let b = &[0., 0., 0., 0., 0., 0., 1., 0., 0.];
    let points = [0., 90., 180., -90.].map(|az| point(az, 0., a));
    let upper = [45., 135., -135., -45.].map(|az| point(az, 20., b));
    let points = [points, upper].concat();
    let mode = bilinear(&points);
    // A rounded 0.1 ms search would miss the fifth lag at 44.1 kHz.
    let mut bank = HrirBank::new(44100, &points).unwrap();
    bank.enable_bilinear_interpolation().unwrap();
    let mut kernel = [[0.; 2]; MAX_HRIR_TAPS];
    BinauralMode::Hrir(bank).add_response(44100, direction(0., 10.), 1., &mut kernel);
    assert!((kernel[6][0] - 1.).abs() < 1e-5);
    for az in [-180., -12., 0., 135.] {
        let k = response(&mode, az, 10.);
        assert!((k[6][0] - 1.).abs() < 1e-5);
        assert!((k[1][0] - 0.06).abs() < 1e-5);
        assert_eq!(&response(&mode, az, 20.)[..9], &b.map(|v| [v; 2]));
    }
}

#[test]
fn interior_itd_curvature_preserves_center_time_and_measured_rings() {
    let mut pulses = [[0.; 32]; 4];
    pulses[0][10] = 1.;
    pulses[1][20] = 1.;
    pulses[2][5] = 1.;
    pulses[3][25] = 1.;
    let mut points = Vec::new();
    for el in [-30., -10., 10., 30.] {
        for az in [-90., 0., 90., 180.] {
            points.push(HrirDirection {
                direction: direction(az, el),
                left: if az == 180. {
                    &pulses[3]
                } else {
                    &pulses[usize::from(el.abs() < 20.)]
                },
                right: if az == 180. { &pulses[2] } else { &pulses[0] },
            });
        }
    }
    let mode = bilinear(&points);
    let times = |el| {
        let k = response(&mode, 0., el);
        [0, 1].map(|ear| {
            k.iter()
                .enumerate()
                .map(|(i, p)| i as f32 * p[ear])
                .sum::<f32>()
        })
    };
    let [l, r] = times(0.);
    assert!((l + r - 30.).abs() < 1e-5);
    assert!((l - r - 10. / 10_f32.to_radians().cos()).abs() < 0.005);
    for el in [-10., 10.] {
        assert_eq!(times(el), [20., 10.]);
        for side in [-0.001, 0.001] {
            assert!((times(el + side)[0] - 20.).abs() < 0.001);
        }
    }
    assert_eq!(times(-40.), [10., 10.]);
}

#[test]
fn strong_vertical_match_recovers_wavefront_beyond_onset_window() {
    // A precursor eight samples ahead of the main wavefront puts its
    // correlation peak outside the usual five-sample search radius.
    let a = &[0., 0.3, 0., 0., 0., 0., 0., 0., 0., 1., 0., 0.];
    let b = &[0., 0., 0., 0., 0., 0., 0., 0., 0., 1., 0., 0.];
    let lower = [0., 90., 180., -90.].map(|az| point(az, 0., a));
    let upper = [0., 90., 180., -90.].map(|az| point(az, 20., b));
    let mode = bilinear(&[lower, upper].concat());
    let k = response(&mode, 0., 10.);
    assert_eq!(k[9], [1.; 2]);
    assert!(k[1].iter().all(|v| (v - 0.15).abs() < 1e-6));
}

#[test]
fn latitude_gain_is_convex_and_preserves_the_measured_endpoints() {
    let mut points = Vec::new();
    for el in [0., 20., 40., 60.] {
        for az in [0., 90., 180., -90.] {
            let mut p = point(az, el, if el <= 20. { &[1.] } else { &[3.] });
            p.right = &[1.];
            points.push(p);
        }
    }
    let mode = bilinear(&points);
    let skew = 20_f32.to_radians().cos() - 40_f32.to_radians().cos();
    for step in 0..=20 {
        let t = step as f32 / 20.;
        let [l, r] = response(&mode, -135., 20. + step as f32)[0];
        assert!((l - (1. + 2. * t * (1. - skew * (1. - t)))).abs() < 1e-5);
        assert!((r - 1.).abs() < 1e-5);
    }
}

#[test]
fn spherical_octants_match_radial_weights_across_cube_bins_and_shared_edges() {
    let axes = [
        [1., 0., 0.],
        [-1., 0., 0.],
        [0., 1., 0.],
        [0., -1., 0.],
        [0., 0., 1.],
        [0., 0., -1.],
    ];
    let gains = [[1.], [2.], [3.], [4.], [5.], [6.]];
    let points: Vec<_> = axes
        .iter()
        .zip(&gains)
        .map(|(&direction, gain)| HrirDirection {
            direction,
            left: gain,
            right: &[1.],
        })
        .collect();
    let mut bank = HrirBank::new(RATE, &points).unwrap();
    let before = bank.resident_bytes();
    bank.enable_spherical_interpolation().unwrap();
    let bytes = bank.resident_bytes();
    assert!(bytes > before);
    bank.enable_spherical_interpolation().unwrap();
    assert_eq!(bytes, bank.resident_bytes());
    let mode = BinauralMode::Hrir(bank);
    for x in -9..=9 {
        for y in -9..=9 {
            for z in -9..=9 {
                let d = [x as f32, y as f32, z as f32];
                let total = d.iter().map(|v| v.abs()).sum::<f32>();
                if total == 0. {
                    continue;
                }
                let expected = d
                    .iter()
                    .enumerate()
                    .map(|(i, v)| v.abs() * gains[2 * i + usize::from(*v < 0.)][0])
                    .sum::<f32>()
                    / total;
                let mut k = [[0.; 2]; MAX_HRIR_TAPS];
                mode.add_response(RATE, d, 1., &mut k);
                assert!((k[0][0] - expected).abs() < 1e-5, "{d:?}");
                assert!((k[0][1] - 1.).abs() < 1e-5);
            }
        }
    }
}

#[test]
fn irregular_mesh_keeps_measured_delays_and_crosses_rear_edge_continuously() {
    let early = &[1., 0., 0., 0., 0.];
    let late = &[0., 0., 0., 0., 1.];
    let points = [
        point(-83., -3., early),
        point(97., 7., late),
        point(0., 90., early),
        point(0., -90., late),
        point(180., 0., late),
        point(5., -2., early),
    ];
    let mut bank = HrirBank::new(RATE, &points).unwrap();
    bank.enable_spherical_interpolation().unwrap();
    let bytes = bank.resident_bytes();
    assert!(bank.enable_bilinear_interpolation().is_err());
    assert_eq!(bytes, bank.resident_bytes());
    let mode = BinauralMode::Hrir(bank);
    for p in points {
        let mut k = [[0.; 2]; MAX_HRIR_TAPS];
        mode.add_response(RATE, p.direction, 1., &mut k);
        for (tap, gain) in k.iter().zip(p.left) {
            assert_eq!(*tap, [*gain; 2]);
        }
    }
    let mid = response(&mode, 180., 45.);
    assert!((mid[2][0] - 1.).abs() < 1e-5);
    for az in [-179.999, 179.999] {
        let side = response(&mode, az, 45.);
        for (x, y) in side.iter().zip(mid) {
            assert!((x[0] - y[0]).abs() < 1e-4);
        }
    }
}

#[test]
fn spherical_rejects_coplanar_or_one_sided_hulls_without_changing_mode() {
    let ring = [0., 90., 180., -90.].map(|az| point(az, 0., &[1.]));
    for extra in [vec![], vec![point(0., 90., &[2.])]] {
        let mut bank = HrirBank::new(RATE, &[ring.to_vec(), extra].concat()).unwrap();
        bank.enable_bilinear_interpolation().unwrap();
        let bytes = bank.resident_bytes();
        assert!(bank.enable_spherical_interpolation().is_err());
        assert_eq!(bytes, bank.resident_bytes());
    }
}

#[test]
fn main_wavefront_recovers_when_a_precursor_moves_the_onset_by_twelve_samples() {
    let mut waves = [[0.; 48]; 2];
    waves[0][6] = 0.12;
    waves[1][6] = 0.07;
    for wave in &mut waves {
        wave[18] = 1.;
    }
    let points = [0., 90., 180., -90.].map(|az| {
        let taps = &waves[usize::from(az > 0.)];
        HrirDirection {
            direction: direction(az, 0.),
            left: taps,
            right: taps,
        }
    });
    let k = response(&bilinear(&points), 45., 0.);
    assert!((k[18][0] - 1.).abs() < 1e-5);
    assert!((k[6][0] - 0.095).abs() < 1e-5);
}

#[test]
fn fractional_lagrange_preserves_delay_dc_and_full_scale_bound() {
    // The outer directions leave room for all four taps on both sides.
    for gain in [1., 14., 16.] {
        let mut waves = [[0.; 48]; 4];
        let azimuths = [-15., 15., 120., -120.];
        for (wave, index) in waves.iter_mut().zip([20, 21, 16, 25]) {
            wave[index] = gain;
        }
        let points: Vec<_> = azimuths
            .iter()
            .zip(&waves)
            .map(|(&az, w)| HrirDirection {
                direction: direction(az, 0.),
                left: w,
                right: w,
            })
            .collect();
        let mode = bilinear(&points);
        for step in 0..=30 {
            let k = response(&mode, step as f32 - 15., 0.);
            let dc: f32 = k.iter().map(|x| x[0]).sum();
            let norm: f32 = k.iter().map(|x| x[0].abs()).sum();
            let time: f32 = k
                .iter()
                .enumerate()
                .map(|(i, x)| i as f32 * x[0])
                .sum::<f32>()
                / dc;
            assert!((dc - gain).abs() < 1e-5);
            assert!((time - 20. - step as f32 / 30.).abs() < 1e-5);
            assert!(norm <= 16.00001);
        }
        let k = response(&mode, 0., 0.);
        if gain == 1. {
            for (v, w) in k[19..23].iter().zip([-1., 9., 9., -1.]) {
                assert!((v[0] - w / 16.).abs() < 1e-6);
            }
        } else if gain == 16. {
            assert_eq!(k[19][0], 0.);
            assert_eq!(k[22][0], 0.);
        }
    }
}

#[test]
fn zero_lag_recovers_two_matching_reflections_when_the_dominant_peak_swaps() {
    // Both the onset and the location of the tallest peak suggest a
    // twelve-sample shift, but at zero lag both reflections coincide.
    let mut waves = [[0.; 64]; 2];
    waves[0][4] = 0.12;
    waves[0][16] = 1.;
    waves[0][28] = 0.9;
    waves[1][16] = 0.9;
    waves[1][28] = 1.;
    let points = [0., 90., 180., -90.].map(|az| {
        let taps = &waves[usize::from(az > 0.)];
        HrirDirection {
            direction: direction(az, 0.),
            left: taps,
            right: taps,
        }
    });
    let k = response(&bilinear(&points), 45., 0.);
    for index in [16, 28] {
        assert!((k[index][0] - 0.95).abs() < 1e-5);
    }
}

#[test]
fn spherical_cap_uses_nearby_measurement_only_for_unreliable_boundary_lag() {
    // A 20-degree edge borders the empty southern cap. A measurement
    // five degrees north of its midpoint is closer than either endpoint.
    let mut base = [0.; 40];
    base[18] = 1.;
    let mut near = base;
    near[18] = 2.;
    for precursor in [0., 0.12] {
        let mut end = base;
        end[6] = precursor;
        let points = [
            (-10., 0., &base),
            (10., 0., &end),
            (0., 5., &near),
            (120., 0., &base),
            (-120., 0., &base),
            (0., -90., &base),
            (0., 90., &base),
        ]
        .map(|(az, el, taps)| HrirDirection {
            direction: direction(az, el),
            left: taps,
            right: taps,
        });
        let mut bank = HrirBank::new(RATE, &points).unwrap();
        bank.enable_spherical_interpolation().unwrap();
        let mode = BinauralMode::Hrir(bank);
        let expected = if precursor > 0. { 2. } else { 1. };
        for az in [-0.0001, 0., 0.0001] {
            assert!((response(&mode, az, 0.)[18][0] - expected).abs() < 0.0001);
        }
        for (az, el, taps) in [(-10., 0., base), (10., 0., end), (0., 5., near)] {
            assert_eq!(&response(&mode, az, el)[..40], &taps.map(|x| [x, x]));
        }
    }
}

#[test]
fn latest_onset_can_delay_the_main_peak_without_losing_the_last_tap() {
    // The precursor makes the lower onset earlier, but its main peak
    // arrives two samples later. Both peaks should meet at sample 19.
    let mut lower = [0.; 40];
    lower[6] = 0.12;
    lower[20] = 1.;
    for tail in [0.01, 0.25] {
        let mut upper = [0.; 40];
        upper[18] = 1.;
        upper[39] = tail;
        let ring = |el, taps| {
            [0., 90., 180., -90.].map(|az| HrirDirection {
                direction: direction(az, el),
                left: taps,
                right: taps,
            })
        };
        let mode = bilinear(&[ring(0., &lower), ring(20., &upper)].concat());
        let mid = response(&mode, 0., 10.);
        let expected = if tail < 0.1 { 1. } else { 0.5 };
        assert!((mid[19][0] - expected).abs() < 1e-5);
        assert!((mid[39][0] - tail * 0.5).abs() < 1e-6);
        assert_eq!(&response(&mode, 0., 20.)[..40], &upper.map(|v| [v; 2]));
    }
}

#[test]
fn treble_correction_respects_spacing_shadow_and_ring_endpoints() {
    let mut pulse = [0.; 64];
    pulse[32] = 1.;
    for (span, gain, active) in [(20., 2., true), (10., 2., false), (20., 8., false)] {
        let mut outer = pulse;
        outer[32] = gain;
        let mut points = Vec::new();
        for i in [-1.5_f32, -0.5, 0.5, 1.5] {
            for az in [0., 90., 180., -90.] {
                let taps = if i.abs() > 1. { &outer } else { &pulse };
                points.push(HrirDirection {
                    direction: direction(az, i * span),
                    left: taps,
                    right: if gain > 5. && i.abs() < 1. {
                        &outer
                    } else {
                        &pulse
                    },
                });
            }
        }
        let mode = bilinear(&points);
        let mid = response(&mode, 0., 0.);
        assert_eq!(mid[28][0] > 0., active);
        assert_eq!(mid[28][1], 0.);
        for el in [-0.5 * span, 0.5 * span] {
            let k = response(&mode, 0., el);
            assert_eq!(k[32][0], 1.);
            assert_eq!(k[28], [0., 0.]);
        }
    }
}

#[test]
fn polar_outer_sample_preserves_linear_delay_and_gain_in_both_hemispheres() {
    let mut pulses = [[0.; 32]; 4];
    for (i, pulse) in pulses.iter_mut().enumerate() {
        pulse[16 - i * 2] = (i + 1) as f32;
    }
    for hemisphere in [-1., 1.] {
        let mut points = Vec::new();
        for (i, el) in [30., 50., 70., 90.].into_iter().enumerate() {
            for az in [0., 90., 180., -90.] {
                points.push(HrirDirection {
                    direction: direction(az, hemisphere * el),
                    left: &pulses[i],
                    right: &pulses[3],
                });
                if el == 90. {
                    break;
                }
            }
        }
        let mode = bilinear(&points);
        let k = response(&mode, 0., hemisphere * 60.);
        let gain: f32 = k.iter().map(|v| v[0]).sum();
        let moment: f32 = k.iter().enumerate().map(|(i, v)| i as f32 * v[0]).sum();
        assert!((gain - 2.5).abs() < 1e-5);
        assert!((moment / gain - 13.).abs() < 1e-4);
        for (el, expected) in [(50., pulses[1]), (70., pulses[2])] {
            let k = response(&mode, 0., hemisphere * el);
            assert!(k.iter().zip(expected).all(|(tap, x)| tap[0] == x));
        }
    }
}

#[test]
fn polar_treble_taper_is_symmetric_and_preserves_dc() {
    // Both sequences have zero discrete curvature. The second has a much
    // steeper change to the pole and should suppress the taper completely.
    for (levels, tapered) in [([12., 8., 4., 0.], true), ([14., 8., 6., 0.], false)] {
        let pulses = levels.map(|db| {
            let mut pulse = [0.; 64];
            pulse[32] = 10f32.powf(db / 20.);
            pulse
        });
        for hemisphere in [-1., 1.] {
            let mut points = Vec::new();
            for (i, el) in [30., 50., 70., 90.].into_iter().enumerate() {
                for az in [0., 90., 180., -90.] {
                    points.push(HrirDirection {
                        direction: direction(az, hemisphere * el),
                        left: &pulses[i],
                        right: &pulses[3],
                    });
                    if el == 90. {
                        break;
                    }
                }
            }
            let mid = response(&bilinear(&points), 0., hemisphere * 60.);
            if tapered {
                assert!(mid[28][0] > 0.05);
            } else {
                assert!(mid[28][0].abs() < 1e-6);
            }
            assert_eq!(mid[28], mid[36]);
            assert_eq!(mid[32][1], 1.);
            let gain = mid.iter().map(|v| v[0]).sum::<f32>();
            assert!((gain - (pulses[1][32] + pulses[2][32]) / 2.).abs() < 1e-5);
        }
    }
}
