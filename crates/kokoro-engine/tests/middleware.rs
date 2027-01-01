use kokoro_dsp::Delay;
use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn engine(voices: usize) -> (EngineControl, EngineRenderer) {
    create_engine(
        EngineConfig::new(AudioConfig {
            channels: 1,
            ..AudioConfig::default()
        })
        .with_max_voices(voices),
    )
    .unwrap()
}
fn clip(c: &EngineControl, value: f32, frames: usize) -> ClipDefinition {
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, frames, vec![value; frames]),
            48000,
        )
        .unwrap();
    ClipDefinition::new(c.asset(id).unwrap())
}
fn output(r: &mut EngineRenderer, count: usize) -> Vec<f32> {
    let mut data = vec![0.; count];
    r.render_interleaved(&mut data);
    data
}

#[test]
fn selector_scopes_are_resolved_once_at_submission() {
    let (c, mut r) = engine(4);
    let actor = c.create_audio_object().unwrap();
    let step = clip(&c, 0.25, 64)
        .with_selector("Surface", "Wood")
        .with_global_selector("Gameplay", "Combat");
    c.register_event(EventDefinition::new("step", BusId::MASTER).with_clip(step))
        .unwrap();
    c.set_selector("Surface", "Wood").unwrap();
    c.set_object_selector(actor, "Surface", "Stone").unwrap();
    c.set_object_selector(actor, "Gameplay", "Combat").unwrap();
    let local = EventParameters::default()
        .with_selector("Surface", "Wood")
        .with_selector("Gameplay", "Combat");
    let missing = c.post_event("step", actor, local).unwrap();
    c.set_selector("Gameplay", "Combat").unwrap();
    let mismatch = c
        .post_event("step", actor, EventParameters::default())
        .unwrap();
    c.set_object_selector(actor, "Gameplay", "Idle").unwrap();
    let once = EventParameters::default()
        .with_selector("Surface", "Wood")
        .with_selector("Gameplay", "Idle");
    let scheduled = c
        .schedule_instance("step", actor, once, 8, LatePolicy::Skip)
        .unwrap();
    let next = c
        .post_event("step", actor, EventParameters::default())
        .unwrap();
    c.clear_selector("Gameplay").unwrap();
    assert_eq!(output(&mut r, 8), [0.; 8]);
    assert_eq!(output(&mut r, 1), [0.25]);
    assert_eq!(scheduled.state(), InstanceState::Playing);
    for rejected in [missing, mismatch, next] {
        assert_eq!(
            rejected.reject_reason(),
            Some(VoiceRejectReason::Conditions)
        );
    }
    c.set_selector("Gameplay", "Combat").unwrap();
    c.clear_object_selector(actor, "Surface").unwrap();
    let inherited = c
        .post_event("step", actor, EventParameters::default())
        .unwrap();
    assert_eq!(output(&mut r, 1), [0.5]);
    assert_eq!(inherited.state(), InstanceState::Playing);
}

#[test]
fn selector_capacity_is_independent_and_failed_updates_preserve_values() {
    let mut config = EngineConfig::new(AudioConfig::default());
    config.max_selectors = 1;
    let (c, mut r) = create_engine(config).unwrap();
    let actor = c.create_audio_object().unwrap();
    c.set_selector("a", "global").unwrap();
    c.set_object_selector(actor, "a", "object").unwrap();
    assert!(c.set_selector("b", "x").is_err());
    assert!(c.set_object_selector(actor, "b", "x").is_err());
    assert!(c.set_object_selector(actor, "a", "").is_err());
    assert!(c.clear_selector(&"x".repeat(33)).is_err());
    let both = clip(&c, 0.25, 64)
        .with_selector("a", "object")
        .with_global_selector("a", "global");
    c.register_event(EventDefinition::new("both", BusId::MASTER).with_clip(both))
        .unwrap();
    let local = EventParameters::default()
        .with_selector("a", "other")
        .with_selector("b", "y");
    assert!(matches!(
        c.post_event("both", actor, local),
        Err(EngineError::CapacityExceeded(_))
    ));
    let ticket = c
        .post_event("both", actor, EventParameters::default())
        .unwrap();
    r.render_block(1);
    assert_eq!(ticket.state(), InstanceState::Playing);
    c.clear_object_selector(actor, "a").unwrap();
    c.set_object_selector(actor, "b", "y").unwrap();
}

#[test]
fn route_edges_follow_audible_sends_solo_and_diagnostic_toggle() {
    let (c, mut r) = engine(1);
    let parent = c.create_bus("parent", None).unwrap();
    let child = c.create_bus("steps", Some(parent)).unwrap();
    let wet = c.create_bus("return", None).unwrap();
    let other = c.create_bus("other", None).unwrap();
    c.set_bus_mute(parent, true).unwrap();
    c.register_event(EventDefinition::new("step", child).with_clip(clip(&c, 0.5, 4096)))
        .unwrap();
    let h = c.play_event("step").unwrap();
    let edges = || {
        std::iter::from_fn(|| c.poll_voice_trace())
            .map(|t| {
                assert_eq!(t.event.handle, h);
                assert_eq!(t.bus, Some(child));
                (t.event.kind, t.event.sample_position)
            })
            .collect::<Vec<_>>()
    };
    use VoiceEventKind::*;
    assert_eq!(output(&mut r, 1), [0.]);
    assert_eq!(edges(), [(Started, 0)]);
    c.set_playback_diagnostics(true);
    r.render_block(64);
    r.render_block(64);
    assert_eq!(edges(), [(RouteMuted, 1)]);
    c.set_bus_send(child, wet, 1.).unwrap();
    assert!(output(&mut r, 256)[255] > 0.);
    assert_eq!(edges(), [(RouteRestored, 129)]);
    c.set_bus_solo(other, true).unwrap();
    assert_eq!(output(&mut r, 1), [0.]);
    assert_eq!(edges(), [(RouteMuted, 385)]);
    c.set_playback_diagnostics(false);
    c.set_bus_solo(other, false).unwrap();
    assert!(output(&mut r, 1)[0] > 0.);
    assert!(edges().is_empty());
}

#[test]
fn trace_correlates_queued_late_and_rejected_instances_without_a_registry_lookup() {
    let (c, mut r) = engine(2);
    let actor = c.create_audio_object().unwrap();
    let source = clip(&c, 0.25, 16);
    let asset = source.asset.clone();
    let id = c
        .register_event(
            EventDefinition::new("step", BusId::MASTER)
                .with_clip(source.with_selector("floor", "rock")),
        )
        .unwrap();
    r.render_block(20);
    let played = c
        .schedule_instance(
            "step",
            actor,
            EventParameters::default().with_selector("floor", "rock"),
            5,
            LatePolicy::PlayImmediately,
        )
        .unwrap();
    let rejected = c.post_event("step", actor, Default::default()).unwrap();
    r.render_block(64);
    c.unregister_event("step");
    c.maintain();
    let mut frames = vec![];
    while let Some(trace) = c.poll_voice_trace() {
        assert_eq!(trace.object, Some(actor));
        assert_eq!(trace.event_id, Some(id));
        assert_eq!(trace.bus, Some(BusId::MASTER));
        if trace.instance == Some(played.id) {
            assert_eq!(trace.asset_id, Some(asset.id));
            assert_eq!(trace.asset_revision, asset.revision);
            assert_eq!(trace.requested_sample, Some(5));
            frames.push((trace.event.kind, trace.event.sample_position));
        } else {
            assert_eq!(trace.instance, Some(rejected.id));
            assert_eq!(trace.asset_id, None);
            assert_eq!(trace.event.reason, Some(VoiceRejectReason::Conditions));
        }
    }
    assert_eq!(
        frames,
        [
            (VoiceEventKind::Scheduled, 20),
            (VoiceEventKind::Started, 20),
            (VoiceEventKind::Finished, 36)
        ]
    );
    assert_eq!(rejected.state(), InstanceState::Rejected);
}

