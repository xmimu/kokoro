use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn engine(limit: usize) -> (EngineControl, EngineRenderer) {
    engine_with(limit, VoiceManagementConfig::new(limit))
}

fn engine_with(
    _limit: usize,
    management: VoiceManagementConfig,
) -> (EngineControl, EngineRenderer) {
    let config = EngineConfig::new(AudioConfig {
        channels: 1,
        ..Default::default()
    })
    .with_max_voices(1);
    let (c, r) = create_engine_with_voice_management(config, management).unwrap();
    for (name, samples, mode, priority) in [
        ("water", vec![0.1, 0.2, 0.3], LoopMode::Loop, 1),
        ("hit", vec![0.8; 3], LoopMode::Once, 200),
    ] {
        let id = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, samples.len(), samples),
                48000,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(mode)
                .with_priority(priority),
        )
        .unwrap();
    }
    (c, r)
}

#[test]
fn hysteresis_virtualizes_and_realizes_only_above_recovery_threshold() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    let (c, mut r) = engine_with(2, management);
    let quiet_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 4, vec![0.5; 4]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("quiet", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(quiet_asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let quiet = c
        .play_event_with("quiet", PlayOptions::new().with_volume(0.05))
        .unwrap();
    assert_eq!(render(&mut r, 1), [0.0]);
    assert_eq!(c.stats().virtual_voices, 1);

    c.set_voice_volume(quiet, 0.2).unwrap(); // -14 dB: hysteresis band, stays virtual.
    assert_eq!(render(&mut r, 1), [0.0]);
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_voice_volume(quiet, 0.5).unwrap(); // -6 dB: eligible to realize.
    let recovered = render(&mut r, 240);
    assert_eq!(recovered.last().copied(), Some(0.25));
    assert_eq!(c.stats().virtual_voices, 0);
}

#[test]
fn group_real_budget_is_hard_for_loops_and_finite_events() {
    let mut management = VoiceManagementConfig::new(3);
    management.groups.push(VoiceGroupBudget::new(7, 1));
    let (c, mut r) = engine_with(3, management);
    for (name, samples, mode, volume) in [
        ("g1", vec![0.1; 4], LoopMode::Loop, 1.0),
        ("g2", vec![0.2; 4], LoopMode::Loop, 1.0),
        ("g3", vec![0.3; 4], LoopMode::Once, 1.0),
    ] {
        let asset = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, samples.len(), samples),
                48000,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_loop_mode(mode)
                .with_priority(100)
                .with_volume(volume)
                .with_voice_group(7),
        )
        .unwrap();
    }
    let first = c.play_event("g1").unwrap();
    let second = c.play_event("g2").unwrap();
    assert_eq!(render(&mut r, 1), [0.1]);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_eq!(c.stats().stolen_voices, 0);

    let finite = c.play_event("g3").unwrap();
    render(&mut r, 1);
    let rejected = std::iter::from_fn(|| c.poll_voice_event())
        .find(|event| event.handle == finite)
        .unwrap();
    assert_eq!(rejected.kind, VoiceEventKind::Rejected);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_ne!(first, second);
}

#[test]
fn equal_priority_realization_uses_estimated_gain_then_stable_handle() {
    let (c, mut r) = engine(3);
    c.play_event("hit").unwrap();
    let low_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 2, vec![0.1; 2]), 48000)
        .unwrap();
    let high_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 2, vec![0.7; 2]), 48000)
        .unwrap();
    for (name, asset, volume) in [("low", low_asset, 0.2), ("high", high_asset, 1.0)] {
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_priority(50)
                .with_volume(volume),
        )
        .unwrap();
    }
    c.play_event("low").unwrap();
    c.play_event("high").unwrap();
    render(&mut r, 3);
    // The finite blocker released R; the louder virtual candidate wins the slot.
    let recovered = render(&mut r, 240);
    assert_eq!(recovered.last().copied(), Some(0.7));
    assert_eq!(c.stats().virtual_voices, 1);
}

fn render(r: &mut EngineRenderer, n: usize) -> Vec<f32> {
    let mut samples = vec![0.; n];
    r.render_interleaved(&mut samples);
    samples
}

