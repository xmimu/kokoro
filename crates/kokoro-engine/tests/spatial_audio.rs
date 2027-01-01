use kokoro_dsp::Reverb;
use kokoro_engine::*;
use kokoro_spatial::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, EmitterId};

const RATE: u32 = 48_000;
const ORIGIN: Vec3 = [0.; 3];
const FLAT: SpatialConfig = SpatialConfig {
    min_distance: 1.,
    max_distance: 5000.,
    attenuation: AttenuationModel::None,
    gain: 1.,
};
const ROOM: ReverbZone = ReverbZone {
    center: ORIGIN,
    inner_radius: 2.,
    outer_radius: 6.,
    send: 0.8,
};

fn engine(block: usize, channels: u16, managed: bool) -> (EngineControl, EngineRenderer) {
    let config = EngineConfig::new(AudioConfig {
        sample_rate: RATE,
        channels,
        max_block_size: block,
    })
    .with_max_voices(2);
    if managed {
        let mut m = VoiceManagementConfig::new(4);
        m.realize_fade_ms = 0.;
        create_engine_with_voice_management(config, m).unwrap()
    } else {
        create_engine(config).unwrap()
    }
}

fn register(c: &EngineControl, samples: Vec<f32>, spatial: SpatialConfig, mode: LoopMode) {
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, samples.len(), samples),
            RATE,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(mode)
            .with_on_realize(RealizePolicy::PlayFromElapsedTime)
            .with_spatial(spatial)
            .with_fades(0., 0.),
    )
    .unwrap();
}

fn pcm(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.; frames * r.audio_config().channels as usize];
    r.render_interleaved(&mut out);
    assert!(out.iter().all(|x| x.is_finite()));
    out
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
}

fn occlude(c: &EngineControl, id: EmitterId, slot: usize, amount: f32) {
    c.set_emitter_occlusion(
        id,
        slot,
        Occlusion {
            sample_frame: c.sample_position(),
            amount,
        },
    )
    .unwrap();
}

#[test]
fn camera_turn_keeps_curve_distance_and_crossfades_pan_once() {
    let spatial = SpatialConfig {
        min_distance: 0.,
        max_distance: 10.,
        attenuation: AttenuationModel::Curve(AttenuationCurve::new(&[(0.5, 0.25)]).unwrap()),
        gain: 1.,
    };
    for block in [1, 64, 257] {
        let (c, mut r) = engine(block, 2, false);
        register(&c, vec![1.; 32], spatial, LoopMode::Loop);
        let mut view = SpatialListener {
            camera: Listener::at([-100., 0., 0.]),
            attenuation_position: Some(ORIGIN),
            ..Default::default()
        };
        c.set_listeners(&[view]).unwrap();
        c.play_event_with("tone", PlayOptions::new().at_position([5., 0., 0.]))
            .unwrap();
        near(pcm(&mut r, 1)[1], 0.25);
        view.camera.forward = [0., 0., 1.];
        c.set_listeners(&[view]).unwrap();
        let half = pcm(&mut r, 120);
        near(half[238], 0.125);
        near(half[239], 0.125);
        c.set_listeners(&[view]).unwrap();
        let end = pcm(&mut r, 120);
        near(end[238], 0.25);
        near(end[239], 0.);
        c.set_listener(Listener::default()).unwrap();
        near(pcm(&mut r, 240)[479], 0.25);
    }
}

#[test]
fn split_screen_uses_independent_anchors_weights_and_measurement_slots() {
    let (c, mut r) = engine(64, 2, true);
    register(&c, vec![1.; 64], SpatialConfig::default(), LoopMode::Loop);
    let id = c.create_emitter().unwrap();
    let a = SpatialListener {
        camera: Listener::at([-5., 0., 0.]),
        attenuation_position: Some([-1., 0., 0.]),
        weight: 0.25,
        ..Default::default()
    };
    let b = SpatialListener {
        camera: Listener::at([10., 0., 0.]),
        attenuation_position: Some([2., 0., 0.]),
        weight: 0.75,
        ..Default::default()
    };
    c.set_listener(Listener::default()).unwrap();
    c.set_listeners(&[a, b]).unwrap();
    occlude(&c, id, 1, 0.5);
    c.set_emitter_position(id, ORIGIN).unwrap();
    c.play_event_with("tone", PlayOptions::new().on_emitter(id))
        .unwrap();
    let first = pcm(&mut r, 1);
    near(first[0], 0.75_f32.sqrt() * 0.25);
    near(first[1], 0.5);
    occlude(&c, id, 0, 1.);
    let end = pcm(&mut r, 240);
    near(end[478], first[0]);
    near(end[479], 0.);
    assert_eq!(c.stats().virtual_voices, 0);
    // A legacy call identical to the old pose must still leave split mode.
    c.set_listener(Listener::default()).unwrap();
    pcm(&mut r, 241);
    assert_eq!(c.stats().virtual_voices, 1);
}