#[test]
fn notifications_carry_scoped_ids_for_admission_rejection_and_completion() {
    let (c, mut r) = engine(2);
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("sfx", BusId::MASTER)
            .with_clip(clip(&c, 0.1, 8))
            .with_concurrency(2, ConcurrencyMode::Reject),
    )
    .unwrap();
    let legacy = c.play_event("sfx").unwrap();
    let t = c
        .post_event("sfx", actor, EventParameters::default())
        .unwrap();
    let denied = c
        .post_event("sfx", actor, EventParameters::default())
        .unwrap();
    r.render_block(8);
    let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_event_with_instance())
        .map(|(e, id)| (e.handle, id, e.kind))
        .collect();
    use VoiceEventKind::*;
    assert_eq!(
        events,
        [
            (legacy, None, Started),
            (t.voice, Some(t.id), Started),
            (denied.voice, Some(denied.id), Rejected),
            (legacy, None, Finished),
            (t.voice, Some(t.id), Finished)
        ]
    );
}

#[test]
fn shutdown_racing_with_submission_never_strands_a_ticket() {
    use std::sync::{Barrier, mpsc};
    let ready = Barrier::new(2);
    let done = Barrier::new(2);
    let (send, receive) = mpsc::sync_channel::<(EngineRenderer, usize)>(1);
    std::thread::scope(|scope| {
        let (start, finish) = (&ready, &done);
        scope.spawn(move || {
            for (renderer, delay) in receive {
                start.wait();
                for _ in 0..delay {
                    std::hint::spin_loop();
                }
                drop(renderer);
                finish.wait();
            }
        });
        for n in 0..512 {
            let (c, r) = create_engine(
                EngineConfig::default()
                    .with_max_voices(1)
                    .with_max_buses(1)
                    .with_max_commands(4),
            )
            .unwrap();
            let actor = c.create_audio_object().unwrap();
            c.register_event(EventDefinition::new("x", BusId::MASTER).with_clip(clip(&c, 1., 8)))
                .unwrap();
            send.send((r, n % 128)).unwrap();
            ready.wait();
            let submitted = c.post_event("x", actor, EventParameters::default());
            done.wait();
            match submitted {
                Ok(t) => assert_eq!(t.state(), InstanceState::Cancelled),
                Err(EngineError::Closed) => (),
                other => panic!("unexpected submission: {other:?}"),
            }
        }
        drop(send);
    });
}

#[test]
fn cooldown_survives_stealing_before_the_first_sample() {
    for scheduled in [false, true] {
        let (c, mut r) = engine(1);
        for (name, level) in [("a", 0.25), ("b", 0.5)] {
            c.register_event(
                EventDefinition::new(name, BusId::MASTER)
                    .with_clip(clip(&c, level, 512))
                    .with_cooldown_ms(100.),
            )
            .unwrap();
        }
        c.play_event("a").unwrap();
        c.play_event("b").unwrap();
        let last = if scheduled {
            c.schedule_event("a", 1)
        } else {
            c.play_event("a")
        }
        .unwrap();
        assert_eq!(output(&mut r, 32), [0.5; 32]);
        assert_eq!(c.stats().total_plays, 2);
        assert!(
            std::iter::from_fn(|| c.poll_voice_event())
                .any(|ev| ev.handle == last && ev.reason == Some(VoiceRejectReason::Cooldown))
        );
    }
}

#[test]
fn peak_counts_short_voices_even_when_all_finish_in_one_segment() {
    let (c, mut r) = engine(4);
    c.register_event(EventDefinition::new("x", BusId::MASTER).with_clip(clip(&c, 0.125, 48)))
        .unwrap();
    for _ in 0..4 {
        c.play_event("x").unwrap();
    }
    assert_eq!(output(&mut r, 512)[0], 0.5);
    assert_eq!(c.stats().active_voices, 0);
    assert_eq!(c.stats().peak_voices, 4);
}

#[test]
fn ordinary_bank_cache_lookup_rejects_mode_conflicts() {
    let (c, _r) = engine(1);
    let id = c.load_asset_bytes("x", &wav(128), Some("wav")).unwrap();
    let update = c.begin_bank_update();
    assert_eq!(
        update
            .try_cached_asset("x", LoadMode::DecompressOnLoad)
            .unwrap()
            .unwrap()
            .id,
        id
    );
    assert!(
        update
            .try_cached_asset("missing", LoadMode::Streaming)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        update.try_cached_asset("x", LoadMode::Streaming),
        Err(EngineError::Asset(
            kokoro_assets::AssetError::LoadModeMismatch(_)
        ))
    ));
    assert_eq!(c.asset(id).unwrap().revision, 1);
}

#[test]
fn bank_state_budget_uses_final_definitions_in_either_order() {
    for order in [["b", "a"], ["a", "b"]] {
        let (c, _r) = create_engine(EngineConfig {
            max_event_states: 1,
            ..Default::default()
        })
        .unwrap();
        let sample = clip(&c, 1., 4);
        let event = |name, mode| {
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(sample.clone())
                .with_selection(mode)
        };
        let a = c
            .register_event(event("a", SelectionMode::Sequential))
            .unwrap();
        let mut update = c.begin_bank_update();
        for name in order {
            update
                .add_event(event(
                    name,
                    if name == "a" {
                        SelectionMode::Single
                    } else {
                        SelectionMode::Sequential
                    },
                ))
                .unwrap();
        }
        let ids = c.commit_bank_update(update).unwrap();
        assert_eq!(ids, order.map(|name| c.event_id(name).unwrap()));
        let mut invalid = c.begin_bank_update();
        invalid
            .add_event(event("a", SelectionMode::Shuffle))
            .unwrap();
        assert!(matches!(
            c.commit_bank_update(invalid),
            Err(EngineError::CapacityExceeded(_))
        ));
        assert_eq!(c.event(a).unwrap().selection, SelectionMode::Single);
    }
}

#[test]
fn shrinking_a_limit_does_not_renew_excess_voices() {
    for managed in [false, true] {
        for bank in [false, true] {
            let (c, mut r) = if managed {
                create_engine_with_voice_management(
                    EngineConfig::new(AudioConfig {
                        channels: 1,
                        ..Default::default()
                    })
                    .with_max_voices(1),
                    VoiceManagementConfig::new(4),
                )
                .unwrap()
            } else {
                engine(4)
            };
            let event = EventDefinition::new("water", BusId::MASTER)
                .with_clip(clip(&c, 0.25, 128))
                .with_loop_mode(LoopMode::Loop);
            let id = c.register_event(event.clone()).unwrap();
            let object = c.create_audio_object().unwrap();
            let post = || c.post_event("water", object, Default::default()).unwrap();
            let old = [post(), post()];
            let baseline = output(&mut r, 1);
            let new = event.with_concurrency(1, ConcurrencyMode::StealOldest);
            if bank {
                let mut update = c.begin_bank_update();
                update.add_event(new).unwrap();
                let warnings = c.diagnose_bank_update(&update);
                assert_eq!(warnings.len(), 1);
                assert!(warnings[0].warning);
                assert_eq!(warnings[0].field, "max_instances");
                c.validate_bank_update(&update).unwrap();
                assert_eq!(c.commit_bank_update(update).unwrap(), [id]);
            } else {
                assert_eq!(c.replace_event(new).unwrap(), id);
            }
            let immediate = post();
            let future = c
                .schedule_instance("water", object, Default::default(), 5, LatePolicy::Skip)
                .unwrap();
            assert_eq!(output(&mut r, 8), vec![baseline[0]; 8]);
            for ticket in [immediate, future] {
                assert_eq!(ticket.reject_reason(), Some(VoiceRejectReason::Concurrency));
            }
            assert!(old.iter().all(|i| i.state() == InstanceState::Playing));
            c.stop_immediately(old[1].voice).unwrap();
            let next = post();
            output(&mut r, 1);
            assert_eq!(old[0].state(), InstanceState::Stolen);
            assert_eq!(next.state(), InstanceState::Playing);
            assert_eq!(c.stats().active_voices, 1);
        }
    }
}

