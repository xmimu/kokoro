use std::f32::consts::PI;
use std::io::Cursor;
use std::time::{Duration, Instant};

use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineError, EventDefinition, LoopMode, SelectionMode,
    create_engine,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn audio_config() -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 256,
    }
}

fn wav_bytes(channels: u16, frames: usize, frequency: f32, amplitude: f32) -> Vec<u8> {
    let sample_rate = 48_000u32;
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for frame in 0..frames {
            let sample =
                amplitude * (2.0 * PI * frequency * frame as f32 / sample_rate as f32).sin();
            let value = (sample * i16::MAX as f32) as i16;
            for _ in 0..channels {
                writer.write_sample(value).unwrap();
            }
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn stream_configuration_has_only_one_winner() {
    let (control, _r) = create_engine(EngineConfig::default()).unwrap();
    assert!(matches!(
        control.configure_streams_with_bandwidth(2, 0),
        Err(EngineError::InvalidValue(_))
    ));
    let winners = std::thread::scope(|s| {
        let calls: Vec<_> = (0..8)
            .map(|_| s.spawn(|| control.configure_streams(2)))
            .collect();
        calls
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(Result::is_ok)
            .count()
    });
    assert_eq!(winners, 1);
    assert!(matches!(
        control.configure_streams(0),
        Err(EngineError::InvalidValue(_))
    ));
}

#[test]
fn streaming_asset_plays_once_and_finishes() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(2, 4_800, 660.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_once.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert!(asset.is_streaming());
    assert!(asset.decoded_buffer().is_none());
    assert!(asset.streaming_source().is_some());
    assert_eq!(asset.metadata.channels, 2);
    assert_eq!(asset.metadata.sample_rate, 48_000);

    let event = EventDefinition::new("Stream.Once", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Once").unwrap();
    assert!(handle.raw() > 0);

    let mut out = AudioBuffer::new(2, 256);
    let mut peak = 0.0_f32;
    let mut rendered_frames = 0usize;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        rendered_frames += out.frames();
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "streaming voice did not finish; rendered {rendered_frames} frames, peak {peak}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.2, "expected audible streaming output, peak={peak}");
    let stats = control.stats();
    assert_eq!(stats.dropped_commands, 0);
    assert_eq!(stats.rejected_plays, 0);
}

#[test]
fn streaming_loop_can_be_stopped() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 2_400, 440.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_loop.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Loop", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Loop").unwrap();

    let mut out = AudioBuffer::new(2, 256);
    let mut total_frames = 0usize;
    let mut late_peak = 0.0_f32;
    for block in 0..80 {
        renderer.render_planar(&mut out);
        control.maintain();
        total_frames += out.frames();
        if block >= 60 {
            late_peak = late_peak.max(out.peak());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(total_frames > 2_400 * 4);
    assert!(
        late_peak > 0.05,
        "stream should keep looping, late peak {late_peak}"
    );
    assert_eq!(control.stats().active_voices, 1);

    control.stop_immediately(handle).unwrap();
    for _ in 0..8 {
        renderer.render_planar(&mut out);
        control.maintain();
        std::thread::sleep(Duration::from_millis(1));
    }
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.completed_voices, 1);
}

#[test]
fn accelerated_playback_and_downsampling_reject_aliases_in_both_modes() {
    for (rate, pitch, freq) in [
        (96_000, 1., 30_000.),
        (48_000, 2., 18_000.),
        (96_000, 1., 1000.),
        (48_000, 2., 1000.),
    ] {
        let mut cursor = Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(
            &mut cursor,
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..9600 {
            let phase = std::f64::consts::TAU * freq * i as f64 / rate as f64;
            w.write_sample((8192. * phase.sin()) as i16).unwrap();
        }
        w.finalize().unwrap();
        let run = |mode| {
            let (c, mut r) = create_engine(EngineConfig::new(audio_config())).unwrap();
            let id = c
                .load_asset_bytes_with_mode("sine", cursor.get_ref(), Some("wav"), mode)
                .unwrap();
            c.register_event(
                EventDefinition::new("sine", BusId::MASTER)
                    .with_pitch(pitch)
                    .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
            )
            .unwrap();
            c.play_event("sine").unwrap();
            let mut y = AudioBuffer::new(2, 4800);
            r.render_planar_offline(&mut y);
            let peak = y.channel(0)[128..4608]
                .iter()
                .fold(0f32, |p, x| p.max(x.abs()));
            if freq > 10000. {
                assert!(peak < 0.01, "{rate}, {pitch}, {mode:?}: alias {peak}");
            } else {
                assert!(
                    (peak - 0.25).abs() < 0.01,
                    "{rate}, {pitch}, {mode:?}: passband {peak}"
                );
            }
            assert_eq!(c.stats().completed_voices, 1);
            y
        };
        let a = run(kokoro_engine::LoadMode::DecompressOnLoad);
        let b = run(kokoro_engine::LoadMode::Streaming);
        assert!(
            a.samples()
                .iter()
                .zip(b.samples())
                .all(|(x, y)| (x - y).abs() < 1e-5)
        );
    }
}

#[test]
fn shorter_streaming_revision_with_stale_loop_bounds_rolls_back() {
    use kokoro_engine::LoadMode;
    for mode in [LoadMode::Streaming, LoadMode::DecompressOnLoad] {
        let (c, _r) = create_engine(EngineConfig::new(audio_config())).unwrap();
        let update = |frames, start, end| {
            let mut u = c.begin_bank_update();
            let a = u
                .load_bytes("song", &wav_bytes(1, frames, 440., 0.2), Some("wav"), mode)
                .unwrap();
            u.add_event(
                EventDefinition::new("song", BusId::MASTER)
                    .with_loop_mode(LoopMode::Loop)
                    .with_clip(ClipDefinition::new(a).with_loop_region(start, Some(end))),
            )
            .unwrap();
            let before = c.event_id("song");
            let result = c.validate_bank_update(&u);
            assert_eq!(c.event_id("song"), before);
            let published = c.commit_bank_update(u);
            assert_eq!(result.is_ok(), published.is_ok());
            published
        };
        let id = update(4800, 3000, 4000).unwrap()[0];
        for (start, end) in [(3000, 4000), (1200, 2401)] {
            assert!(
                matches!(update(2400, start, end), Err(EngineError::InvalidValue(_))),
                "mode={mode:?}"
            );
            let previous = c.event(id).unwrap();
            assert_eq!(previous.clips[0].asset.frames(), 4800);
            assert_eq!(c.asset(previous.clips[0].asset.id).unwrap().revision, 1);
        }
        assert_eq!(update(2400, 1200, 2400).unwrap(), [id]);
    }
}

#[test]
fn streaming_loop_region_wraps_at_clip_bounds() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_constant_segments(&[(2_400, 0.25), (2_400, 0.75), (2_400, 0.5)]);
    let asset_id = control
        .load_asset_bytes_streaming("stream_region.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Region", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset).with_loop_region(2_400, Some(4_800)))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Region").unwrap();

    let mut out = AudioBuffer::new(2, 256);
    let mut rendered = Vec::new();
    for _ in 0..80 {
        renderer.render_planar(&mut out);
        rendered.extend_from_slice(&out.channel(0)[..out.frames()]);
        control.maintain();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(rendered.len() > 5_200);
    assert!(
        (rendered[100] - 0.25).abs() < 0.02,
        "start {}",
        rendered[100]
    );
    assert!(
        (rendered[3_000] - 0.75).abs() < 0.02,
        "region {}",
        rendered[3_000]
    );
    assert!(
        (rendered[5_000] - 0.75).abs() < 0.02,
        "wrapped to loop start, got {}",
        rendered[5_000]
    );
    assert!(
        rendered.iter().all(|sample| (sample - 0.5).abs() > 0.02),
        "audio after the loop end leaked into the output"
    );
    assert_eq!(control.stats().active_voices, 1);

    control.stop_immediately(handle).unwrap();
    for _ in 0..8 {
        renderer.render_planar(&mut out);
        control.maintain();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(control.stats().active_voices, 0);
}

#[test]
fn streaming_clip_selection_uses_selectors() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 4_800, 550.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_selector.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Selector", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset).with_selector("Surface", "Metal"))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();

    control.set_selector("Surface", "Wood").unwrap();
    let _ = control.play_event("Stream.Selector").unwrap();
    let mut out = AudioBuffer::new(2, 256);
    renderer.render_planar(&mut out);
    control.maintain();
    let stats = control.stats();
    assert_eq!(stats.rejected_plays, 1);
    assert_eq!(stats.active_voices, 0);

    control.set_selector("Surface", "Metal").unwrap();
    let _ = control.play_event("Stream.Selector").unwrap();
    let mut peak = 0.0_f32;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "selector streaming voice did not finish"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.2, "expected audible output, peak={peak}");
}

#[test]
fn loads_streaming_asset_from_file() {
    let path = kokoro_testdata::path("tone_440_1s.wav");
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let asset_id = control.load_asset_file_streaming(path).unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert!(asset.is_streaming());
    assert_eq!(asset.metadata.original_sample_rate, 44_100);
    assert_eq!(asset.metadata.sample_rate, 48_000);
    assert_eq!(asset.metadata.channels, 1);
    assert!(asset.metadata.frames > 40_000);

    let event = EventDefinition::new("Stream.File", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    control.play_event("Stream.File").unwrap();
    let mut out = AudioBuffer::new(2, 256);
    let mut peak = 0.0_f32;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "file stream did not finish; peak={peak}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.3, "expected audible output, peak={peak}");
}

fn wav_constant_segments(segments: &[(usize, f32)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for &(frames, value) in segments {
            let sample = (value * i16::MAX as f32) as i16;
            for _ in 0..frames {
                writer.write_sample(sample).unwrap();
            }
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

mod managed {
    use super::*;
    use VoiceEventKind::*;
    use kokoro_engine::{
        EngineControl, EngineRenderer, PlayOptions, VoiceEventKind, VoiceManagementConfig,
        create_engine_with_voice_management,
    };

    fn setup() -> (EngineControl, EngineRenderer) {
        setup_with_slots(1)
    }

    fn setup_with_slots(real: usize) -> (EngineControl, EngineRenderer) {
        let (c, r) = create_engine_with_voice_management(
            EngineConfig::new(audio_config()).with_max_voices(real),
            VoiceManagementConfig::new(3),
        )
        .unwrap();
        c.configure_streams_with_bandwidth(1, 4_800_000).unwrap();
        let id = c
            .load_asset_bytes_streaming(
                "music",
                &wav_constant_segments(&[(512, 0.25), (2048, 0.75), (4096, 0.5)]),
                Some("wav"),
            )
            .unwrap();
        c.register_event(
            EventDefinition::new("music", BusId::MASTER)
                .with_clip(
                    ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(512, Some(6144)),
                )
                .with_priority(10)
                .with_loop_mode(LoopMode::Loop),
        )
        .unwrap();
        let id = c
            .register_asset_buffer(None, AudioBuffer::new(1, 4096), 48000)
            .unwrap();
        c.register_event(
            EventDefinition::new("blocker", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_priority(200),
        )
        .unwrap();
        (c, r)
    }

    fn until(c: &EngineControl, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            c.maintain();
            assert!(c.stream_usage().0 <= 1);
            if done() {
                return;
            }
            assert!(Instant::now() < deadline, "{:?}", c.stats());
            std::thread::yield_now();
        }
    }
    fn closed(c: &EngineControl) {
        until(c, || c.stream_usage() == (0, 0));
    }
    fn ready(c: &EngineControl) {
        until(c, || c.stats().pending_commands == 1);
    }
    fn render(r: &mut EngineRenderer) -> f32 {
        let mut pcm = [0.; 512];
        r.render_interleaved(&mut pcm);
        pcm[510]
    }
    fn events(c: &EngineControl, h: VoiceHandle) -> Vec<VoiceEventKind> {
        std::iter::from_fn(|| c.poll_voice_event())
            .filter(|e| e.handle == h)
            .map(|e| e.kind)
            .collect()
    }

    #[test]
    fn immediate_virtual_stream_does_not_inherit_a_cancelled_skip_policy() {
        let (c, mut r) = setup();
        let first = c
            .schedule_event_with_policy(
                "blocker",
                500,
                PlayOptions::default(),
                kokoro_engine::LatePolicy::Skip,
            )
            .unwrap();
        c.stop_immediately(first).unwrap();
        r.render_block(1);
        assert_eq!(events(&c, first), [Scheduled, Cancelled]);
        c.maintain();

        let next = c
            .play_event_with("music", PlayOptions::new().with_volume(0.))
            .unwrap();
        r.render_block(1);
        assert_eq!(events(&c, next), [Started, Virtualized]);
        assert_eq!(c.stream_usage().0, 0);
    }

    #[test]
    fn pending_stream_does_not_reserve_a_render_slot_or_block_pcm() {
        for slots in [1, 2] {
            let (c, mut r) = setup_with_slots(slots);
            let id = c
                .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.5; 32]), 48_000)
                .unwrap();
            c.register_event(
                EventDefinition::new("pcm", BusId::MASTER)
                    .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                    .with_priority(1)
                    .with_loop_mode(LoopMode::Loop),
            )
            .unwrap();
            let low = c.play_event("music").unwrap();
            render(&mut r);
            let high = c
                .play_event_with("music", PlayOptions::new().with_priority(200))
                .unwrap();
            let pcm = c
                .play_event_with("pcm", PlayOptions::new().with_volume(0.))
                .unwrap();
            render(&mut r);
            c.set_voice_volume(pcm, 1.).unwrap();
            // The worker cannot deliver a new stream until maintain runs.
            assert!(render(&mut r) > 0.0);
            assert!(events(&c, pcm).contains(&Realized));
            ready(&c);
            render(&mut r);
            assert!(events(&c, high).contains(&Realized));
            assert_eq!(c.voice_management_diagnostics().real_voices as usize, slots);
            c.stop_immediately(high).unwrap();
            render(&mut r);
            ready(&c);
            render(&mut r);
            assert!(events(&c, low).contains(&Realized));
            assert_eq!(c.stream_usage().0, 1);
        }
    }

    #[test]
    fn explicit_realize_only_prefills_audible_streams() {
        let (c, mut r) = setup();
        let h = c
            .play_event_with("music", PlayOptions::new().with_volume(0.))
            .unwrap();
        render(&mut r);
        c.realize_voice(h).unwrap();
        render(&mut r);
        assert_eq!(c.voice_management_diagnostics().preparing_streams, 0);
        c.maintain();
        assert_eq!(c.stream_usage().0, 0);
        c.set_voice_volume(h, 1.).unwrap();
        render(&mut r);
        ready(&c);
        render(&mut r);
        assert!(events(&c, h).contains(&Realized));
    }

    #[test]
    fn restart_only_resets_opted_in_effects_once_at_handoff() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        struct History(Arc<AtomicUsize>, bool);
        impl kokoro_dsp::AudioEffect for History {
            fn name(&self) -> &'static str {
                "history"
            }
            fn prepare(&mut self, _: &AudioConfig) {}
            fn process(&mut self, _: &mut AudioBuffer, _: usize) {}
            fn reset(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            fn supports_handoff_reset(&self) -> bool {
                self.1
            }
        }
        let (c, mut r) = setup();
        let id = c
            .load_asset_bytes_streaming("fx", &wav_bytes(1, 4096, 440., 0.5), Some("wav"))
            .unwrap();
        c.register_event(
            EventDefinition::new("fx", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_on_realize(kokoro_engine::RealizePolicy::Restart),
        )
        .unwrap();
        let h = c.play_event("fx").unwrap();
        let counts = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        for (i, count) in counts.iter().enumerate() {
            c.add_voice_effect(h, Box::new(History(count.clone(), i == 1)))
                .unwrap();
        }
        render(&mut r);
        c.virtualize_voice(h).unwrap();
        render(&mut r);
        closed(&c);
        c.realize_voice(h).unwrap();
        for _ in 0..5 {
            render(&mut r);
        }
        assert!(counts.iter().all(|n| n.load(Ordering::Relaxed) == 0));
        ready(&c);
        render(&mut r);
        assert_eq!(counts.map(|n| n.load(Ordering::Relaxed)), [0, 1]);
    }

    #[test]
    fn displaced_stream_releases_session_and_resumes_at_fractional_pitch() {
        let (c, mut r) = setup();
        let h = c
            .play_event_with("music", PlayOptions::new().with_pitch(1.5))
            .unwrap();
        r.render_block(256);
        r.render_block(129);
        let blocker = c.play_event("blocker").unwrap();
        assert_eq!(render(&mut r), 0.);
        closed(&c);
        assert_eq!((c.stats().active_voices, c.stats().virtual_voices), (2, 1));
        let other = c.play_event("music").unwrap();
        c.stop_immediately(other).unwrap();
        r.render_block(1);
        closed(&c);
        c.stop_immediately(blocker).unwrap();
        assert_eq!(render(&mut r), 0.);
        assert_eq!(c.stats().virtual_voices, 1);
        ready(&c);
        assert!((render(&mut r) - 0.75).abs() < 0.001);
        assert_eq!(events(&c, h), [Started, Virtualized, Realized]);
        assert_eq!((c.stats().total_plays, c.stats().stolen_voices), (3, 0));
        c.stop_immediately(h).unwrap();
        r.render_block(1);
        closed(&c);
    }

    #[test]
    fn resume_preserves_interpolation_phase_across_loop_wrap() {
        let (c, mut r) = setup();
        let h = c
            .play_event_with("music", PlayOptions::new().with_pitch(1.5))
            .unwrap();
        // 6144 wraps to 512. After another 1365 frames the next sample
        // interpolates between frame 2559 (0.75) and frame 2560 (0.5).
        let mut out = AudioBuffer::new(2, 4096 + 1365);
        r.render_planar_offline(&mut out);
        let blocker = c.play_event("blocker").unwrap();
        r.render_block(1);
        closed(&c);
        c.stop_immediately(blocker).unwrap();
        r.render_block(1);
        ready(&c);
        let mut first = [0.; 2];
        r.render_interleaved(&mut first);
        assert!((first[0] * 240.0 - 0.625).abs() < 0.001);
        c.stop_immediately(h).unwrap();
        r.render_block(1);
        closed(&c);
    }

    #[test]
    fn one_permit_hands_off_between_two_live_streams() {
        let (c, mut r) = setup();
        let first = c.play_event("music").unwrap();
        render(&mut r);
        let second = c
            .play_event_with("music", PlayOptions::new().with_priority(100))
            .unwrap();
        render(&mut r);
        ready(&c);
        assert!((render(&mut r) - 0.25).abs() < 0.001);
        assert_eq!(c.stats().virtual_voices, 1);
        c.stop_immediately(second).unwrap();
        render(&mut r);
        ready(&c);
        assert!((render(&mut r) - 0.25).abs() < 0.001);
        c.stop_immediately(first).unwrap();
        render(&mut r);
        closed(&c);
        assert_eq!(c.stats().completed_voices, 2);
        assert_eq!(c.stats().stolen_voices, 0);
    }

    #[test]
    fn virtual_seek_and_active_seek_share_one_permit() {
        let (c, mut r) = setup();
        let h = c
            .play_event_with("music", PlayOptions::new().with_volume(0.))
            .unwrap();
        assert_eq!(render(&mut r), 0.);
        assert_eq!(c.stream_usage(), (0, 0));
        c.seek_voice(h, 0.08).unwrap();
        render(&mut r);
        closed(&c);
        c.set_voice_volume(h, 1.).unwrap();
        render(&mut r);
        ready(&c);
        assert!((render(&mut r) - 0.5).abs() < 0.001);
        c.seek_voice(h, 0.08).unwrap();
        c.seek_voice(h, 0.).unwrap();
        assert_eq!(render(&mut r), 0.);
        ready(&c);
        assert!((render(&mut r) - 0.25).abs() < 0.001);
        assert_eq!(events(&c, h), [Started, Virtualized, Realized]);
        c.stop_all_with_fade(0.).unwrap();
        r.render_block(1);
        closed(&c);
    }

    #[test]
    fn seek_before_old_ready_rejects_the_old_generation() {
        let (c, mut r) = setup();
        let h = c.play_event("music").unwrap();
        render(&mut r);
        c.seek_voice(h, 0.08).unwrap();
        render(&mut r);
        c.seek_voice(h, 0.02).unwrap();
        // The second Seek is ahead of the old reply in the same FIFO.
        until(&c, || c.stats().pending_commands == 2);
        assert_eq!(render(&mut r), 0.);
        ready(&c);
        assert!((render(&mut r) - 0.75).abs() < 0.001);
        c.stop_immediately(h).unwrap();
        render(&mut r);
        closed(&c);
        assert_eq!(events(&c, h), [Started, Finished]);
    }

    #[test]
    fn cancel_before_maintenance_never_opens_a_session() {
        let (c, mut r) = setup();
        let h = c
            .play_event_with("music", PlayOptions::new().with_volume(0.))
            .unwrap();
        render(&mut r);
        c.set_voice_volume(h, 1.).unwrap();
        render(&mut r);
        c.set_voice_volume(h, 0.).unwrap();
        render(&mut r);
        c.maintain();
        assert_eq!(c.stream_usage(), (0, 0));
        c.stop(h).unwrap();
        render(&mut r);
        c.maintain();
        assert_eq!(events(&c, h), [Started, Virtualized, Finished]);
        assert!(c.seek_voice(h, 0.).is_err());
    }

    #[test]
    fn missing_file_on_restore_fails_once_and_releases_the_permit() {
        let (c, mut r) = setup();
        let path = std::env::temp_dir().join(format!("kokoro-virtual-{}.wav", std::process::id()));
        std::fs::write(&path, wav_constant_segments(&[(8192, 0.5)])).unwrap();
        let id = c.load_asset_file_streaming(&path).unwrap();
        c.register_event(
            EventDefinition::new("file", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop),
        )
        .unwrap();
        let h = c.play_event("file").unwrap();
        render(&mut r);
        let blocker = c.play_event("blocker").unwrap();
        render(&mut r);
        closed(&c);
        std::fs::remove_file(path).unwrap();
        c.stop_immediately(blocker).unwrap();
        render(&mut r);
        ready(&c);
        assert_eq!(render(&mut r), 0.);
        closed(&c);
        assert_eq!(
            events(&c, h),
            [Started, Virtualized, StreamFailed, Finished]
        );
        assert_eq!(c.stats().active_voices, 0);
    }

    #[test]
    fn elapsed_restore_aligns_the_prefilled_audio_to_the_live_cursor() {
        let (c, mut r) = setup();
        let id = c
            .load_asset_bytes_streaming(
                "elapsed",
                &wav_constant_segments(&[(512, 0.25), (4096, 0.75)]),
                Some("wav"),
            )
            .unwrap();
        c.register_event(
            EventDefinition::new("elapsed", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_on_realize(kokoro_engine::RealizePolicy::PlayFromElapsedTime),
        )
        .unwrap();
        let h = c.play_event("elapsed").unwrap();
        r.render_block(4);
        c.virtualize_voice(h).unwrap();
        r.render_block(4);
        closed(&c);
        c.realize_voice(h).unwrap();
        for _ in 0..3 {
            r.render_block(256);
        }
        ready(&c);
        assert!((render(&mut r) - 0.75).abs() < 0.01);
        assert_eq!(events(&c, h), [Started, Virtualized, Realized]);
    }

    #[test]
    fn finite_virtual_stream_expires_while_a_future_play_holds_the_permit() {
        use kokoro_engine::{RealizePolicy, VoicePolicy};
        for policy in [
            RealizePolicy::Restart,
            RealizePolicy::Resume,
            RealizePolicy::PlayFromElapsedTime,
        ] {
            let (c, mut r) = setup();
            let id = c
                .load_asset_bytes_streaming("finite", &wav_bytes(1, 2400, 220., 0.5), Some("wav"))
                .unwrap();
            let mut e = EventDefinition::new("finite", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_below_threshold(VoicePolicy::Virtualize)
                .with_on_realize(policy);
            let expires = if policy == RealizePolicy::PlayFromElapsedTime {
                2400
            } else {
                e.max_virtual_ms = Some(10.);
                480
            };
            c.register_event(e).unwrap();
            let h = c
                .play_event_with("finite", PlayOptions::new().with_volume(0.))
                .unwrap();
            r.render_block(64);
            closed(&c);
            let future = c.schedule_event("music", 480000).unwrap();
            c.set_voice_volume(h, 1.).unwrap();
            c.realize_voice(h).unwrap();
            for _ in 0..48 {
                r.render_block(64);
                c.maintain();
            }
            let end: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
                .filter(|ev| ev.handle == h && ev.kind == Finished)
                .map(|ev| ev.sample_position)
                .collect();
            assert_eq!(end, [expires], "{policy:?}");
            assert_eq!(c.voice_management_diagnostics().preparing_streams, 0);
            c.stop_immediately(future).unwrap();
            r.render_block(64);
            closed(&c);
            assert_eq!(render(&mut r), 0.);
            assert!(events(&c, h).is_empty());
        }
    }

    #[test]
    fn streaming_restart_and_play_from_elapsed_follow_policy() {
        use kokoro_engine::RealizePolicy;
        fn restored_sample(policy: RealizePolicy) -> f32 {
            let (c, mut r) = create_engine_with_voice_management(
                EngineConfig::new(audio_config()).with_max_voices(1),
                VoiceManagementConfig::new(3),
            )
            .unwrap();
            c.configure_streams_with_bandwidth(1, 4_800_000).unwrap();
            let id = c
                .load_asset_bytes_streaming(
                    "policy",
                    &wav_constant_segments(&[(2_400, 0.25), (2_400, 0.75), (2_400, 0.5)]),
                    Some("wav"),
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("policy", BusId::MASTER)
                    .with_clip(
                        ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(0, Some(4_800)),
                    )
                    .with_loop_mode(LoopMode::Loop)
                    .with_on_realize(policy)
                    .with_priority(10),
            )
            .unwrap();
            let blocker_asset = c
                .register_asset_buffer(
                    None,
                    AudioBuffer::from_planar(1, 256, vec![0.5; 256]),
                    48000,
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("blocker", BusId::MASTER)
                    .with_clip(ClipDefinition::new(c.asset(blocker_asset).unwrap()))
                    .with_loop_mode(LoopMode::Loop)
                    .with_priority(200),
            )
            .unwrap();
            c.play_event("policy").unwrap();
            render(&mut r);
            let blocker = c.play_event("blocker").unwrap();
            render(&mut r);
            for _ in 0..9 {
                render(&mut r);
            }
            assert_eq!(c.stats().virtual_voices, 1);
            c.stop_immediately(blocker).unwrap();
            render(&mut r);
            ready(&c);
            render(&mut r)
        }
        let restarted = restored_sample(RealizePolicy::Restart);
        assert!((restarted - 0.25).abs() < 0.02, "restarted {restarted}");
        let elapsed = restored_sample(RealizePolicy::PlayFromElapsedTime);
        assert!((elapsed - 0.75).abs() < 0.02, "elapsed {elapsed}");
    }

    #[test]
    fn loop_seek_wrap_and_resume_keep_one_cursor() {
        let (c, mut r) = setup();
        let h = c.play_event("music").unwrap();
        render(&mut r);
        // First pass ends at 6144. Frame 6144 + 2400 wraps to 2912,
        // which lies in the 0.5 segment, not the loop's 0.75 intro.
        for target in [6144, 8544, 8544 + 5632 * 2] {
            c.seek_voice(h, target as f32 / 48000.).unwrap();
            render(&mut r);
            ready(&c);
            let expected = if target == 6144 { 0.75 } else { 0.5 };
            assert!((render(&mut r) - expected).abs() < 0.001, "seek {target}");
            c.virtualize_voice(h).unwrap();
            render(&mut r);
            closed(&c);
            c.realize_voice(h).unwrap();
            render(&mut r);
            ready(&c);
            assert!((render(&mut r) - expected).abs() < 0.001, "resume {target}");
        }
        c.stop_immediately(h).unwrap();
        render(&mut r);
        c.seek_voice(h, 0.).unwrap(); // already queued work may become a no-op
        render(&mut r);
        closed(&c);
        assert!(matches!(
            c.seek_voice(h, 0.),
            Err(EngineError::InvalidValue(_))
        ));
    }

    #[test]
    fn mixed_auto_resolves_against_selected_clip() {
        let (c, mut r) = setup();
        let pcm = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, 1024, [vec![0.25; 256], vec![0.75; 768]].concat()),
                48000,
            )
            .unwrap();
        let stream = c.asset(c.asset_id("music").unwrap()).unwrap();
        c.register_event(
            EventDefinition::new("mixed", BusId::MASTER)
                .with_loop_mode(LoopMode::Loop)
                .with_selection(SelectionMode::Sequential)
                .with_clip(ClipDefinition::new(c.asset(pcm).unwrap()))
                .with_clip(ClipDefinition::new(stream)),
        )
        .unwrap();
        let h = c.play_event("mixed").unwrap();
        render(&mut r);
        c.virtualize_voice(h).unwrap();
        render(&mut r);
        c.realize_voice(h).unwrap();
        assert!((render(&mut r) - 0.25).abs() < 0.001);
    }

    #[test]
    fn restart_policy_preserves_explicit_seek_for_active_and_virtual_voices() {
        use kokoro_engine::RealizePolicy;

        fn setup_restart() -> (EngineControl, EngineRenderer) {
            let (c, r) = create_engine_with_voice_management(
                EngineConfig::new(audio_config()).with_max_voices(1),
                VoiceManagementConfig::new(3),
            )
            .unwrap();
            c.configure_streams_with_bandwidth(1, 4_800_000).unwrap();
            let id = c
                .load_asset_bytes_streaming(
                    "restart",
                    &wav_constant_segments(&[(512, 0.25), (2048, 0.75), (4096, 0.5)]),
                    Some("wav"),
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("restart", BusId::MASTER)
                    .with_clip(
                        ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(512, Some(6144)),
                    )
                    .with_loop_mode(LoopMode::Loop)
                    .with_on_realize(RealizePolicy::Restart)
                    .with_priority(10),
            )
            .unwrap();
            (c, r)
        }

        let (c, mut r) = setup_restart();
        let h = c.play_event("restart").unwrap();
        render(&mut r);
        assert!((render(&mut r) - 0.25).abs() < 0.001);
        c.seek_voice(h, 0.08).unwrap();
        assert_eq!(render(&mut r), 0.);
        ready(&c);
        let active = render(&mut r);
        assert!(
            (active - 0.5).abs() < 0.001,
            "active Restart seek lost target: {active}"
        );
        c.stop_immediately(h).unwrap();
        render(&mut r);
        closed(&c);

        let (c, mut r) = setup_restart();
        let h = c
            .play_event_with("restart", PlayOptions::new().with_volume(0.))
            .unwrap();
        assert_eq!(render(&mut r), 0.);
        assert_eq!(c.stream_usage(), (0, 0));
        c.seek_voice(h, 0.08).unwrap();
        render(&mut r);
        closed(&c);
        c.set_voice_volume(h, 1.).unwrap();
        render(&mut r);
        ready(&c);
        let virtual_first = render(&mut r);
        assert!(
            (virtual_first - 0.5).abs() < 0.001,
            "virtual Restart seek lost target: {virtual_first}"
        );
        let virtual_next = render(&mut r);
        assert!(
            (virtual_next - 0.5).abs() < 0.001,
            "virtual Restart seek cursor drifted: {virtual_next}"
        );
        c.stop_immediately(h).unwrap();
        render(&mut r);
        closed(&c);
    }

    #[test]
    fn trace_distinguishes_a_future_schedule_from_due_stream_wait_and_recovery() {
        let (c, mut r) = setup();
        c.set_playback_diagnostics(true);
        let actor = c.create_audio_object().unwrap();
        let ticket = c
            .schedule_instance(
                "music",
                actor,
                Default::default(),
                37,
                kokoro_engine::LatePolicy::PlayImmediately,
            )
            .unwrap();
        c.seek_voice(ticket.voice, 0.08).unwrap();
        r.render_block(32);
        assert_eq!(events(&c, ticket.voice), [Scheduled]);
        // Deliberately defer maintain() so no ready reply can race the wait.
        r.render_block(32);
        r.render_block(32);
        let wait = c.poll_voice_trace().unwrap();
        assert_eq!(
            (wait.event.kind, wait.event.sample_position),
            (StreamWaiting, 37)
        );
        assert_eq!(wait.instance, Some(ticket.id));
        assert!(c.poll_voice_trace().is_none());
        ready(&c);
        r.render_block(32);
        for kind in [StreamReady, Started] {
            let row = c.poll_voice_trace().unwrap();
            assert_eq!(row.event.kind, kind);
            assert_eq!(row.requested_sample, Some(37));
            assert_eq!(row.event.sample_position, 96);
            assert_eq!(row.object, Some(actor));
        }
        c.stop_immediately(ticket.voice).unwrap();
        r.render_block(1);
        closed(&c);
    }

    #[test]
    fn scheduled_stream_seek_prefills_and_starts_at_target() {
        let (c, mut r) = setup();
        let h = c.schedule_event("music", 512).unwrap();
        render(&mut r);
        c.seek_voice(h, 0.08).unwrap();
        render(&mut r);
        ready(&c);
        let sample = render(&mut r);
        assert!(
            (sample - 0.5).abs() < 0.001,
            "scheduled stream seek did not start at target: {sample}"
        );
        assert_eq!(c.stats().scheduled_voices, 0);
        c.stop_immediately(h).unwrap();
        render(&mut r);
        closed(&c);
    }

    #[test]
    fn awaiting_prefill_instance_seek_prefills_and_starts_at_target() {
        use kokoro_engine::{EventParameters, RealizePolicy};

        let (c, mut r) = create_engine_with_voice_management(
            EngineConfig::new(audio_config()).with_max_voices(1),
            VoiceManagementConfig::new(3),
        )
        .unwrap();
        c.configure_streams_with_bandwidth(1, 12_000).unwrap();
        let id = c
            .load_asset_bytes_streaming(
                "instance",
                &wav_constant_segments(&[(512, 0.25), (2048, 0.75), (4096, 0.5)]),
                Some("wav"),
            )
            .unwrap();
        c.register_event(
            EventDefinition::new("instance", BusId::MASTER)
                .with_clip(
                    ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(512, Some(6144)),
                )
                .with_loop_mode(LoopMode::Loop)
                .with_on_realize(RealizePolicy::Restart),
        )
        .unwrap();
        let object = c.create_audio_object().unwrap();
        let ticket = c
            .post_event("instance", object, EventParameters::default())
            .unwrap();
        assert_eq!(render(&mut r), 0.);
        assert_eq!(c.stats().scheduled_voices, 1);
        c.seek_voice(ticket.voice, 0.08).unwrap();
        render(&mut r);
        ready(&c);
        let sample = render(&mut r);
        assert!(
            (sample - 0.5).abs() < 0.001,
            "preparing instance seek did not start at target: {sample}"
        );
        assert_eq!(c.stats().scheduled_voices, 0);
        c.stop_immediately(ticket.voice).unwrap();
        render(&mut r);
        closed(&c);
    }

    #[test]
    fn queued_ready_loses_to_stop_seek_and_new_blocker() {
        for action in ["stop", "seek", "blocker", "pause"] {
            let (c, mut r) = setup();
            let blocker = c.play_event("blocker").unwrap();
            let h = c.play_event("music").unwrap();
            render(&mut r);
            closed(&c);
            c.stop_immediately(blocker).unwrap();
            render(&mut r);
            ready(&c);
            match action {
                "stop" => c.stop_with_fade(h, 100.).unwrap(),
                "seek" => c.seek_voice(h, 0.08).unwrap(),
                "pause" => c.pause(h).unwrap(),
                _ => {
                    c.play_event("blocker").unwrap();
                }
            }
            assert_eq!(render(&mut r), 0.);
            assert!(!events(&c, h).contains(&Realized));
            if action == "seek" {
                ready(&c);
                assert!((render(&mut r) - 0.5).abs() < 0.001);
                assert_eq!(events(&c, h), [Realized]);
            } else {
                closed(&c);
            }
            c.stop_all_with_fade(0.).unwrap();
            assert_eq!(render(&mut r), 0.);
            closed(&c);
            assert!(c.seek_voice(h, 0.).is_err());
            assert_eq!(c.stats().active_voices, 0);
        }
    }
}

#[test]
fn streaming_voice_seek_restarts_at_position() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_constant_segments(&[(48_000, 0.25), (48_000, 0.75)]);
    let asset_id = control
        .load_asset_bytes_streaming("stream_seek.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Seek", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Once)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Seek").unwrap();

    let mut out = AudioBuffer::new(2, 256);
    renderer.render_planar(&mut out);
    assert!((out.sample(0, 32) - 0.25).abs() < 0.02);

    control.seek_voice(handle, 1.0).unwrap();
    renderer.render_planar(&mut out);
    assert!(
        (out.sample(0, 32) - 0.75).abs() < 0.02,
        "expected 0.75 after seek, got {}",
        out.sample(0, 32)
    );

    control.seek_voice(handle, 0.0).unwrap();
    renderer.render_planar(&mut out);
    assert!(
        (out.sample(0, 32) - 0.25).abs() < 0.02,
        "expected 0.25 after seek back, got {}",
        out.sample(0, 32)
    );

    assert!(matches!(
        control.seek_voice(handle, -1.0),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.seek_voice(VoiceHandle(99_999), 0.0),
        Err(EngineError::InvalidValue(_))
    ));

    control.stop_immediately(handle).unwrap();
    renderer.render_planar(&mut out);
    control.maintain();
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.dropped_commands, 0);
}