#[test]
fn occlusion_discards_late_results_and_virtualizes_after_the_pcm_ramp() {
    for block in [1, 64, 257] {
        let (c, mut r) = engine(block, 1, true);
        register(&c, vec![1.; 16], FLAT, LoopMode::Loop);
        let id = c.create_emitter().unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        assert_eq!(pcm(&mut r, 37), vec![1.; 37]);
        occlude(&c, id, 0, 1.);
        c.set_emitter_occlusion(
            id,
            0,
            Occlusion {
                sample_frame: 36,
                amount: 0.,
            },
        )
        .unwrap();
        let fall = pcm(&mut r, 260);
        near(fall[119], 0.5);
        assert!(fall[239..].iter().all(|&x| x == 0.));
        assert_eq!(c.stats().virtual_voices, 1);
        assert!(
            std::iter::from_fn(|| c.poll_voice_event())
                .any(|e| e.kind == VoiceEventKind::Virtualized && e.sample_position == 277)
        );
        occlude(&c, id, 0, 0.5);
        near(pcm(&mut r, 1)[0], 0.5);
        c.destroy_emitter(id).unwrap();
        near(pcm(&mut r, 240)[239], 1.);
        assert!(
            c.set_emitter_occlusion(id, 0, Occlusion::default())
                .is_err()
        );
    }
}

#[test]
fn doppler_ramps_survive_virtual_elapsed_time_and_position_only_teleports() {
    let run = |block, park| {
        let (c, mut r) = engine(block, 1, true);
        register(
            &c,
            (0..4096).map(|x| x as f32 / 4096.).collect(),
            FLAT,
            LoopMode::Loop,
        );
        let id = c.create_emitter().unwrap();
        c.set_emitter_motion(id, [1., 0., 0.], [-171.5, 0., 0.])
            .unwrap();
        let h = c
            .play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        let fast = pcm(&mut r, 32);
        near(fast[20], 40. / 4096.);
        if park {
            c.virtualize_voice(h).unwrap();
        }
        c.set_emitter_position(id, [1., 0., 0.]).unwrap();
        let ramp = pcm(&mut r, 120);
        if park {
            assert_eq!(c.stats().virtual_voices, 1);
            assert!(ramp.iter().all(|&s| s == 0.));
            c.realize_voice(h).unwrap();
        } else {
            near(ramp[1] - ramp[0], 2. / 4096.);
        }
        let mut result = pcm(&mut r, 160);
        near(result[159] - result[158], 1. / 4096.);
        c.set_emitter_positions([(id, [-1000., 0., 0.])]).unwrap();
        result.extend(pcm(&mut r, 256));
        near(result[415] - result[159], 256. / 4096.);
        result
    };
    let reference = run(1, false);
    for block in [1, 64, 257] {
        assert_eq!(run(block, false), reference);
        assert_eq!(run(block, true), reference);
    }
}

#[test]
fn listener_velocity_affects_late_catch_up_and_natural_eof() {
    let (c, mut r) = engine(64, 1, false);
    register(
        &c,
        (0..128).map(|x| x as f32 / 128.).collect(),
        FLAT,
        LoopMode::Once,
    );
    c.set_listeners(&[SpatialListener {
        velocity: [171.5, 0., 0.],
        ..Default::default()
    }])
    .unwrap();
    pcm(&mut r, 16);
    c.schedule_event_with_policy(
        "tone",
        0,
        PlayOptions::new().at_position([1., 0., 0.]),
        LatePolicy::CatchUp,
    )
    .unwrap();
    let out = pcm(&mut r, 80);
    near(out[0], 24. / 128.);
    near(out[68], 126. / 128.);
    assert!(out[70..].iter().all(|&v| v == 0.));
    assert_eq!(c.stats().completed_voices, 1);
}

