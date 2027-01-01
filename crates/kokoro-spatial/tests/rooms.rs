use kokoro_spatial::rooms::*;
fn door(room: u32, x: f32, z: f32) -> Portal {
    Portal {
        rooms: [room, room + 1],
        center: [x, 0., z],
        extent: [1., 2., 0.],
        open: 1.,
    }
}
#[test]
fn door_edge_changes_arrival_and_preserves_visible_ray() {
    let p = door(0, 0., 0.);
    let solve = |x| PortalPath::find(&[p], 0, [x, 0., 2.], 1, [0., 0., -2.]).unwrap();
    let clear = solve(1.9);
    assert_eq!(clear.apparent, [0., 0., -2.]);
    assert_eq!(clear.bands, [1.; 3]);
    let shadow = solve(4.);
    assert!(shadow.excess_seconds > 0.);
    assert!(shadow.bands[2] < shadow.bands[1] && shadow.bands[1] < shadow.bands[0]);
    let t = -2. / (shadow.apparent[2] - 2.);
    assert!((4. + (shadow.apparent[0] - 4.) * t - 1.).abs() < 1e-4);
    for i in 0..80 {
        let x = 1.96 + i as f32 * 0.001;
        assert!((solve(x).bands[2] - solve(x + 0.001).bands[2]).abs() < 0.002);
    }
}
#[test]
fn competing_paths_closed_graph_and_bad_geometry() {
    let mut p = [door(0, 0., 1.), door(0, 5., 1.), door(1, 0., -1.)];
    let solve = |p: &[Portal]| PortalPath::find(p, 0, [0., 0., 3.], 2, [0., 0., -3.]);
    let clear = solve(&p).unwrap();
    assert_eq!((clear.hops, clear.distance), (2, 6.));
    p[0].open = 0.;
    assert!(solve(&p).unwrap().distance > 6.);
    p[1].open = 0.;
    assert!(solve(&p).is_none());
    p[1].open = 1.;
    p[2].extent = [0.; 3];
    assert!(solve(&p).is_none());
    assert!(solve(&[door(0, 0., 1.); MAX_PORTALS + 1]).is_none());
}
#[test]
fn image_order_and_surface_control_energy_and_arrival() {
    let mut room = RoomBake {
        size: [6., 3., 4.],
        ear: [1., 1., 2.],
        source: [2., 1., 2.],
        surfaces: [0.5, 0., 0., 0., 0., 0.],
        order: 1,
        rate: 48000,
    };
    let ir = room.bake().unwrap();
    let frame = (2. * 48000. / 343.) as usize;
    assert!(ir[..2 * frame].iter().all(|&x| x == 0.));
    assert!(ir.iter().skip(1).step_by(2).all(|&x| x == 0.));
    assert!((ir.iter().sum::<f32>() - 0.5 / 3.).abs() < 1e-5);
    room.order = 4;
    assert_eq!(room.bake().unwrap(), ir);
    room.surfaces = [0.65; 6];
    assert!(room.bake().unwrap().len() > ir.len());
    room.ear[1] = f32::NAN;
    assert!(room.bake().is_none());
}
