use kokoro_engine::*;
use kokoro_spatial::*;
use kokoro_types::{AudioBuffer, BusId, VoiceHandle};

fn engine() -> (EngineControl, EngineRenderer) {
    let (c, r) = create_engine(EngineConfig::default().with_max_voices(2)).unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 128, vec![0.25; 128]),
            48_000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("source", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_spatial(SpatialConfig::default()),
    )
    .unwrap();
    (c, r)
}

#[test]
fn live_probe_reports_motion_and_voice_budget_without_claiming_virtual_timing() {
    let (c, mut r) = engine();
    assert!(c.probe_motion(Some(VoiceHandle(0))).is_err());
    assert!(
        c.set_motion_config(MotionConfig {
            speed_of_sound: 0.,
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        c.set_motion_config(MotionConfig {
            near_radius: f32::NAN,
            ..Default::default()
        })
        .is_err()
    );
    c.set_motion_config(MotionConfig {
        speed_of_sound: 300.,
        near_radius: 0.25,
        dominant_only: true,
    })
    .unwrap();
    let position = [2., 0., 0.];
    let id = c.create_emitter().unwrap();
    c.set_emitter_motion(id, position, [-100., 0., 0.]).unwrap();
    let h = c
        .play_event_with("source", PlayOptions::new().on_emitter(id).with_priority(1))
        .unwrap();
    c.probe_motion(Some(h)).unwrap();
    assert_eq!(c.motion_sample(), None);
    r.render_block(128);
    let s = c.motion_sample().unwrap();
    assert_eq!((s.voice, s.frame, s.frames), (h, 0, 128));
    assert_eq!(
        (s.listener, s.distance, s.pitch, s.flags),
        (Some(0), 2., 1.5, 0)
    );
    assert_eq!(
        (s.selected, s.reason),
        (SpatialProfile::Pan, SpatialReason::Disabled)
    );
    c.set_binaural_with_voice_limit(BinauralMode::Parametric, 4096, 1)
        .unwrap();
    let winner = c
        .play_event_with(
            "source",
            PlayOptions::new().at_position(position).with_priority(255),
        )
        .unwrap();
    r.render_block(64);
    let s = c.motion_sample().unwrap();
    assert_eq!(
        (s.selected, s.reason),
        (SpatialProfile::Pan, SpatialReason::VoiceBudget)
    );
    c.pause(winner).unwrap();
    c.set_listener_motion(Listener::default(), [30., 0., 0.])
        .unwrap();
    r.render_block(256);
    let s = c.motion_sample().unwrap();
    assert_eq!(
        (s.selected, s.reason),
        (SpatialProfile::Parametric, SpatialReason::ParametricBank)
    );
    assert_eq!(s.pitch, 1.65);
    c.set_listener(Listener::default()).unwrap();
    c.set_emitter_position(id, position).unwrap();
    r.render_block(256);
    assert_eq!(c.motion_sample().unwrap().pitch, 1.);
    c.pause(h).unwrap();
    r.render_block(64);
    assert_eq!(c.motion_sample(), None);
    c.resume(h).unwrap();
    c.set_emitter_motion(id, [0.2, 0., 0.], [10., 0., 0.])
        .unwrap();
    r.render_block(64);
    assert_eq!(c.motion_sample().unwrap().flags, MOTION_NEAR);
    c.probe_motion(None).unwrap();
    r.render_block(64);
    assert_eq!(c.motion_sample(), None);
}

#[test]
fn listener_choice_changes_clock_without_resetting_spatial_mix() {
    let (c, mut r) = engine();
    let h = c
        .play_event_with("source", PlayOptions::new().at_position([1., 0., 0.]))
        .unwrap();
    c.probe_motion(Some(h)).unwrap();
    let mut views = [SpatialListener::default(); 2];
    views[1].velocity = [171.5, 0., 0.];
    views[0].weight = 0.25;
    c.set_listeners(&views).unwrap();
    r.render_block(128);
    let weighted = c.motion_sample().unwrap();
    assert_eq!(weighted.listener, Some(1));
    assert_eq!(weighted.pitch, 1.4);
    c.set_motion_config(MotionConfig {
        dominant_only: true,
        ..Default::default()
    })
    .unwrap();
    r.render_block(128);
    assert_eq!(c.motion_sample().unwrap().pitch, 1.5);
    views[1].weight = 0.;
    c.set_listeners(&views).unwrap();
    r.render_block(128);
    let selected = c.motion_sample().unwrap();
    assert_eq!(selected.listener, Some(0));
    assert_eq!(selected.pitch, 1.);
}