#[test]
fn scheduled_handoff_restarts_at_exact_eof_without_retriggering() {
    use VoiceEventKind::*;
    for block in [1, 2, 4, 64, 257] {
        let (c, mut r) = engine(2);
        let water = c.play_event("water").unwrap();
        let hit = c.schedule_event("hit", 2).unwrap();
        let mut samples = [0.; 246];
        for chunk in samples.chunks_mut(block) {
            r.render_interleaved(chunk);
        }
        assert_eq!(&samples[..5], &[0.1, 0.2, 0.8, 0.8, 0.8]);
        assert!(samples[5] > 0.0 && samples[5] < 0.01);
        assert_eq!(samples[245], 0.1);
        let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
            .map(|e| (e.handle, e.kind))
            .collect();
        assert_eq!(
            events,
            [
                (water, Started),
                (hit, Scheduled),
                (water, Virtualized),
                (hit, Started),
                (hit, Finished),
                (water, Realized)
            ]
        );
        assert_eq!(c.stats().total_plays, 2);
        assert_eq!(c.stats().stolen_voices, 0);
        c.stop_with_fade(water, 0.).unwrap();
        assert_eq!(render(&mut r, 3), [0.; 3]);
    }
}

#[test]
fn stopped_virtual_loop_cannot_return_even_with_fade() {
    for direct in [false, true] {
        let (c, mut r) = engine(2);
        if direct {
            c.play_event("hit").unwrap();
        }
        let water = c.play_event("water").unwrap();
        if !direct {
            r.render_block(1);
            c.play_event("hit").unwrap();
        }
        assert_eq!(render(&mut r, 1), [0.8]);
        assert_eq!(c.stats().virtual_voices, 1);
        assert_eq!(c.stats().active_voices, 2);
        c.stop_with_fade(water, 100.).unwrap();
        assert_eq!(render(&mut r, 5), [0.8, 0.8, 0., 0., 0.]);
        assert_eq!(c.stats().active_voices, 0);
        assert_eq!(c.stats().virtual_voices, 0);
        assert_eq!(c.stats().completed_voices, 2);
    }
}

#[test]
fn reservations_share_capacity_and_cancellation_frees_it() {
    let (c, mut r) = engine(2);
    c.play_event("water").unwrap();
    let later = c.schedule_event("hit", 10).unwrap();
    let denied = c.play_event("hit").unwrap();
    assert_eq!(render(&mut r, 2), [0.1, 0.2]);
    let event = std::iter::from_fn(|| c.poll_voice_event())
        .find(|e| e.handle == denied)
        .unwrap();
    assert_eq!(event.reason, Some(VoiceRejectReason::LogicalCapacity));
    c.stop(later).unwrap();
    c.play_event("hit").unwrap();
    let recovered = render(&mut r, 244);
    assert_eq!(&recovered[..3], &[0.8, 0.8, 0.8]);
    assert!(recovered[3] > 0.0 && recovered[3] < 0.01);
    assert_eq!(recovered[243], 0.1);
}

#[test]
fn invalid_logical_capacity_fails_before_allocation() {
    for limit in [0, 1, usize::MAX] {
        assert!(matches!(
            create_engine_with_voice_management(
                EngineConfig::default().with_max_voices(2),
                VoiceManagementConfig {
                    max_logical_voices: limit,
                    ..VoiceManagementConfig::new(limit)
                }
            ),
            Err(EngineError::InvalidConfig(_))
        ));
    }
}

mod radius {
    use super::*;
    use kokoro_spatial::{AttenuationModel, SpatialConfig};

    fn engine(
        real: usize,
        logical: usize,
        groups: Vec<VoiceGroupBudget>,
    ) -> (EngineControl, EngineRenderer) {
        let mut management = VoiceManagementConfig::new(logical);
        management.groups = groups;
        let config = EngineConfig::new(AudioConfig {
            channels: 1,
            max_block_size: 64,
            ..Default::default()
        })
        .with_max_voices(real);
        create_engine_with_voice_management(config, management).unwrap()
    }