#[test]
fn overlapping_layers_keep_independent_ramps_and_releases() {
    let (c, mut r) = engine(1);
    c.register_event(
        EventDefinition::new("x", BusId::MASTER)
            .with_clip(clip(&c, 1., 128))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    c.play_event("x").unwrap();
    let slow = c.push_mix_layer(&[(BusId::MASTER, -20.)], 100.).unwrap();
    let before = output(&mut r, 480)[479];
    let neutral = c.push_mix_layer(&[(BusId::MASTER, 0.)], 0.).unwrap();
    assert!((output(&mut r, 1)[0] - before).abs() < 0.001);
    c.pop_mix_layer(neutral, 0.).unwrap();
    let fast = c.push_mix_layer(&[(BusId::MASTER, -6.)], 0.).unwrap();
    let mid = output(&mut r, 1919)[1918];
    assert!((mid - 0.55 * 10f32.powf(-6. / 20.)).abs() < 0.001, "{mid}");
    c.pop_mix_layer(fast, 10.).unwrap();
    assert!((output(&mut r, 480)[479] - 0.46).abs() < 0.001);
    assert!((output(&mut r, 1920)[1919] - 0.1).abs() < 0.001);
    c.pop_mix_layer(slow, 0.).unwrap();
    assert_eq!(output(&mut r, 1), [1.]);
}

#[test]
fn mix_slots_are_returned_after_the_slowest_bus_and_failed_submissions() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_commands(1)).unwrap();
    let bus = c.create_bus("a", None).unwrap();
    let push = || c.push_mix_layer(&[(BusId::MASTER, 0.), (bus, -6.)], 0.);
    for _ in 0..70 {
        assert!(matches!(push(), Err(EngineError::CommandQueueFull)));
    }
    r.render_block(1);
    let mut active = Vec::new();
    for _ in 0..kokoro_mixer::MAX_MIX_LAYERS {
        active.push(push().unwrap());
        r.render_block(1);
        c.maintain();
    }
    let last = active.pop().unwrap();
    c.pop_mix_layer(last, 5.).unwrap();
    r.render_block(239);
    assert!(matches!(push(), Err(EngineError::CapacityExceeded(_))));
    r.render_block(1);
    assert_ne!(push().unwrap(), last);
}

#[test]
fn overlapping_saturated_layers_keep_their_own_duration() {
    let (c, mut r) = engine(1);
    c.register_event(EventDefinition::new("dc", BusId::MASTER).with_clip(clip(&c, 1., 5000)))
        .unwrap();
    c.play_event("dc").unwrap();
    c.push_mix_layer(&[(BusId::MASTER, -144.)], 100.).unwrap();
    output(&mut r, 48);
    c.push_mix_layer(&[(BusId::MASTER, -6.)], 10.).unwrap();
    let y = output(&mut r, 4752);
    assert!((y[479] - 0.89 * 10f32.powf(-0.3)).abs() < 0.001);
    assert!((y[4751] - 10f32.powf(-144. / 20.)).abs() < 1e-12);
}

#[test]
fn retiming_the_same_layer_changes_its_own_ramp() {
    let (c, mut r) = engine(1);
    c.register_event(EventDefinition::new("x", BusId::MASTER).with_clip(clip(&c, 1., 1024)))
        .unwrap();
    c.play_event("x").unwrap();
    let layer = c.push_mix_layer(&[(BusId::MASTER, -144.)], 1000.).unwrap();
    output(&mut r, 48);
    c.set_mix_layer_weight(layer, 1., 10.).unwrap();
    let pcm = output(&mut r, 480);
    assert!(pcm[0] > 0.99 && pcm[239] > 0.49 && pcm[239] < 0.51);
    assert!((pcm[479] - 10f32.powf(-144. / 20.)).abs() < 1e-8);
}

#[test]
fn prepared_effect_settings_match_their_snapshot_and_voice_output() {
    let (c, mut r) = engine(1);
    c.register_event(EventDefinition::new("x", BusId::MASTER).with_clip(clip(&c, 0.25, 2048)))
        .unwrap();
    let mut compressor = kokoro_dsp::Compressor::new(0., 1., 1., 30.);
    compressor.set_makeup_db(6.);
    c.add_bus_effect(BusId::MASTER, Box::new(compressor))
        .unwrap();
    c.save_snapshot("base").unwrap();
    let voice = c.play_event("x").unwrap();
    let pcm = output(&mut r, 512);
    assert!((pcm[0] - 0.25 * 10f32.powf(6. / 20.)).abs() < 1e-6);
    c.apply_snapshot("base").unwrap();
    assert_eq!(output(&mut r, 512), pcm);
    let mut gain = kokoro_dsp::Gain::new(1.);
    gain.set_gain(0.);
    c.add_voice_effect(voice, Box::new(gain)).unwrap();
    assert_eq!(output(&mut r, 512), [0.; 512]);
}

#[test]
fn cancellation_of_future_replacement_keeps_old_loop_and_sends_no_false_start() {
    let (c, mut r) = engine(1);
    c.register_event(
        EventDefinition::new("music", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 10))
            .with_loop_mode(LoopMode::Loop)
            .with_concurrency(1, ConcurrencyMode::StealOldest),
    )
    .unwrap();
    let first = c.play_event("music").unwrap();
    output(&mut r, 1);
    let future = c.schedule_event("music", 128).unwrap();
    assert_eq!(output(&mut r, 64), [0.5; 64]);
    c.stop(future).unwrap();
    assert_eq!(output(&mut r, 128), [0.5; 128]);
    assert_eq!(c.stats().stolen_voices, 0);
    assert_eq!(c.stats().total_plays, 1);
    assert!(
        std::iter::from_fn(|| c.poll_voice_event())
            .all(|e| e.kind != VoiceEventKind::Started || e.handle == first)
    );
}

#[test]
fn scheduled_steal_is_sample_accurate_and_block_independent() {
    for chunk in [1, 64, 257] {
        let (c, mut r) = engine(1);
        for (name, level) in [("a", 0.25), ("b", 0.75)] {
            c.register_event(
                EventDefinition::new(name, BusId::MASTER).with_clip(clip(&c, level, 300)),
            )
            .unwrap();
        }
        c.play_event("a").unwrap();
        c.schedule_event("b", 73).unwrap();
        let mut pcm = vec![0.0; 257];
        for slice in pcm.chunks_mut(chunk) {
            r.render_interleaved(slice);
        }
        assert_eq!(pcm[..73], [0.25; 73]);
        assert_eq!(pcm[73..], [0.75; 184]);
    }
}

