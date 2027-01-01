use kokoro_engine::*;
use kokoro_types::{AudioBuffer, BusId};
use std::io;

fn setup(config: EngineConfig, frames: usize) -> (EngineControl, EngineRenderer) {
    let (c, r) = create_engine(config).unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, frames, vec![0.5; frames]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("step", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()).with_selector("surface", "wood")),
    )
    .unwrap();
    c.set_selector("surface", "wood").unwrap();
    (c, r)
}

#[test]
fn filters_lifecycle_device_and_renderer_shutdown_are_session_local() {
    let (quiet, _) = create_engine(EngineConfig::default()).unwrap();
    assert!(quiet.read_logs(8).is_empty());
    let config = EngineConfig {
        log_filter: LogFilter::new(3, LogFilter::ALL).unwrap(),
        ..Default::default()
    };
    let (c, r) = create_engine(config).unwrap();
    assert_ne!(quiet.session_id(), c.session_id());
    assert!(c.read_logs(0).is_empty());
    assert_eq!(c.read_logs(1)[0].code, LogCode::EngineStarted);
    let device = r.device_errors();
    device.report();
    device.report();
    let logs = c.read_logs(16);
    assert_eq!((logs[0].code, logs[0].count), (LogCode::DeviceFailed, 2));
    assert_eq!(device.count(), 2);
    assert!(c.read_logs(1).is_empty());
    c.set_log_filter(LogFilter::new(5, LogCategory::Mixing as u32).unwrap());
    let layer = c.push_mix_layer(&[(BusId::MASTER, -3.)], 0.).unwrap();
    c.pop_mix_layer(layer, 0.).unwrap();
    device.report();
    let logs = c.read_logs(8);
    assert_eq!(logs.len(), 2);
    assert!(
        logs.iter()
            .all(|row| row.code == LogCode::MixLayerChanged && row.session_id == c.session_id())
    );
    assert_eq!(c.diagnostic_stats().filtered_logs, 1);
    assert!(LogFilter::new(6, 0).is_none() && LogFilter::new(2, 256).is_none());
    c.set_log_filter(LogFilter::new(3, LogFilter::ALL).unwrap());
    drop(r);
    assert_eq!(c.read_logs(1)[0].code, LogCode::EngineStopped);
    assert!(c.read_logs(1).is_empty());
}

#[test]
fn bank_and_asset_failures_keep_location_and_report_only_once() {
    let (c, _r) = create_engine(EngineConfig::default()).unwrap();
    let mut bank = c.begin_bank_update();
    assert!(
        bank.load_bytes(
            "bad.wav",
            b"broken",
            Some("wav"),
            LoadMode::DecompressOnLoad
        )
        .is_err()
    );
    let rows = c.read_logs(20);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].resource, "bad.wav");
    assert_eq!(rows[0].code, LogCode::AssetLoadFailed);
    let id = c
        .register_asset_buffer(None, AudioBuffer::new(1, 100), 48000)
        .unwrap();
    let clip = ClipDefinition::new(c.asset(id).unwrap());
    let mut bank = c.begin_bank_update();
    bank.add_event(
        EventDefinition::new("bad", BusId::MASTER)
            .with_clip(clip.clone())
            .with_clip(
                clip.with_selector("surface", "wood")
                    .with_selector("surface", "sand"),
            ),
    )
    .unwrap();
    assert_eq!(c.diagnose_bank_update(&bank).len(), 1);
    assert!(c.read_logs(10).is_empty()); // Inspection already returned the finding.
    assert!(c.validate_bank_update(&bank).is_err());
    assert!(c.commit_bank_update(bank).is_err());
    assert!(c.event_id("bad").is_none());
    let logs = c.read_logs(100);
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].code, LogCode::BankInvalid);
    assert_eq!(logs[1].code, LogCode::BankCommitFailed);
    for row in logs {
        assert_eq!(
            (row.resource.as_str(), row.field.as_str(), row.clip),
            ("bad", "selector_requirements", Some(1))
        );
        assert!(row.message.contains("contradictory"));
    }
}

#[test]
fn queue_full_log_is_rate_limited_without_changing_submission_results() {
    let (c, mut r) = setup(EngineConfig::default().with_max_commands(1), 48);
    c.play_event("step").unwrap();
    for _ in 0..8 {
        assert!(matches!(
            c.play_event("step"),
            Err(EngineError::CommandQueueFull)
        ));
    }
    assert_eq!(c.read_logs(20)[0].code, LogCode::CommandQueueFull);
    assert_eq!(c.diagnostic_stats().merged_logs, 7);
    assert!(c.read_logs(20).is_empty());
    r.render_block(64);
    c.flush_logs();
    let rows = c.read_logs(8);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].summary && rows[0].count == 7);
    assert_eq!(c.stats().dropped_commands, 8);
    c.play_event("step").unwrap();
}