#[test]
fn zone_send_is_per_source_and_managed_wet_only_path_tracks_boundary() {
    for block in [1, 64, 257] {
        let (c, mut r) = engine(block, 1, true);
        c.set_playback_diagnostics(true);
        let dry = c.create_bus("dry", None).unwrap();
        let wet = c.create_bus("return", None).unwrap();
        c.set_bus_mute(dry, true).unwrap();
        c.set_reverb_zones(wet, &[ROOM, ROOM]).unwrap();
        register(&c, vec![1.; 32], FLAT, LoopMode::Loop);
        let inside = c
            .play_event_with(
                "tone",
                PlayOptions::new().on_bus(dry).at_position([2., 0., 0.]),
            )
            .unwrap();
        c.play_event_with(
            "tone",
            PlayOptions::new().on_bus(dry).at_position([7., 0., 0.]),
        )
        .unwrap();
        near(pcm(&mut r, 8)[0], 0.8);
        assert_eq!(c.stats().virtual_voices, 1);
        c.set_voice_position(inside, [4., 0., 0.]).unwrap();
        let shell = pcm(&mut r, 240);
        near(shell[119], 0.6);
        near(shell[239], 0.4);
        c.set_voice_position(inside, [6., 0., 0.]).unwrap();
        let outside = pcm(&mut r, 241);
        near(outside[119], 0.2);
        near(outside[239], 0.);
        assert_eq!(c.stats().virtual_voices, 2);
        let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
            .filter(|e| e.handle == inside)
            .collect();
        for kind in [VoiceEventKind::RouteMuted, VoiceEventKind::Virtualized] {
            assert!(
                events
                    .iter()
                    .any(|e| e.kind == kind && e.sample_position == 488)
            );
        }
        c.set_voice_position(inside, ORIGIN).unwrap();
        near(pcm(&mut r, 1)[0], 0.8);
        c.set_reverb_zones(wet, &[]).unwrap();
        near(pcm(&mut r, 240)[239], 0.);
    }
}

#[test]
fn wet_impulse_tail_outlives_the_voice_and_region() {
    let run = |block| {
        let (c, mut r) = engine(block, 2, false);
        let wet = c.create_bus("wet", None).unwrap();
        c.add_bus_effect(wet, Box::new(Reverb::new(0.5, 0.4, 1.).with_dry(0.)))
            .unwrap();
        c.set_reverb_zones(wet, &[ROOM]).unwrap();
        register(&c, vec![1.], FLAT, LoopMode::Once);
        c.play_event_with("tone", PlayOptions::new().at_position(ORIGIN))
            .unwrap();
        let start = pcm(&mut r, 1);
        near(start[0], std::f32::consts::FRAC_1_SQRT_2);
        assert_eq!(c.stats().active_voices, 0);
        c.set_reverb_zones(wet, &[]).unwrap();
        let tail = pcm(&mut r, 4096);
        assert!(tail[2000..].iter().any(|s| s.abs() > 0.001));
        tail
    };
    assert_eq!(run(64), run(257));
}

#[test]
fn teleport_across_the_camera_changes_distance_and_pan_without_a_spike() {
    let run = |block| {
        let (c, mut r) = engine(block, 2, true);
        register(&c, vec![1.; 8], SpatialConfig::default(), LoopMode::Loop);
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, [1., 0., 0.]).unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        near(pcm(&mut r, 1)[1], 1.);
        c.set_emitter_positions([(id, [-10., 0., 0.])]).unwrap();
        let out = pcm(&mut r, 241);
        let (frames, remainder) = out.as_chunks::<2>();
        assert!(remainder.is_empty());
        for (i, frame) in frames.iter().enumerate() {
            let t = ((i + 1) as f32 / 240.).min(1.);
            near(frame[0], 0.1 * t);
            near(frame[1], 1. - t);
        }
        out
    };
    assert_eq!(run(1), run(257));
}

