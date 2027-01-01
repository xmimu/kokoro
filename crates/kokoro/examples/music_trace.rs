//! Two synthetic test levels demonstrate scheduling without an audio device.
//! Run with cargo run -p kokoro --no-default-features --example music_trace
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (c, mut renderer) = create_engine(EngineConfig::default())?;
    let owner = c.create_audio_object()?;
    let rate = c.audio_config().sample_rate;
    for (name, level) in [("bed", 0.125), ("accent", 0.25)] {
        let id =
            c.register_asset_buffer(None, AudioBuffer::from_planar(1, 64, vec![level; 64]), rate)?;
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop),
        )?;
    }
    let clock = TempoMap::new(
        rate,
        37,
        &[
            TempoPoint {
                beat: 0,
                bpm: 123.,
                beats_per_bar: 4,
            },
            TempoPoint {
                beat: 3,
                bpm: 137.,
                beats_per_bar: 4,
            },
        ],
    )?;
    let first = c.post_music(
        owner,
        clock.clone(),
        MusicCue {
            role: MusicRole::Segment {
                crossfade_frames: 0,
            },
            grid: Quantization::Beat,
            retries: 1,
            ..MusicCue::layer(
                1,
                vec![
                    MusicTrack::new("bed"),
                    MusicTrack {
                        blend: Some(Blend {
                            parameter: "Energy".into(),
                            silent_at: 0.,
                            full_at: 1.,
                        }),
                        ..MusicTrack::new("accent")
                    },
                ],
            )
        },
    )?;
    c.set_instance_parameter(first.parent, "Energy", 0.5)?;
    let next = c.schedule_music(
        first.parent,
        MusicCue {
            role: MusicRole::Segment {
                crossfade_frames: 480,
            },
            grid: Quantization::Bar,
            retries: 0,
            ..MusicCue::layer(first.target_sample + 1, vec![MusicTrack::new("bed")])
        },
    )?;
    assert_eq!(next.target_sample, clock.sample_at_beat(4)?);
    let mut block = AudioBuffer::new(2, 257);
    while c.sample_position() < next.target_sample + 480 {
        renderer.render_planar_offline(&mut block);
    }
    c.stop_instance(first.parent)?;
    renderer.render_planar_offline(&mut block);
    assert_eq!(
        c.instance_state(first.parent),
        Some(InstanceState::Finished)
    );
    let mut out = std::io::stdout().lock();
    while let Some(row) = c.poll_voice_trace() {
        row.write_json_line(&mut out)?;
    }
    Ok(())
}