    fn add_loop(c: &EngineControl, name: &str, value: f32, group: u32, priority: u8) {
        let asset = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, 32, vec![value; 32]),
                48_000,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_fades(0.0, 0.0)
                .with_priority(priority)
                .with_voice_group(group)
                .with_spatial(SpatialConfig {
                    min_distance: 1.0,
                    max_distance: 10_000.0,
                    attenuation: AttenuationModel::None,
                    gain: 1.0,
                }),
        )
        .unwrap();
    }

    fn play_at(c: &EngineControl, name: &str, position: [f32; 3]) -> VoiceHandle {
        c.play_event_with(name, PlayOptions::new().at_position(position))
            .unwrap()
    }

    fn render(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
        let mut samples = vec![0.0; frames];
        r.render_interleaved(&mut samples);
        samples
    }

    fn was_virtualized(c: &EngineControl, handle: VoiceHandle) -> bool {
        std::iter::from_fn(|| c.poll_voice_event())
            .filter(|e| e.handle == handle)
            .any(|e| e.kind == VoiceEventKind::Virtualized)
    }

    #[test]
    fn chain_neighborhood_prevents_middle_voice_hearing_three() {
        let (c, mut r) = engine(
            3,
            4,
            vec![VoiceGroupBudget::new(7, 3).with_max_within_radius(10.0, 2)],
        );
        add_loop(&c, "a", 0.1, 7, 100);
        add_loop(&c, "b", 0.2, 7, 100);
        add_loop(&c, "c", 0.4, 7, 100);
        let a = play_at(&c, "a", [0.0, 0.0, 0.0]);
        let b = play_at(&c, "b", [0.0, 0.0, -6.0]);
        let cc = play_at(&c, "c", [0.0, 0.0, -12.0]);
        render(&mut r, 64);
        let d = c.voice_management_diagnostics();
        assert_eq!(
            (d.real_voices, d.virtual_voices, d.scheduled_voices),
            (2, 1, 0)
        );
        assert!(c.stats().virtual_voices == 1);
        let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
            .map(|e| (e.handle, e.kind))
            .collect();
        assert!(events.contains(&(cc, VoiceEventKind::Virtualized)));
        assert!(
            !events
                .iter()
                .any(|e| e.0 == cc && e.1 == VoiceEventKind::Rejected)
        );
        assert!(!events.contains(&(a, VoiceEventKind::Stolen)));
        assert!(!events.contains(&(b, VoiceEventKind::Stolen)));
        assert_eq!(c.stats().total_plays, 3);
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 64);
    }

    #[test]
    fn overlapping_clusters_are_independent() {
        let (c, mut r) = engine(
            4,
            5,
            vec![VoiceGroupBudget::new(3, 4).with_max_within_radius(10.0, 2)],
        );
        for (name, value) in [("a", 0.1), ("b", 0.2), ("c", 0.3), ("d", 0.4), ("e", 0.5)] {
            add_loop(&c, name, value, 3, 100);
        }
        let a = play_at(&c, "a", [0.0, 0.0, 0.0]);
        let b = play_at(&c, "b", [0.0, 0.0, -6.0]);
        let c1 = play_at(&c, "c", [100.0, 0.0, 0.0]);
        let d = play_at(&c, "d", [100.0, 0.0, -6.0]);
        render(&mut r, 64);
        assert_eq!(c.stats().virtual_voices, 0);
        assert_eq!(c.voice_management_diagnostics().real_voices, 4);
        // Fifth source overlaps the first cluster through both A and B.
        let e = play_at(&c, "e", [0.0, 0.0, -3.0]);
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 4);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 1);
        assert!(was_virtualized(&c, e));
        for handle in [a, b, c1, d] {
            assert!(c.stats().stolen_voices == 0);
            let _ = handle;
        }
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 64);
    }

    #[test]
    fn radius_boundary_is_inclusive_and_just_outside_is_allowed() {
        let (c, mut r) = engine(
            2,
            3,
            vec![VoiceGroupBudget::new(4, 2).with_max_within_radius(10.0, 1)],
        );
        add_loop(&c, "a", 0.2, 4, 100);
        add_loop(&c, "b", 0.2, 4, 100);
        let a = play_at(&c, "a", [0.0, 0.0, 0.0]);
        render(&mut r, 1);
        let boundary = play_at(&c, "b", [0.0, 0.0, -10.0]);
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 1);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 1);
        assert!(was_virtualized(&c, boundary));
        c.stop_immediately(boundary).unwrap();
        render(&mut r, 1);
        let _outside = play_at(&c, "b", [0.0, 0.0, -10.001]);
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 2);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 0);
        let _ = a;
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 1);
    }

    #[test]
    fn leaving_radius_during_a_handoff_preserves_the_old_reader() {
        let mut m = VoiceManagementConfig::new(3);
        m.groups
            .push(VoiceGroupBudget::new(4, 2).with_max_within_radius(10., 1));
        m.virtualize_fade_ms = 1.;
        m.realize_fade_ms = 0.;
        let config = EngineConfig::new(AudioConfig {
            channels: 1,
            ..Default::default()
        })
        .with_max_voices(2);
        let (c, mut r) = create_engine_with_voice_management(config, m).unwrap();
        add_loop(&c, "a", 0.25, 4, 10);
        add_loop(&c, "b", 0.5, 4, 200);
        let old = play_at(&c, "a", [0.; 3]);
        render(&mut r, 8);
        let new = play_at(&c, "b", [0.; 3]);
        render(&mut r, 8);
        c.set_voice_position(new, [20., 0., 0.]).unwrap();
        render(&mut r, 64);
        assert!(!was_virtualized(&c, old));
        assert_eq!(c.voice_management_diagnostics().real_voices, 2);
    }

    #[test]
    fn moving_sources_are_reevaluated_and_restore_when_apart() {
        let (c, mut r) = engine(
            2,
            3,
            vec![VoiceGroupBudget::new(8, 3).with_max_within_radius(10.0, 1)],
        );
        add_loop(&c, "high", 0.4, 8, 200);
        add_loop(&c, "low", 0.2, 8, 100);
        let high = play_at(&c, "high", [0.0, 0.0, 0.0]);
        let low = play_at(&c, "low", [0.0, 0.0, -100.0]);
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 2);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 0);

        c.set_voice_position(low, [0.0, 0.0, -5.0]).unwrap();
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 1);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 1);
        assert!(was_virtualized(&c, low));

        c.set_voice_position(low, [0.0, 0.0, -100.0]).unwrap();
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 2);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 0);
        let realized = std::iter::from_fn(|| c.poll_voice_event())
            .any(|e| e.handle == low && e.kind == VoiceEventKind::Realized);
        assert!(realized);
        assert!(c.stats().stolen_voices == 0);
        let _ = high;
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 1);
    }

    #[test]
    fn stronger_neighbor_can_replace_even_with_free_or_unrelated_weaker_slots() {
        for full in [false, true] {
            let (c, mut r) = engine(
                2,
                4,
                vec![VoiceGroupBudget::new(7, 2).with_max_within_radius(2., 1)],
            );
            add_loop(&c, "low", 0.1, 7, 10);
            add_loop(&c, "high", 0.2, 7, 250);
            if full {
                add_loop(&c, "unrelated", 0.1, 8, 1);
                c.play_event("unrelated").unwrap();
            }
            let low = play_at(&c, "low", [0.; 3]);
            render(&mut r, 1);
            let high = play_at(&c, "high", [0.; 3]);
            render(&mut r, 1);
            assert!(was_virtualized(&c, low));
            assert_eq!(c.stats().virtual_voices, 1);
            c.stop_immediately(high).unwrap();
            render(&mut r, 1);
            assert_eq!(c.stats().virtual_voices, 0);
        }
    }

    #[test]
    fn paused_real_owner_keeps_slot_during_radius_recheck() {
        let (c, mut r) = engine(
            2,
            2,
            vec![VoiceGroupBudget::new(7, 2).with_max_within_radius(2., 1)],
        );
        add_loop(&c, "low", 0.1, 7, 1);
        add_loop(&c, "high", 0.2, 7, 250);
        let low = play_at(&c, "low", [3., 0., 0.]);
        let high = play_at(&c, "high", [0.; 3]);
        render(&mut r, 1);
        c.pause(low).unwrap();
        c.set_voice_position(low, [0.; 3]).unwrap();
        render(&mut r, 1);
        assert!(was_virtualized(&c, high));
        assert_eq!(c.voice_management_diagnostics().real_voices, 1);
    }

    #[test]
    fn tiny_radius_handles_saturated_cell_coordinates() {
        let (c, mut r) = engine(
            2,
            2,
            vec![VoiceGroupBudget::new(7, 2).with_max_within_radius(1e-20, 1)],
        );
        add_loop(&c, "loop", 0.1, 7, 1);
        play_at(&c, "loop", [1., -1., 0.]);
        play_at(&c, "loop", [1., -1., 0.]);
        render(&mut r, 1);
        assert_eq!(c.stats().virtual_voices, 1);
    }

    #[test]
    fn overflowing_fixed_owners_do_not_block_other_groups_or_hide_neighbors() {
        for paused in [true, false] {
            let mut m = VoiceManagementConfig::new(6);
            m.radius_bucket_capacity = 2;
            m.groups = vec![
                VoiceGroupBudget::new(7, 4).with_max_within_radius(2., if paused { 1 } else { 4 }),
                VoiceGroupBudget::new(8, 2).with_max_within_radius(2., 1),
            ];
            let (c, mut r) =
                create_engine_with_voice_management(EngineConfig::default().with_max_voices(6), m)
                    .unwrap();
            add_loop(&c, "crowd", 0.1, 7, 10);
            add_loop(&c, "pair", 0.2, 8, 120);
            let crowd: Vec<_> = (0..4).map(|_| c.play_event("crowd").unwrap()).collect();
            let pair: Vec<_> = (0..2).map(|_| c.play_event("pair").unwrap()).collect();
            r.render_block(64);
            if paused {
                for &h in &crowd[..3] {
                    c.pause(h).unwrap();
                }
            }
            for &h in &crowd {
                c.set_voice_position(h, [0.; 3]).unwrap();
            }
            for &h in &pair {
                c.set_voice_position(h, [100., 0., 0.]).unwrap();
            }
            for _ in 0..3 {
                r.render_block(64);
                assert_eq!(c.stats().virtual_voices, if paused { 2 } else { 1 });
            }
            assert!(was_virtualized(&c, pair[1]));
            c.set_voice_position(pair[1], [120., 0., 0.]).unwrap();
            r.render_block(64);
            assert_eq!(c.stats().virtual_voices, u32::from(paused));
        }
    }

    #[test]
    fn radius_checks_are_shared_across_the_block_but_isolated_by_group() {
        let mut m = VoiceManagementConfig::new(16);
        m.max_radius_checks = 1;
        m.groups = vec![
            VoiceGroupBudget::new(7, 8).with_max_within_radius(2., 1),
            VoiceGroupBudget::new(8, 8).with_max_within_radius(2., 1),
        ];
        let (c, mut r) =
            create_engine_with_voice_management(EngineConfig::default().with_max_voices(16), m)
                .unwrap();
        for (name, group) in [("a", 7), ("b", 8)] {
            add_loop(&c, name, 0.2, group, 100);
            for _ in 0..8 {
                play_at(&c, name, [0.; 3]);
            }
        }
        for block in 1..=3 {
            r.render_block(64);
            let d = c.voice_management_diagnostics();
            assert_eq!(d.real_voices, 2);
            assert_eq!(d.radius_checks, 2 * block);
            assert!(d.radius_deferred > 0);
        }
    }

    #[test]
    fn replacement_checks_weakest_neighbor_first_with_a_tight_budget() {
        for checks in [5, 6, 9, 10] {
            for priorities in [[100, 50], [50, 100]] {
                let mut m = VoiceManagementConfig::new(3);
                m.groups = vec![VoiceGroupBudget::new(7, 3).with_max_within_radius(2., 2)];
                m.max_radius_checks = checks;
                let (c, mut r) = create_engine_with_voice_management(
                    EngineConfig::default().with_max_voices(3),
                    m,
                )
                .unwrap();
                add_loop(&c, "loop", 0.1, 7, 1);
                let handles = priorities.map(|p| {
                    c.play_event_with(
                        "loop",
                        PlayOptions::new().at_position([0.; 3]).with_priority(p),
                    )
                    .unwrap()
                });
                r.render_block(1);
                let actor = c.create_audio_object().unwrap();
                let id = c
                    .register_asset_buffer(None, AudioBuffer::new(1, 1024), 48000)
                    .unwrap();
                c.register_event(
                    EventDefinition::new("hit", BusId::MASTER)
                        .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                        .with_voice_group(7)
                        .with_priority(200),
                )
                .unwrap();
                let hit = c
                    .post_event(
                        "hit",
                        actor,
                        EventParameters::default()
                            .with_options(PlayOptions::new().at_position([0.; 3])),
                    )
                    .unwrap();
                r.render_block(1);
                if checks < 6 {
                    assert_eq!(hit.state(), InstanceState::Rejected);
                    assert_eq!(hit.reject_reason(), Some(VoiceRejectReason::RadiusBudget));
                    assert_eq!(c.stats().virtual_voices, 0);
                } else {
                    assert_eq!(
                        hit.state(),
                        InstanceState::Playing,
                        "{priorities:?} {checks}"
                    );
                    assert!(was_virtualized(
                        &c,
                        handles[usize::from(priorities[0] != 50)]
                    ));
                }
            }
        }
    }

    #[test]
    fn same_block_movement_uses_latest_importance_with_or_without_a_plan() {
        for plan in ["none", "before", "after"] {
            let (c, mut r) = engine(
                2,
                2,
                vec![VoiceGroupBudget::new(7, 2).with_max_within_radius(2., 1)],
            );
            add_loop(&c, "a", 0.1, 7, 100);
            add_loop(&c, "b", 0.2, 7, 50);
            let a = c.create_audio_object().unwrap();
            let b = c.create_audio_object().unwrap();
            let opts = |x| {
                EventParameters::default().with_options(PlayOptions::new().at_position([x, 0., 0.]))
            };
            let first = c.post_event("a", a, opts(0.)).unwrap();
            let second = c.post_event("b", b, opts(8.)).unwrap();
            r.render_block(64);
            if plan == "before" {
                c.tick_logic();
            }
            c.set_voice_position(second.voice, [0.; 3]).unwrap();
            c.set_object_importance(b, 100).unwrap();
            if plan == "after" {
                c.tick_logic();
            }
            r.render_block(64);
            assert!(was_virtualized(&c, first.voice));
        }
    }

    #[test]
    fn movement_overflow_counts_each_deferred_candidate() {
        let mut m = VoiceManagementConfig::new(6);
        m.groups = vec![VoiceGroupBudget::new(7, 6).with_max_within_radius(2., 6)];
        m.radius_buckets = 1;
        m.radius_bucket_capacity = 1;
        let (c, mut r) =
            create_engine_with_voice_management(EngineConfig::default().with_max_voices(6), m)
                .unwrap();
        add_loop(&c, "loop", 0.1, 7, 1);
        let handles: Vec<_> = (0..6).map(|_| c.play_event("loop").unwrap()).collect();
        r.render_block(1);
        for h in handles {
            c.set_voice_position(h, [0.; 3]).unwrap();
        }
        r.render_block(1);
        let d = c.voice_management_diagnostics();
        assert_eq!(d.radius_bucket_overflows, 1);
        assert_eq!(d.radius_deferred, 5); // Failed insertion plus four unexamined voices.
    }

    #[test]
    fn dense_bucket_overflow_defers_candidates_with_diagnostics() {
        let mut management = VoiceManagementConfig::new(6);
        management.radius_buckets = 1;
        management.radius_bucket_capacity = 2;
        management.max_radius_checks = 1000;
        management.groups = vec![VoiceGroupBudget::new(9, 6).with_max_within_radius(100.0, 5)];
        let config = EngineConfig::new(AudioConfig {
            channels: 1,
            max_block_size: 64,
            ..Default::default()
        })
        .with_max_voices(4);
        let (c, mut r) = create_engine_with_voice_management(config, management).unwrap();
        add_loop(&c, "many", 0.1, 9, 100);
        for index in 0..6 {
            play_at(&c, "many", [index as f32 * 0.1, 0.0, 0.0]);
        }
        render(&mut r, 64);
        let d = c.voice_management_diagnostics();
        assert_eq!(d.real_voices, 3, "{d:?}");
        assert!(d.virtual_voices >= 1, "{d:?}");
        assert!(d.radius_bucket_overflows > 0, "{d:?}");
        assert!(d.radius_deferred > 0, "{d:?}");
        assert!(d.real_voices <= 4);
        assert!(d.radius_checks > 0);
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 1);
    }

    #[test]
    fn bounded_bucket_matches_all_pairs_reference_for_sparse_layout() {
        let positions: Vec<[f32; 3]> = (0..16)
            .map(|i| {
                let cluster = (i / 4) as f32 * 40.0;
                let x = (i % 4) as f32 * 7.5;
                [cluster + x, 0.0, -((i % 3) as f32) * 5.0]
            })
            .collect();
        let radius = 12.0f32;
        let max_count = 2usize;
        let mut reference = Vec::new();
        for (index, position) in positions.iter().enumerate() {
            let mut accepted = true;
            // Candidate neighborhood.
            let existing = reference.clone();
            let candidate_neighbors = existing
                .iter()
                .filter(|&&j: &&usize| distance(&positions[j], position) <= radius + 1e-4)
                .count();
            if candidate_neighbors + 1 > max_count {
                accepted = false;
            }
            if accepted {
                for &j in &existing {
                    if distance(&positions[j], position) <= radius + 1e-4 {
                        let n = existing
                            .iter()
                            .filter(|&&k| distance(&positions[k], &positions[j]) <= radius + 1e-4)
                            .count();
                        if n + 1 > max_count {
                            accepted = false;
                            break;
                        }
                    }
                }
            }
            if accepted {
                reference.push(index);
            }
        }

        let (c, mut r) = engine(
            16,
            32,
            vec![VoiceGroupBudget::new(5, 16).with_max_within_radius(radius, max_count)],
        );
        add_loop(&c, "voice", 0.1, 5, 100);
        let handles: Vec<_> = positions
            .iter()
            .map(|&position| play_at(&c, "voice", position))
            .collect();
        render(&mut r, 64);
        let mut virtual_handles = std::collections::HashSet::new();
        while let Some(event) = c.poll_voice_event() {
            if event.kind == VoiceEventKind::Virtualized {
                virtual_handles.insert(event.handle);
            }
        }
        let virtualized: Vec<usize> = handles
            .iter()
            .enumerate()
            .filter(|(_, handle)| virtual_handles.contains(handle))
            .map(|(index, _)| index)
            .collect();
        let expected_virtual: Vec<usize> = (0..positions.len())
            .filter(|index| !reference.contains(index))
            .collect();
        assert_eq!(virtualized, expected_virtual);
        assert_eq!(
            c.voice_management_diagnostics().real_voices as usize,
            reference.len()
        );
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 1);
    }

    fn distance(a: &[f32; 3], b: &[f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    #[test]
    fn radius_rule_is_group_scoped_and_ignores_positionless_voices() {
        let (c, mut r) = engine(
            4,
            5,
            vec![
                VoiceGroupBudget::new(1, 4).with_max_within_radius(10.0, 1),
                VoiceGroupBudget::new(2, 4).with_max_within_radius(10.0, 1),
            ],
        );
        add_loop(&c, "one", 0.1, 1, 100);
        add_loop(&c, "two", 0.2, 2, 100);
        play_at(&c, "one", [0.0, 0.0, 0.0]);
        play_at(&c, "two", [0.0, 0.0, 0.0]);
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 2);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 0);

        let first = c.play_event("one").unwrap();
        let second = c.play_event("one").unwrap();
        render(&mut r, 64);
        assert_eq!(c.voice_management_diagnostics().real_voices, 4);
        assert_eq!(c.voice_management_diagnostics().virtual_voices, 0);
        let _ = (first, second);
        c.stop_all_with_fade(0.0).unwrap();
        render(&mut r, 1);
    }

    #[test]
    fn rejects_invalid_radius_configuration() {
        for mutate in [
            |m: &mut VoiceManagementConfig| {
                m.groups
                    .push(VoiceGroupBudget::new(1, 1).with_max_within_radius(0.0, 1))
            },
            |m: &mut VoiceManagementConfig| {
                m.groups
                    .push(VoiceGroupBudget::new(1, 1).with_max_within_radius(f32::NAN, 1))
            },
            |m: &mut VoiceManagementConfig| {
                m.groups
                    .push(VoiceGroupBudget::new(1, 1).with_max_within_radius(1.0, 0))
            },
            |m: &mut VoiceManagementConfig| m.radius_buckets = 0,
            |m: &mut VoiceManagementConfig| m.radius_buckets = usize::MAX,
            |m: &mut VoiceManagementConfig| m.radius_bucket_capacity = 0,
            |m: &mut VoiceManagementConfig| m.max_radius_checks = 0,
        ] {
            let mut management = VoiceManagementConfig::new(2);
            mutate(&mut management);
            assert!(matches!(
                create_engine_with_voice_management(
                    EngineConfig::default().with_max_voices(1),
                    management,
                ),
                Err(EngineError::InvalidConfig(_))
            ));
        }
    }
}