#[test]
fn streaming_and_decoded_doppler_match_across_a_velocity_change() {
    let run = |stream| {
        let (c, mut r) = engine(if stream { 64 } else { 257 }, 2, false);
        let wav = kokoro_testdata::TONE_WAV;
        let asset = if stream {
            c.load_asset_bytes_streaming("wave", wav, Some("wav"))
        } else {
            c.load_asset_bytes("wave", wav, Some("wav"))
        }
        .unwrap();
        c.register_event(
            EventDefinition::new("tone", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_spatial(FLAT),
        )
        .unwrap();
        let id = c.create_emitter().unwrap();
        c.set_emitter_motion(id, [1., 0., 0.], [-171.5, 0., 0.])
            .unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        r.render_planar_offline(&mut AudioBuffer::new(2, 128));
        c.set_emitter_motion(id, [1., 0., 0.], [343., 0., 0.])
            .unwrap();
        let mut out = AudioBuffer::new(2, 2048);
        r.render_planar_offline(&mut out);
        assert_eq!(c.stats().stream_underruns, 0);
        assert!(out.peak() > 0.01);
        out
    };
    let reference = run(false);
    let stream = run(true);
    for (&a, &b) in reference.samples().iter().zip(stream.samples()) {
        near(a, b);
    }
}

#[test]
fn queue_full_does_not_commit_velocity_or_split_mode() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_commands(1)).unwrap();
    let id = c.create_emitter().unwrap();
    c.set_listener(Listener::default()).unwrap();
    assert!(matches!(
        c.set_listeners(&[SpatialListener::default(); 2]),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    c.set_listener(Listener::default()).unwrap();
    assert_eq!(c.stats().pending_commands, 0);
    c.set_emitter_position(id, ORIGIN).unwrap();
    assert!(matches!(
        c.set_emitter_motion(id, ORIGIN, [1.; 3]),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    c.set_emitter_motion(id, ORIGIN, [1.; 3]).unwrap();
    assert_eq!(c.stats().pending_commands, 1);
}

#[test]
fn invalid_scene_inputs_fail_before_enqueue() {
    let (c, _r) = engine(64, 1, false);
    let bad = SpatialListener {
        weight: 0.,
        ..Default::default()
    };
    assert!(c.set_listeners(&[bad]).is_err());
    assert!(
        c.set_listeners(&[SpatialListener::default(); MAX_LISTENERS + 1])
            .is_err()
    );
    assert!(
        c.set_listeners(&[SpatialListener {
            velocity: [f32::NAN; 3],
            ..Default::default()
        }])
        .is_err()
    );
    let id = c.create_emitter().unwrap();
    assert!(
        c.set_emitter_motion(id, ORIGIN, [f32::INFINITY; 3])
            .is_err()
    );
    for (slot, sample_frame, amount) in [
        (MAX_LISTENERS, 0, 0.),
        (0, 1, 0.),
        (0, 0, f32::NAN),
        (0, 0, 1.1),
    ] {
        assert!(
            c.set_emitter_occlusion(
                id,
                slot,
                Occlusion {
                    sample_frame,
                    amount
                }
            )
            .is_err()
        );
    }
    assert!(c.set_reverb_zones(BusId::MASTER, &[ROOM]).is_err());
    assert!(c.set_reverb_zones(BusId(999), &[ROOM]).is_err());
    assert!(
        c.set_reverb_zones(
            BusId::MASTER,
            &[ReverbZone {
                outer_radius: 1.,
                ..ROOM
            }]
        )
        .is_err()
    );
    assert_eq!(c.stats().pending_commands, 0);
}

fn wall(sample_frame: u64, valid_frames: u32, transmission: [f32; 3]) -> Propagation {
    Propagation {
        sample_frame,
        valid_frames,
        blocked: 1.,
        transmission,
    }
}

#[test]
fn propagation_expires_before_admission_at_the_same_sample() {
    for block in [1, 7, 32] {
        let (c, mut r) = engine(block, 1, true);
        register(&c, vec![1.; 1], FLAT, LoopMode::Once);
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, ORIGIN).unwrap();
        c.set_emitter_propagation(id, 0, wall(0, 7, [0.; 3]))
            .unwrap();
        for frame in [6, 7, 8] {
            c.schedule_event_with("tone", frame, PlayOptions::new().on_emitter(id))
                .unwrap();
        }
        assert_eq!(pcm(&mut r, 9), [0., 0., 0., 0., 0., 0., 0., 1., 1.]);
        assert_eq!(c.stats().rejected_plays, 1);
        assert_eq!(c.stats().completed_voices, 2);

        c.set_emitter_propagation(id, 0, wall(9, 7, [0.; 3]))
            .unwrap();
        pcm(&mut r, 7);
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        assert_eq!(pcm(&mut r, 1), [1.]);

        // A delayed result that already expired advances the watermark.
        c.set_emitter_propagation(id, 0, wall(13, 2, [0.; 3]))
            .unwrap();
        c.set_emitter_propagation(id, 0, wall(12, 64, [0.; 3]))
            .unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        assert_eq!(pcm(&mut r, 1), [1.]);
    }
}

#[test]
fn door_expiry_and_delayed_updates_follow_audio_time() {
    let run = |block| {
        let (c, mut r) = engine(block, 1, false);
        register(&c, vec![1.; 512], FLAT, LoopMode::Loop);
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, ORIGIN).unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        pcm(&mut r, 37);
        for bad in [
            wall(38, 1, [0.; 3]),
            wall(0, 0, [1.; 3]),
            wall(0, 10, [f32::NAN; 3]),
        ] {
            assert!(c.set_emitter_propagation(id, 0, bad).is_err());
        }
        c.set_emitter_propagation(id, 0, wall(30, 307, [0.25; 3]))
            .unwrap();
        c.set_emitter_propagation(id, 0, wall(29, 500, [1.; 3]))
            .unwrap();
        let mut a = pcm(&mut r, 540);
        near(a[239], 0.25);
        near(a[299], 0.25);
        near(a[300], 0.25 + 0.75 / 240.);
        near(a[539], 1.);
        c.set_emitter_propagation(id, 0, wall(29, 4096, [0.; 3]))
            .unwrap();
        assert_eq!(pcm(&mut r, 10), [1.; 10]);
        for t in [[0.9, 0.5, 0.1], [0.3, 0.2, 0.1], [1.; 3]] {
            c.set_emitter_propagation(id, 0, wall(c.sample_position(), 480, t))
                .unwrap();
            a.extend(pcm(&mut r, 320));
        }
        assert!(a.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01));
        a
    };
    let a = run(1);
    assert_eq!(a, run(37));
    assert_eq!(a, run(512));
}
#[test]
fn material_response_across_bands() {
    let measure = |hz: f32, blocked: f32| {
        let (c, mut r) = engine(257, 1, false);
        register(
            &c,
            (0..4800)
                .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48000.).sin())
                .collect(),
            FLAT,
            LoopMode::Loop,
        );
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, ORIGIN).unwrap();
        c.set_emitter_propagation(
            id,
            0,
            Propagation {
                blocked,
                ..wall(0, 12000, [0.8, 0.4, 0.1])
            },
        )
        .unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        pcm(&mut r, 4800);
        (pcm(&mut r, 4800).into_iter().map(|x| x * x).sum::<f32>() / 2400.).sqrt()
    };
    let amps = [50., 1200., 16000.].map(|hz| measure(hz, 1.));
    eprintln!("material gain {amps:?}");
    assert!(
        (amps[0] - 0.8).abs() < 0.02
            && (amps[1] - 0.4).abs() < 0.08
            && (amps[2] - 0.1).abs() < 0.04
    );
    near(measure(1200., 0.), 1.);
    assert!((measure(50., 0.5) - 0.9).abs() < 0.02);
}

