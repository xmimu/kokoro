//! Single-asset or batch preflight and offline playback trace. No device is opened.
#[path = "audio_check/batch.rs"]
mod batch;
use kokoro::prelude::*;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "audio_check FILE [--stream] [--loop START END] [--pitch RATE] [--bandwidth FRAMES_PER_SECOND] [--trace | --trace-jsonl FILE]\naudio_check --batch MANIFEST.json";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    if path == "--help" {
        println!("{USAGE}\nLoop coordinates use 48 kHz output frames, end exclusive.");
        return ExitCode::SUCCESS;
    }
    if path == "--batch" {
        if let Some(file) = args.next()
            && args.next().is_none()
        {
            return batch::run(Path::new(&file));
        }
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }
    match check(Path::new(&path), args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("event=Inspect clip=0 asset={path}: {err}");
            ExitCode::FAILURE
        }
    }
}

fn check(
    path: &Path,
    mut args: impl Iterator<Item = String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut mode = LoadMode::DecompressOnLoad;
    let mut region = None;
    let mut pitch = 1.0_f32;
    let mut bandwidth = None;
    let mut trace = false;
    let mut export = None;
    while let Some(option) = args.next() {
        match option.as_str() {
            "--stream" => mode = LoadMode::Streaming,
            "--loop" => {
                region = Some((
                    args.next().ok_or(USAGE)?.parse::<u64>()?,
                    args.next().ok_or(USAGE)?.parse::<u64>()?,
                ))
            }
            "--pitch" => pitch = args.next().ok_or(USAGE)?.parse()?,
            "--bandwidth" => bandwidth = Some(args.next().ok_or(USAGE)?.parse::<u64>()?),
            "--trace" => trace = true,
            "--trace-jsonl" => {
                trace = true;
                export = Some(args.next().ok_or(USAGE)?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let config = EngineConfig::new(AudioConfig::stereo_48k()).with_max_voices(1);
    let rate = config.audio.sample_rate;
    let (c, mut r) = create_engine_with_voice_management(config, VoiceManagementConfig::new(2))?;
    let id = c.load_asset_file_with_mode(path, mode).map_err(|e| {
        c.read_logs(1)
            .first()
            .map_or_else(|| e.to_string(), ToString::to_string)
    })?;
    let asset = c.asset(id).ok_or("missing asset")?;
    let frames = asset.frames();
    let mut clip = ClipDefinition::new(asset);
    let mut event = EventDefinition::new("Inspect", BusId::MASTER).with_pitch(pitch);
    if let Some((start, end)) = region {
        clip = clip.with_loop_region(start, Some(end));
        event = event.with_loop_mode(LoopMode::Loop);
    }
    let mut bank = c.begin_bank_update();
    bank.add_event(event.with_clip(clip))?;
    c.validate_bank_update(&bank).map_err(|e| {
        let error = c
            .read_logs(1)
            .first()
            .map_or_else(|| e.to_string(), ToString::to_string);
        format!("frames={frames} loop={region:?}: {error}")
    })?;
    if let Some(cap) = bandwidth {
        if mode != LoadMode::Streaming {
            return Err("--bandwidth requires --stream".into());
        }
        let demand = stream_rate(rate, pitch);
        if cap < demand {
            return Err(format!(
                "bandwidth={cap}: allow at least {demand} frames/s for one stream at this pitch"
            )
            .into());
        }
        c.configure_streams_with_bandwidth(1, cap)?;
    }
    println!(
        "valid event=Inspect asset={} frames={frames} sample_rate={rate} mode={mode:?} loop={region:?}",
        path.display()
    );
    if trace {
        let mut out = export.map(std::fs::File::create_new).transpose()?;
        c.set_playback_diagnostics(true);
        c.commit_bank_update(bank)?;
        let actor = c.create_audio_object()?;
        let ticket =
            c.schedule_instance("Inspect", actor, Default::default(), 37, LatePolicy::Skip)?;
        let audio = kokoro::backend::render_offline_with_logic(&c, &mut r, 1024);
        while let Some(row) = c.poll_voice_trace() {
            if let Some(file) = &mut out {
                row.write_json_line(file)?;
            } else {
                println!("{row:?}");
            }
        }
        println!(
            "state={:?} peak={} master={:?} stream_usage={:?} dropped_notifications={}",
            ticket.state(),
            audio.peak(),
            c.bus_meter(BusId::MASTER),
            c.stream_usage(),
            c.stats().dropped_notifications
        );
        if ticket.state() == InstanceState::Rejected {
            return Err(format!("playback rejected: {:?}", ticket.reject_reason()).into());
        }
    }
    Ok(())
}

fn stream_rate(rate: u32, pitch: f32) -> u64 {
    (f64::from(rate) * f64::from(pitch.clamp(0.01, 16.))).ceil() as u64
}
