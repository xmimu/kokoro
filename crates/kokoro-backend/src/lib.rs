//! Audio output backends for Kokoro.
//!
//! * [`render_offline`] renders engine output without any audio device, which
//!   is ideal for automated tests, CI and offline export.
//! * `CpalBackend` (feature `cpal`, enabled by default) drives a real output
//!   device using [CPAL].
//!
//! The Godot adapter does **not** use CPAL: Godot's `AudioServer` is the
//! backend in that host. CPAL is the standalone/desktop backend.
//!
//! [CPAL]: https://github.com/RustAudio/cpal

#![forbid(unsafe_code)]

mod error;
mod offline;

#[cfg(feature = "cpal")]
mod cpal_backend;

pub use error::BackendError;
pub use offline::{
    render_offline, render_offline_to_wav, render_offline_with_logic, write_wav_file,
};

#[cfg(feature = "cpal")]
pub use cpal_backend::{CpalBackend, CpalStream};

#[cfg(test)]
mod tests {
    use super::*;
    use kokoro_engine::{
        ClipDefinition, EngineConfig, EventDefinition, InstanceState, SelectionMode, create_engine,
    };
    use kokoro_types::{AudioBuffer, AudioConfig, BusId};

    #[test]
    fn offline_immediate_stream_observes_fifo_admission_and_pause() {
        let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
        let wav = include_bytes!("../../../testdata/tone_440_1s.wav");
        let stream = c.load_asset_bytes_streaming("s", wav, Some("wav")).unwrap();
        let pcm = c
            .register_asset_buffer(None, AudioBuffer::new(1, 64), 48000)
            .unwrap();
        for (name, id) in [("stream", stream), ("silence", pcm)] {
            c.register_event(
                EventDefinition::new(name, BusId::MASTER)
                    .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
            )
            .unwrap();
        }
        let actor = c.create_audio_object().unwrap();
        let first = c.post_event("stream", actor, Default::default()).unwrap();
        c.play_event("silence").unwrap();
        assert_eq!(render_offline(&mut r, 64).peak(), 0.);
        assert_eq!(first.state(), InstanceState::Stolen);
        c.maintain();
        let next = c.post_event("stream", actor, Default::default()).unwrap();
        c.pause(next.voice).unwrap();
        assert_eq!(render_offline(&mut r, 1024).peak(), 0.);
        c.seek_voice(next.voice, 0.5).unwrap();
        assert_eq!(render_offline(&mut r, 512).peak(), 0.);
        c.resume(next.voice).unwrap();
        assert!(render_offline(&mut r, 24000).peak() > 0.1);
        assert_eq!(next.state(), InstanceState::Finished);
        assert_eq!(c.stats().stream_underruns, 0);
    }

    #[test]
    fn offline_stream_matches_decoded_through_eof_and_scheduled_onset() {
        for (rate, pitch, block) in [(48000, 1., 512), (8000, 16., 4096), (48000, 0.5, 257)] {
            let run = |stream, scheduled| {
                let (c, mut r) = create_engine(EngineConfig::new(AudioConfig {
                    sample_rate: rate,
                    channels: 1,
                    max_block_size: block,
                }))
                .unwrap();
                let wav = include_bytes!("../../../testdata/tone_440_1s.wav");
                let id = if stream {
                    c.load_asset_bytes_streaming("tone", wav, Some("wav"))
                } else {
                    c.load_asset_bytes("tone", wav, Some("wav"))
                }
                .unwrap();
                c.register_event(
                    EventDefinition::new("x", BusId::MASTER)
                        .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                        .with_pitch(pitch),
                )
                .unwrap();
                let offset = if scheduled { 17 } else { 0 };
                if scheduled {
                    let object = c.create_audio_object().unwrap();
                    c.schedule_instance(
                        "x",
                        object,
                        Default::default(),
                        offset,
                        kokoro_engine::LatePolicy::Skip,
                    )
                    .unwrap();
                } else {
                    c.play_event("x").unwrap();
                }
                let audio =
                    render_offline(&mut r, offset as usize + (rate as f32 / pitch) as usize);
                assert_eq!(c.stats().stream_underruns, 0);
                assert_eq!(c.stats().completed_voices, 1);
                audio
            };
            for scheduled in [false, true] {
                let expected = run(false, scheduled);
                let streamed = run(true, scheduled);
                assert!(
                    expected
                        .samples()
                        .iter()
                        .zip(streamed.samples())
                        .all(|(a, b)| (a - b).abs() < 1e-5)
                );
            }
        }
    }

