#[path = "common/lag.rs"]
mod lag;
use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use lag::lag;

fn config(block: usize) -> EngineConfig {
    EngineConfig::new(AudioConfig {
        channels: 1,
        max_block_size: block,
        ..Default::default()
    })
    .with_max_voices(8)
}

fn impulse(c: &EngineControl, bus: BusId, value: f32) {
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![value]), 48_000)
        .unwrap();
    let name = format!("i{}", id.0);
    c.register_event(
        EventDefinition::new(&name, bus).with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    c.play_event(&name).unwrap();
}

fn render(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.; frames];
    r.render_interleaved(&mut out);
    out
}

fn events(pcm: &[f32]) -> Vec<(usize, f32)> {
    pcm.iter()
        .copied()
        .enumerate()
        .filter(|&(_, v)| v != 0.)
        .collect()
}

#[test]
fn compensation_preserves_interaural_delay_and_leaves_ui_on_its_own_clock() {
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection};
    for block in [1, 7, 64, 257] {
        let (c, mut r) = create_engine(
            EngineConfig::new(AudioConfig {
                max_block_size: block,
                ..AudioConfig::stereo_48k()
            })
            .with_max_voices(3),
        )
        .unwrap();
        c.set_resampling_quality(ResamplingQuality::High).unwrap();
        let group = c.create_bus("music", None).unwrap();
        let slow = c.create_bus("slow", Some(group)).unwrap();
        c.add_bus_effect(slow, lag(17)).unwrap();
        c.set_bus_latency_compensation(group, 17).unwrap();
        let bank = HrirBank::new(
            48000,
            &[HrirDirection {
                direction: [0., 0., -1.],
                left: &[1., 0., 0.],
                right: &[0., 0., 0.5],
            }],
        )
        .unwrap();
        c.set_binaural(BinauralMode::Hrir(bank)).unwrap();
        let asset = c
            .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![0.25]), 48000)
            .unwrap();
        c.register_event(
            EventDefinition::new("tap", group)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
        )
        .unwrap();
        for bus in [slow, group] {
            c.schedule_event_with(
                "tap",
                37,
                PlayOptions::new().on_bus(bus).at_position([0., 0., -1.]),
            )
            .unwrap();
        }
        c.schedule_event_with("tap", 37, PlayOptions::new().on_bus(BusId::MASTER))
            .unwrap();
        let mut pcm = [[0.; 2]; 80];
        r.render_interleaved(pcm.as_flattened_mut());
        let mut expected = [[0.; 2]; 80];
        expected[37] = [0.25; 2];
        expected[54] = [0.5, 0.];
        expected[56] = [0., 0.25];
        assert_eq!(pcm, expected);
    }
}

#[test]
fn aligns_nested_parent_direct_and_send_inputs_only_in_the_selected_group() {
    for block in [1, 7, 64, 257] {
        for enabled in [false, true] {
            let (c, mut r) = create_engine(config(block)).unwrap();
            let group = c.create_bus("group", None).unwrap();
            let dry = c.create_bus("dry", Some(group)).unwrap();
            let slow = c.create_bus("slow", Some(group)).unwrap();
            let other = c.create_bus("independent", None).unwrap();
            if enabled {
                c.set_bus_latency_compensation(group, 40).unwrap();
            }
            let deep = c.create_bus("deep", Some(slow)).unwrap();
            c.add_bus_effect(deep, lag(11)).unwrap();
            c.add_bus_effect(slow, lag(17)).unwrap();
            c.add_bus_effect(group, lag(5)).unwrap();
            c.add_bus_effect(dry, lag(3)).unwrap();
            c.set_bus_send(dry, slow, 0.5).unwrap();
            impulse(&c, group, 0.125);
            impulse(&c, slow, 0.25);
            impulse(&c, deep, 0.5);
            impulse(&c, dry, 1.);
            impulse(&c, other, 0.0625);
            let out = render(&mut r, 80);
            if enabled {
                assert_eq!(events(&out), [(0, 0.0625), (33, 2.375)]);
            } else {
                assert_eq!(
                    events(&out),
                    [
                        (0, 0.0625),
                        (5, 0.125),
                        (8, 1.),
                        (22, 0.25),
                        (25, 0.5),
                        (33, 0.5)
                    ]
                );
            }
        }
    }
}

