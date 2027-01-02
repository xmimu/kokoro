use kokoro_spatial::{Vec3, rooms::*};

const WALL: Vec3 = [0.18, 0.04, 0.01];
const CURTAIN: Vec3 = [0.96, 0.80, 0.55];
const EAR: Vec3 = [0., 1.55, -6.];
const CAR: Vec3 = [0., 0.67, 14.5];

fn doorway(i: u32) -> Portal {
    Portal {
        rooms: [i, i + 1],
        center: [0., 1.25, 3. - 6. * i as f32],
        extent: [1.15, 1.25, 0.],
        open: 1.,
    }
}
fn curtain(x: f32) -> SlidingPanel {
    SlidingPanel {
        portal_index: 1,
        offset: [x, 0., 0.],
        transmission: CURTAIN,
    }
}
fn close(a: Vec3, b: Vec3) {
    for (x, y) in a.into_iter().zip(b) {
        assert!((x - y).abs() < 1e-5, "{a:?} vs {b:?}");
    }
}

#[test]
fn direct_layers_clear_rays_and_disconnected_rooms() {
    let layers = [CURTAIN, WALL];
    for (a, b) in [(0, 0), (0, 2)] {
        let s =
            AcousticSolution::solve(&[doorway(0)], &[], &[&layers, &[]], a, EAR, b, CAR).unwrap();
        assert_eq!((s.hits, s.blocked), (1, 0.5));
        close(s.transmission, [0.1728, 0.032, 0.0055]);
        close(s.gain, [0.5864, 0.516, 0.50275]);
        assert_eq!(s.apparent, CAR);
    }
    let s = AcousticSolution::solve(&[doorway(0)], &[], &[&[]], 0, EAR, 1, [12., 0., 10.]).unwrap();
    assert_eq!(s.gain, [1.; 3]);
    assert_eq!(s.apparent, [12., 0., 10.]);
}

#[test]
fn fractions_and_materials_do_not_double_count_the_panel() {
    let frames = [doorway(0), doorway(1)];
    let solve =
        |x| AcousticSolution::solve(&frames, &[curtain(x)], &[&[CURTAIN]], 2, EAR, 0, CAR).unwrap();
    close(solve(0.).gain, CURTAIN);
    close(
        solve(1.15).gain,
        CURTAIN.map(|t| (0.5 + 0.5 * t * t).sqrt()),
    );
    close(solve(-1.15).gain, solve(1.15).gain);
    close(solve(2.55).gain, [1.; 3]);
    let mut last = solve(0.);
    for i in 1..=500 {
        let s = solve(i as f32 * 0.005);
        for k in 0..3 {
            assert!((s.gain[k] - last.gain[k]).abs() < 0.015);
            assert!((s.apparent[k] - last.apparent[k]).abs() < 0.05);
        }
        last = s;
    }
}

#[test]
fn gallery_drive_by_crosses_both_jambs_with_all_five_rays_blocked() {
    let frames = [doorway(0), doorway(1)];
    for material in [CURTAIN, [0.85, 0.35, 0.10], [0.25, 0.07, 0.01]] {
        let panel = SlidingPanel {
            transmission: material,
            ..curtain(0.)
        };
        for sign in [-1., 1.] {
            let mut last = None::<Vec3>;
            let mut peak = [0f32; 3];
            for tick in 0..182 {
                let x = sign * (42. - tick as f32 * 27.78 / 60.);
                // The first hit changes from masonry to fabric at x ~= 8.
                // The outer wall still blocks the road beyond x ~= 2.6.
                let stack = [material, WALL];
                let ray: &[Vec3] = if x.abs() > 8. {
                    &[WALL]
                } else if x.abs() > 2.6 {
                    &stack
                } else {
                    &stack[..1]
                };
                let s = AcousticSolution::solve(
                    &frames,
                    &[panel],
                    &[ray; 5],
                    2,
                    EAR,
                    0,
                    [x, CAR[1], CAR[2]],
                )
                .unwrap();
                assert_eq!(s.hits, 5);
                for k in 0..3 {
                    if let Some(prev) = last {
                        assert!(
                            (s.gain[k] - prev[k]).abs() < 0.12,
                            "x={x} {prev:?} -> {:?}",
                            s.gain
                        );
                    }
                    peak[k] = peak[k].max(s.gain[k]);
                }
                last = Some(s.gain);
            }
            close(peak, material);
        }
    }
}

#[test]
fn serial_and_unrelated_panels_conserve_power() {
    let frames = [doorway(0), doorway(1), doorway(2)];
    let mut panels = [curtain(0.), curtain(0.), curtain(1.15)];
    panels[0].portal_index = 0;
    panels[2].portal_index = 2;
    let solve = |p: &[SlidingPanel]| {
        AcousticSolution::solve(&frames, p, &[&[[0.; 3]]], 2, EAR, 0, CAR).unwrap()
    };
    close(solve(&panels).gain, CURTAIN.map(|t| t * t));
    panels[0].offset[0] = 1.15;
    panels[1].offset[0] = -1.15;
    close(solve(&panels).gain, CURTAIN.map(|t| 0.5 + 0.5 * t * t));
    panels[1].transmission = [0.; 3];
    panels[1].offset = [0.; 3];
    close(solve(&panels).gain, [0.; 3]);
    let many: Vec<_> = (0..MAX_PORTALS as u32).map(doorway).collect();
    let moving: Vec<_> = (0..many.len())
        .map(|portal_index| SlidingPanel {
            portal_index,
            ..curtain(1.15)
        })
        .collect();
    let s = AcousticSolution::solve(
        &many,
        &moving,
        &[&[[0.; 3]]],
        0,
        [0., 1., 6.],
        many.len() as u32,
        [0., 1., -200.],
    )
    .unwrap();
    close(s.gain, CURTAIN.map(|t| (0.5 + 0.5 * t * t).powi(16)));
}

#[test]
fn malformed_geometry_panels_and_hits_are_rejected() {
    let frames = [doorway(0), doorway(1)];
    let invalid = |p: &[SlidingPanel], r: &[&[Vec3]]| {
        AcousticSolution::solve(&frames, p, r, 2, EAR, 0, CAR).is_none()
    };
    assert!(invalid(&[], &[]));
    assert!(invalid(&[], &[&[] as &[Vec3]; MAX_RAYS + 1]));
    assert!(invalid(&[], &[&[WALL; MAX_LAYERS + 1]]));
    assert!(invalid(&[], &[&[[0.; 3], [f32::NAN; 3]]]));
    assert!(invalid(&[curtain(0.); 2], &[&[]]));
    for panel in [
        SlidingPanel {
            portal_index: 2,
            ..curtain(0.)
        },
        SlidingPanel {
            offset: [0., 0., 1.],
            ..curtain(0.)
        },
        SlidingPanel {
            offset: [1., 1., 0.],
            ..curtain(0.)
        },
        SlidingPanel {
            transmission: [1.1; 3],
            ..curtain(0.)
        },
        curtain(f32::NAN),
    ] {
        assert!(invalid(&[panel], &[&[]]));
    }
}
