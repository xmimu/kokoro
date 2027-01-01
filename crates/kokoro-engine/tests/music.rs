use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn point(beat: u64, bpm: f64, beats_per_bar: u32) -> TempoPoint {
    TempoPoint {
        beat,
        bpm,
        beats_per_bar,
    }
}
fn map() -> TempoMap {
    TempoMap::new(48000, 0, &[point(0, 28800., 4)]).unwrap()
}
fn config(n: usize) -> EngineConfig {
    EngineConfig::new(AudioConfig {
        channels: 1,
        ..AudioConfig::default()
    })
    .with_max_voices(n)
}
fn event(c: &EngineControl, name: &str, level: f32) -> EventDefinition {
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 32, vec![level; 32]),
            48000,
        )
        .unwrap();
    EventDefinition::new(name, BusId::MASTER)
        .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0., 0.)
}
fn setup(n: usize, managed: bool) -> (EngineControl, EngineRenderer, AudioObjectId) {
    let (c, r) = if managed {
        create_engine_with_voice_management(config(n), VoiceManagementConfig::new(n + 1))
    } else {
        create_engine(config(n))
    }
    .unwrap();
    let owner = c.create_audio_object().unwrap();
    c.register_event(event(&c, "A", 0.25)).unwrap();
    c.register_event(event(&c, "B", 0.5)).unwrap();
    c.register_event(event(&c, "hit", 0.125).with_loop_mode(LoopMode::Once))
        .unwrap();
    (c, r, owner)
}
fn cue(at: u64, names: &[&str]) -> MusicCue {
    MusicCue::layer(at, names.iter().map(|&n| MusicTrack::new(n)).collect())
}
fn segment(at: u64, names: &[&str], crossfade_frames: u32) -> MusicCue {
    MusicCue {
        role: MusicRole::Segment { crossfade_frames },
        ..cue(at, names)
    }
}
fn pcm(r: &mut EngineRenderer, n: usize) -> Vec<f32> {
    let mut data = vec![0.; n];
    r.render_interleaved(&mut data);
    data
}
fn traces(c: &EngineControl) -> Vec<VoiceTrace> {
    std::iter::from_fn(|| c.poll_voice_trace()).collect()
}

#[test]
fn tempo_integrates_fractional_beats_preserves_meter_and_handles_large_origins() {
    for rate in [44100, 48000, 96000] {
        let origin = (1u64 << 54) + 3;
        let map = TempoMap::new(
            rate,
            origin,
            &[point(0, 123., 4), point(3, 137., 4), point(13, 109., 3)],
        )
        .unwrap();
        for b in [0u64, 1, 2, 3, 4, 11, 12, 13, 15, 16, 1230, 1234567] {
            let seconds = (b.min(3) as f64 / 123.
                + (b.min(13).saturating_sub(3)) as f64 / 137.
                + b.saturating_sub(13) as f64 / 109.)
                * 60.;
            let s = origin + (seconds * f64::from(rate)).round() as u64;
            assert_eq!(map.sample_at_beat(b).unwrap(), s);
            assert_eq!(map.quantize(s, Quantization::Beat).unwrap(), s);
            assert_eq!(
                map.quantize(s + 1, Quantization::Beat).unwrap(),
                map.sample_at_beat(b + 1).unwrap()
            );
        }
        for (from, to) in [(1, 4), (3, 4), (4, 4), (13, 13), (14, 16)] {
            assert_eq!(
                map.quantize(map.sample_at_beat(from).unwrap(), Quantization::Bar)
                    .unwrap(),
                map.sample_at_beat(to).unwrap()
            );
        }
        assert_eq!(
            map.quantize(map.sample_at_beat(12).unwrap() + 1, Quantization::Bar)
                .unwrap(),
            map.sample_at_beat(13).unwrap()
        );
    }
    for bad in [
        vec![],
        vec![point(1, 120., 4)],
        vec![point(0, f64::NAN, 4)],
        vec![point(0, 120., 0)],
        vec![point(0, 100., 4); 2],
    ] {
        assert!(TempoMap::new(48000, 0, &bad).is_err());
    }
    assert!(
        TempoMap::new(48000, u64::MAX, &[point(0, 123., 4)])
            .unwrap()
            .sample_at_beat(1)
            .is_err()
    );
}

