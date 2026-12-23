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
pub use offline::{render_offline, render_offline_to_wav, write_wav_file};

#[cfg(feature = "cpal")]
pub use cpal_backend::{CpalBackend, CpalStream};

#[cfg(test)]
mod tests {
    use super::*;
    use kokoro_engine::{
        ClipDefinition, EngineConfig, EventDefinition, SelectionMode, create_engine,
    };
    use kokoro_types::{AudioBuffer, AudioConfig, BusId};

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
}