    #[test]
    fn offline_render_and_wav_roundtrip() {
        let audio = AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            max_block_size: 128,
        };
        let (control, mut renderer) = create_engine(EngineConfig::new(audio)).unwrap();
        let asset_id = control
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, 4_800, vec![0.5; 4_800]),
                48_000,
            )
            .unwrap();
        let asset = control.asset(asset_id).unwrap();
        control
            .register_event(
                EventDefinition::new("SFX.DC", BusId::MASTER)
                    .with_clip(ClipDefinition::new(asset))
                    .with_selection(SelectionMode::Single),
            )
            .unwrap();
        control.play_event("SFX.DC").unwrap();

        let buffer = render_offline(&mut renderer, 512);
        assert_eq!(buffer.channels(), 2);
        assert_eq!(buffer.frames(), 512);
        assert!((buffer.sample(0, 100) - 0.5).abs() < 1e-3);
        assert!((buffer.sample(1, 400) - 0.5).abs() < 1e-3);

        let path =
            std::env::temp_dir().join(format!("kokoro_backend_test_{}.wav", std::process::id()));
        write_wav_file(&path, &buffer, 48_000).unwrap();
        let mut reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_rate, 48_000);
        assert_eq!(spec.bits_per_sample, 16);
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(samples.len(), 512 * 2);
        let first = samples[200] as f32 / i16::MAX as f32;
        assert!((first - 0.5).abs() < 0.01);
        let _ = std::fs::remove_file(&path);

        // render_offline_to_wav should also advance the engine clock and write a file.
        let path2 =
            std::env::temp_dir().join(format!("kokoro_backend_test2_{}.wav", std::process::id()));
        let buffer2 = render_offline_to_wav(&mut renderer, 256, &path2).unwrap();
        assert_eq!(buffer2.frames(), 256);
        assert!(path2.exists());
        let _ = std::fs::remove_file(&path2);
        assert_eq!(control.sample_position(), 512 + 256);
    }

    #[test]
    fn unsupported_output_reports_actual_channels_and_supported_layouts() {
        let message = super::BackendError::UnsupportedChannelCount(6).to_string();
        assert!(
            message.contains("6 channels")
                && message.contains("mono")
                && message.contains("stereo")
        );
    }

    #[test]
    fn offline_logic_driver_ticks_the_control_side_once_per_block() {
        let (control, mut renderer) =
            create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
        let actor = control.create_audio_object().unwrap();
        let pcm = control
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, 4096, vec![0.5; 4096]),
                48_000,
            )
            .unwrap();
        let asset = control.asset(pcm).unwrap();
        control
            .register_event(
                EventDefinition::new("tone", BusId::MASTER)
                    .with_clip(ClipDefinition::new(asset))
                    .with_fades(0., 0.),
            )
            .unwrap();
        let instance = control
            .post_event("tone", actor, Default::default())
            .unwrap();
        let first = control.tick_logic();
        let buffer = render_offline_with_logic(&control, &mut renderer, 16);
        assert_eq!(buffer.frames(), 16);
        assert_eq!(instance.state(), InstanceState::Playing);
        // One tick before the helper's render plus the explicit tick after it.
        assert_eq!(control.tick_logic(), first + 2);
        let frames = renderer.audio_config().max_block_size * 2 + 1;
        let buffer = render_offline_with_logic(&control, &mut renderer, frames);
        assert!(buffer.samples().iter().all(|&s| s == 0.5));
        assert_eq!(control.tick_logic(), first + 6);
    }
}