#[test]
fn load_mode_switches_streaming_or_decoded() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 480, 440.0, 0.5);
    let decoded = control
        .load_asset_bytes_with_mode(
            "mode_decoded.wav",
            &bytes,
            Some("wav"),
            kokoro_engine::LoadMode::DecompressOnLoad,
        )
        .unwrap();
    let streamed = control
        .load_asset_bytes_with_mode(
            "mode_streamed.wav",
            &bytes,
            Some("wav"),
            kokoro_engine::LoadMode::Streaming,
        )
        .unwrap();
    assert!(!control.asset(decoded).unwrap().is_streaming());
    assert!(control.asset(streamed).unwrap().is_streaming());
}

#[test]
fn fast_stream_releases_slot_on_last_sample() {
    let (c, mut r) = create_engine(EngineConfig::new(audio_config()).with_max_voices(1)).unwrap();
    let id = c
        .load_asset_bytes_streaming("short", &wav_constant_segments(&[(4, 0.5)]), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("short", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_pitch(2.0),
    )
    .unwrap();
    c.play_event("short").unwrap();
    r.render_block(2);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn paused_stream_can_seek_resume_and_stop_without_a_stuck_worker() {
    let (c, mut r) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let id = c
        .load_asset_bytes_streaming("loop", &wav_constant_segments(&[(4800, 0.5)]), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("loop", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let h = c.play_event("loop").unwrap();
    c.pause(h).unwrap();
    c.seek_voice(h, 0.01).unwrap();
    let mut output = [1.0; 128];
    r.render_interleaved(&mut output);
    assert_eq!(output, [0.0; 128]);
    c.maintain();
    c.resume(h).unwrap();
    r.render_interleaved(&mut output);
    assert!(output[0] > 0.49);
    c.pause(h).unwrap();
    c.stop(h).unwrap();
    r.render_block(32);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn failed_stream_open_does_not_skip_sequential_clip() {
    let (c, _r) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let path = std::env::temp_dir().join(format!("kokoro-reopen-{}.wav", std::process::id()));
    std::fs::write(&path, wav_constant_segments(&[(8, 0.5)])).unwrap();
    let first = c.load_asset_file_streaming(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let second = c
        .register_asset_buffer(None, AudioBuffer::new(1, 8), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("seq", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(first).unwrap()))
            .with_clip(ClipDefinition::new(c.asset(second).unwrap()))
            .with_selection(SelectionMode::Sequential),
    )
    .unwrap();
    for _ in 0..2 {
        assert!(matches!(c.play_event("seq"), Err(EngineError::Stream(_))));
    }
}

#[test]
fn streaming_tail_receives_silence_after_eof() {
    let bytes = wav_constant_segments(&[(1, 0.5)]);
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let id = control
        .load_asset_bytes_streaming("tail", &bytes, Some("wav"))
        .unwrap();
    control
        .register_event(
            EventDefinition::new("tail", BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(id).unwrap()))
                .with_fades(0.0, 0.0),
        )
        .unwrap();
    let voice = control.play_event("tail").unwrap();
    control
        .add_voice_effect(
            voice,
            Box::new(kokoro_dsp::Delay::with_max_delay(1.0, 0.0, 1.0, 1.0)),
        )
        .unwrap();
    let mut output = vec![0.0; 128 * 2];
    for chunk in output.chunks_mut(16 * 2) {
        renderer.render_interleaved(chunk);
    }
    assert!((output[48 * 2] - 0.5).abs() < 1e-4);
    assert_eq!(
        output.iter().filter(|sample| sample.abs() > 1e-5).count(),
        2
    );
    assert_eq!(control.stats().active_voices, 0);
}

#[test]
fn concurrent_seek_maintenance_and_rendering_leave_no_stale_voice_mapping() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_constant_segments(&[(4800, 0.25)]);
    let id = control
        .load_asset_bytes_streaming("concurrent", &bytes, Some("wav"))
        .unwrap();
    control
        .register_event(
            EventDefinition::new("concurrent", BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop),
        )
        .unwrap();
    let voice = control.play_event("concurrent").unwrap();
    let running = Arc::new(AtomicBool::new(true));
    std::thread::scope(|scope| {
        let render_running = running.clone();
        let control_ref = &control;
        scope.spawn(move || {
            let mut pcm = [0.0; 512];
            while render_running.load(Ordering::Acquire) {
                renderer.render_interleaved(&mut pcm);
                control_ref.maintain();
                std::thread::yield_now();
            }
            control_ref.stop_immediately(voice).unwrap();
            renderer.render_interleaved(&mut pcm);
            control_ref.maintain();
        });
        let seeks = (0..12).try_for_each(|_| control.seek_voice(voice, 0.01));
        running.store(false, Ordering::Release);
        seeks.unwrap();
    });
    assert!(control.seek_voice(voice, 0.0).is_err());
    assert_eq!(control.stats().active_voices, 0);
}
