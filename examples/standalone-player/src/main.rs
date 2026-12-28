use std::time::{Duration, Instant};

use kokoro::backend::{CpalBackend, CpalStream};
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let soak_seconds = parse_soak_seconds(&args)?;

    // Match the engine format to the default output device.
    let audio = CpalBackend::default_output_audio_config()?;
    println!(
        "Output device format: {} Hz, {} ch",
        audio.sample_rate, audio.channels
    );

    let config = EngineConfig::new(audio).with_max_voices(32);
    let (control, renderer) = create_engine(config)?;

    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let asset_id = control.load_asset_file(fixture)?;
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("SFX.Tone", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(5.0, 20.0);
    control.register_event(event)?;
    control.add_bus_effect(BusId::MASTER, Box::new(Limiter::new(0.95)))?;

    // Move the renderer into the CPAL audio callback.
    let stream = CpalBackend::start(renderer)?;

    if let Some(seconds) = soak_seconds {
        run_stream_soak(&control, &stream, seconds, audio)?;
        drop(stream);
        return Ok(());
    }

    control.play_event("SFX.Tone")?;
    control.play_event_with(
        "SFX.Tone",
        PlayOptions::new().with_volume(0.5).with_pitch(1.5),
    )?;

    std::thread::sleep(Duration::from_millis(1_200));
    let stats = control.stats();
    println!("Stats: {stats:?}");

    control.stop_all()?;
    std::thread::sleep(Duration::from_millis(200));
    drop(stream);
    println!("Done.");
    Ok(())
}

fn parse_soak_seconds(args: &[String]) -> Result<Option<f64>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    if args.len() == 2 && args[0] == "--soak-seconds" {
        let value: f64 = args[1]
            .parse()
            .map_err(|_| format!("invalid --soak-seconds '{}'", args[1]))?;
        if !value.is_finite() || value <= 0.0 {
            return Err("--soak-seconds must be finite and > 0".into());
        }
        return Ok(Some(value));
    }
    Err("usage: standalone-player [--soak-seconds <seconds>]".into())
}

fn run_stream_soak(
    control: &EngineControl,
    stream: &CpalStream,
    seconds: f64,
    audio: AudioConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.ogg"
    );
    let asset_id = control.load_asset_file_streaming(fixture)?;
    let asset = control.asset(asset_id).unwrap();
    let loop_start = audio.sample_rate as u64 / 10;
    let loop_end = audio.sample_rate as u64 / 2;
    let event = EventDefinition::new("Soak.Stream", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset).with_loop_region(loop_start, Some(loop_end)))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(5.0, 20.0);
    control.register_event(event)?;
    let handle = control.play_event("Soak.Stream")?;

    let started = Instant::now();
    let duration = Duration::from_secs_f64(seconds);
    let mut last_tick = Duration::ZERO;
    let mut failures = Vec::new();
    let mut last_signal = Duration::ZERO;
    let mut longest_silence = Duration::ZERO;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        control.maintain();
        let elapsed = started.elapsed();
        let stats = control.stats();
        longest_silence = longest_silence.max(elapsed.saturating_sub(last_signal));
        if stats.master_peak.is_finite() && stats.master_peak > 1e-5 {
            last_signal = elapsed;
        }
        while let Some(event) = control.poll_voice_event() {
            if event.handle == handle
                && matches!(
                    event.kind,
                    VoiceEventKind::Finished
                        | VoiceEventKind::StreamFailed
                        | VoiceEventKind::Rejected
                        | VoiceEventKind::Stolen
                        | VoiceEventKind::Cancelled
                )
            {
                failures.push(format!("loop ended before stop: {event:?}"));
            }
        }
        if elapsed >= duration {
            break;
        }
        if elapsed.saturating_sub(last_tick) >= Duration::from_secs(10) {
            last_tick = elapsed;
            println!(
                "[soak] {:.0}s audio={:.1}s underruns={} dropped={} errors={} active={}",
                elapsed.as_secs_f64(),
                stats.audio_time_seconds,
                stats.stream_underruns,
                stats.dropped_commands,
                stream.error_count(),
                stats.active_voices
            );
        }
    }

    let stats = control.stats();
    if stats.active_voices != 1
        || stats.total_plays != 1
        || stats.completed_voices != 0
        || stats.rejected_plays != 0
    {
        failures.push(format!("unexpected loop state before stop: {stats:?}"));
    }
    if last_signal.is_zero() || longest_silence > Duration::from_secs(1) {
        failures.push(format!(
            "missing test tone; longest gap {longest_silence:?}"
        ));
    }
    control.stop_immediately(handle)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        control.maintain();
        if control.stats().active_voices == 0 && control.stream_usage() == (0, 0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let final_stats = control.stats();
    println!("Soak final: {final_stats:?}");

    let expected_audio = seconds * 0.95;
    if final_stats.active_voices != 0
        || final_stats.completed_voices != 1
        || control.stream_usage() != (0, 0)
    {
        failures.push(format!(
            "loop did not drain; stream usage={:?}",
            control.stream_usage()
        ));
    }
    if final_stats.dropped_notifications != 0
        || std::iter::from_fn(|| control.poll_voice_event())
            .any(|e| e.kind == VoiceEventKind::StreamFailed)
    {
        failures.push("lost notifications or stream failed during shutdown".into());
    }
    if final_stats.stream_underruns != 0 {
        failures.push(format!("stream_underruns={}", final_stats.stream_underruns));
    }
    if final_stats.dropped_commands != 0 {
        failures.push(format!("dropped_commands={}", final_stats.dropped_commands));
    }
    if stream.error_count() != 0 {
        failures.push(format!("backend_errors={}", stream.error_count()));
    }
    if stats.audio_time_seconds < expected_audio {
        failures.push(format!(
            "audio_time_seconds={:.2} < {:.2}",
            stats.audio_time_seconds, expected_audio
        ));
    }
    if failures.is_empty() {
        println!(
            "[SOAK] RESULT: PASS ({:.1}s realtime streaming, {:.1}s audio, underruns=0, dropped=0)",
            seconds, stats.audio_time_seconds
        );
        Ok(())
    } else {
        Err(format!("[SOAK] RESULT: FAIL ({})", failures.join(", ")).into())
    }
}
