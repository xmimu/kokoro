use kokoro_dsp::{Biquad, Delay, Gain, Reverb};
use kokoro_engine::BusParameterTarget::*;
use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn config() -> EngineConfig {
    EngineConfig::new(AudioConfig {
        channels: 1,
        ..Default::default()
    })
    .with_max_voices(4)
    .with_max_buses(8)
}

fn signal(c: &EngineControl, name: &str, bus: BusId, pcm: Vec<f32>) {
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, pcm.len(), pcm), 48_000)
        .unwrap();
    c.register_event(
        EventDefinition::new(name, bus)
            .with_loop_mode(LoopMode::Loop)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
    )
    .unwrap();
    c.play_event(name).unwrap();
}

fn render(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.; frames];
    r.render_interleaved(&mut out);
    out
}

fn settled(r: &mut EngineRenderer, expected: f32) {
    let actual = render(r, 256)[255];
    assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
}

fn send(source: BusId, target: BusId, gain: f32) -> BusSendState {
    BusSendState {
        source,
        target,
        gain,
    }
}

#[test]
fn send_priority_ties_clear_unbind_and_dormant_routes_restore_the_latest_base() {
    let (c, mut r) = create_engine(config()).unwrap();
    let source = c.create_bus("source", None).unwrap();
    let target = c.create_bus("wet", None).unwrap();
    let edge = SendGain { source, target };
    c.save_snapshot("dry").unwrap();
    c.set_bus_send(source, target, 0.25).unwrap();
    c.save_snapshot("base").unwrap();
    signal(&c, "loop", source, vec![0.5; 8]);
    c.set_parameter("a", 0.5).unwrap();
    for (name, priority) in [("a", 0), ("b", 10), ("c", 0)] {
        c.bind_bus_parameter(
            BusParameterMapping::new(name, edge, 0., 1., 0., 1.).with_priority(priority),
        )
        .unwrap();
    }
    settled(&mut r, 0.75); // unset bindings do not mask a
    c.set_parameter("c", 4.).unwrap();
    c.set_parameter("a", 0.75).unwrap();
    settled(&mut r, 1.); // newest bind, not newest value
    c.set_parameter("b", -2.).unwrap();
    c.set_bus_send(source, target, 0.125).unwrap();
    c.save_snapshot("edited").unwrap();
    assert_eq!(c.snapshot("edited").unwrap().sends[0].gain, 0.125);
    settled(&mut r, 0.5);
    c.clear_parameter("b").unwrap();
    let ramp = render(&mut r, 240);
    assert!((ramp[119] - 0.75).abs() < 1e-5);
    assert_eq!(ramp[239], 1.);
    c.unbind_bus_parameter("c", edge).unwrap();
    settled(&mut r, 0.875);
    c.apply_snapshot("dry").unwrap();
    c.set_parameter("a", 0.5).unwrap();
    settled(&mut r, 0.5); // absent send stays absent
    c.apply_snapshot("base").unwrap();
    assert_eq!(render(&mut r, 1), [0.75]);
    c.unbind_bus_parameter("a", edge).unwrap();
    settled(&mut r, 0.625);
    c.set_parameter("b", 0.5).unwrap();
    c.set_bus_send(source, target, 0.125).unwrap();
    settled(&mut r, 0.75);
    c.unbind_bus_parameter("b", edge).unwrap();
    settled(&mut r, 0.5625);
}

