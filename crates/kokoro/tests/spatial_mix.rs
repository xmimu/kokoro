//! Cross-module regression through the facade used by Rust hosts.
use kokoro::prelude::*;

fn room_mix(block: usize) -> Vec<f32> {
    let config = EngineConfig::new(AudioConfig {
        channels: 1,
        max_block_size: block,
        ..AudioConfig::stereo_48k()
    })
    .with_max_voices(1);
    let mut management = VoiceManagementConfig::new(2);
    management.realize_fade_ms = 0.;
    let (c, mut r) = create_engine_with_voice_management(config, management).unwrap();
    c.set_playback_diagnostics(true);
    // Only the zone -> room -> output send bypasses the muted parent.
    let parent = c.create_bus("muted", None).unwrap();
    let dry = c.create_bus("source", Some(parent)).unwrap();
    let room = c.create_bus("room", Some(parent)).unwrap();
    let output = c.create_bus("output", None).unwrap();
    c.set_bus_mute(parent, true).unwrap();
    c.set_reverb_zones(
        room,
        &[ReverbZone {
            center: [0.; 3],
            inner_radius: 1.,
            outer_radius: 2.,
            send: 0.5,
        }],
    )
    .unwrap();
    c.set_bus_send(room, output, 0.).unwrap();
    c.save_snapshot("room").unwrap();
    let target = BusParameterTarget::SendGain {
        source: room,
        target: output,
    };
    c.bind_bus_parameter(BusParameterMapping::new("depth", target, 0., 1., 0., 1.))
        .unwrap();
    c.set_parameter("depth", 1.).unwrap();
    let emitter = c.create_emitter().unwrap();
    c.set_emitter_motion(emitter, [0., 0., -1.], [0.; 3])
        .unwrap();
    c.set_listeners(&[SpatialListener::default(); 2]).unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.5; 32]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("loop", dry)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let voice = c
        .play_event_with("loop", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    let mut pcm = Vec::new();
    let mut render = |n| {
        let start = pcm.len();
        pcm.resize(start + n, 0.);
        r.render_interleaved(&mut pcm[start..]);
        c.maintain();
        pcm[start + n - 1]
    };
    assert_eq!(render(300), 0.25);
    c.replace_bus_sends(&[]).unwrap();
    assert_eq!(render(37), 0.);
    assert_eq!(c.stats().virtual_voices, 1);
    c.apply_snapshot("room").unwrap();
    assert_eq!(render(1), 0.25);
    assert_eq!(c.stats().virtual_voices, 0);
    // Blocking just one view halves power while the route stays open.
    c.set_emitter_occlusion(
        emitter,
        1,
        Occlusion {
            sample_frame: c.sample_position(),
            amount: 1.,
        },
    )
    .unwrap();
    assert!((render(240) - 0.25 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    c.clear_parameter("depth").unwrap();
    assert_eq!(render(241), 0.);
    assert_eq!(c.stats().virtual_voices, 1);
    let edges: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
        .filter(|e| {
            e.handle == voice
                && matches!(
                    e.kind,
                    VoiceEventKind::RouteMuted | VoiceEventKind::RouteRestored
                )
        })
        .map(|e| (e.kind, e.sample_position))
        .collect();
    assert_eq!(
        edges,
        [
            (VoiceEventKind::RouteMuted, 300),
            (VoiceEventKind::RouteRestored, 337),
            (VoiceEventKind::RouteMuted, 818)
        ]
    );
    pcm
}

#[test]
fn automated_zone_return_survives_route_replacement_and_snapshot_recall() {
    let reference = room_mix(1);
    for block in [64, 257, 512] {
        assert_eq!(room_mix(block), reference);
    }
}
