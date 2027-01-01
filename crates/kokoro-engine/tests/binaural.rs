use kokoro_engine::*;
use kokoro_spatial::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

const SR: u32 = 48_000;
const RIGHT: Vec3 = [1., 0., 0.];
const LEFT: Vec3 = [-1., 0., 0.];
const FRONT: Vec3 = [0., 0., -1.];

fn config(block: usize) -> EngineConfig {
    EngineConfig::new(AudioConfig {
        max_block_size: block,
        ..Default::default()
    })
    .with_max_voices(1)
}

fn bank(left: &[f32], right: &[f32]) -> BinauralMode {
    BinauralMode::Hrir(
        HrirBank::new(
            SR,
            &[HrirDirection {
                direction: FRONT,
                left,
                right,
            }],
        )
        .unwrap(),
    )
}

fn directional() -> BinauralMode {
    BinauralMode::Hrir(
        HrirBank::new(
            SR,
            &[
                HrirDirection {
                    direction: LEFT,
                    left: &[1.],
                    right: &[0.],
                },
                HrirDirection {
                    direction: RIGHT,
                    left: &[0.],
                    right: &[1.],
                },
            ],
        )
        .unwrap(),
    )
}

fn register(c: &EngineControl, name: &str, samples: Vec<f32>, mode: LoopMode) {
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, samples.len(), samples),
            SR,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new(name, BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(mode)
            .with_on_realize(RealizePolicy::PlayFromElapsedTime)
            .with_fades(0., 0.),
    )
    .unwrap();
}

fn pcm(r: &mut EngineRenderer, frames: usize) -> Vec<[f32; 2]> {
    let mut out = vec![[0.; 2]; frames];
    r.render_interleaved(out.as_flattened_mut());
    assert!(out.iter().flatten().all(|s| s.is_finite()));
    out
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
}

#[test]
fn scheduled_impulse_reproduces_both_ears_and_exact_tail_before_voice_effects() {
    for block in [1, 64, 257] {
        for delay in [false, true] {
            let (c, mut r) = create_engine(config(block)).unwrap();
            c.set_binaural(bank(&[1., 0., -0.25], &[0., 0.75, 0.5]))
                .unwrap();
            register(&c, "tap", vec![1.], LoopMode::Once);
            let h = c
                .schedule_event_with("tap", 37, PlayOptions::new().at_position(RIGHT))
                .unwrap();
            if delay {
                c.add_voice_effect(
                    h,
                    Box::new(kokoro_dsp::Delay::with_max_delay(1., 0., 1., 1.)),
                )
                .unwrap();
            }
            let out = pcm(&mut r, 192);
            let start = if delay { 85 } else { 37 };
            assert!(out[..start].iter().all(|s| *s == [0.; 2]));
            assert_eq!(
                &out[start..start + 3],
                &[[1., 0.], [0., 0.75], [-0.25, 0.5]]
            );
            assert!(out[start + 3..].iter().all(|s| *s == [0.; 2]));
            assert_eq!(c.stats().active_voices, 0);
            assert_eq!(c.voice_management_diagnostics().source_frames_read, 1);
            if !delay {
                assert!(
                    std::iter::from_fn(|| c.poll_voice_event())
                        .any(|e| e.kind == VoiceEventKind::Finished && e.sample_position == 40)
                );
            }
        }
    }
}

#[test]
fn parametric_lateral_delay_mirrors_and_unpositioned_audio_is_unchanged() {
    let run = |position: Option<Vec3>| {
        let (c, mut r) = create_engine(config(7)).unwrap();
        c.set_binaural(BinauralMode::Parametric).unwrap();
        register(&c, "tap", vec![1.], LoopMode::Once);
        c.play_event_with(
            "tap",
            PlayOptions {
                position,
                ..Default::default()
            },
        )
        .unwrap();
        pcm(&mut r, 64)
    };
    let left = run(Some(LEFT));
    let right = run(Some(RIGHT));
    assert!(right[0][1] > 0.9);
    assert!(right[..30].iter().all(|s| s[0] == 0.));
    assert!(right[30][0] > 0.1);
    for (a, b) in left.iter().zip(right) {
        assert_eq!(*a, [b[1], b[0]]);
    }
    let plain = run(None);
    assert_eq!(plain[0], [1., 1.]);
    assert!(plain[1..].iter().all(|s| *s == [0.; 2]));
}

#[test]
fn direction_changes_can_retarget_mid_ramp_without_restarting_on_repeated_poses() {
    let run = |block| {
        let (c, mut r) = create_engine(config(block)).unwrap();
        c.set_binaural(directional()).unwrap();
        register(&c, "dc", vec![1.; 16], LoopMode::Loop);
        c.play_event_with("dc", PlayOptions::new().at_position(RIGHT))
            .unwrap();
        assert_eq!(pcm(&mut r, 1)[0], [0., 1.]);
        let turned = Listener {
            forward: [0., 0., 1.],
            ..Default::default()
        };
        c.set_listener(turned).unwrap();
        let mut out = pcm(&mut r, 120);
        near(out[119][0], 0.5);
        c.set_listener(Listener::default()).unwrap();
        out.extend(pcm(&mut r, 60));
        c.set_listeners(&[SpatialListener::default()]).unwrap();
        out.extend(pcm(&mut r, 180));
        near(out[239][0], 0.25);
        assert_eq!(out[359], [0., 1.]);
        for pair in out.windows(2) {
            assert!((pair[0][0] - pair[1][0]).abs() < 0.0042);
        }
        out
    };
    assert_eq!(run(1), run(257));
}