#[test]
fn offline_layers_segments_and_stinger_are_sample_exact() {
    for managed in [false, true] {
        for block in [1, 31, 64, 257, 512] {
            let (c, mut r, o) = setup(5, managed);
            let a = c
                .post_music(
                    o,
                    map(),
                    MusicCue {
                        grid: Quantization::Beat,
                        ..segment(17, &["A", "B"], 0)
                    },
                )
                .unwrap();
            let b = c
                .schedule_music(
                    a.parent,
                    MusicCue {
                        grid: Quantization::Bar,
                        ..segment(221, &["A"], 16)
                    },
                )
                .unwrap();
            let s = c
                .schedule_music(
                    a.parent,
                    MusicCue {
                        role: MusicRole::Stinger,
                        ..cue(394, &["hit"])
                    },
                )
                .unwrap();
            c.tick_logic();
            let mut samples = vec![];
            while samples.len() < 550 {
                let mut out = AudioBuffer::new(1, block.min(550 - samples.len()));
                r.render_planar_offline(&mut out);
                samples.extend_from_slice(out.channel(0));
            }
            for (i, x) in samples.into_iter().enumerate() {
                let old = if i < 100 { 0. } else { 0.75 };
                let fade = ((i as f32 - 399.) / 16.).clamp(0., 1.);
                let hit = if (394..426).contains(&i) { 0.125 } else { 0. };
                assert_eq!(
                    x,
                    old * (1. - fade) + 0.25 * fade + hit,
                    "block={block} frame={i}"
                );
            }
            let rows = traces(&c);
            for (g, at) in [(&a, 100), (&b, 400), (&s, 394)] {
                for child in &g.children {
                    let row = rows
                        .iter()
                        .find(|t| {
                            t.instance == Some(child.id) && t.event.kind == VoiceEventKind::Started
                        })
                        .unwrap();
                    assert_eq!(
                        (row.parent, row.sync_group, row.event.handle),
                        (Some(a.parent), Some(g.sync_group), child.voice)
                    );
                    assert_eq!(
                        (
                            row.requested_sample,
                            row.target_sample,
                            row.event.sample_position
                        ),
                        (Some(at), Some(at), at)
                    );
                }
            }
            assert_eq!(s.children[0].state(), InstanceState::Finished);
            assert_eq!(c.instance_state(a.parent), Some(InstanceState::Playing));
        }
    }
}

#[test]
fn deferred_deadline_retries_in_same_block_and_stop_cancels_all_future_tracks() {
    for block in [1, 257] {
        let (c, mut r, o) = setup(5, false);
        r.render_block(1);
        let mut layer = cue(0, &["A", "B"]);
        layer.grid = Quantization::Beat;
        layer.retries = 1;
        let a = c.post_music(o, map(), layer).unwrap();
        let future = c
            .schedule_music(a.parent, segment(300, &["B", "A"], 4))
            .unwrap();
        for chunk in vec![0.; 256].chunks_mut(block) {
            r.render_interleaved(chunk);
        }
        c.stop_instance(a.parent).unwrap();
        assert!(c.schedule_music(a.parent, cue(500, &["A"])).is_err());
        assert_eq!(pcm(&mut r, 512), vec![0.; 512]);
        let rows = traces(&c);
        for child in a.children {
            let d = rows
                .iter()
                .find(|t| t.instance == Some(child.id) && t.event.kind == VoiceEventKind::Deferred)
                .unwrap();
            assert_eq!(
                (d.requested_sample, d.target_sample, d.event.reason),
                (Some(0), Some(100), Some(VoiceRejectReason::MissedStart))
            );
            assert_eq!(
                rows.iter()
                    .find(
                        |t| t.instance == Some(child.id) && t.event.kind == VoiceEventKind::Started
                    )
                    .unwrap()
                    .event
                    .sample_position,
                100
            );
        }
        for child in future.children {
            assert_eq!(child.state(), InstanceState::Cancelled);
            assert!(
                !rows.iter().any(
                    |t| t.instance == Some(child.id) && t.event.kind == VoiceEventKind::Started
                )
            );
        }
        assert_eq!(c.instance_state(a.parent), Some(InstanceState::Finished));
    }
}

#[test]
fn reservation_protects_silence_and_failed_transition_keeps_old_segment() {
    for managed in [false, true] {
        let (c, mut r, o) = setup(2, managed);
        let a = c.post_music(o, map(), segment(10, &["A", "B"], 0)).unwrap();
        let extra = c.play_event("hit").unwrap();
        let mut samples = pcm(&mut r, 16);
        let b = c.schedule_music(a.parent, segment(20, &["A"], 0)).unwrap();
        samples.extend(pcm(&mut r, 112));
        assert_eq!(&samples[..10], &[0.; 10]);
        assert!(samples[10..].iter().all(|&v| v == 0.75));
        assert_eq!(
            b.children[0].reject_reason(),
            Some(VoiceRejectReason::MusicBudget)
        );
        assert!(
            !traces(&c)
                .iter()
                .any(|t| t.event.handle == extra && t.event.kind == VoiceEventKind::Started)
        );
        c.destroy_audio_object(o).unwrap();
        assert_eq!(pcm(&mut r, 1), [0.]);
        assert_eq!(c.instance_state(a.parent), Some(InstanceState::Finished));
    }
}

