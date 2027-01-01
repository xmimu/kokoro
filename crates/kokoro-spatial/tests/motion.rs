use kokoro_spatial::*;

const ZERO: Vec3 = [0.; 3];
fn ratio(source: f32, observer: f32) -> f32 {
    doppler_pitch(
        ZERO,
        [observer, 0., 0.],
        [10., 0., 0.],
        [source, 0., 0.],
        300.,
    )
}
#[test]
fn approaching_transducer_and_observer_obey_separate_radial_laws() {
    assert_eq!(ratio(-100., 0.), 1.5);
    assert_eq!(ratio(0., 100.), 4. / 3.);
    assert_eq!(ratio(-100., 100.), 2.);
    assert_eq!(ratio(100., -100.), 0.5);
    assert_eq!(ratio(230., 230.), 1.);
    assert_eq!(ratio(-299., 20.), 2.);
    assert_eq!(ratio(0., -400.), 0.5);
    assert_eq!(ratio(f32::MAX, 0.), 1.);
    assert_eq!(ratio(1., f32::NAN), 1.);
}

#[test]
fn flyby_and_teleport_return_to_unity_without_singularities() {
    let view = [SpatialListener::default()];
    let f = |x, z, speed| {
        spatialize_motion(
            &view,
            [x, 0., z],
            [speed, 0., 0.],
            &[1.; MAX_LISTENERS],
            &SpatialConfig::default(),
            MotionConfig::default(),
        )
    };
    for z in [0., -0.002, -0.1, -1.] {
        let mut previous = f(-1., z, 70.).mix.pitch;
        for i in -1000..=1000 {
            let m = f(i as f32 * 0.001, z, 70.);
            let p = m.mix.pitch;
            assert!((p - previous).abs() < 0.002, "{i} {z} {p} {previous}");
            if i == 0 {
                assert_eq!(p, 1.);
            } else if i < 0 {
                assert!(p >= 1.)
            } else {
                assert!(p <= 1.)
            }
            previous = p;
        }
    }
    assert_eq!(f(-0.1, 0., 70.).flags, MOTION_NEAR);
    assert_eq!(f(-3., 0., 400.).flags, MOTION_CLIPPED);
    let teleport = f(-3., 0., 9000.);
    assert_eq!(teleport.flags, MOTION_OUTLIER);
    assert_eq!(teleport.mix.pitch, 1.);
}

#[test]
fn dominant_view_uses_audible_power_then_lowest_slot() {
    let mut views = [SpatialListener::default(); 2];
    views[0].velocity = [100., 0., 0.];
    views[1].velocity = [-100., 0., 0.];
    let f = |transmission, dominant_only| {
        spatialize_motion(
            &views,
            [1., 0., 0.],
            ZERO,
            &[transmission, 1., 0., 0.],
            &SpatialConfig::default(),
            MotionConfig {
                speed_of_sound: 200.,
                near_radius: 0.,
                dominant_only,
            },
        )
    };
    assert_eq!(f(1., false).mix.pitch, 1.);
    let a = f(1., true);
    assert_eq!(a.dominant, Some(0));
    assert_eq!(a.mix.pitch, 1.5);
    let b = f(0.99, true);
    assert_eq!(b.dominant, Some(1));
    assert_eq!(b.mix.pitch, 0.5);
}