#[test]
fn sweep_matches_manual_filter_instances_and_send_at_every_sample() {
    fn run(block: usize, automated: bool) -> Vec<f32> {
        let mut cfg = config();
        cfg.audio.max_block_size = block;
        let (c, mut r) = create_engine(cfg).unwrap();
        let bus = c.create_bus("sfx", None).unwrap();
        let wet = c.create_bus("wet", None).unwrap();
        c.set_bus_send(bus, wet, 0.25).unwrap();
        c.add_bus_effect(bus, Box::new(Biquad::low_pass(16_000., 0.7)))
            .unwrap();
        let lp = c
            .add_bus_effect_with_id(bus, Box::new(Biquad::low_pass(12_000., 0.75)))
            .unwrap();
        let hp = c
            .add_bus_effect_with_id(bus, Box::new(Biquad::high_pass(100., 1.)))
            .unwrap();
        c.save_snapshot("initial").unwrap();
        signal(
            &c,
            "sweep",
            bus,
            (0..8192)
                .map(|i| (0.00014 * (i as f32).powi(2)).sin() * 0.1)
                .collect(),
        );
        let filters = [
            (lp, "frequency", 20_000., 20.),
            (lp, "q", 0.5, 20.),
            (hp, "frequency", 20., 8000.),
            (hp, "q", 8., 0.5),
        ];
        if automated {
            for (index, param, start, end) in filters {
                let target = if param == "q" {
                    FilterQ { bus, index }
                } else {
                    FilterFrequency { bus, index }
                };
                c.bind_bus_parameter(BusParameterMapping::new(
                    "depth",
                    target,
                    -f32::MAX,
                    f32::MAX,
                    start,
                    end,
                ))
                .unwrap();
            }
            c.bind_bus_parameter(BusParameterMapping::new(
                "depth",
                SendGain {
                    source: bus,
                    target: wet,
                },
                -f32::MAX,
                f32::MAX,
                0.,
                1.,
            ))
            .unwrap();
        }
        let mut pcm = Vec::new();
        for step in 0..150 {
            let v = [-f32::MAX, 0., f32::MAX][step % 3];
            if automated {
                c.set_parameter("depth", v).unwrap();
            } else {
                let t = (step % 3) as f32 / 2.;
                for (index, param, start, end) in filters {
                    c.set_bus_effect_param_at(bus, index, param, start * (1. - t) + end * t)
                        .unwrap();
                }
                c.set_bus_send(bus, wet, t).unwrap();
            }
            if step == 23 || step == 75 {
                c.set_bus_effect_bypass(bus, lp, step == 23, 3.).unwrap();
            }
            if automated && step == 44 {
                c.set_bus_effect_param_at(bus, hp, "q", 3.).unwrap();
                c.save_snapshot("masked").unwrap();
                assert!(
                    c.snapshot("masked")
                        .unwrap()
                        .effect_params
                        .iter()
                        .any(|p| p.index == hp && p.param == "q" && p.value == 3.)
                );
                c.apply_snapshot("initial").unwrap();
            }
            pcm.extend(render(&mut r, 37));
            c.maintain();
        }
        if automated {
            c.clear_parameter("depth").unwrap();
        } else {
            c.apply_snapshot("initial").unwrap();
        }
        pcm.extend(render(&mut r, 2048));
        pcm
    }
    let expected = run(512, false);
    assert!(expected.iter().all(|s| s.is_finite()));
    assert!(expected.iter().any(|s| s.abs() > 0.01));
    for block in [1, 64, 257, 512] {
        let actual = run(block, true);
        for (frame, (a, b)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(a, b, "block {block}, frame {frame}");
        }
    }
}

#[test]
fn water_combat_dialogue_enter_and_leave_in_all_orders_with_user_settings() {
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for enter in orders {
        for leave in orders {
            let (c, mut r) = create_engine(config()).unwrap();
            let bus = c.create_bus("music", None).unwrap();
            let wet = c.create_bus("water", None).unwrap();
            c.add_bus_effect(bus, Box::new(Biquad::low_pass(16_000., 0.707)))
                .unwrap();
            c.add_bus_effect(wet, Box::new(Reverb::new(0.5, 0.5, 1.).with_dry(0.)))
                .unwrap();
            c.set_bus_send(bus, wet, 0.).unwrap();
            c.save_snapshot("base").unwrap();
            c.set_user_volume(bus, 0.5).unwrap();
            c.bind_bus_parameter(BusParameterMapping::new(
                "water",
                FilterFrequency { bus, index: 0 },
                0.,
                1.,
                16_000.,
                800.,
            ))
            .unwrap();
            c.bind_bus_parameter(BusParameterMapping::new(
                "water",
                SendGain {
                    source: bus,
                    target: wet,
                },
                0.,
                1.,
                0.,
                0.75,
            ))
            .unwrap();
            signal(&c, "music", bus, vec![0.5, 0., -0.5, 0.]);
            let mut active = [false; 3];
            let mut ids = [None; 3];
            for (step, scene) in enter.into_iter().chain(leave).enumerate() {
                let on = step < 3;
                active[scene] = on;
                match (scene, on) {
                    (0, true) => c.set_parameter("water", 1.).unwrap(),
                    (0, false) => c.clear_parameter("water").unwrap(),
                    (_, true) => {
                        ids[scene] = Some(
                            c.push_mix_layer(
                                &[(bus, if scene == 1 { 6. } else { -12. })],
                                if scene == 1 { 2. } else { 7. },
                            )
                            .unwrap(),
                        )
                    }
                    (_, false) => c.pop_mix_layer(ids[scene].take().unwrap(), 4.).unwrap(),
                }
                c.apply_snapshot("base").unwrap();
                assert!(render(&mut r, 2048).iter().all(|s| s.is_finite()));
                let db = if active[1] { 6. } else { 0. } + if active[2] { -12. } else { 0. };
                let rms = c.bus_meter(bus).unwrap().rms / 10f32.powf(db / 20.);
                if active[0] {
                    assert!((0.0004..0.0006).contains(&rms), "water rms {rms}");
                    assert!(c.bus_meter(wet).unwrap().peak > 0.);
                } else {
                    assert!((0.166..0.17).contains(&rms), "dry rms {rms}");
                }
            }
        }
    }
}