#[test]
fn muted_and_solo_excluded_buses_do_not_replay_stale_delay() {
    for solo in [false, true] {
        let (c, mut r) = engine(1);
        let bus = c.create_bus("wet", None).unwrap();
        let other = c.create_bus("other", None).unwrap();
        c.register_event(EventDefinition::new("impulse", bus).with_clip(clip(&c, 0.5, 1)))
            .unwrap();
        c.add_bus_effect(bus, Box::new(Delay::new(1., 0., 1.)))
            .unwrap();
        c.play_event("impulse").unwrap();
        output(&mut r, 1);
        let silence = |value| {
            if solo {
                c.set_bus_solo(other, value)
            } else {
                c.set_bus_mute(bus, value)
            }
        };
        silence(true).unwrap();
        assert_eq!(output(&mut r, 128), [0.; 128]);
        silence(false).unwrap();
        assert_eq!(output(&mut r, 64), [0.; 64]);
    }
}

#[test]
fn reverse_creation_order_send_and_cycle_rejection() {
    let (c, mut r) = engine(1);
    let source = c.create_bus("source", None).unwrap();
    let ret = c.create_bus("return", None).unwrap();
    c.set_bus_send(source, ret, 0.5).unwrap();
    assert!(c.set_bus_send(ret, source, 1.).is_err());
    c.register_event(EventDefinition::new("dry", source).with_clip(clip(&c, 0.5, 100)))
        .unwrap();
    c.play_event("dry").unwrap();
    assert_eq!(output(&mut r, 64), [0.75; 64]);
}

#[test]
fn continuous_updates_cannot_crowd_out_stop() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_commands(4)).unwrap();
    c.register_event(
        EventDefinition::new("loop", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 16))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let h = c.play_event("loop").unwrap();
    r.render_block(1);
    for n in 1..=4 {
        c.set_master_volume(n as f32 / 4.).unwrap();
    }
    c.stop_immediately(h).unwrap();
    r.render_block(1);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn meter_covers_early_segments_and_missed_start_preserves_old_voice() {
    let (c, mut r) = engine(1);
    let object = c.create_audio_object().unwrap();
    for (name, value) in [("old", 1.), ("quiet", 0.), ("late", 0.5)] {
        c.register_event(EventDefinition::new(name, BusId::MASTER).with_clip(clip(&c, value, 16)))
            .unwrap();
    }
    c.play_event("old").unwrap();
    c.schedule_event("quiet", 4).unwrap();
    r.render_block(16);
    let meter = c.bus_meter(BusId::MASTER).unwrap();
    assert_eq!((meter.peak, meter.rms), (1., 0.5));
    let t = c
        .schedule_instance(
            "late",
            object,
            EventParameters::default(),
            17,
            LatePolicy::CatchUp,
        )
        .unwrap();
    c.pause(t.voice).unwrap();
    r.render_block(24);
    assert_eq!(t.state(), InstanceState::Scheduled);
    c.play_event("old").unwrap();
    c.resume(t.voice).unwrap();
    assert_eq!(output(&mut r, 4), [1.; 4]);
    assert_eq!(t.state(), InstanceState::Rejected);
    assert_eq!(c.stats().late_plays, 1);
}

#[test]
fn tickets_survive_notification_loss_and_renderer_shutdown() {
    let (c, mut r) = create_engine(
        EngineConfig::default()
            .with_max_commands(2)
            .with_max_voices(1),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.register_event(EventDefinition::new("tone", BusId::MASTER).with_clip(clip(&c, 0.5, 1)))
        .unwrap();
    for _ in 0..64 {
        let ticket = c
            .post_event("tone", actor, EventParameters::default())
            .unwrap();
        r.render_block(1);
        assert_eq!(ticket.state(), InstanceState::Finished);
        c.maintain();
    }
    assert!(c.stats().dropped_notifications > 0);
    let future = c
        .schedule_instance(
            "tone",
            actor,
            EventParameters::default(),
            1024,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    let more = c
        .schedule_instance(
            "tone",
            actor,
            EventParameters::default(),
            2048,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(more.state(), InstanceState::Rejected);
    c.stop_instance(future.id).unwrap();
    r.render_block(1);
    assert_eq!(future.state(), InstanceState::Cancelled);
    let queued = c
        .post_event("tone", actor, EventParameters::default())
        .unwrap();
    drop(r);
    assert_eq!(queued.state(), InstanceState::Cancelled);
}

#[test]
fn stats_snapshots_share_a_completed_block_across_threads() {
    let (c, mut r) = engine(1);
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            for _ in 0..5000 {
                r.render_block(7);
            }
        });
        loop {
            let stats = c.stats();
            assert_eq!(stats.sample_position, stats.block_number * 7);
            if worker.is_finished() {
                break;
            }
        }
    });
    assert_eq!(c.stats().block_number, 5000);
}

#[test]
fn late_arrivals_are_explicit_and_observable() {
    let (c, mut r) = engine(4);
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 8, vec![0., 1., 2., 3., 4., 5., 6., 7.]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("cue", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    r.render_block(5);
    for policy in [
        LatePolicy::Skip,
        LatePolicy::CatchUp,
        LatePolicy::NextGrid(8),
    ] {
        c.schedule_event_with_policy("cue", 3, PlayOptions::default(), policy)
            .unwrap();
    }
    assert_eq!(output(&mut r, 7), [2., 3., 4., 5., 7., 9., 3.]);
    assert_eq!(c.stats().late_plays, 3);
    assert_eq!(c.stats().rejected_plays, 1);
}

#[test]
fn object_parameters_and_instances_are_isolated() {
    let (c, mut r) = engine(4);
    let a = c.create_audio_object().unwrap();
    let b = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("step", BusId::MASTER)
            .with_clip(clip(&c, 1., 4096).with_selector("floor", "metal"))
            .with_clip(clip(&c, 0.5, 4096).with_selector("floor", "wood"))
            .with_parameter_mapping(ParameterMapping::new(
                "speed",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                0.,
                1.,
            ))
            .with_fades(0., 0.),
    )
    .unwrap();
    c.set_selector("floor", "metal").unwrap();
    c.set_parameter("speed", 0.1).unwrap();
    c.set_object_selector(b, "floor", "wood").unwrap();
    c.set_object_parameter(a, "speed", 0.25).unwrap();
    c.set_object_parameter(b, "speed", 0.5).unwrap();
    let first = c.post_event("step", a, EventParameters::default()).unwrap();
    let second = c
        .post_event(
            "step",
            b,
            EventParameters::default().with_parameter("speed", 1.),
        )
        .unwrap();
    assert_eq!(first.state(), InstanceState::Submitted);
    assert_eq!(output(&mut r, 1), [0.75]);
    assert_eq!(second.state(), InstanceState::Playing);
    c.set_object_parameter(b, "speed", 0.).unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.75);
    c.clear_instance_parameter(second.id, "speed").unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.25);
    c.set_instance_parameter(first.id, "speed", 1.).unwrap();
    assert_eq!(output(&mut r, 256)[255], 1.);
    c.destroy_audio_object(a).unwrap();
    r.render_block(8);
    assert_eq!(first.state(), InstanceState::Finished);
    assert_eq!(second.state(), InstanceState::Playing);
    assert!(c.post_event("step", a, EventParameters::default()).is_err());
    c.stop_instance(second.id).unwrap();
    r.render_block(8);
    assert_eq!(second.state(), InstanceState::Finished);
}