#[test]
fn split_views_mix_responses_by_audible_power_and_read_one_source() {
    let (c, mut r) = create_engine(config(64)).unwrap();
    c.set_binaural(directional()).unwrap();
    let view = |position, weight| SpatialListener {
        camera: Listener::at(position),
        weight,
        ..Default::default()
    };
    c.set_listeners(&[
        view(LEFT, 0.75),
        view(RIGHT, 0.25),
        view(RIGHT, 0.),
        view(LEFT, 0.),
    ])
    .unwrap();
    let id = c.create_emitter().unwrap();
    c.set_emitter_position(id, [0.; 3]).unwrap();
    register(&c, "dc", vec![1.; 8], LoopMode::Loop);
    c.play_event_with("dc", PlayOptions::new().on_emitter(id))
        .unwrap();
    assert_eq!(pcm(&mut r, 1)[0], [0.25, 0.75]);
    c.set_emitter_occlusion(
        id,
        0,
        Occlusion {
            sample_frame: 1,
            amount: 1.,
        },
    )
    .unwrap();
    let end = pcm(&mut r, 240)[239];
    near(end[0], 0.5);
    near(end[1], 0.);
    assert_eq!(c.voice_management_diagnostics().source_frames_read, 241);
}

#[test]
fn mode_switch_keeps_convolution_history_and_retires_both_pools() {
    let (c, mut r) = create_engine(config(32)).unwrap();
    register(&c, "dc", vec![1.; 32], LoopMode::Loop);
    c.play_event_with("dc", PlayOptions::new().at_position(RIGHT))
        .unwrap();
    pcm(&mut r, 10);
    c.set_binaural(bank(&[1.], &[0.])).unwrap();
    let bytes = c.voice_management_diagnostics().resident_effect_bytes;
    let enabled = pcm(&mut r, 240);
    near(enabled[119][0], 0.5);
    near(enabled[239][0], 1.);
    c.set_binaural(bank(&[0., 0., 1.], &[0.; 3])).unwrap();
    assert!(c.voice_management_diagnostics().resident_effect_bytes > bytes);
    let changed = pcm(&mut r, 240);
    for frame in changed {
        near(frame[0], 1.);
    }
    c.maintain();
    assert_eq!(
        c.voice_management_diagnostics().resident_effect_bytes,
        bytes + 16
    );
    assert!(matches!(
        c.set_binaural_with_budget(directional(), 1),
        Err(EngineError::CapacityExceeded(_))
    ));
    c.set_binaural(BinauralMode::Off).unwrap();
    let disabled = pcm(&mut r, 240);
    near(disabled[119][0], 0.5);
    near(disabled[239][0], 0.);
    near(disabled[239][1], 1.);
    c.maintain();
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);
    c.set_binaural_with_budget(directional(), 1).unwrap();
}

#[test]
fn rejected_bank_preserves_live_mode_and_memory_charge() {
    let (c, mut r) = create_engine(config(16).with_max_commands(1)).unwrap();
    c.set_binaural_with_budget(bank(&[1.], &[0.]), 1).unwrap();
    let bytes = c.voice_management_diagnostics().resident_effect_bytes;
    assert!(matches!(
        c.set_binaural(directional()),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    assert!(matches!(
        c.set_binaural_with_budget(bank(&[0., 1.], &[1., 0.]), 1),
        Err(EngineError::CapacityExceeded(_))
    ));
    let wrong_rate = HrirBank::new(
        44100,
        &[HrirDirection {
            direction: FRONT,
            left: &[1.],
            right: &[1.],
        }],
    )
    .unwrap();
    assert!(matches!(
        c.set_binaural(BinauralMode::Hrir(wrong_rate)),
        Err(EngineError::InvalidValue(_))
    ));
    assert_eq!(
        c.voice_management_diagnostics().resident_effect_bytes,
        bytes
    );
    register(&c, "dc", vec![1.; 8], LoopMode::Once);
    c.play_event_with("dc", PlayOptions::new().at_position(RIGHT))
        .unwrap();
    assert_eq!(pcm(&mut r, 1), [[1., 0.]]);
    drop(r);
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);

    let (tight, _r) =
        create_engine(config(64).with_max_effect_memory_bytes(bytes as usize - 1)).unwrap();
    assert!(matches!(
        tight.set_binaural(bank(&[1.], &[0.])),
        Err(EngineError::CapacityExceeded(_))
    ));
    let mut mono = config(64);
    mono.audio.channels = 1;
    let (single, _r) = create_engine(mono).unwrap();
    assert!(matches!(
        single.set_binaural(BinauralMode::Parametric),
        Err(EngineError::InvalidValue(_))
    ));
}

#[test]
fn virtual_recovery_and_slot_reuse_start_with_empty_fir_and_lowpass_history() {
    let mut management = VoiceManagementConfig::new(32);
    management.realize_fade_ms = 0.;
    let (c, mut r) = create_engine_with_voice_management(config(16), management).unwrap();
    let mut delay = [0.; 16];
    delay[0] = 0.5;
    delay[15] = 0.5;
    c.set_binaural_with_budget(bank(&delay, &delay), 16)
        .unwrap();
    let id = c.create_emitter().unwrap();
    c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(1000.))
        .unwrap();
    let mut tap = vec![0.; 128];
    tap[0] = 1.;
    register(&c, "tap", tap, LoopMode::Loop);
    register(&c, "silence", vec![0.; 32], LoopMode::Once);
    let opts = PlayOptions::new().on_emitter(id);
    let h = c.play_event_with("tap", opts).unwrap();
    assert!(pcm(&mut r, 1)[0][0] > 0.);
    c.virtualize_voice(h).unwrap();
    pcm(&mut r, 1);
    assert_eq!(c.stats().virtual_voices, 1);
    c.realize_voice(h).unwrap();
    assert_eq!(pcm(&mut r, 32), vec![[0.; 2]; 32]);
    assert_eq!(c.stats().virtual_voices, 0);
    c.stop_all_with_fade(0.).unwrap();
    c.play_event_with("tap", opts).unwrap();
    assert!(pcm(&mut r, 1)[0][0] > 0.);
    c.stop_all_with_fade(0.).unwrap();
    c.play_event_with("silence", opts).unwrap();
    assert_eq!(pcm(&mut r, 32), vec![[0.; 2]; 32]);
}