#[test]
fn failed_member_and_stopped_child_never_start_a_subset() {
    let (c, mut r, o) = setup(6, false);
    let mut e = event(&c, "guard", 0.125);
    e.clips[0] = e.clips[0].clone().with_selector("mode", "on");
    c.register_event(e).unwrap();
    let bad = c.post_music(o, map(), cue(0, &["A", "guard"])).unwrap();
    c.set_object_selector(o, "mode", "on").unwrap();
    let good = c.post_music(o, map(), cue(0, &["A", "guard"])).unwrap();
    c.clear_object_selector(o, "mode").unwrap();
    let stopped = c.schedule_music(good.parent, cue(5, &["B", "A"])).unwrap();
    c.stop_immediately(stopped.children[1].voice).unwrap();
    assert_eq!(pcm(&mut r, 16), [0.375; 16]);
    assert_eq!(
        c.instance_reject_reason(bad.parent),
        Some(VoiceRejectReason::Conditions)
    );
    assert!(
        stopped
            .children
            .iter()
            .all(|t| t.state() == InstanceState::Cancelled)
    );
    let pending = c.schedule_music(good.parent, cue(32, &["B", "A"])).unwrap();
    c.stop_all().unwrap();
    assert!(c.schedule_music(good.parent, cue(18, &["B"])).is_err());
    assert_eq!(pcm(&mut r, 64), [0.; 64]);
    assert!(
        pending
            .children
            .iter()
            .all(|t| t.state() == InstanceState::Cancelled)
    );
}

#[test]
fn blend_uses_parameter_precedence_and_retains_silent_stems() {
    let (c, mut r, o) = setup(4, true);
    let mut layer = cue(0, &["A", "B"]);
    for (i, t) in layer.tracks.iter_mut().enumerate() {
        t.blend = Some(Blend {
            parameter: "energy".into(),
            silent_at: 1. - i as f32,
            full_at: i as f32,
        });
    }
    c.set_parameter("energy", 0.).unwrap();
    c.set_object_parameter(o, "energy", 0.5).unwrap();
    let a = c.post_music(o, map(), layer).unwrap();
    c.set_instance_parameter(a.parent, "energy", 1.).unwrap();
    assert_eq!(pcm(&mut r, 20), [0.5; 20]);
    c.clear_instance_parameter(a.parent, "energy").unwrap();
    let x = pcm(&mut r, 1024);
    assert!(x[0] > 0.375 && x[0] < 0.5);
    assert_eq!(x[1023], 0.375);
    c.clear_object_parameter(o, "energy").unwrap();
    assert_eq!(pcm(&mut r, 1024)[1023], 0.25);
    assert!(
        a.children
            .iter()
            .all(|t| t.state() == InstanceState::Playing)
    );
    assert_eq!(c.stats().virtual_voices, 0);
}

#[test]
fn concurrent_limit_and_group_reserve_are_atomic() {
    let mut rules = VoiceManagementConfig::new(4);
    rules
        .groups
        .push(VoiceGroupBudget::new(7, 2).with_reserved_real_voices(2));
    let (c, mut r) = create_engine_with_voice_management(config(3), rules).unwrap();
    let o = c.create_audio_object().unwrap();
    c.register_event(event(&c, "A", 0.25)).unwrap();
    c.register_event(
        event(&c, "B", 0.5)
            .with_voice_group(7)
            .with_concurrency(1, ConcurrencyMode::StealOldest),
    )
    .unwrap();
    for (names, reason) in [
        (vec!["A", "A"], VoiceRejectReason::MusicBudget),
        (vec!["B", "B", "B"], VoiceRejectReason::MusicBudget),
        (vec!["B", "B"], VoiceRejectReason::Concurrency),
    ] {
        let a = c
            .post_music(o, map(), cue(c.sample_position(), &names))
            .unwrap();
        assert_eq!(pcm(&mut r, 1), [0.]);
        assert!(a.children.iter().all(|t| t.reject_reason() == Some(reason)));
    }
    let a = c
        .post_music(o, map(), cue(c.sample_position(), &["A", "B"]))
        .unwrap();
    assert_eq!(pcm(&mut r, 1), [0.75]);
    c.play_event("B").unwrap();
    assert_eq!(pcm(&mut r, 1), [0.75]);
    assert!(
        a.children
            .iter()
            .all(|t| t.state() == InstanceState::Playing)
    );
}