#[test]
fn bypass_mute_solo_and_send_removal_advance_echoes_without_freezing() {
    for mode in ["bypass", "mute", "solo", "remove"] {
        let (c, mut r) = create_engine(config()).unwrap();
        let source = c.create_bus("sfx", None).unwrap();
        let wet = c.create_bus("wet", None).unwrap();
        let other = c.create_bus("other", None).unwrap();
        c.set_bus_send(source, wet, 1.).unwrap();
        c.add_bus_effect(wet, Box::new(Delay::new(2., 0.5, 1.)))
            .unwrap();
        let mut impulse = vec![0.; 512];
        impulse[0] = 1.;
        signal(&c, "impulse", source, impulse);
        assert_eq!(render(&mut r, 1), [1.]);
        let toggle = |on| match mode {
            "bypass" => c.set_bus_effect_bypass(wet, 0, on, 0.),
            "mute" => c.set_bus_mute(wet, on),
            "solo" => c.set_bus_solo(other, on),
            _ => c.replace_bus_sends(&[]),
        };
        toggle(true).unwrap();
        assert_eq!(
            render(&mut r, 100)[95],
            if mode == "remove" { 1. } else { 0. }
        );
        toggle(false).unwrap();
        let echo = render(&mut r, 128);
        assert_eq!(echo[91], 0.5);
        assert_eq!(echo.iter().filter(|&&v| v != 0.).count(), 1);
    }
}

#[test]
fn routing_reverses_full_slots_atomically_and_rejects_bad_plans() {
    let mut cfg = config().with_max_commands(1);
    cfg.max_sends_per_bus = 1;
    let (c, mut r) = create_engine(cfg).unwrap();
    let a = c.create_bus("a", None).unwrap();
    r.render_block(1);
    let b = c.create_bus("b", None).unwrap();
    r.render_block(1);
    let d = c.create_bus("d", Some(a)).unwrap();
    r.render_block(1);
    signal(&c, "a", a, vec![0.25; 8]);
    r.render_block(1);
    signal(&c, "b", b, vec![0.5; 8]);
    r.render_block(1);
    c.replace_bus_sends(&[send(a, b, 1.), send(b, BusId::MASTER, 0.5)])
        .unwrap();
    c.save_snapshot("first").unwrap();
    let reversed = [send(b, a, 1.), send(a, BusId::MASTER, 1.)];
    assert!(matches!(
        c.replace_bus_sends(&reversed),
        Err(EngineError::CommandQueueFull)
    ));
    for bad in [
        vec![send(a, b, 1.), send(b, a, 1.)],
        vec![send(a, d, 1.)],
        vec![send(a, b, 1.), send(a, b, 2.)],
        vec![send(a, BusId(99), 1.)],
        vec![send(a, b, f32::NAN)],
        vec![send(BusId::MASTER, b, 1.)],
    ] {
        assert!(c.replace_bus_sends(&bad).is_err());
    }
    c.save_snapshot("mirror").unwrap();
    assert_eq!(
        c.snapshot("first").unwrap().sends,
        c.snapshot("mirror").unwrap().sends
    );
    assert_eq!(render(&mut r, 1), [1.375]);
    c.replace_bus_sends(&reversed).unwrap();
    assert_eq!(render(&mut r, 1), [2.]);
    c.replace_bus_sends(&[send(b, a, 0.), send(a, BusId::MASTER, 1.)])
        .unwrap();
    let ramp = render(&mut r, 240);
    assert!((ramp[119] - 1.5).abs() < 1e-5);
    assert_eq!(ramp[239], 1.);
    c.apply_snapshot("first").unwrap();
    assert_eq!(render(&mut r, 1), [1.375]);
}

