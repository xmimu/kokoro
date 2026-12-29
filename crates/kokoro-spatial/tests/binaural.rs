use kokoro_spatial::*;

const FRONT: Vec3 = [0., 0., -1.];
const RIGHT: Vec3 = [1., 0., 0.];

#[test]
fn hrir_validation_rejects_invalid_geometry_sizes_and_unbounded_coefficients() {
    let valid = HrirDirection {
        direction: FRONT,
        left: &[1.],
        right: &[0.],
    };
    assert!(HrirBank::new(0, &[valid]).is_err());
    assert!(HrirBank::new(48000, &[]).is_err());
    assert!(HrirBank::new(48000, &vec![valid; MAX_HRIR_DIRECTIONS + 1]).is_err());
    for invalid in [
        HrirDirection {
            direction: [0.; 3],
            ..valid
        },
        HrirDirection {
            direction: [f32::NAN; 3],
            ..valid
        },
        HrirDirection {
            direction: [f32::INFINITY; 3],
            ..valid
        },
        HrirDirection {
            left: &[],
            right: &[],
            ..valid
        },
        HrirDirection {
            left: &[1., 0.],
            ..valid
        },
        HrirDirection {
            left: &[0.],
            ..valid
        },
        HrirDirection {
            left: &[f32::NAN],
            ..valid
        },
        HrirDirection {
            right: &[f32::INFINITY],
            ..valid
        },
        HrirDirection {
            right: &[17.],
            ..valid
        },
        HrirDirection {
            left: &[1.; MAX_HRIR_TAPS + 1],
            right: &[1.; MAX_HRIR_TAPS + 1],
            ..valid
        },
    ] {
        assert!(HrirBank::new(48000, &[invalid]).is_err());
    }
    assert!(
        HrirBank::new(
            48000,
            &[
                valid,
                HrirDirection {
                    direction: [0., 0., -2.],
                    ..valid
                }
            ]
        )
        .is_err()
    );
}

#[test]
fn nearest_measurement_uses_camera_axes_and_first_tie() {
    let bank = HrirBank::new(
        48000,
        &[
            HrirDirection {
                direction: FRONT,
                left: &[1.],
                right: &[0.],
            },
            HrirDirection {
                direction: RIGHT,
                left: &[0., -0.2],
                right: &[0.5, 0.],
            },
        ],
    )
    .unwrap();
    assert_eq!(
        (bank.sample_rate(), bank.directions(), bank.max_taps()),
        (48000, 2, 2)
    );
    assert_eq!(bank.nearest([1., 0., -1.]), &[[1., 0.]]);
    let turned = Listener {
        forward: [1., 0., 0.],
        ..Default::default()
    };
    assert_eq!(turned.local_direction(RIGHT), FRONT);
    assert_eq!(turned.local_direction([0., 1., 0.]), [0., 1., 0.]);
    assert_eq!(
        bank.nearest(turned.local_direction([0., 0., 2.])),
        &[[0., 0.5], [-0.2, 0.]]
    );
    assert_eq!(turned.local_direction(turned.position), FRONT);
}

#[test]
fn parametric_shadow_delay_and_pinna_are_bounded_at_supported_rates() {
    let mode = BinauralMode::Parametric;
    assert!(mode.max_taps(u32::MAX).is_err());
    for rate in [8000, 44100, 48000, 96000, 192000, 384000] {
        let mut taps = [[0.; 2]; MAX_HRIR_TAPS];
        let n = mode.add_response(rate, RIGHT, 1., &mut taps);
        assert!(n <= mode.max_taps(rate).unwrap());
        assert!(taps[0][1] > 0.9);
        let start = taps.iter().position(|t| t[0] != 0.).unwrap();
        assert_eq!(start, (rate as f32 * 0.00063).floor() as usize);
        let dc = taps.iter().map(|h| h[0]).sum::<f32>();
        let hf = taps
            .iter()
            .enumerate()
            .map(|(i, h)| if i % 2 == 0 { h[0] } else { -h[0] })
            .sum::<f32>()
            .abs();
        assert!(hf < dc * 0.3 && dc < taps[0][1]);
        for direction in [[0., 1., 0.], [0., 0., 1.]] {
            taps.fill([0.; 2]);
            let n = mode.add_response(rate, direction, 1., &mut taps);
            assert!(taps[1..n].iter().any(|h| h[0] != 0.));
        }
    }
}