#[test]
fn parameter_clear_falls_back_through_layers_and_zero_is_an_override() {
    let (c, mut r) = engine(1);
    let a = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(clip(&c, 1.0, 4096))
            .with_parameter_mapping(ParameterMapping::new(
                "speed",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                0.,
                1.,
            ))
            .with_fades(0., 0.),
    )
    .unwrap();
    c.set_parameter("speed", 0.2).unwrap();
    c.set_object_parameter(a, "speed", 0.4).unwrap();
    let instance = c
        .post_event(
            "tone",
            a,
            EventParameters::default().with_parameter("speed", 0.8),
        )
        .unwrap();
    assert_eq!(output(&mut r, 1), [0.8]);

    // Zero is a real instance override, not an absent value.
    c.set_instance_parameter(instance.id, "speed", 0.0).unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.0);

    // Clearing the instance layer falls back to the object layer.
    c.clear_instance_parameter(instance.id, "speed").unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.4);

    // Clearing the object layer falls back to the global value.
    c.clear_object_parameter(a, "speed").unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.2);

    // Zero at the object layer also overrides the global value.
    c.set_object_parameter(a, "speed", 0.0).unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.0);
}

#[test]
fn instance_status_stays_consistent_when_notifications_overflow() {
    let (c, mut r) = create_engine(
        EngineConfig::new(AudioConfig {
            channels: 1,
            ..AudioConfig::default()
        })
        .with_max_commands(2)
        .with_max_voices(1),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("sfx", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 4096))
            .with_concurrency(1, ConcurrencyMode::Reject)
            .with_fades(0., 0.),
    )
    .unwrap();
    let playing = c
        .post_event("sfx", actor, EventParameters::default())
        .unwrap();
    let mut denied = Vec::new();
    for _ in 0..40 {
        let ticket = c
            .post_event("sfx", actor, EventParameters::default())
            .unwrap();
        denied.push(ticket.id);
        r.render_block(16);
        c.maintain();
    }
    assert!(c.stats().dropped_notifications > 0);
    assert_eq!(
        c.instance_status(playing.id),
        Some((InstanceState::Playing, None))
    );
    // The oldest terminal records may be evicted, but every retained rejected
    // record keeps both its state and reason without any polled notification.
    let mut retained = 0usize;
    for id in &denied {
        match c.instance_status(*id) {
            Some((InstanceState::Rejected, Some(VoiceRejectReason::Concurrency))) => {
                retained += 1;
            }
            Some(other) => panic!("inconsistent instance status: {other:?}"),
            None => (),
        }
    }
    assert!(retained >= 20);
    assert_eq!(
        c.instance_reject_reason(*denied.last().unwrap()),
        Some(VoiceRejectReason::Concurrency)
    );
}

#[test]
fn object_importance_and_instance_selector_override() {
    let (c, mut r) = engine(1);
    c.register_event(
        EventDefinition::new("a", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 2048).with_selector("s", "A")),
    )
    .unwrap();
    let a = c.create_audio_object().unwrap();
    let b = c.create_audio_object().unwrap();
    c.set_object_selector(a, "s", "B").unwrap();
    let p = EventParameters::default().with_selector("s", "A");
    let first = c.post_event("a", a, p.clone()).unwrap();
    c.set_object_importance(a, 100).unwrap();
    let other = c.post_event("a", b, p).unwrap();
    assert_eq!(output(&mut r, 32)[0], 0.5);
    assert_eq!(first.state(), InstanceState::Playing);
    assert_eq!(other.state(), InstanceState::Rejected);
}

#[test]
fn instance_status_and_reject_reason_are_readable_without_notifications() {
    let (c, mut r) = create_engine(
        EngineConfig::new(AudioConfig {
            channels: 1,
            ..AudioConfig::default()
        })
        .with_max_voices(1),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("sfx", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 4096))
            .with_concurrency(1, ConcurrencyMode::Reject)
            .with_fades(0., 0.),
    )
    .unwrap();
    let playing = c
        .post_event("sfx", actor, EventParameters::default())
        .unwrap();
    let denied = c
        .post_event("sfx", actor, EventParameters::default())
        .unwrap();
    assert_eq!(c.instance_state(playing.id), Some(InstanceState::Submitted));
    assert_eq!(c.instance_reject_reason(playing.id), None);
    r.render_block(16);
    assert_eq!(c.instance_state(playing.id), Some(InstanceState::Playing));
    assert_eq!(c.instance_state(denied.id), Some(InstanceState::Rejected));
    assert_eq!(
        c.instance_reject_reason(denied.id),
        Some(VoiceRejectReason::Concurrency)
    );
    assert_eq!(c.instance_state(EventInstanceId(999_999)), None);
    assert_eq!(c.instance_reject_reason(EventInstanceId(999_999)), None);
    c.stop_instance(playing.id).unwrap();
    r.render_block(16);
    assert_eq!(c.instance_state(playing.id), Some(InstanceState::Finished));

    let future = c
        .schedule_instance(
            "sfx",
            actor,
            EventParameters::default(),
            1_000_000,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(future.id), Some(InstanceState::Scheduled));
    let overflow = c
        .schedule_instance(
            "sfx",
            actor,
            EventParameters::default(),
            2_000_000,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(overflow.id), Some(InstanceState::Rejected));
    assert_eq!(
        c.instance_reject_reason(overflow.id),
        Some(VoiceRejectReason::ScheduleCapacity)
    );
    c.stop_instance(future.id).unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(future.id), Some(InstanceState::Cancelled));
    let missed = c
        .schedule_instance(
            "sfx",
            actor,
            EventParameters::default(),
            0,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(missed.id), Some(InstanceState::Rejected));
    assert_eq!(
        c.instance_reject_reason(missed.id),
        Some(VoiceRejectReason::MissedStart)
    );
}

#[test]
fn instance_registry_evicts_oldest_terminal_and_retains_live_records() {
    let (c, mut r) = create_engine(
        EngineConfig::default()
            .with_max_commands(4)
            .with_max_voices(1),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.register_event(EventDefinition::new("tone", BusId::MASTER).with_clip(clip(&c, 0.5, 1)))
        .unwrap();
    let live = c
        .schedule_instance(
            "tone",
            actor,
            EventParameters::default(),
            1_000_000,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(live.id), Some(InstanceState::Scheduled));
    let mut first = None;
    let mut last = None;
    for n in 0..48 {
        let ticket = c
            .post_event("tone", actor, EventParameters::default())
            .unwrap();
        if n == 0 {
            first = Some(ticket.id);
        }
        last = Some(ticket.id);
        r.render_block(1);
        c.maintain();
        assert_eq!(c.instance_state(ticket.id), Some(InstanceState::Finished));
    }
    assert_eq!(c.instance_state(first.unwrap()), None);
    assert_eq!(
        c.instance_state(last.unwrap()),
        Some(InstanceState::Finished)
    );
    assert_eq!(c.instance_state(live.id), Some(InstanceState::Scheduled));
}

#[test]
fn logic_plan_versions_never_revive_stopped_instances() {
    let (c, mut r) = engine(1);
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 4096))
            .with_fades(0., 0.),
    )
    .unwrap();
    let instance = c
        .post_event("tone", actor, EventParameters::default())
        .unwrap();
    r.render_block(16);
    assert_eq!(c.instance_state(instance.id), Some(InstanceState::Playing));
    let first = c.tick_logic();
    assert_eq!(c.tick_logic(), first + 1);
    c.set_object_importance(actor, 50).unwrap();
    let after_importance = c.tick_logic();
    assert_eq!(after_importance, first + 2);
    // Publish a plan while the voice is live, then stop it before the renderer
    // can adopt that plan. Adoption must not revive the stopped voice.
    let stale = c.tick_logic();
    assert!(stale > after_importance);
    c.stop_instance(instance.id).unwrap();
    r.render_block(16);
    assert_eq!(c.instance_state(instance.id), Some(InstanceState::Finished));
    assert_eq!(c.stats().active_voices, 0);
    assert!(c.tick_logic() > stale);
    assert_eq!(c.stats().active_voices, 0);

    let pending = c
        .schedule_instance(
            "tone",
            actor,
            EventParameters::default(),
            1_000_000,
            LatePolicy::Skip,
        )
        .unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(pending.id), Some(InstanceState::Scheduled));
    c.tick_logic();
    c.stop_instance(pending.id).unwrap();
    r.render_block(1);
    assert_eq!(c.instance_state(pending.id), Some(InstanceState::Cancelled));
}