#[test]
fn queue_failure_keeps_bindings_global_slots_and_base_in_sync() {
    let mut cfg = config().with_max_commands(1);
    cfg.max_parameters = 1;
    let (c, mut r) = create_engine(cfg).unwrap();
    let source = c.create_bus("source", None).unwrap();
    let target = BusId::MASTER;
    let edge = SendGain { source, target };
    let binding = BusParameterMapping::new("depth", edge, 0., 1., 0., 1.);
    r.render_block(1);
    c.set_bus_send(source, target, 0.25).unwrap();
    assert!(matches!(
        c.bind_bus_parameter(binding.clone()),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    c.set_parameter("depth", 1.).unwrap();
    r.render_block(1);
    signal(&c, "loop", source, vec![0.5; 8]);
    settled(&mut r, 0.625);
    c.bind_bus_parameter(binding).unwrap();
    assert!(matches!(
        c.unbind_bus_parameter("depth", edge),
        Err(EngineError::CommandQueueFull)
    ));
    assert!(matches!(
        c.set_parameter("depth", 0.),
        Err(EngineError::CommandQueueFull)
    ));
    assert!(matches!(
        c.set_bus_send(source, target, 0.),
        Err(EngineError::CommandQueueFull)
    ));
    assert!(matches!(
        c.clear_parameter("depth"),
        Err(EngineError::CommandQueueFull)
    ));
    settled(&mut r, 1.);
    assert!(matches!(
        c.set_parameter("other", 0.),
        Err(EngineError::CapacityExceeded(_))
    ));
    c.set_parameter("depth", 0.).unwrap();
    settled(&mut r, 0.5);
    c.clear_parameter("depth").unwrap();
    settled(&mut r, 0.625);
    c.set_parameter("other", 1.).unwrap();
    settled(&mut r, 0.625);
}

#[test]
fn bypass_crossfades_only_the_selected_instance_and_survives_snapshots() {
    let (c, mut r) = create_engine(config()).unwrap();
    let m = BusId::MASTER;
    c.add_bus_effect(m, Box::new(Gain::new(0.5))).unwrap();
    c.add_bus_effect(m, Box::new(Gain::new(0.25))).unwrap();
    signal(&c, "loop", m, vec![1.; 8]);
    c.save_snapshot("base").unwrap();
    settled(&mut r, 0.125);
    c.set_bus_effect_bypass(m, 1, true, 5.).unwrap();
    assert!((render(&mut r, 120)[119] - 0.3125).abs() < 1e-5);
    c.set_bus_effect_bypass(m, 1, true, 5.).unwrap();
    c.apply_snapshot("base").unwrap();
    assert_eq!(render(&mut r, 120)[119], 0.5);
    c.set_bus_effect_param_at(m, 1, "gain", 0.75).unwrap();
    settled(&mut r, 0.5);
    c.set_bus_effect_bypass(m, 1, false, 0.).unwrap();
    assert_eq!(render(&mut r, 1), [0.375]);
}

#[test]
fn global_value_reaches_send_and_voice_together_without_local_bus_overrides() {
    let (c, mut r) = create_engine(config().with_max_commands(1)).unwrap();
    let bus = c.create_bus("source", None).unwrap();
    r.render_block(1);
    let target = BusId::MASTER;
    c.set_bus_send(bus, target, 0.25).unwrap();
    r.render_block(1);
    c.bind_bus_parameter(BusParameterMapping::new(
        "p",
        SendGain {
            source: bus,
            target,
        },
        0.,
        1.,
        0.,
        1.,
    ))
    .unwrap();
    r.render_block(1);
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 8, vec![0.5; 8]), 48_000)
        .unwrap();
    c.register_event(
        EventDefinition::new("loop", bus)
            .with_loop_mode(LoopMode::Loop)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_parameter_mapping(ParameterMapping::new(
                "p",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                0.,
                1.,
            )),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.post_event("loop", actor, Default::default()).unwrap();
    settled(&mut r, 0.625);
    c.set_parameter("p", 0.5).unwrap();
    assert_eq!(c.stats().pending_commands, 1);
    settled(&mut r, 0.375);
    c.set_object_parameter(actor, "p", 1.).unwrap();
    settled(&mut r, 0.75);
    c.clear_parameter("p").unwrap();
    settled(&mut r, 0.625);
    c.clear_object_parameter(actor, "p").unwrap();
    settled(&mut r, 0.625);
}

#[test]
fn invalid_targets_ranges_and_fades_never_queue() {
    let (c, mut r) = create_engine(config()).unwrap();
    let bus = BusId::MASTER;
    c.add_bus_effect(bus, Box::new(Gain::new(1.))).unwrap();
    c.add_bus_effect(bus, Box::new(Biquad::high_pass(20., 0.7)))
        .unwrap();
    r.render_block(1);
    let q = FilterQ { bus, index: 1 };
    for binding in [
        BusParameterMapping::new("a", FilterQ { bus, index: 0 }, 0., 1., 1., 2.),
        BusParameterMapping::new("a", FilterFrequency { bus, index: 2 }, 0., 1., 20., 200.),
        BusParameterMapping::new(
            "a",
            SendGain {
                source: BusId(1),
                target: bus,
            },
            0.,
            1.,
            0.,
            1.,
        ),
        BusParameterMapping::new("", q, 0., 1., 1., 2.),
        BusParameterMapping::new("a", q, 1., 1., 1., 2.),
        BusParameterMapping::new("a", q, 0., 1., 0., 2.),
        BusParameterMapping::new("a", q, 0., 1., 1., f32::INFINITY),
    ] {
        assert!(c.bind_bus_parameter(binding).is_err());
    }
    assert!(c.set_bus_effect_bypass(bus, 1, true, f32::NAN).is_err());
    assert!(c.set_bus_effect_bypass(bus, 2, true, 1.).is_err());
    assert_eq!(c.stats().pending_commands, 0);
}

#[test]
fn bus_curves_reach_exact_endpoints_and_expected_interior_levels() {
    use ParameterCurve::*;
    let (c, mut r) = create_engine(config()).unwrap();
    let bus = BusId::MASTER;
    signal(&c, "constant", bus, vec![0.25; 8]);
    settled(&mut r, 0.25);
    for (curve, from, to, t, expected) in [
        (Linear, 1., 0., 0.25, 0.75),
        (Decibels, -40., 0., 0.5, 0.1),
        (Logarithmic, 0.125, 2., 0.5, 0.5),
        (Stepped { steps: 4 }, 0., 1., 0.74, 0.5),
        (Stepped { steps: 4 }, 0., 1., 0.75, 0.75),
        (Stepped { steps: 1 }, 1., 0., 0.999, 1.),
        (Power { exponent: 2. }, 0., 1., 0.25, 0.0625),
        (Power { exponent: 0.5 }, 0., 1., 0.25, 0.5),
        (
            Hermite {
                start_slope: 0.,
                end_slope: 0.,
            },
            1.,
            0.,
            0.25,
            0.84375,
        ),
        (
            Hermite {
                start_slope: 3.,
                end_slope: 0.,
            },
            0.,
            1.,
            0.5,
            0.875,
        ),
    ] {
        c.bind_bus_parameter(
            BusParameterMapping::new("p", Volume { bus }, 0., 1., from, to)
                .with_curve(curve)
                .with_smoothing_ms(0.),
        )
        .unwrap();
        let endpoint = |v: f32| {
            if curve == Decibels {
                10f32.powf(v / 20.)
            } else {
                v
            }
        };
        for (input, gain) in [
            (-f32::MAX, endpoint(from)),
            (t, expected),
            (f32::MAX, endpoint(to)),
        ] {
            c.set_parameter("p", input).unwrap();
            let actual = render(&mut r, 1)[0];
            assert!(
                (actual - 0.25 * gain).abs() < 1e-6,
                "{curve:?}, {input}: {actual}"
            );
        }
    }
}

#[test]
fn volume_layers_resolve_once_per_batch_and_follow_base_snapshot_and_clear() {
    use ParameterOperation::*;
    let (c, mut r) = create_engine(config()).unwrap();
    let bus = c.create_bus("mix", None).unwrap();
    let volume = Volume { bus };
    signal(&c, "dry", bus, vec![0.25; 8]);
    c.set_bus_volume(bus, 0.25).unwrap();
    c.save_snapshot("quarter").unwrap();
    for p in ["other", "scale", "offset", "base"] {
        c.set_parameter(p, 1.).unwrap();
    }
    settled(&mut r, 0.0625);
    let b = |name, mode, value| {
        BusParameterMapping::new(name, volume, 0., 1., 0., value)
            .with_mode(mode)
            .with_smoothing_ms(0.)
    };
    c.bind_bus_parameters(&[
        b("scale", Multiply, 2.),
        b("base", Override, 0.75),
        b("offset", Add, -0.125),
        b("other", Override, 0.5),
        b("base", Override, 1.),
    ])
    .unwrap();
    assert_eq!(c.stats().pending_commands, 1);
    assert_eq!(render(&mut r, 1), [0.4375]);
    c.set_bus_volume(bus, 0.625).unwrap();
    c.save_snapshot("edited-volume").unwrap();
    assert_eq!(render(&mut r, 1), [0.4375]);
    c.clear_parameter("base").unwrap();
    assert_eq!(render(&mut r, 1), [0.1875]);
    c.unbind_bus_parameter("other", volume).unwrap();
    assert_eq!(render(&mut r, 1), [0.25]);
    c.apply_snapshot("quarter").unwrap();
    assert_eq!(render(&mut r, 1), [0.0625]);
    c.apply_snapshot("edited-volume").unwrap();
    c.set_parameter("scale", 0.).unwrap();
    assert_eq!(render(&mut r, 1), [0.]);
    c.clear_parameter("scale").unwrap();
    c.clear_parameter("offset").unwrap();
    assert_eq!(render(&mut r, 1), [0.15625]);
    c.set_bus_volume(bus, 1.).unwrap();
    let fade = render(&mut r, 240);
    assert!((fade[119] - 0.203125).abs() < 1e-5);
    assert_eq!(fade[239], 0.25);
}

#[test]
fn bindings_roll_back_on_invalid_curve_target_capacity_or_full_queue() {
    use ParameterCurve::*;
    let mut cfg = config().with_max_commands(1);
    cfg.max_parameters = 1;
    let (c, mut r) = create_engine(cfg).unwrap();
    let bus = BusId::MASTER;
    let v = Volume { bus };
    signal(&c, "one", bus, vec![0.25; 8]);
    settled(&mut r, 0.25);
    c.set_parameter("a", 1.).unwrap();
    r.render_block(1);
    let b = BusParameterMapping::new("a", v, 0., 1., 0., 0.5).with_smoothing_ms(0.);
    let replacement = b.clone().with_curve(Power { exponent: 0.25 });
    for curve in [
        Stepped { steps: 0 },
        Power { exponent: f32::NAN },
        Power { exponent: 0. },
        Power {
            exponent: f32::INFINITY,
        },
        Hermite {
            start_slope: -1.,
            end_slope: 0.,
        },
        Hermite {
            start_slope: 0.,
            end_slope: 3.001,
        },
        Hermite {
            start_slope: f32::NAN,
            end_slope: 0.,
        },
        Logarithmic,
    ] {
        assert!(
            c.bind_bus_parameters(&[b.clone(), b.clone().with_curve(curve)])
                .is_err()
        );
    }
    for ms in [f32::NAN, -1., 60_001., f32::INFINITY] {
        assert!(
            c.bind_bus_parameters(&[b.clone(), b.clone().with_smoothing_ms(ms)])
                .is_err()
        );
    }
    for bad in [
        BusParameterMapping::new("b", v, 0., 1., 0., 1.),
        BusParameterMapping::new("a", Volume { bus: BusId(99) }, 0., 1., 0., 1.),
        BusParameterMapping::new("a", v, 0., 1., -121., 0.).with_curve(Decibels),
        BusParameterMapping::new("a", v, 0., 1., 0., 25.).with_curve(Decibels),
        b.clone()
            .with_curve(Decibels)
            .with_mode(ParameterOperation::Add),
        BusParameterMapping::new("a", v, 0., 1., -0.1, 2.).with_mode(ParameterOperation::Multiply),
        BusParameterMapping::new("a", v, 0., 1., -17., 0.).with_mode(ParameterOperation::Add),
    ] {
        assert!(c.bind_bus_parameters(&[b.clone(), bad]).is_err());
    }
    c.bind_bus_parameters(&[]).unwrap();
    assert_eq!(c.stats().pending_commands, 0);
    c.set_parameter("a", 0.5).unwrap();
    assert!(matches!(
        c.bind_bus_parameters(&[b.clone(), replacement]),
        Err(EngineError::CommandQueueFull)
    ));
    assert_eq!(render(&mut r, 1), [0.25]);
    assert!(c.unbind_bus_parameter("a", v).is_err());
    c.bind_bus_parameters(&[b.clone(), b]).unwrap();
    assert_eq!(render(&mut r, 1), [0.0625]);
}

#[test]
fn send_modulation_applies_to_rebuilt_routes_and_does_not_retime_existing_ramps() {
    let (c, mut r) = create_engine(config()).unwrap();
    let bus = c.create_bus("source", None).unwrap();
    let target = BusId::MASTER;
    let edge = SendGain {
        source: bus,
        target,
    };
    c.set_bus_send(bus, target, 0.5).unwrap();
    c.save_snapshot("half").unwrap();
    signal(&c, "src", bus, vec![0.25; 8]);
    settled(&mut r, 0.375);
    c.bind_bus_parameter(
        BusParameterMapping::new("factor", edge, 0., 1., 0., 2.)
            .with_mode(ParameterOperation::Multiply)
            .with_smoothing_ms(10.),
    )
    .unwrap();
    c.set_parameter("factor", 1.).unwrap();
    assert!((render(&mut r, 240)[239] - 0.4375).abs() < 1e-5);
    c.apply_snapshot("half").unwrap();
    assert_eq!(render(&mut r, 240)[239], 0.5);
    c.replace_bus_sends(&[send(bus, target, 0.25)]).unwrap();
    assert!((render(&mut r, 240)[239] - 0.4375).abs() < 1e-5);
    c.set_bus_send(bus, target, 0.125).unwrap();
    assert!((render(&mut r, 240)[239] - 0.375).abs() < 1e-5);
    c.remove_bus_send(bus, target).unwrap();
    c.apply_snapshot("half").unwrap();
    assert_eq!(render(&mut r, 1), [0.5]);
    c.clear_parameter("factor").unwrap();
    assert!((render(&mut r, 240)[239] - 0.4375).abs() < 1e-5);
    assert_eq!(render(&mut r, 240)[239], 0.375);
}

#[test]
fn custom_transitions_are_sample_identical_across_block_sizes_and_retargeting() {
    fn run(block: usize) -> Vec<f32> {
        let mut cfg = config();
        cfg.audio.max_block_size = block;
        let (c, mut r) = create_engine(cfg).unwrap();
        let bus = c.create_bus("source", None).unwrap();
        c.set_bus_send(bus, BusId::MASTER, 0.).unwrap();
        c.add_bus_effect(bus, Box::new(Biquad::low_pass(300., 0.7)))
            .unwrap();
        signal(
            &c,
            "loop",
            bus,
            (0..128).map(|i| 0.1 * (i as f32 * 0.35).sin()).collect(),
        );
        c.bind_bus_parameters(&[
            BusParameterMapping::new(
                "p",
                FilterFrequency { bus, index: 0 },
                0.,
                1.,
                200.,
                15_000.,
            )
            .with_curve(ParameterCurve::Logarithmic)
            .with_smoothing_ms(9.),
            BusParameterMapping::new("p", FilterQ { bus, index: 0 }, 0., 1., 1., 4.)
                .with_curve(ParameterCurve::Power { exponent: 2. })
                .with_smoothing_ms(2.),
            BusParameterMapping::new(
                "p",
                SendGain {
                    source: bus,
                    target: BusId::MASTER,
                },
                0.,
                1.,
                -40.,
                -6.,
            )
            .with_curve(ParameterCurve::Decibels)
            .with_smoothing_ms(1.),
            BusParameterMapping::new("p", Volume { bus }, 0., 1., 0.5, 1.)
                .with_curve(ParameterCurve::Hermite {
                    start_slope: 0.,
                    end_slope: 0.,
                })
                .with_smoothing_ms(11.),
        ])
        .unwrap();
        let mut output = Vec::new();
        for (v, n) in [(1., 57), (0.8, 177), (0., 295), (0.6, 1), (0.25, 600)] {
            c.set_parameter("p", v).unwrap();
            output.extend(render(&mut r, n));
        }
        c.clear_parameter("p").unwrap();
        output.extend(render(&mut r, 1000));
        output
    }
    let expected = run(1);
    assert!(expected.iter().all(|v| v.is_finite()) && expected.iter().any(|v| v.abs() > 0.01));
    for n in [37, 64, 257, 512] {
        assert_eq!(run(n), expected);
    }
}

#[test]
fn same_target_zero_time_completes_only_the_requested_ramp() {
    let (c, mut r) = create_engine(config()).unwrap();
    let bus = c.create_bus("source", None).unwrap();
    signal(&c, "loop", bus, vec![0.25; 8]);
    settled(&mut r, 0.25);
    let binding = |name, target| {
        BusParameterMapping::new(name, target, 0., 1., 1., 0.5).with_smoothing_ms(10.)
    };
    let dry = binding("dry", Volume { bus });
    let master = binding("out", Volume { bus: BusId::MASTER });
    c.bind_bus_parameters(&[dry.clone(), master.clone()])
        .unwrap();
    c.set_parameter("dry", 1.).unwrap();
    c.set_parameter("out", 1.).unwrap();
    assert!((render(&mut r, 240)[239] - 0.25 * 0.75 * 0.75).abs() < 1e-5);
    c.bind_bus_parameters(&[dry.with_smoothing_ms(0.), master])
        .unwrap();
    let second = render(&mut r, 240);
    assert!((second[0] - 0.125 * (0.75 - 0.5 / 480.)).abs() < 1e-5);
    assert_eq!(second[239], 0.0625);
}

fn duck(source: BusId) -> Sidechain {
    Sidechain {
        source,
        detector: Detector::Peak,
        dynamics: Dynamics::Duck {
            depth_db: 20. * 2f32.log10(),
        },
        threshold_db: -6.,
        attack_ms: 0.,
        hold_ms: 1.,
        release_ms: 0.,
    }
}
#[test]
fn sidechain_same_frame_hold_mute_and_replan() {
    let (c, mut r) = create_engine(config()).unwrap();
    let key = c.create_bus("key", None).unwrap();
    let target = c.create_bus("target", None).unwrap();
    signal(&c, "music", target, vec![0.25; 512]);
    let mut pulse = vec![0.; 512];
    pulse[7] = 1.;
    signal(&c, "key", key, pulse);
    c.set_sidechain(target, Some(duck(key))).unwrap();
    let a = render(&mut r, 8);
    assert_eq!(&a[..7], &[0.25; 7]);
    assert_eq!(a[7], 1.125);
    c.set_bus_mute(key, true).unwrap();
    c.replace_bus_sends(&[]).unwrap();
    assert!(render(&mut r, 48).iter().all(|v| (v - 0.125).abs() < 1e-7));
    assert_eq!(render(&mut r, 512), vec![0.25; 512]);
    c.set_bus_mute(key, false).unwrap();
    c.set_bus_solo(target, true).unwrap();
    assert_eq!(render(&mut r, 512), vec![0.25; 512]);
}
#[test]
fn sidechain_rejects_cycles_and_invalid_changes() {
    let (c, mut r) = create_engine(config()).unwrap();
    let a = c.create_bus("a", None).unwrap();
    let b = c.create_bus("b", None).unwrap();
    let child = c.create_bus("c", Some(a)).unwrap();
    c.set_sidechain(b, Some(duck(a))).unwrap();
    for (target, key) in [(a, b), (child, a), (child, b), (a, a), (b, BusId::MASTER)] {
        assert!(c.set_sidechain(target, Some(duck(key))).is_err());
    }
    assert!(
        c.set_sidechain(
            b,
            Some(Sidechain {
                attack_ms: f32::NAN,
                ..duck(a)
            })
        )
        .is_err()
    );
    assert!(c.set_bus_send(b, child, 1.).is_err());
    assert!(c.replace_bus_sends(&[send(b, a, 1.)]).is_err());
    c.set_sidechain(b, None).unwrap();
    c.set_bus_send(b, a, 1.).unwrap();
    assert!(c.set_sidechain(b, Some(duck(a))).is_err());
    render(&mut r, 1);
}
#[test]
fn compression_rms_and_envelope_are_block_invariant() {
    let run = |step: usize, detector| {
        let (c, mut r) = create_engine(config()).unwrap();
        let key = c.create_bus("k", None).unwrap();
        let dst = c.create_bus("d", None).unwrap();
        signal(&c, "target", dst, vec![0.25; 1024]);
        let mut v = vec![0.; 1024];
        v[..480].fill(1.);
        signal(&c, "source", key, v);
        c.set_sidechain(
            dst,
            Some(Sidechain {
                detector,
                dynamics: Dynamics::Compress { ratio: 2. },
                threshold_db: -20. * 4f32.log10(),
                attack_ms: 1.,
                release_ms: 1.,
                ..duck(key)
            }),
        )
        .unwrap();
        let mut out = Vec::new();
        for i in (0..1024).step_by(step) {
            out.extend(render(&mut r, step.min(1024 - i)));
        }
        out
    };
    let p = run(1, Detector::Peak);
    assert_eq!(p, run(257, Detector::Peak));
    assert!((p[47] - 1.125 - 0.125 / std::f32::consts::E).abs() < 1e-5);
    assert!((p[527] - 0.125).abs() < 1e-5);
    assert!((p[575] - 0.25 + 0.125 / std::f32::consts::E).abs() < 1e-5);
    let rms = Detector::Rms { window_ms: 2. };
    let a = run(37, rms);
    assert_eq!(a, run(512, rms));
    assert_eq!(a[0], 1.25);
    assert!(a[479] < 1.126);
}

#[test]
fn sidechain_queue_failure_keeps_dependency_and_envelope() {
    let (c, mut r) = create_engine(config().with_max_commands(1)).unwrap();
    let a = c.create_bus("a", None).unwrap();
    render(&mut r, 1);
    let b = c.create_bus("b", None).unwrap();
    render(&mut r, 1);
    c.set_sidechain(a, Some(duck(b))).unwrap();
    assert!(matches!(
        c.set_sidechain(a, None),
        Err(EngineError::CommandQueueFull)
    ));
    render(&mut r, 1);
    assert!(c.set_bus_send(a, b, 1.).is_err());
}

#[test]
fn parametric_eq_snapshot_restores_gain_and_bypass_keeps_phase() {
    use kokoro_dsp::{EqBand, EqKind, ParametricEq};
    let (c, mut r) = create_engine(config()).unwrap();
    let b = BusId::MASTER;
    let input: Vec<_> = (0..48)
        .map(|i| (std::f32::consts::TAU * i as f32 / 48.).sin() * 0.25)
        .collect();
    signal(&c, "eq", b, input.clone());
    let band = EqBand {
        kind: EqKind::Peak,
        frequency: 1000.,
        q: 1.,
        gain_db: 6.,
    };
    let idx = c
        .add_bus_effect_with_id(b, Box::new(ParametricEq::new(&[band]).unwrap()))
        .unwrap();
    c.save_snapshot("bright").unwrap();
    let mut check = |db: f32| {
        let y = render(&mut r, 48 * 60);
        for (&actual, &x) in y[y.len() - 48..].iter().zip(&input) {
            assert!((actual - x * 10f32.powf(db / 20.)).abs() < 1e-5);
        }
    };
    check(6.);
    assert!(c.set_bus_effect_param_at(b, idx, "b2.q", 1.).is_err());
    assert!(c.set_bus_effect_param_at(b, idx, "b1.q", 0.).is_err());
    c.set_bus_effect_param_at(b, idx, "b1.gain_db", -3.)
        .unwrap();
    check(-3.);
    c.set_bus_effect_bypass(b, idx, true, 5.).unwrap();
    c.apply_snapshot("bright").unwrap();
    check(0.);
    c.set_bus_effect_bypass(b, idx, false, 5.).unwrap();
    check(6.);
}
