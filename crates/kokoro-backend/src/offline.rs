use std::path::Path;

use kokoro_engine::EngineRenderer;
use kokoro_types::AudioBuffer;

use crate::BackendError;

/// Renders `frames` frames from the engine into a planar buffer without
/// touching any audio device. Waits for streaming input when necessary.
pub fn render_offline(renderer: &mut EngineRenderer, frames: usize) -> AudioBuffer {
    let audio = renderer.audio_config();
    let mut out = AudioBuffer::new(audio.channels, frames);
    renderer.render_planar_offline(&mut out);
    out
}

/// Renders `frames` frames offline and writes them to a 16-bit PCM WAV file.
pub fn render_offline_to_wav(
    renderer: &mut EngineRenderer,
    frames: usize,
    path: impl AsRef<Path>,
) -> Result<AudioBuffer, BackendError> {
    let sample_rate = renderer.audio_config().sample_rate;
    let buffer = render_offline(renderer, frames);
    write_wav_file(path, &buffer, sample_rate)?;
    Ok(buffer)
}

/// Writes a planar buffer to a 16-bit PCM WAV file.
pub fn write_wav_file(
    path: impl AsRef<Path>,
    buffer: &AudioBuffer,
    sample_rate: u32,
) -> Result<(), BackendError> {
    let spec = hound::WavSpec {
        channels: buffer.channels(),
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    let channels = buffer.channels() as usize;
    for frame in 0..buffer.frames() {
        for channel in 0..channels {
            let sample = buffer.sample(channel, frame).clamp(-1.0, 1.0);
            let value = (sample * i16::MAX as f32).round() as i16;
            writer.write_sample(value)?;
        }
    }
    writer.finalize()?;
    Ok(())
}