const CONE: Directivity = Directivity {
    forward: [0., 0., 2.],
    inner_degrees: 60.,
    outer_degrees: 120.,
    outer_gain: 0.2,
};

#[test]
fn emitter_cone_and_air_follow_anchor_independently_of_wall_expiry() {
    fn run(block: usize) -> Vec<f32> {
        let (c, mut r) = engine(block, 1, false);
        register(&c, vec![1.; 64], FLAT, LoopMode::Loop);
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, [0., 0., -10.]).unwrap();
        c.set_emitter_air_absorption(id, [1.; 3]).unwrap();
        c.set_emitter_directivity(id, Some(CONE)).unwrap();
        c.set_emitter_propagation(id, 0, wall(0, 128, [0.5; 3]))
            .unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        let g = 10f32.powf(-0.5);
        let mut out = pcm(&mut r, 368);
        near(out[127], g * 0.5);
        near(out[128], g * (0.5 + 0.5 / 240.));
        near(out[367], g);
        for (anchor, expected) in [
            ([10., 0., -10.], 0.6 * g),
            ([0., 0., -20.], 0.2 * g),
            ([0., 0., -10.], 1.),
        ] {
            c.set_attenuation_position(Some(anchor)).unwrap();
            out.extend(pcm(&mut r, 240));
            near(*out.last().unwrap(), expected);
        }
        c.set_emitter_positions([(id, [0., 0., 10.])]).unwrap();
        out.extend(pcm(&mut r, 240));
        near(*out.last().unwrap(), 0.02);
        c.set_emitter_air_absorption(id, [0.; 3]).unwrap();
        out.extend(pcm(&mut r, 240));
        near(*out.last().unwrap(), 0.2);
        c.set_emitter_directivity(id, None).unwrap();
        out.extend(pcm(&mut r, 240));
        near(*out.last().unwrap(), 1.);
        assert!(out.windows(2).all(|w| (w[1] - w[0]).abs() < 0.005));
        out
    }
    let a = run(1);
    assert_eq!(a, run(37));
    assert_eq!(a, run(512));
}

