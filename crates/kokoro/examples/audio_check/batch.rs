//! Small CI input only. Keep file access and JSON outside the runtime.
use kokoro::prelude::*;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    assets: Vec<Asset>,
    events: Vec<Event>,
    #[serde(default)]
    buses: Vec<String>,
    memory_bytes: Option<usize>,
    stream_sessions: Option<usize>,
    bandwidth: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    key: String,
    path: PathBuf,
    #[serde(default)]
    stream: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    name: String,
    bus: Option<String>,
    selection: Option<String>,
    pitch: Option<f32>,
    max_instances: Option<u32>,
    previous_max_instances: Option<u32>,
    voices: Option<u32>,
    clips: Vec<Clip>,
    #[serde(default)]
    probes: Vec<Probe>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    asset: String,
    pitch: Option<f32>,
    weight: Option<f32>,
    loop_start_frames: Option<u64>,
    loop_end_frames: Option<u64>,
    #[serde(default)]
    selector_requirements: Vec<Condition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    name: String,
    value: String,
    #[serde(default)]
    scope: Scope,
}

#[derive(Deserialize, Default)]
enum Scope {
    #[default]
    Inherited,
    GlobalOnly,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Probe {
    global: HashMap<String, String>,
    object: HashMap<String, String>,
    submission: HashMap<String, String>,
}

fn error(field: &'static str, reason: impl ToString, suggestion: &'static str) -> BankDiagnostic {
    BankDiagnostic {
        warning: false,
        event: None,
        clip: None,
        asset: None,
        field,
        reason: reason.to_string(),
        suggestion,
    }
}

pub(super) fn run(file: &Path) -> ExitCode {
    let rows = inspect(file).unwrap_or_else(|e| {
        vec![error(
            "manifest",
            e,
            "Check the file path, JSON types and field names",
        )]
    });
    for d in &rows {
        let scope = if d.clip.is_some() {
            "clip"
        } else if d.event.is_some() {
            "event"
        } else if d.asset.is_some() {
            "asset"
        } else {
            "batch"
        };
        let diagnostic = d.diagnostic_code() as u32;
        println!(
            "{}",
            json!({"source": file, "diagnostic_code":diagnostic, "code":format!("{scope}.{}", d.field), "severity": if d.warning {"warning"} else {"error"},
            "event":d.event, "clip":d.clip, "asset":d.asset, "field":d.field,
            "reason":d.reason, "suggestion":d.suggestion})
        );
    }
    if rows.iter().any(|d| !d.warning) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn inspect(file: &Path) -> Result<Vec<BankDiagnostic>, Box<dyn std::error::Error>> {
    let batch: Batch = serde_json::from_slice(&fs::read(file)?)?;
    let root = file.parent().unwrap_or(Path::new("."));
    check(&batch, root)
}

// A valid container header alone does not guarantee any playable samples.
fn verify_audio(asset: &AudioAsset) -> Result<u64, Box<dyn std::error::Error>> {
    let frames = if let Some(stream) = asset.streaming_source() {
        let mut decoder =
            kokoro::decoder::StreamDecoder::open(&stream.source, stream.target_sample_rate)?;
        let mut frames = 0;
        while let Some(chunk) = decoder.read_chunk(4096)? {
            frames += chunk.frames as u64;
        }
        if frames < asset.frames() as u64 {
            return Err(format!(
                "early EOF: decoded {frames} of {} engine frames",
                asset.frames()
            )
            .into());
        }
        frames
    } else {
        asset.frames() as u64
    };
    if frames == 0 {
        return Err("no playable frames".into());
    }
    Ok(frames)
}

fn check(batch: &Batch, root: &Path) -> Result<Vec<BankDiagnostic>, Box<dyn std::error::Error>> {
    let (control, _renderer) = create_engine(EngineConfig::new(AudioConfig::stereo_48k()))?;
    let mut rows = Vec::new();
    if let Some(limit) = batch.stream_sessions
        && let Err(err) = control.validate_stream_budget(limit, 1)
    {
        rows.push(error(
            "stream_sessions",
            err,
            "Use a positive session count within the engine handle capacity",
        ));
    }
    if let Some(rate) = batch.bandwidth
        && let Err(err) = control.validate_stream_budget(1, rate)
    {
        rows.push(error("bandwidth", err, "Use a positive decoded frame rate"));
    }
    for name in &batch.buses {
        if let Err(e) = control.create_bus(name, None) {
            rows.push(error(
                "buses",
                format!("{name}: {e}"),
                "Use unique bus names within engine capacity",
            ));
        }
    }
    let mut bank = control.begin_bank_update();
    bank.set_staging_logging(false);
    let mut assets = HashMap::new();
    for a in &batch.assets {
        if a.key.trim().is_empty() || assets.contains_key(&a.key) {
            rows.push(BankDiagnostic {
                asset: Some(a.key.clone()),
                ..error(
                    "key",
                    "empty or duplicate asset key",
                    "Use one unique key per asset",
                )
            });
            continue;
        }
        let path = root.join(&a.path);
        let mode = if a.stream {
            LoadMode::Streaming
        } else {
            LoadMode::DecompressOnLoad
        };
        let result = (|| -> Result<_, Box<dyn std::error::Error>> {
            let asset = bank.load_bytes(
                &a.key,
                &fs::read(&path)?,
                path.extension().and_then(|s| s.to_str()),
                mode,
            )?;
            let frames = verify_audio(&asset)?;
            Ok((asset, frames))
        })();
        if let Err(e) = &result {
            rows.push(BankDiagnostic {
                asset: Some(a.key.clone()),
                ..error(
                    "path",
                    format!("{}: {e}", path.display()),
                    "Check the relative path and provide a valid WAV, OGG or FLAC file",
                )
            });
        }
        assets.insert(&a.key, result.ok());
    }
    let mut indices = HashMap::new();
    let mut demand = Demand::default();
    for e in &batch.events {
        let issue = |field, reason: String, fix| BankDiagnostic {
            event: Some(e.name.clone()),
            ..error(field, reason, fix)
        };
        let bus = e.bus.as_deref().unwrap_or("Master");
        let mut event =
            EventDefinition::new(&e.name, control.bus_id(bus).unwrap_or(BusId(u32::MAX)))
                .with_pitch(e.pitch.unwrap_or(1.0))
                .with_concurrency(e.max_instances.unwrap_or(0), ConcurrencyMode::Reject);
        event.selection = match e.selection.as_deref().unwrap_or("random") {
            "single" => SelectionMode::Single,
            "random" => SelectionMode::Random,
            "weighted" => SelectionMode::WeightedRandom,
            "sequential" => SelectionMode::Sequential,
            "shuffle" => SelectionMode::Shuffle,
            other => {
                rows.push(issue(
                    "selection",
                    format!("unknown mode: {other}"),
                    "Use single, random, weighted, sequential or shuffle",
                ));
                SelectionMode::Random
            }
        };
        let mut original = Vec::new();
        for (i, spec) in e.clips.iter().enumerate() {
            let Some(Some((asset, frames))) = assets.get(&spec.asset) else {
                rows.push(BankDiagnostic {
                    clip: Some(i),
                    asset: Some(spec.asset.clone()),
                    ..issue(
                        "asset",
                        "missing or unreadable asset".into(),
                        "Reference a successfully loaded asset key",
                    )
                });
                continue;
            };
            if spec.loop_start_frames.is_some() || spec.loop_end_frames.is_some() {
                event.loop_mode = LoopMode::Loop;
            }
            let mut clip = ClipDefinition::new(asset.clone())
                .with_pitch(spec.pitch.unwrap_or(1.0))
                .with_weight(spec.weight.unwrap_or(1.0))
                .with_loop_region(spec.loop_start_frames.unwrap_or(0), spec.loop_end_frames);
            // Bank preflight can only check ordering for streams without metadata.
            if asset.frames() == 0
                && clip.validate_loop_region(None).is_ok()
                && let Err((field, reason)) = clip.validate_loop_region(Some(*frames))
            {
                rows.push(BankDiagnostic {
                    clip: Some(i),
                    asset: Some(spec.asset.clone()),
                    ..issue(
                        field,
                        format!("{reason} (decoded frames: {frames})"),
                        "Use 0 <= start < end <= decoded frames",
                    )
                });
            }
            for condition in &spec.selector_requirements {
                clip = match condition.scope {
                    Scope::Inherited => clip.with_selector(&condition.name, &condition.value),
                    Scope::GlobalOnly => {
                        clip.with_global_selector(&condition.name, &condition.value)
                    }
                };
            }
            original.push(i);
            event.add_clip(clip);
        }
        if let Some(old) = e.previous_max_instances {
            rows.extend(BankDiagnostic::concurrency_change(&event, old));
        }
        if original.len() == e.clips.len() {
            for (i, p) in e.probes.iter().enumerate() {
                if !event
                    .clips
                    .iter()
                    .any(|c| c.matches_conditions(&p.global, Some(&p.object), Some(&p.submission)))
                {
                    rows.push(issue(
                        "probes",
                        format!("probes[{i}] has no eligible clip"),
                        "Check selector values and scopes or add a fallback clip",
                    ));
                }
            }
        }
        let voices = e.voices.unwrap_or(1);
        if event.concurrency.max_instances != 0 && voices > event.concurrency.max_instances {
            rows.push(issue(
                "voices",
                format!("{voices} voices exceed the event cap"),
                "Lower the expected count or raise max_instances",
            ));
        }
        let peak = event
            .clips
            .iter()
            .enumerate()
            .filter(|(_, c)| c.asset.is_streaming())
            .map(|(i, c)| {
                (
                    super::stream_rate(control.audio_config().sample_rate, event.pitch * c.pitch),
                    original[i],
                )
            })
            .max();
        if let Err(err) = bank.add_event(event) {
            rows.push(issue(
                "name",
                err.to_string(),
                "Give each event a unique name",
            ));
            continue;
        }
        indices.insert(e.name.as_str(), (original, bus));
        if let Some((rate, i)) = peak {
            demand.add(batch, e, i, rate, &mut rows);
        }
    }
    // Charge the whole staged batch, including unused assets, in one preflight.
    control.set_memory_budget(batch.memory_bytes);
    for mut row in control.diagnose_bank_update(&bank) {
        if let Some(name) = row.event.as_deref() {
            let (original, bus) = &indices[name];
            row.clip = row.clip.map(|i| original[i]);
            if row.field == "bus" {
                row.reason = format!("unknown bus: {bus}");
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

#[derive(Default)]
struct Demand {
    sessions: u64,
    bandwidth: u64,
}

impl Demand {
    // One clip per voice. Count the fastest streaming candidate once per
    // expected voice, even when several events share its encoded bytes.
    fn add(
        &mut self,
        batch: &Batch,
        e: &Event,
        i: usize,
        rate: u64,
        rows: &mut Vec<BankDiagnostic>,
    ) {
        let voices = u64::from(e.voices.unwrap_or(1));
        self.sessions = self.sessions.saturating_add(voices);
        self.bandwidth = self.bandwidth.saturating_add(rate.saturating_mul(voices));
        for (field, used, limit) in [
            (
                "stream_sessions",
                self.sessions,
                batch.stream_sessions.map(|n| n as u64),
            ),
            ("bandwidth", self.bandwidth, batch.bandwidth),
        ] {
            if let Some(limit) = limit
                && used > limit
            {
                rows.push(BankDiagnostic {
                    event: Some(e.name.clone()),
                    clip: Some(i),
                    asset: Some(e.clips[i].asset.clone()),
                    ..error(
                        field,
                        format!("aggregate {field} demand {used} exceeds {limit}"),
                        "Raise this budget, use PCM or reduce simultaneous streams",
                    )
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_boundaries_and_concurrency_warnings() {
        let root = kokoro_testdata::path("");
        let mut batch: Batch = serde_json::from_value(json!({
            "assets":[{"key":"ogg", "path":"tone_440_1s.ogg", "stream":true}],
            "events":[{"name":"wind", "previous_max_instances":4, "max_instances":2, "voices":2,
                "clips":[{"asset":"ogg", "pitch":0.5}, {"asset":"ogg", "pitch":2}]}],
            "stream_sessions":2, "bandwidth":192000
        }))
        .unwrap();
        let rows = check(&batch, &root).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].warning);
        batch.bandwidth = Some(191999);
        batch.memory_bytes = Some(1);
        batch.stream_sessions = Some(usize::MAX);
        let rows = check(&batch, &root).unwrap();
        assert!(
            rows.iter()
                .any(|d| d.field == "bandwidth" && d.clip == Some(1))
        );
        assert!(rows.iter().any(|d| d.field == "memory_bytes"));
        assert!(rows.iter().any(|d| d.field == "stream_sessions"));
    }

    #[test]
    fn batch_resolves_paths_and_reports_multiple_precise_failures() {
        let root = kokoro_testdata::path("");
        assert!(inspect(&root.join("audio_check.json")).unwrap().is_empty());
        let file = root.join("audio_check_invalid.json");
        let rows = inspect(&file).unwrap();
        assert_eq!(rows, inspect(&file).unwrap());
        for field in [
            "path",
            "asset",
            "selection",
            "selector_requirements",
            "probes",
            "bus",
            "name",
            "stream_sessions",
            "bandwidth",
        ] {
            assert!(
                rows.iter().any(|r| !r.warning && r.field == field),
                "{field}: {rows:?}"
            );
        }
        let region = rows.iter().find(|r| r.field == "loop_end_frames").unwrap();
        assert_eq!(region.diagnostic_code() as u32, 4001);
        assert!(
            rows.iter()
                .any(|r| r.diagnostic_code() as u32 == 3001 && r.field == "path")
        );
        assert!(
            rows.iter()
                .any(|r| r.diagnostic_code() as u32 == 4004 && r.warning)
        );
        assert_eq!(region.clip, Some(1));
        assert_eq!(region.asset.as_deref(), Some("tone"));
        assert_eq!(region.event.as_deref(), Some("Footstep"));
        assert!(region.reason.contains("48000"));
        assert!(rows.iter().any(|r| r.warning && r.field == "max_instances"));
        assert!(rows.iter().all(|r| !r.suggestion.is_empty()));
        assert_eq!(run(&file), ExitCode::FAILURE);
    }
}