#[test]
fn filtered_measurements_suppress_highs_ignore_old_results_and_restore_bypass() {
    let run = |block| {
        let (c, mut r) = create_engine(config(block)).unwrap();
        let id = c.create_emitter().unwrap();
        c.set_emitter_position(id, RIGHT).unwrap();
        register(&c, "bright", vec![1., -1.], LoopMode::Loop);
        c.play_event_with("bright", PlayOptions::new().on_emitter(id))
            .unwrap();
        pcm(&mut r, 8);
        for cutoff in [0., 19., 24001., f32::INFINITY, f32::NAN] {
            assert!(
                c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(cutoff))
                    .is_err()
            );
        }
        c.set_emitter_occlusion_filtered(
            id,
            0,
            Occlusion {
                sample_frame: 8,
                amount: 0.,
            },
            Some(1000.),
        )
        .unwrap();
        c.set_emitter_occlusion(
            id,
            0,
            Occlusion {
                sample_frame: 7,
                amount: 0.,
            },
        )
        .unwrap();
        let mut out = pcm(&mut r, 512);
        assert!(out[0][1] > 0.98);
        assert!(out[511][1].abs() < 0.07);
        c.set_emitter_occlusion(
            id,
            0,
            Occlusion {
                sample_frame: c.sample_position(),
                amount: 0.25,
            },
        )
        .unwrap();
        out.extend(pcm(&mut r, 240));
        near(out[751][1], -0.75);
        out
    };
    assert_eq!(run(1), run(257));
}

#[test]
fn lowpass_tail_preserves_dc_and_true_last_hrir_tap() {
    let (c, mut r) = create_engine(config(13)).unwrap();
    c.set_binaural(bank(&[0., 0., 1.], &[0., 0., 1.])).unwrap();
    let id = c.create_emitter().unwrap();
    c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(1000.))
        .unwrap();
    register(&c, "tap", vec![1.], LoopMode::Once);
    c.play_event_with("tap", PlayOptions::new().on_emitter(id))
        .unwrap();
    let out = pcm(&mut r, 128);
    assert_eq!(&out[..2], &[[0.; 2]; 2]);
    assert!(out[2][0] > out[3][0] && out[3][0] > 0.);
    near(out.iter().map(|s| s[0]).sum(), 1.);
    assert_eq!(c.stats().active_voices, 0);
    assert_eq!(c.voice_management_diagnostics().source_frames_read, 1);
}

#[test]
fn initially_occluded_binaural_voice_has_one_transmission_ramp() {
    let (c, mut r) = create_engine(config(16)).unwrap();
    c.set_binaural(directional()).unwrap();
    let id = c.create_emitter().unwrap();
    c.set_emitter_position(id, RIGHT).unwrap();
    c.set_emitter_occlusion(
        id,
        0,
        Occlusion {
            sample_frame: 0,
            amount: 1.,
        },
    )
    .unwrap();
    register(&c, "silent", vec![1.; 64], LoopMode::Loop);
    c.play_event_with("silent", PlayOptions::new().on_emitter(id))
        .unwrap();
    assert_eq!(pcm(&mut r, 8), [[0.; 2]; 8]);
    c.set_emitter_occlusion(
        id,
        0,
        Occlusion {
            sample_frame: 8,
            amount: 0.,
        },
    )
    .unwrap();
    let opened = pcm(&mut r, 240);
    near(opened[119][1], 0.5);
    near(opened[239][1], 1.);
}

