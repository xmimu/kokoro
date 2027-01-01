//! Move a source past two listeners, then teleport it without inferred velocity.
//! Outputs per-phase aggregates of the opt-in single-voice probe.
use kokoro_engine::*;
use kokoro_spatial::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn main() {
    let (c, mut r) =
        create_engine(EngineConfig::new(AudioConfig::stereo_48k()).with_max_voices(1)).unwrap();
    let tone = (0..4800)
        .map(|i| 0.1 * (std::f32::consts::TAU * 440. * i as f32 / 48_000.).sin())
        .collect();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 4800, tone), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("pass", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_spatial(SpatialConfig::default()),
    )
    .unwrap();
    let emitter = c.create_emitter().unwrap();
    c.set_binaural(BinauralMode::Parametric).unwrap();
    let h = c
        .play_event_with("pass", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    c.probe_motion(Some(h)).unwrap();
    println!("phase,spans,min_pitch,max_pitch,near,dominant_switches,p95_ns,max_ns");
    for (phase, n) in [("approach", 240), ("pass", 240), ("teleport", 24)] {
        let mut costs = Vec::new();
        let mut previous = None;
        let mut switches = 0;
        let mut near = 0;
        let mut low = 2f32;
        let mut high = 0.5f32;
        for i in 0..n {
            let t = (i as f32 - if phase == "approach" { 240. } else { 0. }) / 240.;
            let obs = SpatialListener {
                camera: Listener::at([-2. * t, 0., 0.]),
                velocity: [-2., 0., 0.],
                ..Default::default()
            };
            if phase == "teleport" {
                c.set_listener(Listener::default()).unwrap();
                c.set_emitter_position(emitter, [-3., 0., 0.]).unwrap();
            } else {
                c.set_listeners(&[
                    obs,
                    SpatialListener {
                        camera: Listener::at([6., 0., 0.]),
                        ..Default::default()
                    },
                ])
                .unwrap();
                c.set_emitter_motion(emitter, [12. * t, 0., -0.05], [12., 0., 0.])
                    .unwrap();
            }
            r.render_block(200);
            let s = c.motion_sample().unwrap();
            assert_eq!(s.frames, 200);
            assert_eq!(s.selected, SpatialProfile::Parametric);
            if phase == "teleport" {
                assert_eq!(s.pitch, 1.);
            }
            if i != 0 && previous != s.listener {
                switches += 1;
            }
            previous = s.listener;
            low = low.min(s.pitch);
            high = high.max(s.pitch);
            near += u32::from(s.flags & MOTION_NEAR != 0);
            costs.push(s.render_ns);
            c.maintain();
        }
        costs.sort_unstable();
        println!(
            "{phase},{n},{low:.6},{high:.6},{near},{switches},{},{}",
            costs[(costs.len() * 95).div_ceil(100) - 1],
            costs.last().unwrap()
        );
    }
}
