use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use kokoro_engine::EngineRenderer;
use kokoro_types::AudioConfig;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crate::BackendError;

/// Factory and driver for the CPAL realtime output backend.
pub struct CpalBackend;

impl CpalBackend {
    /// Queries the default output device and returns an [`AudioConfig`] that
    /// matches it, suitable for [`kokoro_engine::EngineConfig::new`].
    pub fn default_output_audio_config() -> Result<AudioConfig, BackendError> {
        let device = default_output_device()?;
        let supported = device.default_output_config()?;
        let channels = supported.channels();
        if channels == 0 || channels > 2 {
            return Err(BackendError::ConfigMismatch {
                engine: AudioConfig {
                    sample_rate: supported.sample_rate(),
                    channels,
                    max_block_size: 512,
                },
                device_sample_rate: supported.sample_rate(),
                device_channels: channels,
            });
        }
        Ok(AudioConfig {
            sample_rate: supported.sample_rate(),
            channels,
            max_block_size: 512,
        })
    }

    /// Starts rendering `renderer` to the default output device.
    ///
    /// The renderer is moved into the audio callback. The returned
    /// [`CpalStream`] must be kept alive for audio to keep playing.
    pub fn start(renderer: EngineRenderer) -> Result<CpalStream, BackendError> {
        let audio = renderer.audio_config();
        let device = default_output_device()?;
        let supported = find_output_config(&device, audio)?;
        let stream_config = supported.config();
        let sample_format = supported.sample_format();

        let (stream, errors) = match sample_format {
            SampleFormat::F32 => build_stream::<f32>(&device, stream_config, renderer, audio)?,
            SampleFormat::F64 => build_stream::<f64>(&device, stream_config, renderer, audio)?,
            SampleFormat::I16 => build_stream::<i16>(&device, stream_config, renderer, audio)?,
            SampleFormat::U16 => build_stream::<u16>(&device, stream_config, renderer, audio)?,
            SampleFormat::I32 => build_stream::<i32>(&device, stream_config, renderer, audio)?,
            SampleFormat::U32 => build_stream::<u32>(&device, stream_config, renderer, audio)?,
            SampleFormat::I8 => build_stream::<i8>(&device, stream_config, renderer, audio)?,
            SampleFormat::U8 => build_stream::<u8>(&device, stream_config, renderer, audio)?,
            other => {
                return Err(BackendError::UnsupportedSampleFormat(format!("{other:?}")));
            }
        };
        stream.play()?;
        Ok(CpalStream {
            stream,
            audio,
            errors,
        })
    }
}

/// A running CPAL output stream.
///
/// Dropping the stream stops audio output.
pub struct CpalStream {
    stream: cpal::Stream,
    audio: AudioConfig,
    errors: Arc<AtomicU64>,
}

impl CpalStream {
    /// Backend error callbacks since this stream was created. Poll on the host thread.
    pub fn error_count(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Starts or resumes playback.
    pub fn play(&self) -> Result<(), BackendError> {
        self.stream.play()?;
        Ok(())
    }

    /// Pauses playback. The stream and engine state are preserved.
    pub fn pause(&self) -> Result<(), BackendError> {
        self.stream.pause()?;
        Ok(())
    }

    /// Audio format of the stream.
    pub fn audio_config(&self) -> AudioConfig {
        self.audio
    }
}

fn default_output_device() -> Result<cpal::Device, BackendError> {
    cpal::default_host()
        .default_output_device()
        .ok_or(BackendError::NoOutputDevice)
}

fn find_output_config(
    device: &cpal::Device,
    audio: AudioConfig,
) -> Result<SupportedStreamConfig, BackendError> {
    let default = device.default_output_config()?;
    if default.channels() == audio.channels && default.sample_rate() == audio.sample_rate {
        return Ok(default);
    }
    if let Ok(configs) = device.supported_output_configs() {
        let mut fallback = None;
        for range in configs {
            if range.channels() == audio.channels && range.contains_rate(audio.sample_rate) {
                let config = range.with_sample_rate(audio.sample_rate);
                if config.sample_format() == SampleFormat::F32 {
                    return Ok(config);
                }
                if fallback.is_none() {
                    fallback = Some(config);
                }
            }
        }
        if let Some(config) = fallback {
            return Ok(config);
        }
    }
    Err(BackendError::ConfigMismatch {
        engine: audio,
        device_sample_rate: default.sample_rate(),
        device_channels: default.channels(),
    })
}

fn build_stream<T>(
    device: &cpal::Device,
    stream_config: StreamConfig,
    mut renderer: EngineRenderer,
    audio: AudioConfig,
) -> Result<(cpal::Stream, Arc<AtomicU64>), BackendError>
where
    T: SizedSample + FromSample<f32> + 'static,
{
    let channels = audio.channels as usize;
    let max_block = audio.max_block_size.max(1);
    // Preallocated once on the control thread. The audio callback never allocates.
    let mut scratch = vec![0.0_f32; max_block * channels];
    let errors = Arc::new(AtomicU64::new(0));
    let counter = errors.clone();
    let stream = device.build_output_stream(
        stream_config,
        move |data: &mut [T], _info| {
            let total_frames = data.len() / channels;
            let mut offset = 0;
            while offset < total_frames {
                let chunk = (total_frames - offset).min(max_block);
                let samples = chunk * channels;
                renderer.render_interleaved(&mut scratch[..samples]);
                let start = offset * channels;
                let end = start + samples;
                for (dst, &src) in data[start..end].iter_mut().zip(scratch[..samples].iter()) {
                    *dst = T::from_sample(src.clamp(-1.0, 1.0));
                }
                offset += chunk;
            }
        },
        move |_err| {
            counter.fetch_add(1, Ordering::Relaxed);
        },
        None,
    )?;
    Ok((stream, errors))
}