#[test]
fn streaming_seek_clears_ear_and_filter_memory() {
    let (c, mut r) = create_engine(config(64)).unwrap();
    let wav = kokoro_testdata::TONE_WAV;
    let id = c
        .load_asset_bytes_streaming("tone", wav, Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    let mut impulse = [0.; MAX_HRIR_TAPS];
    impulse[255] = 1.;
    c.set_binaural(bank(&impulse, &impulse)).unwrap();
    let emitter = c.create_emitter().unwrap();
    c.set_emitter_occlusion_filtered(emitter, 0, Occlusion::default(), Some(500.))
        .unwrap();
    let handle = c
        .play_event_with("tone", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    let mut first = AudioBuffer::new(2, 512);
    r.render_planar_offline(&mut first);
    assert!(first.peak() > 0.01);
    assert!(first.channel(0)[..255].iter().all(|&x| x == 0.));
    c.seek_voice(handle, 0.).unwrap();
    let mut replay = AudioBuffer::new(2, 512);
    r.render_planar_offline(&mut replay);
    assert_eq!(replay.samples(), first.samples());
    assert_eq!(c.stats().stream_underruns, 0);
}

#[test]
fn pause_group_fader_ramps_both_ears_while_foreground_keeps_playing() {
    let (c, mut r) = create_engine(config(253).with_max_voices(3)).unwrap();
    let mut impulse = [0.; 128];
    impulse[12] = 1.;
    c.set_binaural(bank(&impulse, &impulse)).unwrap();
    let bus = c.create_bus("Background", Some(BusId::MASTER)).unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 1024, vec![0.125; 1024]),
            SR,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("layer", bus)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_fades(0., 0.)
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    register(&c, "foreground", vec![0.125; 1024], LoopMode::Loop);
    let play = |name| {
        c.play_event_with(name, PlayOptions::new().at_position(FRONT))
            .unwrap()
    };
    let _front = play("foreground");
    let background = [play("layer"), play("layer")];
    let mut out = pcm(&mut r, 512).split_off(511);
    c.set_bus_volume(bus, 0.).unwrap();
    out.extend(pcm(&mut r, 239));
    out.extend(pcm(&mut r, 1));
    for h in background {
        c.pause(h).unwrap();
    }
    out.extend(pcm(&mut r, 253));
    for h in background {
        c.resume(h).unwrap();
    }
    c.set_bus_volume(bus, 1.).unwrap();
    out.extend(pcm(&mut r, 257));
    for ear in 0..2 {
        near(out[0][ear], 0.375);
        for frame in &out[240..494] {
            near(frame[ear], 0.125);
        }
        near(out.last().unwrap()[ear], 0.375);
        assert!(
            out.windows(2)
                .all(|w| (w[1][ear] - w[0][ear]).abs() <= 0.25 / 240. + 1e-6)
        );
    }
}

#[test]
fn paused_fir_tail_retains_its_original_response_after_replacement() {
    let (c, mut r) = create_engine(config(32)).unwrap();
    c.set_binaural(bank(&[0., 0., 0., 1.], &[0.; 4])).unwrap();
    register(&c, "tap", vec![1.], LoopMode::Once);
    let h = c
        .play_event_with("tap", PlayOptions::new().at_position(FRONT))
        .unwrap();
    assert_eq!(pcm(&mut r, 1), [[0.; 2]]);
    c.pause(h).unwrap();
    c.set_binaural(bank(&[0.], &[1.])).unwrap();
    assert_eq!(pcm(&mut r, 32), [[0.; 2]; 32]);
    c.maintain();
    c.resume(h).unwrap();
    assert_eq!(pcm(&mut r, 3), [[0.; 2], [0.; 2], [1., 0.]]);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn split_occlusion_uses_independent_ear_powers_and_clear_restores_both() {
    let (c, mut r) = create_engine(config(64)).unwrap();
    let view = |position| SpatialListener {
        camera: Listener::at(position),
        ..Default::default()
    };
    c.set_listeners(&[view(RIGHT), view(LEFT)]).unwrap();
    let id = c.create_emitter().unwrap();
    c.set_emitter_position(id, [0.; 3]).unwrap();
    c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(500.))
        .unwrap();
    register(&c, "noise", vec![1., -1.], LoopMode::Loop);
    c.play_event_with("noise", PlayOptions::new().on_emitter(id))
        .unwrap();
    let filtered = pcm(&mut r, 256);
    assert!(filtered[255][0].abs() < 0.03);
    near(filtered[255][1], -std::f32::consts::FRAC_1_SQRT_2);
    c.set_emitter_occlusion(
        id,
        0,
        Occlusion {
            sample_frame: 256,
            amount: 0.,
        },
    )
    .unwrap();
    let clear = pcm(&mut r, 240);
    near(clear[239][0], clear[239][1]);
}

#[test]
fn positioning_an_active_voice_crossfades_even_after_contiguous_pcm_copy() {
    let play = |channels| {
        let (c, mut r) = create_engine(config(64)).unwrap();
        c.set_binaural(directional()).unwrap();
        let asset = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(channels, 512, vec![1.; 512 * channels as usize]),
                SR,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new("dc", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
        )
        .unwrap();
        let h = c.play_event("dc").unwrap();
        assert_eq!(pcm(&mut r, 8), [[1.; 2]; 8]);
        c.set_voice_position(h, RIGHT).unwrap();
        pcm(&mut r, 240)
    };
    // Mono takes the scalar path. Identical stereo channels allow a direct copy.
    let reference = play(1);
    assert!(reference[0][0] > 0.98);
    assert_eq!(reference[239], [0., 1.]);
    assert_eq!(play(2), reference);
}

#[test]
fn automatic_virtualization_waits_for_the_delayed_occlusion_ramp() {
    let play = |block, managed| {
        let (c, mut r) = if managed {
            create_engine_with_voice_management(config(block), VoiceManagementConfig::new(2))
        } else {
            create_engine(config(block))
        }
        .unwrap();
        let mut impulse = [0.; MAX_HRIR_TAPS];
        impulse[MAX_HRIR_TAPS - 1] = 1.;
        c.set_binaural(bank(&impulse, &impulse)).unwrap();
        register(&c, "dc", vec![1.; 64], LoopMode::Loop);
        let id = c.create_emitter().unwrap();
        c.play_event_with("dc", PlayOptions::new().on_emitter(id))
            .unwrap();
        pcm(&mut r, 512);
        c.set_emitter_occlusion(
            id,
            0,
            Occlusion {
                sample_frame: 512,
                amount: 1.,
            },
        )
        .unwrap();
        let output = pcm(&mut r, 512);
        if managed {
            assert_eq!(c.stats().virtual_voices, 1);
            let event = std::iter::from_fn(|| c.poll_voice_event())
                .find(|e| e.kind == VoiceEventKind::Virtualized)
                .unwrap();
            assert_eq!(event.sample_position, 512 + 240 + MAX_HRIR_TAPS as u64 - 1);
        }
        output
    };
    let reference = play(512, false);
    assert_eq!(reference[240], [1.; 2]);
    near(reference[374][0], 0.5);
    for block in [1, 64, 512] {
        assert_eq!(play(block, true), reference);
    }
}

#[test]
fn quiet_lowpass_tail_freezes_on_pause_and_restarts_after_recovery() {
    let (c, mut r) =
        create_engine_with_voice_management(config(64), VoiceManagementConfig::new(2)).unwrap();
    register(&c, "dc", vec![1.; 64], LoopMode::Loop);
    let id = c.create_emitter().unwrap();
    c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(500.))
        .unwrap();
    let h = c
        .play_event_with("dc", PlayOptions::new().on_emitter(id))
        .unwrap();
    pcm(&mut r, 512);
    // At 48 kHz the 500 Hz low-pass has a 176-frame decay after the gain ramp.
    c.set_voice_volume(h, 0.).unwrap();
    assert!(pcm(&mut r, 300)[240][0] > 0.01);
    c.pause(h).unwrap();
    assert_eq!(pcm(&mut r, 256), [[0.; 2]; 256]);
    c.resume(h).unwrap();
    assert!(pcm(&mut r, 1)[0][0] > 0.);
    c.set_voice_volume(h, 1.).unwrap();
    near(pcm(&mut r, 512)[511][0], std::f32::consts::FRAC_1_SQRT_2);
    c.set_voice_volume(h, 0.).unwrap();
    pcm(&mut r, 400);
    assert_eq!(c.stats().virtual_voices, 0);
    pcm(&mut r, 32);
    assert_eq!(c.stats().virtual_voices, 1);
}