#[test]
fn stream_permit_and_queue_failure_roll_back_selection_and_leave_no_orphans() {
    let (c, mut r) = create_engine(config(4).with_max_commands(1)).unwrap();
    let o = c.create_audio_object().unwrap();
    c.configure_streams(1).unwrap();
    let id = c
        .load_asset_bytes_streaming("test", kokoro_testdata::TONE_WAV, Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("stream", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    let a = event(&c, "first", 0.25);
    let b = event(&c, "second", 0.5);
    c.register_event(
        a.with_selection(SelectionMode::Sequential)
            .with_clip(b.clips[0].clone()),
    )
    .unwrap();
    assert!(matches!(
        c.post_music(o, map(), cue(0, &["first", "stream", "stream"])),
        Err(EngineError::CapacityExceeded(_))
    ));
    let wait = || {
        let start = std::time::Instant::now();
        while c.stream_usage().0 > 0 {
            assert!(start.elapsed().as_secs() < 3);
            std::thread::yield_now();
        }
    };
    wait();
    c.set_parameter("dummy", 1.).unwrap();
    assert!(matches!(
        c.post_music(o, map(), cue(0, &["first", "stream"])),
        Err(EngineError::CommandQueueFull)
    ));
    wait();
    assert_eq!(pcm(&mut r, 1), [0.]);
    assert!(traces(&c).is_empty());
    let g = c
        .post_music(o, map(), cue(7, &["first", "stream"]))
        .unwrap();
    let mut out = AudioBuffer::new(1, 64);
    r.render_planar_offline(&mut out);
    assert_eq!(out.channel(0)[6], 0.25);
    assert_eq!(
        traces(&c)
            .iter()
            .filter(|t| t.event.kind == VoiceEventKind::Started && t.event.sample_position == 7)
            .count(),
        2
    );
    c.stop_instance(g.parent).unwrap();
    r.render_block(512);
    c.maintain();
    wait();
}

#[test]
fn pending_overflow_stop_before_first_frame_and_shutdown_are_observable() {
    let (c, mut r, o) = setup(2, false);
    let a = c.post_music(o, map(), cue(0, &["A", "B"])).unwrap();
    let b = c.post_music(o, map(), cue(1, &["B"])).unwrap();
    c.stop_instance(a.parent).unwrap();
    assert_eq!(pcm(&mut r, 16), [0.; 16]);
    assert_eq!(
        c.instance_reject_reason(b.parent),
        Some(VoiceRejectReason::ScheduleCapacity)
    );
    assert_eq!(c.instance_state(a.parent), Some(InstanceState::Cancelled));
    let active = c.post_music(o, map(), cue(16, &["A", "B"])).unwrap();
    r.render_block(1);
    let queued = c.post_music(o, map(), cue(18, &["A"])).unwrap();
    drop(r);
    for parent in [active.parent, queued.parent] {
        assert_eq!(c.instance_state(parent), Some(InstanceState::Cancelled));
    }
}

#[test]
fn parent_blend_extends_to_future_groups_and_child_clear_reveals_latest_parent_value() {
    let (c, mut r, o) = setup(4, true);
    let mut layer = cue(0, &["A"]);
    layer.tracks[0].blend = Some(Blend {
        parameter: "energy".into(),
        silent_at: 0.,
        full_at: 1.,
    });
    let first = c.post_music(o, map(), layer.clone()).unwrap();
    c.set_instance_parameter(first.parent, "energy", 0.5)
        .unwrap();
    let second = c.schedule_music(first.parent, layer).unwrap();
    assert_eq!(pcm(&mut r, 1), [0.25]);
    c.set_instance_parameter(second.children[0].id, "energy", 0.)
        .unwrap();
    c.set_instance_parameter(first.parent, "energy", 1.)
        .unwrap();
    assert_eq!(pcm(&mut r, 512)[511], 0.25);
    c.clear_instance_parameter(second.children[0].id, "energy")
        .unwrap();
    assert_eq!(pcm(&mut r, 512)[511], 0.5);
}

#[test]
fn logical_capacity_includes_parked_voices_and_failed_stop_is_retryable() {
    let (c, mut r) = create_engine_with_voice_management(
        config(2).with_max_commands(1),
        VoiceManagementConfig::new(2),
    )
    .unwrap();
    let o = c.create_audio_object().unwrap();
    c.register_event(event(&c, "A", 0.25)).unwrap();
    let old = c.play_event("A").unwrap();
    r.render_block(1);
    c.virtualize_voice(old).unwrap();
    r.render_block(1);
    let full = c.post_music(o, map(), cue(100, &["A", "A"])).unwrap();
    r.render_block(1);
    assert_eq!(
        c.instance_reject_reason(full.parent),
        Some(VoiceRejectReason::LogicalCapacity)
    );
    let group = c.post_music(o, map(), cue(100, &["A"])).unwrap();
    assert!(matches!(
        c.stop_instance(group.parent),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    c.stop_instance(group.parent).unwrap();
    r.render_block(200);
    assert_eq!(
        c.instance_state(group.parent),
        Some(InstanceState::Cancelled)
    );
}