#[test]
fn mix_layers_and_player_preferences_survive_snapshot() {
    let (c, mut r) = engine(1);
    let m = BusId::MASTER;
    c.register_event(EventDefinition::new("dc", m).with_clip(clip(&c, 1., 4096)))
        .unwrap();
    c.save_snapshot("base").unwrap();
    c.set_user_volume(m, 0.2).unwrap();
    let a = c.push_mix_layer(&[(m, -6.)], 0.).unwrap();
    let b = c.push_mix_layer(&[(m, -12.)], 0.).unwrap();
    c.set_mix_layer_weight(b, 0.5, 0.).unwrap();
    c.apply_snapshot("base").unwrap();
    c.play_event("dc").unwrap();
    assert!((output(&mut r, 256)[255] - 0.2 * 10.0f32.powf(-0.6)).abs() < 1e-5);
    c.pop_mix_layer(a, 0.).unwrap();
    let pcm = output(&mut r, 64);
    assert!((pcm[0] - 0.2 * 10.0f32.powf(-0.3)).abs() < 1e-5);
    assert!((c.bus_meter(m).unwrap().rms - pcm[0]).abs() < 1e-6);
    c.pop_mix_layer(b, 5.).unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.2);
    c.set_volume_slider(m, 0., 60.).unwrap();
    assert_eq!(output(&mut r, 256)[255], 0.);
}

#[test]
fn camera_pan_and_avatar_distance_are_independent() {
    let listener = kokoro_spatial::Listener::default();
    let spatial = kokoro_spatial::spatialize_from(
        &listener,
        [9., 0., 0.],
        [10., 0., 0.],
        &Default::default(),
    );
    assert_eq!(spatial.distance, 1.);
    assert_eq!(spatial.pan, 1.);
    assert_eq!(spatial.gain, 1.);
    let (c, mut r) = engine(1);
    c.set_attenuation_position(Some([9., 0., 0.])).unwrap();
    c.register_event(EventDefinition::new("x", BusId::MASTER).with_clip(clip(&c, 1., 500)))
        .unwrap();
    c.play_event_with("x", PlayOptions::new().at_position([10., 0., 0.]))
        .unwrap();
    assert_eq!(output(&mut r, 1)[0], 1.0);
}

fn wav(level: i16) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(
        &mut bytes,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..4800 {
        writer.write_sample(level).unwrap();
    }
    writer.finalize().unwrap();
    bytes.into_inner()
}

#[test]
fn direct_registration_and_bank_updates_reject_foreign_assets_even_with_matching_ids() {
    let (c, mut r) = engine(1);
    let local = clip(&c, 0.25, 1);
    c.set_memory_budget(Some(4));
    let existing = c
        .register_event(EventDefinition::new("live", BusId::MASTER).with_clip(local.clone()))
        .unwrap();
    for sample_rate in [24_000, 48_000] {
        let (other, _r) = create_engine(EngineConfig::new(AudioConfig {
            sample_rate,
            ..Default::default()
        }))
        .unwrap();
        let foreign = clip(&other, 1., 48_000);
        assert_eq!(local.asset.id, foreign.asset.id);
        assert_eq!(local.asset.revision, foreign.asset.revision);
        let event = |name| {
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(local.clone())
                .with_clip(foreign.clone())
        };
        assert!(matches!(
            c.register_event(event("new")),
            Err(EngineError::InvalidValue(_))
        ));
        assert!(matches!(
            c.replace_event(event("live")),
            Err(EngineError::InvalidValue(_))
        ));
        let mut update = c.begin_bank_update();
        update.add_event(event("live")).unwrap();
        let diagnostics = c.diagnose_bank_update(&update);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].field, "asset");
        assert_eq!(diagnostics[0].clip, Some(1));
        assert!(c.commit_bank_update(update).is_err());
        assert!(c.event_id("new").is_none());
        assert_eq!(c.event(existing).unwrap().clips.len(), 1);
        assert_eq!(c.memory_usage_bytes(), 4);
    }
    c.play_event("live").unwrap();
    assert_eq!(output(&mut r, 1), [0.25]);
}

#[test]
fn retired_revisions_can_play_but_cannot_be_registered_again() {
    let (c, mut r) = engine(2);
    let id = c
        .load_asset_bytes("tone", &wav(16384), Some("wav"))
        .unwrap();
    let event = |name, asset| {
        EventDefinition::new(name, BusId::MASTER).with_clip(ClipDefinition::new(asset))
    };
    let original = c.asset(id).unwrap();
    c.register_event(event("live", original.clone())).unwrap();
    c.reload_asset_bytes("tone", &wav(8192), Some("wav"), LoadMode::DecompressOnLoad)
        .unwrap();
    assert!(matches!(
        c.replace_event(event("live", original.clone())),
        Err(EngineError::InvalidValue(_))
    ));
    let current = c.asset(id).unwrap();
    c.register_event(event("fresh", current.clone())).unwrap();
    c.unload_asset(id);
    for retired in [original, current] {
        assert!(matches!(
            c.register_event(event("new", retired.clone())),
            Err(EngineError::InvalidValue(_))
        ));
        assert!(matches!(
            c.replace_event(event("live", retired)),
            Err(EngineError::InvalidValue(_))
        ));
    }
    c.play_event("live").unwrap();
    c.play_event("fresh").unwrap();
    assert_eq!(output(&mut r, 1), [0.75]);
}

#[test]
fn reload_publishes_asset_and_definition_together_and_rolls_back_on_error() {
    let (c, mut r) = engine(4);
    let id = c.load_asset_bytes("a", &wav(16384), Some("wav")).unwrap();
    let event = |a| EventDefinition::new("sound", BusId::MASTER).with_clip(ClipDefinition::new(a));
    let eid = c.register_event(event(c.asset(id).unwrap())).unwrap();
    c.play_event("sound").unwrap();
    assert_eq!(output(&mut r, 1), [0.5]);
    for invalid in [true, false] {
        let mut update = c.begin_bank_update();
        let fresh = update
            .load_bytes("a", &wav(8192), Some("wav"), LoadMode::DecompressOnLoad)
            .unwrap();
        assert_eq!(fresh.id, id);
        assert_eq!(fresh.revision, 2);
        update.add_event(event(fresh)).unwrap();
        if invalid {
            update
                .add_event(EventDefinition::new("empty", BusId::MASTER))
                .unwrap();
            assert!(c.commit_bank_update(update).is_err());
            assert_eq!(c.asset(id).unwrap().revision, 1);
            assert_eq!(c.event(eid).unwrap().clips[0].asset.revision, 1);
        } else {
            assert_eq!(c.commit_bank_update(update).unwrap(), [eid]);
        }
    }
    c.play_event("sound").unwrap();
    assert_eq!(output(&mut r, 1), [0.75]);
    assert!(
        c.reload_asset_bytes("a", &[1, 2], None, LoadMode::DecompressOnLoad)
            .is_err()
    );
    assert_eq!(c.asset(id).unwrap().revision, 2);
}