#[test]
fn priority_overflow_keeps_playing_and_crossfades_back() {
    let (c, mut r) = create_engine(config(64).with_max_voices(2)).unwrap();
    assert!(
        c.set_binaural_with_voice_limit(directional(), 2, 0)
            .is_err()
    );
    assert!(
        c.set_binaural_with_voice_limit(directional(), 1, 1)
            .is_err()
    );
    c.set_binaural_with_voice_limit(bank(&[1.], &[0.]), 2, 1)
        .unwrap();
    register(&c, "soft", vec![0.125; 16], LoopMode::Loop);
    register(&c, "loud", vec![0.25; 16], LoopMode::Loop);
    c.play_event_with(
        "soft",
        PlayOptions::new().at_position(RIGHT).with_priority(1),
    )
    .unwrap();
    let high = c
        .play_event_with(
            "loud",
            PlayOptions::new().at_position(RIGHT).with_priority(2),
        )
        .unwrap();
    let mixed = pcm(&mut r, 256)[255];
    near(mixed[0], 0.25);
    near(mixed[1], 0.125);
    c.stop(high).unwrap();
    let frames = pcm(&mut r, 600);
    near(frames[599][0], 0.125);
    near(frames[599][1], 0.);
    assert!(frames.iter().any(|x| x[1] > 0.02 && x[1] < 0.1));
}

#[test]
fn mirrored_fir_matches_scalar_reference_at_all_wrap_offsets() {
    let input: Vec<_> = (0..800).map(|i| (i as f32 * 0.123).sin() * 0.125).collect();
    for taps in [1, 3, 4, 7, 33, 128, 166, 255, 256] {
        let coeff: Vec<_> = (0..taps).map(|i| (i as f32 * 0.21).cos() / 32.).collect();
        let (c, mut r) = create_engine(config(73)).unwrap();
        c.set_binaural(bank(&coeff, &coeff)).unwrap();
        register(&c, "fir", input.clone(), LoopMode::Once);
        c.play_event_with("fir", PlayOptions::new().at_position(FRONT))
            .unwrap();
        for (i, y) in pcm(&mut r, input.len()).iter().enumerate() {
            let reference = coeff
                .iter()
                .zip(input[..=i].iter().rev())
                .map(|(k, x)| k * x)
                .sum::<f32>();
            near(y[0], reference);
            near(y[1], reference);
        }
    }
}

#[test]
fn scheduled_high_priority_does_not_reserve_a_binaural_slot() {
    for adaptive in [false, true] {
        let (c, mut r) = create_engine(config(64).with_max_voices(2)).unwrap();
        let mode = bank(&[1.], &[0.]);
        if adaptive {
            c.set_adaptive_binaural(mode, 2, 1, 1, 60).unwrap();
        } else {
            c.set_binaural_with_voice_limit(mode, 2, 1).unwrap();
        }
        register(&c, "live", vec![0.25; 64], LoopMode::Loop);
        register(&c, "future", vec![0.5; 64], LoopMode::Loop);
        c.play_event_with(
            "live",
            PlayOptions::new().at_position(RIGHT).with_priority(1),
        )
        .unwrap();
        c.schedule_event_with(
            "future",
            333,
            PlayOptions::new().at_position(RIGHT).with_priority(255),
        )
        .unwrap();
        let frames = pcm(&mut r, 640);
        assert!(frames[..333].iter().all(|&v| v == [0.25, 0.]));
        near(frames[639][0], 0.5);
        near(frames[639][1], 0.25);
        assert_eq!(c.binaural_stats().voice_limit, 1);
    }
}

