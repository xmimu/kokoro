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