#[test]
fn overload_counts_filter_key_capacity_and_queue_overflow_separately() {
    let (c, _r) = create_engine(EngineConfig::default()).unwrap();
    c.set_log_filter(LogFilter::new(5, LogFilter::ALL).unwrap());
    for i in 0..65 {
        c.report_diagnostic(
            LogCode::AssetLoadFailed,
            &i.to_string(),
            "file",
            None,
            &"🧩".repeat(70),
        );
    }
    for _ in 0..66 {
        c.report_diagnostic(LogCode::BankPublished, "", "", None, "ok");
    }
    let stats = c.diagnostic_stats();
    assert_eq!(
        (stats.full_log_keys, stats.dropped_logs, stats.pending_logs),
        (1, 2, 128)
    );
    assert_eq!(c.read_logs(1)[0].message.len(), LOG_TEXT_BYTES);
    assert_eq!(c.read_logs(usize::MAX).len(), 127);
    c.set_log_filter(LogFilter::new(0, LogFilter::ALL).unwrap());
    c.report_diagnostic(LogCode::EngineStarted, "", "", None, "");
    assert!(c.read_logs(1).is_empty());
}

#[test]
fn game_recorder_and_profiler_keep_independent_timing_and_loss() {
    let (c, mut r) = setup(EngineConfig::default(), 16);
    c.set_playback_diagnostics(true);
    let a = c.create_audio_object().unwrap();
    let b = c.create_audio_object().unwrap();
    c.set_object_selector(b, "surface", "stone").unwrap();
    let recorder = c.subscribe_trace(16).unwrap();
    let profiler = c.subscribe_trace(16).unwrap();
    let stalled = c.subscribe_trace(1).unwrap();
    let first = c
        .schedule_instance("step", a, Default::default(), 0, LatePolicy::Skip)
        .unwrap();
    let second = c
        .schedule_instance("step", b, Default::default(), 0, LatePolicy::Skip)
        .unwrap();
    r.render_block(64);
    let late = c.subscribe_trace(16).unwrap();
    assert_eq!(c.dispatch_traces(0), 0);
    assert_eq!(c.dispatch_traces(2), 2);
    assert_eq!(c.trace_stats(recorder).unwrap().pending, 2);
    let game: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace()).collect();
    assert!(
        c.write_trace_jsonl(recorder, 20, io::Cursor::new(&mut [0u8; 1][..]))
            .is_err()
    );
    let recording = c.read_trace(recorder, 20).unwrap();
    let analysis = c.read_trace(profiler, 20).unwrap();
    assert_eq!(game, recording);
    assert_eq!(analysis, game);
    assert!(
        game.iter()
            .all(|t| t.session_id == c.session_id() && t.requested_sample == Some(0))
    );
    assert!(
        game.iter()
            .any(|t| t.instance == Some(first.id) && t.event.kind == VoiceEventKind::Started)
    );
    assert!(
        game.iter().any(|t| t.instance == Some(second.id)
            && t.event.reason == Some(VoiceRejectReason::Conditions))
    );
    assert!(c.read_logs(100).is_empty());
    assert_eq!(
        c.trace_stats(stalled).unwrap().dropped,
        game.len() as u64 - 1
    );
    assert_eq!(c.trace_stats(0).unwrap().dropped, 0);
    assert_eq!(c.diagnostic_stats().dropped_notifications, 0);
    assert!(c.read_trace(late, 16).unwrap().is_empty());

    c.play_event("step").unwrap();
    r.render_block(64);
    c.maintain();
    assert_eq!(c.dispatch_traces(20), 2);
    assert_eq!(c.read_trace(late, 16).unwrap().len(), 2);
    assert_eq!(c.read_trace(profiler, 16).unwrap().len(), 2);
    assert_eq!(first.state(), InstanceState::Finished);
    assert_eq!(second.state(), InstanceState::Rejected);
    assert!(c.unsubscribe_trace(stalled));
    assert!(!c.unsubscribe_trace(stalled));
    assert!(c.read_trace(stalled, 1).is_none());
    let (other, _) = create_engine(EngineConfig::default()).unwrap();
    assert!(other.trace_stats(profiler).is_none());
}