#[test]
fn cone_split_listener_power_and_slot_reactivation() {
    let (c, mut r) = engine(128, 1, false);
    register(&c, vec![1.; 64], FLAT, LoopMode::Loop);
    let id = c.create_emitter().unwrap();
    c.set_emitter_position(id, ORIGIN).unwrap();
    let views = [1., -1.].map(|z| SpatialListener {
        attenuation_position: Some([0., 0., z]),
        ..Default::default()
    });
    c.set_listeners(&views).unwrap();
    c.set_emitter_directivity(id, Some(CONE)).unwrap();
    c.play_event_with("tone", PlayOptions::new().on_emitter(id))
        .unwrap();
    near(pcm(&mut r, 256)[255], 0.52f32.sqrt());
    c.set_listeners(&views[..1]).unwrap();
    c.set_emitter_directivity(id, None).unwrap();
    c.set_listeners(&views).unwrap();
    near(pcm(&mut r, 256)[255], 1.);
    c.set_emitter_directivity(id, Some(CONE)).unwrap();
    c.set_emitter_air_absorption(id, [2.; 3]).unwrap();
    c.destroy_emitter(id).unwrap();
    near(pcm(&mut r, 256)[255], 1.);
    assert!(c.set_emitter_air_absorption(id, [0.; 3]).is_err());
    assert!(c.set_emitter_directivity(id, None).is_err());
}

#[test]
fn emission_rejects_invalid_settings_before_enqueue() {
    let (c, mut r) = engine(256, 2, false);
    let id = c.create_emitter().unwrap();
    pcm(&mut r, 256);
    for bad in [
        Directivity {
            forward: ORIGIN,
            ..CONE
        },
        Directivity {
            forward: [f32::INFINITY; 3],
            ..CONE
        },
        Directivity {
            inner_degrees: 120.,
            ..CONE
        },
        Directivity {
            outer_degrees: 180.01,
            ..CONE
        },
        Directivity {
            outer_gain: f32::NAN,
            ..CONE
        },
        Directivity {
            inner_degrees: -1.,
            ..CONE
        },
    ] {
        assert!(c.set_emitter_directivity(id, Some(bad)).is_err());
    }
    for bad in [-1., 12.1, f32::INFINITY, f32::NAN] {
        assert!(c.set_emitter_air_absorption(id, [0., bad, 0.]).is_err());
    }
    assert_eq!(c.stats().pending_commands, 0);
}

#[test]
fn air_is_band_specific_and_multiplies_material_before_normalization() {
    let response = |hz: f32| {
        let (c, mut r) = engine(257, 1, false);
        register(
            &c,
            (0..4800)
                .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48000.).sin())
                .collect(),
            FLAT,
            LoopMode::Loop,
        );
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, [0., 0., -10.]).unwrap();
        c.set_emitter_propagation(id, 0, wall(0, 12000, [0.5, 1., 1.]))
            .unwrap();
        c.set_emitter_air_absorption(id, [0., 0.60206, 1.20412])
            .unwrap();
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        pcm(&mut r, 4800);
        (pcm(&mut r, 4800).into_iter().map(|x| x * x).sum::<f32>() / 2400.).sqrt()
    };
    let gains = [50., 1200., 16000.].map(response);
    eprintln!("10m material and air gain {gains:?}");
    assert!(
        (gains[0] - 0.5).abs() < 0.01
            && (gains[1] - 0.5).abs() < 0.04
            && (gains[2] - 0.25).abs() < 0.03
    );
}

fn hall(bus: BusId) -> EnvironmentZone {
    EnvironmentZone {
        bus,
        center: ORIGIN,
        extent: [2., 2., 2.],
        blend: 2.,
        priority: 1,
        send: 1.,
    }
}