#[test]
fn bypass_fades_and_route_reordering_preserve_impulses_already_in_flight() {
    for block in [1, 17, 128] {
        let (c, mut r) = create_engine(config(block)).unwrap();
        let group = c.create_bus("group", None).unwrap();
        let wet = c.create_bus("wet", Some(group)).unwrap();
        let fast = c.create_bus("fast", Some(group)).unwrap();
        let source = c.create_bus("source", None).unwrap();
        c.add_bus_effect(wet, lag(79)).unwrap();
        c.set_bus_send(source, group, 1.).unwrap();
        c.set_bus_latency_compensation(group, 79).unwrap();
        c.save_snapshot("base").unwrap();
        impulse(&c, source, 0.25);
        impulse(&c, wet, 0.5);
        impulse(&c, fast, 1.);
        impulse(&c, group, 0.125);
        let mut pcm = render(&mut r, 13);
        c.set_bus_effect_bypass(wet, 0, true, 1.).unwrap();
        c.set_bus_send(source, BusId::MASTER, 0.5).unwrap();
        pcm.extend(render(&mut r, 11));
        c.apply_snapshot("base").unwrap();
        pcm.extend(render(&mut r, 64));
        // The source's own parent path is outside this group.
        assert_eq!(events(&pcm), [(0, 0.25), (79, 1.875)]);
        impulse(&c, wet, 1.);
        let mut pcm = render(&mut r, 60);
        c.set_bus_effect_bypass(wet, 0, false, 1.).unwrap();
        pcm.extend(render(&mut r, 100));
        assert_eq!(events(&pcm), [(79, 1.)]);
        c.set_bus_latency_compensation(group, 0).unwrap();
        c.set_bus_effect_bypass(wet, 0, true, 0.).unwrap();
        impulse(&c, wet, 1.);
        assert_eq!(events(&render(&mut r, 90)), [(0, 1.)]);
    }
}

#[test]
fn creative_echo_remains_late_and_overlapping_groups_keep_their_own_limits() {
    let (c, mut r) = create_engine(config(13)).unwrap();
    let group = c.create_bus("group", None).unwrap();
    let wet = c.create_bus("wet", Some(group)).unwrap();
    let slow = c.create_bus("slow", Some(group)).unwrap();
    c.add_bus_effect(wet, Box::new(kokoro_dsp::Delay::new(1., 0., 1.)))
        .unwrap();
    c.add_bus_effect(slow, lag(9)).unwrap();
    c.set_bus_latency_compensation(group, 9).unwrap();
    c.set_bus_latency_compensation(BusId::MASTER, 100).unwrap();
    assert!(c.add_bus_effect(slow, lag(1)).is_err());
    c.set_bus_latency_compensation(BusId::MASTER, 0).unwrap();
    impulse(&c, wet, 1.);
    impulse(&c, group, 0.5);
    impulse(&c, BusId::MASTER, 0.25);
    assert_eq!(events(&render(&mut r, 80)), [(0, 0.25), (9, 0.5), (57, 1.)]);
}