#[test]
fn adaptive_binaural_is_explicit_and_offline_rendering_does_not_use_the_clock() {
    let (c, mut r) = create_engine(config(64).with_max_voices(4)).unwrap();
    assert_eq!(c.binaural_stats(), BinauralStats::default());
    for (floor, ceiling, target) in [(0, 2, 60), (3, 2, 60), (2, 5, 60), (1, 2, 9), (1, 2, 91)] {
        assert!(
            c.set_adaptive_binaural(directional(), 4, floor, ceiling, target)
                .is_err()
        );
    }
    assert!(matches!(
        c.set_adaptive_binaural(directional(), 3, 1, 2, 30),
        Err(EngineError::CapacityExceeded(_))
    ));
    c.set_adaptive_binaural(directional(), 4, 1, 3, 30).unwrap();
    let mut out = AudioBuffer::new(2, 4096);
    r.render_planar_offline(&mut out);
    assert_eq!(
        c.binaural_stats(),
        BinauralStats {
            voice_limit: 3,
            target_percent: 30,
            render_permille: 0
        }
    );
    c.set_binaural(directional()).unwrap();
    r.render_block(64);
    assert_eq!(
        c.binaural_stats(),
        BinauralStats {
            voice_limit: 4,
            ..Default::default()
        }
    );
    c.set_binaural(BinauralMode::Off).unwrap();
    r.render_block(64);
    assert_eq!(c.binaural_stats(), BinauralStats::default());
}

#[test]
fn offline_after_realtime_pressure_uses_the_configured_ceiling_and_quality() {
    let (c, mut r) = create_engine(config(64).with_max_voices(64)).unwrap();
    c.set_adaptive_binaural(directional(), 64, 8, 48, 25)
        .unwrap();
    register(&c, "moving", vec![0.001; 64], LoopMode::Loop);
    let mut handles = Vec::new();
    for i in 0..64 {
        handles.push(
            c.play_event_with(
                "moving",
                PlayOptions::new().at_position(RIGHT).with_priority(100 - i),
            )
            .unwrap(),
        );
    }
    c.probe_motion(Some(handles[40])).unwrap();
    let mut output = AudioBuffer::new(2, 64);
    r.render_block(64);
    assert_eq!(c.binaural_stats().voice_limit, 30);
    assert_eq!(c.motion_sample().unwrap().selected, SpatialProfile::Pan);
    r.render_planar_offline(&mut output);
    assert_eq!(c.binaural_stats().voice_limit, 48);
    assert_eq!(c.binaural_stats().render_permille, 0);
    assert_eq!(
        c.motion_sample().unwrap().selected,
        SpatialProfile::HrtfHigh
    );
    c.probe_motion(Some(handles[48])).unwrap();
    r.render_planar_offline(&mut output);
    assert_eq!(c.motion_sample().unwrap().selected, SpatialProfile::Pan);
    // Returning to live starts a fresh demand window.
    r.render_block(64);
    assert_eq!(c.binaural_stats().voice_limit, 30);
    c.set_binaural_with_voice_limit(directional(), 64, 12)
        .unwrap();
    r.render_planar_offline(&mut output);
    assert_eq!(c.binaural_stats().voice_limit, 12);
}

fn near_pair(actual: [f32; 2], expected: [f32; 2]) {
    near(actual[0], expected[0]);
    near(actual[1], expected[1]);
}

fn spatial_loop(
    c: &EngineControl,
    name: &str,
    profile: SpatialProfile,
    gain: f32,
) -> EventDefinition {
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 64, vec![gain; 64]), SR)
        .unwrap();
    EventDefinition::new(name, BusId::MASTER)
        .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
        .with_loop_mode(LoopMode::Loop)
        .with_spatial_profile(profile)
        .with_fades(0., 0.)
}

#[test]
fn per_play_profile_and_live_reset_use_the_original_event_even_after_replacement() {
    use SpatialProfile::*;
    let (c, mut r) = create_engine(config(37)).unwrap();
    c.set_binaural(bank(&[1.], &[0.])).unwrap();
    c.register_event(spatial_loop(&c, "profile", Pan, 1.))
        .unwrap();
    let h = c
        .schedule_event_with(
            "profile",
            12,
            PlayOptions::new()
                .at_position(RIGHT)
                .with_spatial_profile(Auto),
        )
        .unwrap();
    c.replace_event(spatial_loop(&c, "profile", HrtfHigh, 1.))
        .unwrap();
    let start = pcm(&mut r, 13);
    assert!(start[..12].iter().all(|&s| s == [0.; 2]));
    assert_eq!(start[12], [1., 0.]);
    c.set_voice_spatial_profile(h, None).unwrap();
    let out = pcm(&mut r, 240);
    near(out[119][0], 0.5);
    near(out[119][1], 0.5);
    near_pair(out[239], [0., 1.]);
    for pair in out.windows(2) {
        assert!((pair[1][0] - pair[0][0]).abs() <= 1. / 240. + 1e-5);
    }
    for p in [HrtfLow, HrtfMedium, HrtfHigh, Auto] {
        c.set_voice_spatial_profile(h, Some(p)).unwrap();
        assert_eq!(pcm(&mut r, 240)[239], [1., 0.]);
    }
    c.set_voice_spatial_profile(h, Some(Parametric)).unwrap();
    let param = pcm(&mut r, 256);
    near(param[255][1], 1.35 * std::f32::consts::FRAC_1_SQRT_2);
    near(param[255][0], 0.65 * std::f32::consts::FRAC_1_SQRT_2);
    assert_eq!(
        c.voice_management_diagnostics().source_frames_read,
        1 + 5 * 240 + 256
    );
}