#[test]
fn immediate_admission_uses_only_preceding_listener_and_environment_commands() {
    for scheduled in [false, true] {
        let (c, mut r) = engine(64, 1, true);
        register(&c, vec![0.5; 4], FLAT, LoopMode::Once);
        let bus = c.create_bus("hall", None).unwrap();
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, ORIGIN).unwrap();
        occlude(&c, id, 0, 1.);
        let options = PlayOptions::new().on_emitter(id);
        c.play_event_with("tone", options).unwrap();
        c.set_environments(&[hall(bus)]).unwrap();
        if scheduled {
            c.schedule_event_with("tone", 0, options).unwrap();
        } else {
            c.play_event_with("tone", options).unwrap();
        }
        assert_eq!(pcm(&mut r, 4), [0.5; 4]);
        assert_eq!(c.stats().rejected_plays, 1);

        c.set_listener(Listener::at([10., 0., 0.])).unwrap();
        pcm(&mut r, 3200);
        c.play_event_with("tone", options).unwrap();
        c.set_listeners(&[SpatialListener::default()]).unwrap();
        c.play_event_with("tone", options).unwrap();
        assert!(pcm(&mut r, 4)[3] > 0.);
        assert_eq!(c.stats().rejected_plays, 2);
        assert_eq!(c.stats().completed_voices, 2);
    }
}

#[test]
fn blocked_direct_still_reflects_and_tail_outlives_voice() {
    for block in [1, 37, 512] {
        let (c, mut r) = engine(block, 2, false);
        let bus = c.create_bus("hall", None).unwrap();
        c.add_bus_effect(
            bus,
            Box::new(kokoro_dsp::RoomReverb::new(5., 0.4, 0.4, 1., 1.).unwrap()),
        )
        .unwrap();
        c.set_environments(&[hall(bus)]).unwrap();
        register(&c, vec![1.; 1], FLAT, LoopMode::Once);
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, [1., 0., 0.]).unwrap();
        occlude(&c, id, 0, 1.);
        c.play_event_with("tone", PlayOptions::new().on_emitter(id))
            .unwrap();
        let x = pcm(&mut r, 241);
        assert!(x[..480].iter().all(|v| *v == 0.));
        near(x[480], 0.65);
        near(x[481], 0.65 * 0.23);
        c.set_environments(&[]).unwrap();
        let tail = pcm(&mut r, 48000);
        assert!(tail[4000..8000].iter().any(|x| x.abs() > 0.0001));
        assert!(tail[90000..].iter().all(|x| *x == 0.));
    }
}

#[test]
fn listener_regions_share_coverage_by_priority_and_ramp_independently() {
    let (c, mut r) = engine(64, 1, true);
    let a = c.create_bus("A", None).unwrap();
    let b = c.create_bus("B", None).unwrap();
    let low = EnvironmentZone {
        extent: [10., 0., 0.],
        priority: 0,
        ..hall(b)
    };
    c.set_environments(&[low, hall(a)]).unwrap();
    assert!(
        c.set_environments(&[EnvironmentZone {
            blend: f32::NAN,
            ..low
        }])
        .is_err()
    );
    register(&c, vec![1.; 64], FLAT, LoopMode::Loop);
    let id = c.create_emitter().unwrap();
    c.set_emitter_position(id, ORIGIN).unwrap();
    occlude(&c, id, 0, 1.);
    c.play_event_with("tone", PlayOptions::new().on_emitter(id))
        .unwrap();
    near(pcm(&mut r, 256)[255], 1.);
    near(c.bus_meter(a).unwrap().peak, 1.);
    near(c.bus_meter(b).unwrap().peak, 0.);
    c.set_listener(Listener::at([3., 0., 0.])).unwrap();
    assert!(pcm(&mut r, 3200).iter().all(|x| (x - 1.).abs() < 0.0001));
    near(c.bus_meter(a).unwrap().peak, 0.5);
    near(c.bus_meter(b).unwrap().peak, 0.5);
    c.set_environments(&[low, EnvironmentZone { bus: a, ..low }])
        .unwrap();
    pcm(&mut r, 3200);
    near(c.bus_meter(a).unwrap().peak, 0.5);
    near(c.bus_meter(b).unwrap().peak, 0.5);
    c.set_environments(&[]).unwrap();
    let x = pcm(&mut r, 3250);
    assert!(x.windows(2).all(|p| (p[1] - p[0]).abs() < 0.0004));
    near(x[3249], 0.);
}
