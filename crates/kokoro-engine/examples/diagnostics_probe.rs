//! Reproducible offline callback comparison. Only render_interleaved is timed.
use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use std::time::Instant;

const VOICES: usize = 32;
const BLOCK: usize = 256;
const WARMUP: usize = 47;
const BLOCKS: usize = 938;

fn main() -> Result<(), EngineError> {
    println!(
        "mode,p99_us,peak_us,late,blocks,trace_payload_bytes,source_basic,source_detail,game,subscriber_basic,subscriber_detail"
    );
    let mut baseline = None;
    for (mode, level, detailed, stalled) in [
        ("off", 0, false, false),
        ("default", 2, false, false),
        ("detailed", 5, true, false),
        ("stalled", 5, true, true),
    ] {
        let mut audio = AudioConfig::stereo_48k();
        audio.max_block_size = BLOCK;
        let config = EngineConfig {
            log_filter: LogFilter::new(level, LogFilter::ALL).unwrap(),
            ..EngineConfig::new(audio)
                .with_max_voices(VOICES)
                .with_max_commands(128)
        };
        let (c, mut r) = create_engine(config)?;
        c.set_playback_diagnostics(detailed);
        let sub = detailed.then(|| c.subscribe_trace(128)).transpose()?;
        let asset = c.register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, BLOCK * 16, vec![0.01; BLOCK * 16]),
            48000,
        )?;
        c.register_event(
            EventDefinition::new("pulse", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
        )?;
        let mut pcm = [0.; BLOCK * 2];
        let mut times = Vec::with_capacity(BLOCKS);
        let mut checksum = 0u64;
        for i in 0..WARMUP + BLOCKS {
            if i % 16 == 0 {
                for _ in 0..VOICES {
                    c.play_event("pulse")?;
                }
            }
            if i % 8 == 0 {
                c.set_bus_mute(BusId::MASTER, i % 16 != 0)?;
            }
            let start = Instant::now();
            r.render_interleaved(&mut pcm);
            let nanos = start.elapsed().as_nanos();
            if i >= WARMUP {
                times.push(nanos);
            }
            for sample in pcm {
                checksum = checksum
                    .wrapping_mul(31)
                    .wrapping_add(u64::from(sample.to_bits()));
            }
            c.maintain();
            c.dispatch_traces(512);
            while c.poll_voice_trace().is_some() {}
            if let Some(id) = sub
                && !stalled
            {
                let _ = c.read_trace(id, 512);
            }
            let _ = c.read_logs(32);
        }
        assert_eq!(c.stats().dropped_commands, 0);
        assert_eq!(c.stats().rejected_plays, 0);
        assert_eq!(*baseline.get_or_insert(checksum), checksum);
        let g = c.trace_stats(0).unwrap();
        let s = sub.and_then(|id| c.trace_stats(id)).unwrap_or_default();
        let d = c.diagnostic_stats();
        let bytes = (2 * (g.capacity + g.detail_capacity) + s.capacity + s.detail_capacity)
            * size_of::<VoiceTrace>();
        times.sort_unstable();
        let late = times
            .iter()
            .filter(|&&ns| ns * 48000 > BLOCK as u128 * 1_000_000_000)
            .count();
        println!(
            "{mode},{:.2},{:.2},{late},{BLOCKS},{bytes},{},{},{},{},{}",
            times[(BLOCKS * 99).div_ceil(100) - 1] as f64 / 1000.,
            times[BLOCKS - 1] as f64 / 1000.,
            d.dropped_notifications,
            d.dropped_details,
            g.dropped + g.dropped_details,
            s.dropped,
            s.dropped_details
        );
        c.stop_all_with_fade(0.)?;
        r.render_interleaved(&mut pcm);
        c.maintain();
        assert_eq!(c.stats().active_voices, 0);
    }
    Ok(())
}