#[test]
fn pan_and_unavailable_profiles_never_take_priority_slots() {
    use SpatialProfile::*;
    for p in [Pan, Parametric] {
        let (c, mut r) = create_engine(config(23).with_max_voices(2)).unwrap();
        // This custom bank fits exactly, but the longer synthetic model cannot.
        c.set_adaptive_binaural(bank(&[1.], &[0.]), 2, 1, 1, 60)
            .unwrap();
        c.register_event(spatial_loop(&c, "bypass", p, 0.5))
            .unwrap();
        c.register_event(spatial_loop(&c, "ears", HrtfMedium, 0.25))
            .unwrap();
        let high = c
            .play_event_with(
                "bypass",
                PlayOptions::new().at_position(RIGHT).with_priority(255),
            )
            .unwrap();
        c.play_event_with(
            "ears",
            PlayOptions::new().at_position(RIGHT).with_priority(1),
        )
        .unwrap();
        near_pair(pcm(&mut r, 1)[0], [0.25, 0.5]);
        c.set_voice_spatial_profile(high, Some(HrtfLow)).unwrap();
        near_pair(pcm(&mut r, 240)[239], [0.5, 0.25]);
        c.set_voice_spatial_profile(high, None).unwrap();
        near_pair(pcm(&mut r, 240)[239], [0.25, 0.5]);
    }
}

#[test]
fn scheduled_voice_profile_changes_and_global_headphone_switch_are_independent() {
    use SpatialProfile::*;
    for n in 0..=5 {
        let p = SpatialProfile::from_u8(n).unwrap();
        assert_eq!(p as u8, n);
        let (c, mut r) = create_engine(config(29)).unwrap();
        c.register_event(spatial_loop(&c, "future", HrtfHigh, 1.))
            .unwrap();
        let h = c
            .schedule_event_with("future", 51, PlayOptions::new().at_position(RIGHT))
            .unwrap();
        c.set_voice_spatial_profile(h, Some(p)).unwrap();
        near_pair(pcm(&mut r, 52)[51], [0., 1.]);
        c.set_binaural(bank(&[1.], &[0.])).unwrap();
        let end = pcm(&mut r, 300)[299];
        match p {
            Pan => near_pair(end, [0., 1.]),
            Parametric => near(end[1], 1.35 * std::f32::consts::FRAC_1_SQRT_2),
            _ => assert_eq!(end, [1., 0.]),
        }
        c.set_binaural(BinauralMode::Off).unwrap();
        near_pair(pcm(&mut r, 240)[239], [0., 1.]);
    }
    assert_eq!(SpatialProfile::from_u8(6), None);
    assert_eq!(SpatialProfile::from_u8(255), None);
}

#[test]
fn motion_profiles_keep_measured_taps_and_refresh_after_small_turns_or_instant_flips() {
    use SpatialProfile::*;
    let dir = |angle: f32| {
        let (x, z) = angle.to_radians().sin_cos();
        [x, 0., -z]
    };
    for (profile, period) in [(Auto, 1), (HrtfHigh, 1), (HrtfMedium, 480), (HrtfLow, 960)] {
        let (c, mut r) = create_engine(config(16)).unwrap();
        let bank = HrirBank::new(
            SR,
            &[
                HrirDirection {
                    direction: FRONT,
                    left: &[1.],
                    right: &[0.],
                },
                HrirDirection {
                    direction: dir(5.),
                    left: &[0.],
                    right: &[1.],
                },
                HrirDirection {
                    direction: LEFT,
                    left: &[1.],
                    right: &[0.],
                },
            ],
        )
        .unwrap();
        c.set_binaural(BinauralMode::Hrir(bank)).unwrap();
        c.register_event(spatial_loop(&c, "move", profile, 1.))
            .unwrap();
        let h = c
            .play_event_with("move", PlayOptions::new().at_position(FRONT))
            .unwrap();
        assert_eq!(pcm(&mut r, 1)[0], [1., 0.]);
        c.set_voice_position(h, dir(5.)).unwrap();
        if period > 1 {
            assert!(pcm(&mut r, period - 1).iter().all(|&s| s == [1., 0.]));
        }
        let turn = pcm(&mut r, 240);
        near(turn[119][0], 0.5);
        assert_eq!(turn[239], [0., 1.]);
        // A large jump must not wait for the lower tier's next update.
        c.set_voice_position(h, LEFT).unwrap();
        let snap = pcm(&mut r, 240);
        near(snap[119][0], 0.5);
        assert_eq!(snap[239], [1., 0.]);
    }
}