#[test]
fn over_budget_effect_send_snapshot_and_queue_failure_leave_graph_unchanged() {
    let (c, mut r) = create_engine(config(64).with_max_commands(1)).unwrap();
    let group = c.create_bus("group", None).unwrap();
    r.render_block(1);
    let slow = c.create_bus("slow", Some(group)).unwrap();
    r.render_block(1);
    let other = c.create_bus("other", None).unwrap();
    r.render_block(1);
    c.add_bus_effect(slow, lag(10)).unwrap();
    r.render_block(1);
    c.add_bus_effect(other, lag(11)).unwrap();
    r.render_block(1);
    c.set_bus_send(other, group, 1.).unwrap();
    c.save_snapshot("large").unwrap();
    r.render_block(1);
    c.remove_bus_send(other, group).unwrap();
    r.render_block(1);
    c.set_bus_latency_compensation(group, 10).unwrap();
    assert!(matches!(
        c.set_bus_latency_compensation(group, 0),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    let edge = BusSendState {
        source: other,
        target: group,
        gain: 1.,
    };
    for result in [
        c.set_bus_latency_compensation(group, 9),
        c.set_bus_latency_compensation(group, usize::MAX),
        c.add_bus_effect(group, lag(1)),
        c.set_bus_send(other, group, 0.),
        c.replace_bus_sends(&[edge]),
        c.apply_snapshot("large"),
    ] {
        assert!(matches!(result, Err(EngineError::CapacityExceeded(_))));
    }
    assert_eq!(c.stats().pending_commands, 0);
    c.save_snapshot("check").unwrap();
    assert!(c.snapshot("check").unwrap().sends.is_empty());
    impulse(&c, group, 1.);
    assert_eq!(events(&render(&mut r, 32)), [(10, 1.)]);
    c.set_bus_latency_compensation(group, 11).unwrap();
    r.render_block(1);
    c.apply_snapshot("large").unwrap();
    r.render_block(1);
    impulse(&c, group, 1.);
    assert_eq!(events(&render(&mut r, 32)), [(11, 1.)]);
    c.remove_bus_send(other, group).unwrap();
    r.render_block(1);
    assert_eq!(c.add_bus_effect_with_id(group, lag(1)).unwrap(), 0);
}

#[test]
fn aggregate_delay_storage_is_bounded_across_pending_plans_and_reclaimed_by_maintenance() {
    let (c, mut r) = create_engine(config(64)).unwrap();
    let m = BusId::MASTER;
    let slow = c.create_bus("slow", None).unwrap();
    c.add_bus_effect(slow, lag(65536)).unwrap();
    for i in 0..14 {
        c.create_bus(&format!("b{i}"), None).unwrap();
    }
    // 14 parent lines + direct + bypass, each 65,536 stereo frames.
    c.set_bus_latency_compensation(m, 65536).unwrap();
    assert!(matches!(
        c.create_bus("too many", None),
        Err(EngineError::CapacityExceeded(_))
    ));
    assert!(c.bus_id("too many").is_none());
    c.save_snapshot("s").unwrap();
    for _ in 0..3 {
        c.apply_snapshot("s").unwrap();
    }
    assert!(matches!(
        c.apply_snapshot("s"),
        Err(EngineError::CapacityExceeded(_))
    ));
    r.render_block(1);
    assert!(c.apply_snapshot("s").is_err());
    c.maintain();
    c.apply_snapshot("s").unwrap();
    r.render_block(1);
    c.set_bus_latency_compensation(m, 0).unwrap();
    assert!(c.create_bus("too many", None).is_ok());
}

#[test]
fn removed_compensated_sends_discard_history_even_when_slots_reorder() {
    use kokoro_mixer::{LatencyBudget, Mixer, MixerConfig, RoutingPlan};
    let (source, group, slow) = (BusId(1), BusId(2), BusId(3));
    let master = BusId::MASTER;
    for retain in [false, true] {
        let mut mixer = Mixer::new(MixerConfig::default());
        mixer.add_bus(source, "source".into(), None).unwrap();
        mixer.add_bus(group, "group".into(), None).unwrap();
        mixer.add_bus(slow, "slow".into(), Some(group)).unwrap();
        assert!(mixer.push_effect(slow, lag(4)).is_ok());
        let mut plan = RoutingPlan::compile(
            vec![None, Some(master), Some(master), Some(group)],
            [(source, master, 0.), (source, group, 1.)],
            4,
        )
        .unwrap()
        .prepare_latency(
            &[(group, 4)],
            &[vec![], vec![], vec![], vec![4]],
            &LatencyBudget::default(),
        )
        .unwrap();
        assert!(mixer.apply_prepared_routing(&mut plan));
        let mut out = AudioBuffer::new(2, 32);
        let input = AudioBuffer::from_planar(2, 1, vec![1.; 2]);
        mixer.begin_block(1);
        mixer.add_to_bus(source, &input, 1);
        mixer.process(1, &mut out);
        if retain {
            mixer.retain_sends(|_, _| false);
        } else {
            mixer.remove_bus_send(source, group);
        }
        mixer.begin_block(32);
        mixer.process(32, &mut out);
        assert_eq!(out.peak(), 0.);
        // After retain_sends the group edge now occupies the first slot.
        let gain = if retain { 1. } else { 0. };
        mixer.set_bus_send(source, group, gain).unwrap();
        mixer.begin_block(32);
        mixer.add_to_bus(source, &input, 1);
        mixer.process(32, &mut out);
        for ch in 0..2 {
            if retain {
                assert_eq!(events(out.channel(ch)), [(0, 1.), (4, 1.)]);
            } else {
                assert_eq!(events(out.channel(ch)), [(0, 1.)]);
            }
        }
    }
}

#[test]
fn real_limiter_compensates_parallel_and_bypassed_paths() {
    for block in [1, 17, 128] {
        let (c, mut r) = create_engine(config(block)).unwrap();
        let wet = c.create_bus("wet", None).unwrap();
        c.add_bus_effect(wet, Box::new(kokoro_dsp::Limiter::with_lookahead(0.5, 79)))
            .unwrap();
        c.set_bus_latency_compensation(BusId::MASTER, 79).unwrap();
        for bypass in [false, true, false] {
            c.set_bus_effect_bypass(wet, 0, bypass, 0.).unwrap();
            impulse(&c, wet, 1.);
            impulse(&c, BusId::MASTER, 0.25);
            assert_eq!(
                events(&render(&mut r, 100)),
                [(79, if bypass { 1.25 } else { 0.75 })]
            );
        }
    }
}

#[test]
fn true_peak_delay_and_bypass_align_with_parallel_dry_signal() {
    for block in [1, 17, 128, 257] {
        let (c, mut r) = create_engine(config(block)).unwrap();
        let wet = c.create_bus("wet", None).unwrap();
        c.set_bus_latency_compensation(BusId::MASTER, 221).unwrap();
        let slot = c
            .add_bus_effect_with_id(
                wet,
                Box::new(kokoro_dsp::TruePeakLimiter::new(0.5, 221).unwrap()),
            )
            .unwrap();
        for bypass in [false, true, false] {
            c.set_bus_effect_bypass(wet, slot, bypass, 0.).unwrap();
            impulse(&c, wet, 1.);
            impulse(&c, BusId::MASTER, 0.25);
            let peaks = events(&render(&mut r, 256));
            assert_eq!(peaks.len(), 1);
            assert_eq!(peaks[0].0, 221);
            assert!((peaks[0].1 - if bypass { 1.25 } else { 0.75 }).abs() < 0.004);
        }
    }
}
