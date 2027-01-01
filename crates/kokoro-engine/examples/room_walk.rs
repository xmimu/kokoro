//! Deterministic outdoor / hall / passage / booth traversal. Time only rendering.
use kokoro_engine::*;
use kokoro_spatial::{Listener, SpatialConfig};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use std::time::Instant;
fn main() {
    for count in [1, 32, 128] {
        for mode in ["dry", "early", "fdn"] {
            let (c, mut r) =
                create_engine(EngineConfig::new(AudioConfig::stereo_48k()).with_max_voices(128))
                    .unwrap();
            let asset = c
                .register_asset_buffer(
                    None,
                    AudioBuffer::from_planar(
                        1,
                        4800,
                        (0..4800)
                            .map(|i| (i as f32 * 0.0576).sin() * 0.004)
                            .collect(),
                    ),
                    48000,
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("room", BusId::MASTER)
                    .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                    .with_loop_mode(LoopMode::Loop)
                    .with_spatial(SpatialConfig::default()),
            )
            .unwrap();
            let mut zones = vec![];
            if mode != "dry" {
                for (name, z, size, rt) in [
                    ("hall", 0., 16., 2.1),
                    ("passage", -6., 6., 0.85),
                    ("booth", -12., 4., 0.36),
                ] {
                    let bus = c.create_bus(name, None).unwrap();
                    c.add_bus_effect(
                        bus,
                        Box::new(
                            kokoro_dsp::RoomReverb::new(
                                size,
                                rt,
                                0.48,
                                0.45,
                                if mode == "fdn" { 0.6 } else { 0. },
                            )
                            .unwrap(),
                        ),
                    )
                    .unwrap();
                    zones.push(EnvironmentZone {
                        bus,
                        center: [0., 0., z],
                        extent: [3., 2., 2.8],
                        priority: 0,
                        blend: 1.,
                        send: 0.5,
                    });
                }
                c.set_environments(&zones).unwrap();
            }
            for i in 0..count {
                c.play_event_with(
                    "room",
                    PlayOptions::new().at_position([(i % 5) as f32 - 2., 0., -5.]),
                )
                .unwrap();
            }
            let mut times = Vec::new();
            for i in 0..3000 {
                let z = 8. - 20. * (1. - (i as f32 / 1500. - 1.).abs());
                c.set_listener(Listener::at([0., 0., z])).unwrap();
                let now = Instant::now();
                r.render_block(256);
                times.push(now.elapsed().as_secs_f64() * 1e6);
                c.maintain();
            }
            times.sort_by(f64::total_cmp);
            println!(
                "{count:3} {mode:5} us p50={:.1} p95={:.1} p99={:.1} max={:.1} over_period={}",
                times[1499],
                times[2849],
                times[2969],
                times[2999],
                times.iter().filter(|&&x| x > 256e6 / 48000.).count()
            );
        }
    }
}