#[test]
fn detail_overflow_cannot_consume_basic_slots_or_hide_terminal_state() {
    let (c, mut r) = setup(
        EngineConfig::default()
            .with_max_voices(1)
            .with_max_commands(4),
        16384,
    );
    c.set_playback_diagnostics(true);
    let a = c.create_audio_object().unwrap();
    let ticket = c.post_event("step", a, Default::default()).unwrap();
    r.render_block(32);
    for n in 0..80 {
        c.set_bus_mute(BusId::MASTER, n % 2 == 0).unwrap();
        r.render_block(32);
    }
    c.stop_instance(ticket.id).unwrap();
    for _ in 0..16 {
        r.render_block(64);
    }
    assert!(c.diagnostic_stats().dropped_details > 0);
    assert_eq!(c.diagnostic_stats().dropped_notifications, 0);
    let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace()).collect();
    assert!(events.windows(2).all(|w| w[0].sequence < w[1].sequence));
    assert_eq!(events.last().unwrap().event.kind, VoiceEventKind::Finished);
    assert_eq!(ticket.state(), InstanceState::Finished);
    for _ in 0..50 {
        c.post_event(
            "step",
            a,
            EventParameters::default().with_selector("surface", "sand"),
        )
        .unwrap();
        r.render_block(1);
        c.maintain();
    }
    assert!(c.diagnostic_stats().dropped_notifications > 0);
    assert_eq!(c.trace_stats(0).unwrap().dropped, 0);
}

#[test]
fn subscriptions_are_bounded_and_can_be_reused() {
    let (c, _r) = create_engine(EngineConfig::default()).unwrap();
    assert!(c.subscribe_trace(0).is_err());
    assert!(c.subscribe_trace(MAX_TRACE_CAPACITY + 1).is_err());
    let ids: Vec<_> = (0..8).map(|_| c.subscribe_trace(32).unwrap()).collect();
    assert!(c.subscribe_trace(32).is_err());
    assert!(c.unsubscribe_trace(ids[0]));
    assert_ne!(c.subscribe_trace(32).unwrap(), ids[0]);
}

#[test]
fn jsonl_flush_failure_retains_the_batch_and_writer_can_reenter_dispatch() {
    struct FailsOnFlush<'a>(&'a EngineControl, u64);
    impl io::Write for FailsOnFlush<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            assert_eq!(self.0.trace_stats(self.1).unwrap().pending, 2);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.dispatch_traces(64);
            Err(io::Error::other("disk full"))
        }
    }
    let (c, mut r) = setup(EngineConfig::default(), 16);
    let id = c.subscribe_trace(16).unwrap();
    c.play_event("step").unwrap();
    r.render_block(32);
    c.dispatch_traces(8);
    c.play_event("step").unwrap();
    r.render_block(32);
    assert!(c.write_trace_jsonl(id, 2, FailsOnFlush(&c, id)).is_err());
    assert_eq!(c.trace_stats(id).unwrap().pending, 4);
    let mut json = Vec::new();
    assert_eq!(c.write_trace_jsonl(id, 2, &mut json).unwrap(), 2);
    assert_eq!(String::from_utf8(json).unwrap().lines().count(), 2);
    assert_eq!(c.read_trace(id, 16).unwrap()[0].sequence, 3);
    assert_eq!(std::iter::from_fn(|| c.poll_voice_trace()).count(), 4);
}

#[test]
fn trace_filter_exposes_condition_sources_parameter_scopes_and_mix_changes() {
    let (c, _r) = setup(EngineConfig::default(), 32);
    let owner = c.create_audio_object().unwrap();
    c.set_log_filter(LogFilter::new(5, LogFilter::ALL).unwrap());
    c.set_object_selector(owner, "surface", "snow").unwrap();
    c.set_object_parameter(owner, "gain", 0.2).unwrap();
    c.set_parameter("gain", 0.4).unwrap();
    c.post_event("step", owner, EventParameters::default())
        .unwrap();
    c.post_event(
        "step",
        owner,
        EventParameters::default().with_selector("surface", "wood"),
    )
    .unwrap();
    let layer = c.push_mix_layer(&[(BusId::MASTER, -2.)], 2.).unwrap();
    c.pop_mix_layer(layer, 1.).unwrap();
    let rows = c.read_logs(32);
    assert!(
        rows.iter().any(|r| r.code == LogCode::SelectorResolved
            && r.message.contains("source=object match=false"))
    );
    assert!(rows.iter().any(|r| r.code == LogCode::SelectorResolved
        && r.message.contains("source=submission match=true")));
    assert_eq!(
        rows.iter()
            .filter(|r| r.code == LogCode::ParameterChanged)
            .count(),
        2
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.code == LogCode::MixLayerChanged)
            .count(),
        2
    );
}