#[test]
fn batch_diagnostics_preserve_identity_sequence_and_live_budget() {
    let (c, mut r) = engine(2);
    let a = clip(&c, 0.25, 1);
    let b = clip(&c, 0.5, 1);
    let id = c
        .register_event(
            EventDefinition::new("step", BusId::MASTER)
                .with_selection(SelectionMode::Sequential)
                .with_clip(a.clone())
                .with_clip(b),
        )
        .unwrap();
    c.play_event("step").unwrap();
    assert_eq!(output(&mut r, 1), [0.25]);
    let original = c.event(id).unwrap();
    let bytes = c.memory_usage_bytes();
    let mut update = c.begin_bank_update();
    let staged = update
        .load_bytes("new", &wav(42), Some("wav"), LoadMode::Streaming)
        .unwrap();
    update
        .add_event(
            EventDefinition::new("step", BusId::MASTER)
                .with_concurrency(1, ConcurrencyMode::StealOldest)
                .with_clip(ClipDefinition::new(staged).with_loop_region(99999, None)),
        )
        .unwrap();
    let (foreign, _r) = engine(1);
    update
        .add_event(EventDefinition::new("other", BusId::MASTER).with_clip(clip(&foreign, 1., 1)))
        .unwrap();
    c.set_memory_budget(Some(bytes));
    let rows = c.diagnose_bank_update(&update);
    assert!(rows.iter().any(|d| d.warning && d.field == "max_instances"));
    assert!(
        rows.iter()
            .any(|d| d.field == "asset" && d.event.as_deref() == Some("other"))
    );
    assert!(
        rows.iter()
            .any(|d| d.field == "loop_start_frames" && d.asset.as_deref() == Some("new"))
    );
    assert!(rows.iter().any(|d| d.field == "memory_bytes"));
    assert!(c.validate_bank_update(&update).is_err());
    assert!(c.commit_bank_update(update).is_err());
    assert!(std::sync::Arc::ptr_eq(&original, &c.event(id).unwrap()));
    assert_eq!(c.asset_id("new"), None);
    assert_eq!(c.memory_usage_bytes(), bytes);
    assert_eq!(
        c.register_event(EventDefinition::new("other", BusId::MASTER).with_clip(a))
            .unwrap()
            .0,
        id.0 + 1
    );
    c.play_event("step").unwrap();
    assert_eq!(output(&mut r, 1), [0.5]);
}

