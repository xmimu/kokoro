use kokoro_spatial::*;

#[test]
fn distance_curve_validates_knots_and_uses_player_distance() {
    for invalid in [
        &[(0., 0.)][..],
        &[(1., 0.)],
        &[(0.3, f32::NAN)],
        &[(f32::NAN, 1.)],
        &[(0.4, 0.6), (0.4, 0.2)],
        &[(0.9, 1.), (0.1, 0.)],
        &[(0.5, -1.)],
        &[
            (0.1, 1.),
            (0.2, 1.),
            (0.3, 1.),
            (0.4, 1.),
            (0.5, 1.),
            (0.6, 1.),
            (0.7, 1.),
        ],
    ] {
        assert!(AttenuationCurve::new(invalid).is_none());
    }
    let config = SpatialConfig {
        min_distance: 2.,
        max_distance: 10.,
        gain: 0.5,
        attenuation: AttenuationModel::Curve(
            AttenuationCurve::new(&[(0.25, 0.5), (0.75, 0.25)]).unwrap(),
        ),
    };
    for (distance, gain) in [
        (0., 0.5),
        (2., 0.5),
        (4., 0.25),
        (6., 0.1875),
        (9., 0.0625),
        (10., 0.),
    ] {
        let output = spatialize_from(
            &Listener::at([-100., 0., 0.]),
            [0.; 3],
            [distance, 0., 0.],
            &config,
        );
        assert_eq!((output.distance, output.gain), (distance, gain));
        assert!((output.pan - 1.).abs() < 1e-6);
    }
}

#[test]
fn split_views_share_one_pitch_and_normalize_power_after_occlusion() {
    let a = SpatialListener {
        camera: Listener::at([-1., 0., 0.]),
        velocity: [171.5, 0., 0.],
        ..Default::default()
    };
    let b = SpatialListener {
        camera: Listener::at([1., 0., 0.]),
        velocity: [343., 0., 0.],
        ..Default::default()
    };
    let mix = |views: &[SpatialListener], occlusion: &[f32]| {
        spatialize_listeners(
            views,
            [0.; 3],
            [0.; 3],
            occlusion,
            &SpatialConfig::default(),
        )
    };
    let both = mix(&[a, b], &[]);
    assert_eq!(both.pitch, 1.25);
    assert_eq!(both.gain, 1.);
    assert_eq!(both.left_gain, both.right_gain);
    let blocked = mix(&[a, b], &[1., 0.]);
    assert_eq!(blocked.pitch, 0.5);
    assert_eq!(blocked.right_gain, 0.);
    assert_eq!(blocked.left_gain, std::f32::consts::FRAC_1_SQRT_2);
    assert_eq!(mix(&[a; MAX_LISTENERS], &[]).gain, 1.);
    let disabled = SpatialListener { weight: 0., ..a };
    assert_eq!(mix(&[disabled, b], &[]), mix(&[b], &[]));
    let tiny = SpatialListener {
        weight: f32::from_bits(1),
        ..b
    };
    assert_eq!(mix(&[disabled, tiny], &[0., 0.75]).gain, 0.25);
}

#[test]
fn zone_blends_across_the_shell_without_an_edge_step() {
    let zone = ReverbZone {
        center: [0.; 3],
        inner_radius: 2.,
        outer_radius: 6.,
        send: 0.8,
    };
    assert!(zone.is_valid());
    for (x, expected) in [
        (0., 0.8),
        (2., 0.8),
        (3., 0.675),
        (4., 0.4),
        (6., 0.),
        (7., 0.),
    ] {
        assert!((zone.send_at([x, 0., 0.]) - expected).abs() < 1e-6);
    }
    for x in [2., 6.] {
        let delta = zone.send_at([x - 0.001, 0., 0.]) - zone.send_at([x + 0.001, 0., 0.]);
        assert!(delta.abs() < 1e-6);
    }
}
