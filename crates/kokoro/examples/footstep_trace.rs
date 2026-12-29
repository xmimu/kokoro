//! Reproduce two simultaneous footsteps. Only the first reaches the master.
use kokoro::prelude::*;
use std::{error::Error, io::Write, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let case = std::env::args()
        .nth(1)
        .ok_or("footstep_trace conditions|reject|virtual|stream|mute")?;
    reproduce(&case, std::io::stdout().lock())
}

fn reproduce(case: &str, mut out: impl Write) -> Result<(), Box<dyn Error>> {
    let config = EngineConfig::default().with_max_voices(if case == "virtual" { 1 } else { 2 });
    let (c, mut r) = create_engine_with_voice_management(config, VoiceManagementConfig::new(2))?;
    c.set_playback_diagnostics(true);
    let pcm = c.register_asset_buffer(
        Some("stone".into()),
        AudioBuffer::from_planar(1, 512, vec![0.25; 512]),
        48000,
    )?;
    let mut step = EventDefinition::new("Footstep", BusId::MASTER)
        .with_clip(ClipDefinition::new(c.asset(pcm).unwrap()).with_switch("floor", "stone"));
    let a = c.create_audio_object()?;
    let b = c.create_audio_object()?;
    c.set_object_switch(a, "floor", "stone")?;
    c.set_object_switch(b, "floor", "stone")?;
    let mut options = PlayOptions::new().with_priority(1);
    match case {
        "conditions" => c.set_object_switch(b, "floor", "sand")?,
        "reject" => step = step.with_concurrency(1, ConcurrencyMode::Reject),
        "virtual" => step = step.with_over_limit(VoicePolicy::Virtualize),
        "stream" => {
            // Keep the initial 1024-frame burst below the 2048-frame prefill.
            c.configure_streams_with_bandwidth(1, 1)?;
            let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/tone_440_1s.wav");
            let id = c.load_asset_file_streaming(file)?;
            step.add_clip(ClipDefinition::new(c.asset(id).unwrap()).with_switch("floor", "wood"));
            c.set_object_switch(b, "floor", "wood")?;
        }
        "mute" => {
            let bus = c.create_bus("SFX", None)?;
            c.set_bus_mute(bus, true)?;
            options = options.on_bus(bus);
            step = step.with_below_threshold(VoicePolicy::ContinueToPlay);
        }
        _ => return Err("expected conditions, reject, virtual, stream or mute".into()),
    }
    c.register_event(step)?;
    let schedule = |actor, parameters| {
        c.schedule_instance(
            "Footstep",
            actor,
            parameters,
            37,
            LatePolicy::PlayImmediately,
        )
    };
    let first = schedule(a, Default::default())?;
    let second = schedule(b, EventParameters::default().with_options(options))?;
    // Use realtime semantics without a device. Offline prefill would hide the wait.
    let mut samples = [0.; 256];
    r.render_interleaved(&mut samples[..128]);
    r.render_interleaved(&mut samples[128..]);
    assert!(samples[..74].iter().all(|&v| v == 0.));
    assert!(samples[74..].iter().all(|&v| v == 0.25));
    assert_eq!(first.state(), InstanceState::Playing);
    while let Some(row) = c.poll_voice_trace() {
        row.write_json_line(&mut out)?;
    }
    eprintln!(
        "first={:?} second={:?} dropped={}",
        first.state(),
        second.state(),
        c.stats().dropped_notifications
    );
    Ok(())
}

#[test]
fn same_frame_trace_explains_the_missing_footstep() {
    use serde_json::Value;
    for (case, kind, reason, transition) in [
        ("conditions", "Rejected", Some("Conditions"), None),
        ("reject", "Rejected", Some("Concurrency"), None),
        ("virtual", "Virtualized", None, Some("OverLimit")),
        ("stream", "StreamWaiting", None, None),
        ("mute", "RouteMuted", None, None),
    ] {
        let mut out = Vec::new();
        reproduce(case, &mut out).unwrap();
        let rows: Vec<Value> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let first = rows.iter().find(|r| r["kind"] == "Started").unwrap();
        assert_eq!(first["sample_position"], 37);
        assert_eq!(first["requested_sample"], 37);
        let mut matches = rows.iter().filter(|r| r["kind"] == kind);
        let second = matches.next().unwrap_or_else(|| panic!("{case}: {rows:?}"));
        assert!(matches.next().is_none());
        for key in ["handle", "object_id", "instance_id"] {
            assert!(second[key].is_u64());
            assert_ne!(first[key], second[key]);
        }
        assert_eq!(second["event_id"], first["event_id"]);
        assert_eq!(second["requested_sample"], 37);
        assert_eq!(
            second["sample_position"],
            if case == "conditions" { 0 } else { 37 }
        );
        assert_eq!(second["reason"].as_str(), reason);
        assert_eq!(second["transition"].as_str(), transition);
        assert_eq!(second["asset_id"].is_null(), case == "conditions");
        assert_eq!(second["bus_id"], if case == "mute" { 1 } else { 0 });
    }
}