#[test]
fn pan_and_priority_recovery_do_not_expose_a_cold_delay_line() {
    use SpatialProfile::*;
    let mut delayed = [0.; MAX_HRIR_TAPS];
    delayed[255] = 1.;
    // The maximum delay exceeds the 240-frame blend. With a cold history the
    // listener would hear a dropout followed by a full-scale step at frame 255.
    for case in ["pan", "priority", "global"] {
        let (c, mut r) = create_engine(config(31).with_max_voices(2)).unwrap();
        let install = || {
            c.set_binaural_with_voice_limit(bank(&delayed, &[0.; MAX_HRIR_TAPS]), 512, 1)
                .unwrap()
        };
        if case != "global" {
            install();
        }
        let profile = if case == "pan" { Pan } else { HrtfHigh };
        c.register_event(spatial_loop(&c, "steady", profile, 1.))
            .unwrap();
        let position = PlayOptions::new().at_position(RIGHT);
        let h = c.play_event_with("steady", position).unwrap();
        let winner = if case == "priority" {
            c.register_event(spatial_loop(&c, "winner", HrtfHigh, 0.))
                .unwrap();
            Some(
                c.play_event_with("winner", position.with_priority(255))
                    .unwrap(),
            )
        } else {
            None
        };
        near_pair(pcm(&mut r, 512)[511], [0., 1.]);
        if let Some(winner) = winner {
            c.stop(winner).unwrap();
        }
        if case == "global" {
            install();
        }
        c.set_voice_spatial_profile(h, Some(HrtfHigh)).unwrap();
        let out = pcm(&mut r, 512);
        let mut previous = [0., 1.];
        for frame in out {
            near(frame[0] + frame[1], 1.);
            assert!(
                (frame[0] - previous[0]).abs() <= 1. / 240. + 1e-5,
                "{case} {previous:?} -> {frame:?}"
            );
            previous = frame;
        }
        assert_eq!(previous, [1., 0.]);
    }
}

#[test]
fn live_changes_after_source_end_cannot_erase_the_last_fir_tap() {
    let (c, mut r) = create_engine(config(33)).unwrap();
    let mut delayed = [0.; MAX_HRIR_TAPS];
    delayed[255] = 1.;
    c.set_binaural(bank(&delayed, &delayed)).unwrap();
    register(&c, "late", vec![1.], LoopMode::Once);
    let h = c
        .play_event_with("late", PlayOptions::new().at_position(FRONT))
        .unwrap();
    assert_eq!(pcm(&mut r, 1), [[0.; 2]]);
    c.set_voice_spatial_profile(h, Some(SpatialProfile::Pan))
        .unwrap();
    let tail = pcm(&mut r, 256);
    assert!(tail[..254].iter().all(|&p| p == [0.; 2]));
    assert_eq!(tail[254], [1.; 2]);
    assert_eq!(tail[255], [0.; 2]);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn panned_pcm_span_matches_scalar_through_wrap_filter_and_reentry() {
    let run = |block, scalar, channels| {
        let (c, mut r) = create_engine(config(block)).unwrap();
        let mut kernel = [0.; 256];
        kernel[255] = 0.7;
        kernel[63] = 0.3;
        c.set_binaural(bank(&kernel, &kernel)).unwrap();
        let n = 601;
        let samples = (0..n * channels as usize)
            .map(|i| (i as f32 * 0.013).sin())
            .collect();
        let id = c
            .register_asset_buffer(None, AudioBuffer::from_planar(channels, n, samples), SR)
            .unwrap();
        let mut event = EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(17, Some(531)))
            .with_loop_mode(LoopMode::Loop)
            .with_spatial_profile(SpatialProfile::Pan)
            .with_fades(0., 0.);
        // An unused mapping forces the regular per-frame path with identical targets.
        if scalar {
            event.add_parameter_mapping(ParameterMapping::new(
                "unused",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                0.,
                1.,
            ));
        }
        c.register_event(event).unwrap();
        let e = c.create_emitter().unwrap();
        c.set_emitter_position(e, FRONT).unwrap();
        let h = c
            .play_event_with("tone", PlayOptions::new().on_emitter(e))
            .unwrap();
        let mut out = pcm(&mut r, 37);
        c.set_emitter_position(e, [2., 0., -1.]).unwrap();
        out.extend(pcm(&mut r, 1221));
        c.set_voice_spatial_profile(h, Some(SpatialProfile::HrtfHigh))
            .unwrap();
        out.extend(pcm(&mut r, 333));
        c.set_voice_spatial_profile(h, Some(SpatialProfile::Pan))
            .unwrap();
        out.extend(pcm(&mut r, 1024));
        c.set_emitter_occlusion_filtered(
            e,
            0,
            Occlusion {
                sample_frame: c.sample_position(),
                amount: 0.,
            },
            Some(1000.),
        )
        .unwrap();
        out.extend(pcm(&mut r, 300));
        out
    };
    for channels in [1, 2] {
        for block in [1, 37, 256, 512] {
            assert_eq!(run(block, false, channels), run(block, true, channels));
        }
    }
}

#[test]
fn contiguous_headphone_spans_match_the_scalar_voice_path() {
    fn run(scalar: bool) -> Vec<[f32; 2]> {
        let (c, mut r) = create_engine(config(113)).unwrap();
        c.set_binaural(directional()).unwrap();
        let src = (0..67).map(|i| (i as f32 * 0.127).sin() * 0.32).collect();
        register(&c, "loop", src, LoopMode::Loop);
        let h = c
            .play_event_with("loop", PlayOptions::new().at_position(LEFT))
            .unwrap();
        if scalar {
            c.add_voice_effect(h, Box::new(kokoro_dsp::Gain::new(1.)))
                .unwrap();
        }
        let mut out = pcm(&mut r, 420);
        for (n, pos, profile) in [
            (41, RIGHT, SpatialProfile::HrtfHigh),
            (77, LEFT, SpatialProfile::Pan),
            (401, RIGHT, SpatialProfile::Pan),
            (313, LEFT, SpatialProfile::HrtfLow),
        ] {
            c.set_voice_position(h, pos).unwrap();
            c.set_voice_spatial_profile(h, Some(profile)).unwrap();
            out.extend(pcm(&mut r, n));
        }
        out
    }
    assert_eq!(run(false), run(true));
}