#[test]
fn bank_preflight_rejects_unreachable_clips_without_advancing_registration() {
    let (c, _r) = engine(2);
    let mut u = c.begin_bank_update();
    let asset = u
        .load_bytes("step", &wav(12000), Some("wav"), LoadMode::Streaming)
        .unwrap();
    u.add_event(
        EventDefinition::new("step", BusId::MASTER).with_clip(
            ClipDefinition::new(asset)
                .with_selector("floor", "stone")
                .with_selector("floor", "wood"),
        ),
    )
    .unwrap();
    assert!(matches!(
        c.validate_bank_update(&u),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(c.asset_id("step").is_none());
    assert!(c.event_id("step").is_none());
    assert_eq!(
        c.register_event(EventDefinition::new("ok", BusId::MASTER).with_clip(clip(&c, 1., 5)))
            .unwrap()
            .0,
        1
    );
}

#[test]
fn stale_or_over_budget_bank_cannot_overwrite_current_content() {
    let (c, mut r) = engine(1);
    let id = c
        .load_asset_bytes("asset", &wav(8192), Some("wav"))
        .unwrap();
    let def =
        |asset| EventDefinition::new("cue", BusId::MASTER).with_clip(ClipDefinition::new(asset));
    c.register_event(def(c.asset(id).unwrap())).unwrap();
    let stage = || {
        let mut update = c.begin_bank_update();
        let asset = update
            .load_bytes(
                "asset",
                &wav(16384),
                Some("wav"),
                LoadMode::DecompressOnLoad,
            )
            .unwrap();
        update.add_event(def(asset)).unwrap();
        update
    };
    let stale = stage();
    c.replace_event(def(c.asset(id).unwrap())).unwrap();
    assert!(c.commit_bank_update(stale).is_err());
    let over = stage();
    c.set_memory_budget(Some(4800 * 4));
    assert!(matches!(
        c.commit_bank_update(over),
        Err(EngineError::Asset(_))
    ));
    assert_eq!(c.asset(id).unwrap().revision, 1);
    c.play_event("cue").unwrap();
    assert_eq!(output(&mut r, 1), [0.25]);
}

#[test]
fn parked_sessions_do_not_starve_new_streams_or_leak_on_renderer_drop() {
    let (c, mut r) = engine(4);
    c.configure_streams(4).unwrap();
    let asset = c
        .load_asset_bytes_streaming("music", &wav(8192), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("music", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    for _ in 0..3 {
        let voice = c.play_event("music").unwrap();
        c.pause(voice).unwrap();
    }
    let voice = c.play_event("music").unwrap();
    assert_eq!(output(&mut r, 4), [0.25; 4]);
    assert!(matches!(
        c.seek_voice(voice, 0.01),
        Err(EngineError::CapacityExceeded(_))
    ));
    assert_eq!(output(&mut r, 4), [0.25; 4]);
    assert_eq!(c.stream_usage().0, 4);
    drop(r);
    c.maintain();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while c.stream_usage().0 != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn scoped_streams_are_prepared_by_bounded_workers() {
    let (c, mut r) = engine(4);
    c.configure_streams(1).unwrap();
    let asset = c
        .load_asset_bytes_streaming("s", &wav(16384), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("s", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let object = c.create_audio_object().unwrap();
    let ticket = c
        .post_event("s", object, EventParameters::default())
        .unwrap();
    assert!(matches!(
        c.post_event("s", object, EventParameters::default()),
        Err(EngineError::CapacityExceeded(_))
    ));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while ticket.state() != InstanceState::Playing {
        assert!(std::time::Instant::now() < end);
        r.render_block(1);
        std::thread::yield_now();
    }
    assert_eq!(output(&mut r, 1), [0.5]);
    c.destroy_audio_object(object).unwrap();
    r.render_block(1);
    assert_eq!(c.stats().active_voices, 0);
    c.maintain();
    while c.stream_usage().0 != 0 {
        assert!(std::time::Instant::now() < end);
        std::thread::yield_now();
    }
}

#[test]
fn pending_commands_stays_within_physical_capacity_during_concurrent_submission() {
    let (c, mut r) = create_engine(
        EngineConfig::default()
            .with_max_voices(1)
            .with_max_buses(1)
            .with_max_commands(1),
    )
    .unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..50_000 {
                let _ = c.set_master_volume(0.9);
            }
        });
        s.spawn(|| {
            for _ in 0..10_000 {
                r.render_block(1);
            }
        });
        for _ in 0..50_000 {
            assert!(c.stats().pending_commands <= 1);
        }
    });
    r.render_block(1);
    assert_eq!(c.stats().pending_commands, 0);
}

#[test]
fn pending_commands_tracks_queue_depth_until_renderer_consumes() {
    let (c, mut r) = engine(4);
    c.register_event(
        EventDefinition::new("p", BusId::MASTER)
            .with_clip(clip(&c, 0.1, 8))
            .with_loop_mode(LoopMode::Once),
    )
    .unwrap();
    let object = c.create_audio_object().unwrap();
    assert_eq!(c.stats().pending_commands, 0);
    c.post_event("p", object, EventParameters::default())
        .unwrap();
    assert!(c.stats().pending_commands > 0);
    r.render_block(16);
    assert_eq!(c.stats().pending_commands, 0);
    assert_eq!(c.stats().commands_processed, 1);
    drop(r);
    assert_eq!(c.stats().pending_commands, 0);
}

#[test]
fn paused_instance_keeps_policy_state_across_logic_ticks_and_resumes() {
    let (c, mut r) = engine(2);
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("loop", BusId::MASTER)
            .with_clip(clip(&c, 0.5, 4096))
            .with_fades(0., 0.)
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let instance = c
        .post_event("loop", actor, EventParameters::default())
        .unwrap();
    r.render_block(16);
    assert_eq!(output(&mut r, 4), [0.5; 4]);
    c.pause(instance.voice).unwrap();
    r.render_block(16);
    c.tick_logic();
    assert!(output(&mut r, 16).iter().all(|s| s.abs() < 1e-6));
    assert_eq!(c.stats().active_voices, 1);
    c.tick_logic();
    c.resume(instance.voice).unwrap();
    r.render_block(16);
    assert_eq!(output(&mut r, 4), [0.5; 4]);
    assert_eq!(c.stats().active_voices, 1);
}

#[test]
fn scoped_transactions_follow_definition_lifetime() {
    use ParameterScope::*;
    let (c, mut r) = engine(3);
    let make = || {
        EventDefinition::new("tone", BusId::MASTER)
            .with_fades(0., 0.)
            .with_clip(clip(&c, 1., 4096))
            .with_parameter_mapping(
                ParameterMapping::new("p", VoiceParameterTarget::Gain, 0., 1., 0., 1.)
                    .with_smoothing_ms(0.)
                    .with_priority(2),
            )
            .with_parameter_mapping(
                ParameterMapping::new("q", VoiceParameterTarget::Gain, 0., 1., 0., 1.)
                    .with_smoothing_ms(0.),
            )
            .with_parameter_mapping(
                ParameterMapping::new("scale", VoiceParameterTarget::Gain, 0., 1., 0., 1.)
                    .with_mode(ParameterOperation::Multiply)
                    .with_curve(ParameterCurve::Power { exponent: 2. }),
            )
    };
    let id = c.register_event(make()).unwrap();
    let actor = c.create_audio_object().unwrap();
    assert!(
        c.post_event(
            "tone",
            actor,
            EventParameters::default().with_parameter("missing", 1.)
        )
        .is_err()
    );
    c.set_parameter("p", 0.125).unwrap();
    c.set_parameters(
        Event(id),
        &[("p", Some(0.5)), ("q", Some(1.)), ("scale", Some(0.5))],
    )
    .unwrap();
    let t = c.post_event("tone", actor, Default::default()).unwrap();
    assert_eq!(output(&mut r, 1), [0.125]);
    c.set_object_parameter(actor, "p", 1.).unwrap();
    c.set_parameters(Instance(t.id), &[("p", Some(0.)), ("p", Some(0.25))])
        .unwrap();
    assert!(
        c.set_parameters(Instance(t.id), &[("p", None), ("bad", Some(1.))])
            .is_err()
    );
    assert_eq!(output(&mut r, 1), [0.0625]);
    c.clear_instance_parameter(t.id, "p").unwrap();
    assert_eq!(output(&mut r, 1), [0.25]);
    c.clear_object_parameter(actor, "p").unwrap();
    c.replace_event(make()).unwrap();
    c.play_event("tone").unwrap();
    assert_eq!(output(&mut r, 1), [0.25]);
    c.set_parameters(Event(id), &[("p", Some(0.))]).unwrap();
    assert_eq!(output(&mut r, 1), [0.125]);
    c.stop_instance(t.id).unwrap();
    output(&mut r, 256);
    assert!(c.set_instance_parameter(t.id, "p", 1.).is_err());
}
#[test]
fn scoped_smoothing_is_sample_clocked() {
    let run = |n: usize| {
        let (c, mut r) = engine(1);
        let id = c
            .register_event(
                EventDefinition::new("tone", BusId::MASTER)
                    .with_fades(0., 0.)
                    .with_clip(clip(&c, 1., 4096))
                    .with_parameter_mapping(
                        ParameterMapping::new("p", VoiceParameterTarget::Gain, 0., 1., 0., 1.)
                            .with_smoothing_ms(2.),
                    ),
            )
            .unwrap();
        c.play_event("tone").unwrap();
        output(&mut r, 1);
        let mut samples = Vec::new();
        for v in [Some(0.), None] {
            c.set_parameters(ParameterScope::Event(id), &[("p", v)])
                .unwrap();
            for i in (0..101).step_by(n) {
                samples.extend(output(&mut r, n.min(101 - i)));
            }
        }
        samples
    };
    let a = run(1);
    assert_eq!(a, run(37));
    assert_eq!(a, run(101));
    assert_eq!(a[95], 0.);
    assert_eq!(a[196], 1.);
}

#[test]
fn scoped_queue_failure_preserves_future_object_values() {
    let (c, mut r) = create_engine(
        EngineConfig::new(AudioConfig {
            channels: 1,
            ..Default::default()
        })
        .with_max_commands(1),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_fades(0., 0.)
            .with_clip(clip(&c, 1., 256))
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
    c.set_object_parameter(actor, "p", 0.5).unwrap();
    assert!(matches!(
        c.set_parameters(
            ParameterScope::Object(actor),
            &[("p", None), ("q", Some(0.))]
        ),
        Err(EngineError::CommandQueueFull)
    ));
    output(&mut r, 1);
    c.post_event("tone", actor, Default::default()).unwrap();
    assert_eq!(output(&mut r, 1), [0.5]);
}

#[test]
fn snapshot_priority_and_independent_release_preserve_player() {
    let (c, mut r) = engine(1);
    let m = BusId::MASTER;
    c.register_event(EventDefinition::new("dc", m).with_clip(clip(&c, 1., 4096)))
        .unwrap();
    for (name, v) in [("high", 0.), ("low", 0.5), ("base", 1.)] {
        c.set_bus_volume(m, v).unwrap();
        c.save_snapshot(name).unwrap();
    }
    c.set_user_volume(m, 0.4).unwrap();
    let a = c.push_snapshot("high", 2, 0.5, 0.).unwrap();
    let b = c.push_snapshot("low", 1, 1., 0.).unwrap();
    c.play_event("dc").unwrap();
    assert!((output(&mut r, 256)[255] - 0.1).abs() < 1e-5);
    c.pop_mix_layer(a, 5.).unwrap();
    c.set_mix_layer_weight(b, 0., 10.).unwrap();
    let x = output(&mut r, 240);
    assert!((x[239] - 0.3).abs() < 1e-4);
    assert!(x.windows(2).all(|p| p[1] >= p[0]));
    assert!((output(&mut r, 240)[239] - 0.4).abs() < 1e-4);
    c.pop_mix_layer(b, 0.).unwrap();
    assert!(c.push_snapshot("bad", 0, 1., 0.).is_err());
}
