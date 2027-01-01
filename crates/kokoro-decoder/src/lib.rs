//! Audio file decoding and resampling for Kokoro.
//!
//! Decoding is powered by [Symphonia] and supports WAV, OGG/Vorbis, FLAC and
//! PCM containers in Kokoro 0.1. Decoding is intended to run on a control or
//! background thread, never on the audio thread.
//! Non-finite PCM samples are replaced with silence before resampling.
//!
//! [Symphonia]: https://github.com/pdeljanov/Symphonia

#![forbid(unsafe_code)]

mod resample;
mod stream;

use std::fs::File;
use std::io::Cursor;
use std::path::Path;

use kokoro_types::AudioBuffer;

use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

pub use resample::design_lowpass;
pub use stream::{StreamChunk, StreamDecoder, StreamSource};

/// Error returned while decoding or resampling audio.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// File system or stream I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The container format or codec is not supported by the enabled features.
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    /// The media has no usable audio track.
    #[error("no audio track found")]
    NoAudioTrack,
    /// The stream uses more channels than Kokoro 0.1 can represent.
    #[error("unsupported channel count {0}; only mono and stereo are supported")]
    UnsupportedChannels(usize),
    /// A decoder error occurred while reading packets.
    #[error("decode error: {0}")]
    Decode(String),
    /// The stream contained an invalid or zero sample rate.
    #[error("invalid sample rate: {0}")]
    InvalidSampleRate(u32),
}

/// Fully decoded audio in engine-independent form.
#[derive(Clone, Debug)]
pub struct DecodedAudio {
    /// Planar decoded samples at `sample_rate`.
    pub buffer: AudioBuffer,
    /// Native sample rate of the decoded audio in Hz.
    pub sample_rate: u32,
}

impl DecodedAudio {
    /// Number of frames in the decoded buffer.
    pub fn frames(&self) -> usize {
        self.buffer.frames()
    }

    /// Duration in seconds.
    pub fn duration_seconds(&self) -> f32 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.buffer.frames() as f32 / self.sample_rate as f32
    }

    /// Returns a copy resampled to `target_rate`.
    pub fn resampled(&self, target_rate: u32) -> Result<DecodedAudio, DecodeError> {
        if target_rate == 0 {
            return Err(DecodeError::InvalidSampleRate(target_rate));
        }
        if self.sample_rate == target_rate {
            return Ok(self.clone());
        }
        Ok(DecodedAudio {
            buffer: resample(&self.buffer, self.sample_rate, target_rate),
            sample_rate: target_rate,
        })
    }
}

/// Decodes an audio file from disk.
pub fn decode_file(path: impl AsRef<Path>) -> Result<DecodedAudio, DecodeError> {
    let path = path.as_ref();
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    decode_stream(mss, &hint)
}

/// Decodes audio from an in-memory byte slice.
///
/// `extension` is an optional format hint such as `"wav"` or `"ogg"`.
pub fn decode_bytes(bytes: &[u8], extension: Option<&str>) -> Result<DecodedAudio, DecodeError> {
    let source = Cursor::new(bytes.to_vec());
    let mss = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
    decode_stream(mss, &hint)
}

fn decode_stream(
    mss: MediaSourceStream<'static>,
    hint: &Hint,
) -> Result<DecodedAudio, DecodeError> {
    let fmt_opts: FormatOptions = Default::default();
    let meta_opts: MetadataOptions = Default::default();
    let dec_opts: AudioDecoderOptions = Default::default();

    let mut format = symphonia::default::get_probe()
        .probe(hint, mss, fmt_opts, meta_opts)
        .map_err(|e| DecodeError::UnsupportedFormat(e.to_string()))?;

    let track = format
        .default_track(TrackType::Audio)
        .or_else(|| format.first_track_known_codec(TrackType::Audio))
        .ok_or(DecodeError::NoAudioTrack)?;
    let track_id = track.id;
    let codec_params: AudioCodecParameters = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .cloned()
        .ok_or(DecodeError::NoAudioTrack)?;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&codec_params, &dec_opts)
        .map_err(|e| DecodeError::UnsupportedFormat(e.to_string()))?;

    let mut planes: Vec<Vec<f32>> = Vec::new();
    let mut scratch_planes: Vec<Vec<f32>> = Vec::new();
    let mut channels: usize = codec_params
        .channels
        .as_ref()
        .map(|c| c.count())
        .unwrap_or(0);
    if channels > 2 {
        return Err(DecodeError::UnsupportedChannels(channels));
    }
    let mut sample_rate: u32 = codec_params.sample_rate.unwrap_or(0);

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::ResetRequired) => break,
            Err(err) => return Err(DecodeError::Decode(err.to_string())),
        };

        if packet.track_id != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                append_decoded(
                    &decoded,
                    &mut planes,
                    &mut scratch_planes,
                    &mut channels,
                    &mut sample_rate,
                )?;
            }
            Err(SymphoniaError::IoError(_)) | Err(SymphoniaError::DecodeError(_)) => continue,
            Err(err) => return Err(DecodeError::Decode(err.to_string())),
        }
    }

    if channels == 0 {
        channels = 2;
    }
    if sample_rate == 0 {
        return Err(DecodeError::InvalidSampleRate(sample_rate));
    }

    let frames = planes.first().map(|p| p.len()).unwrap_or(0);
    let mut data = Vec::with_capacity(channels * frames);
    for mut plane in planes {
        plane.resize(frames, 0.0);
        data.append(&mut plane);
    }
    if data.len() < channels * frames {
        data.resize(channels * frames, 0.0);
    }

    Ok(DecodedAudio {
        buffer: AudioBuffer::from_planar(channels as u16, frames, data),
        sample_rate,
    })
}

fn append_decoded(
    decoded: &GenericAudioBufferRef<'_>,
    planes: &mut Vec<Vec<f32>>,
    scratch: &mut Vec<Vec<f32>>,
    channels: &mut usize,
    sample_rate: &mut u32,
) -> Result<(), DecodeError> {
    let spec = decoded.spec();
    let decoded_channels = spec.channels().count();
    if decoded_channels > 2 {
        return Err(DecodeError::UnsupportedChannels(decoded_channels));
    }
    if decoded_channels == 0 {
        return Ok(());
    }
    let rate = spec.rate();
    if rate == 0 {
        return Err(DecodeError::InvalidSampleRate(rate));
    }
    if *channels == 0 {
        *channels = decoded_channels;
        *sample_rate = rate;
    } else if *channels != decoded_channels {
        return Err(DecodeError::UnsupportedChannels(decoded_channels));
    } else if *sample_rate != rate {
        return Err(DecodeError::Decode(format!(
            "sample rate changed mid-stream from {} to {}",
            *sample_rate, rate
        )));
    }

    if decoded.is_unused() {
        return Ok(());
    }

    if planes.len() < *channels {
        planes.resize_with(*channels, Vec::new);
    }

    append_pcm(decoded, planes, scratch);
    Ok(())
}

/// Silence invalid samples before they reach a resampler or a feedback filter.
/// Preserve finite samples, including peaks above full scale.
pub fn sanitize_pcm(samples: &mut [f32]) {
    for sample in samples {
        if !sample.is_finite() {
            *sample = 0.;
        }
    }
}

fn append_pcm(
    decoded: &GenericAudioBufferRef<'_>,
    planes: &mut [Vec<f32>],
    scratch: &mut Vec<Vec<f32>>,
) {
    scratch.clear();
    decoded.copy_to_vecs_planar::<f32>(scratch);
    for (dst, src) in planes.iter_mut().zip(scratch) {
        sanitize_pcm(src);
        dst.extend_from_slice(src);
    }
}

/// Round half up consistently for full buffers, streaming chunks and metadata.
fn target_frames(frames: u64, from_rate: u32, to_rate: u32) -> u64 {
    let scaled = u128::from(frames) * u128::from(to_rate);
    ((scaled + u128::from(from_rate / 2)) / u128::from(from_rate)).min(u128::from(u64::MAX)) as u64
}

/// Default conversion. Apply a zero-phase low-pass filter before downsampling.
pub fn resample(buffer: &AudioBuffer, from_rate: u32, to_rate: u32) -> AudioBuffer {
    convert(
        buffer,
        from_rate,
        to_rate,
        resample::LowPass::new(from_rate, to_rate),
    )
}

/// Explicit unfiltered linear interpolation, retained for compatibility.
pub fn resample_linear(buffer: &AudioBuffer, from_rate: u32, to_rate: u32) -> AudioBuffer {
    convert(buffer, from_rate, to_rate, resample::LowPass::default())
}

fn convert(
    buffer: &AudioBuffer,
    from_rate: u32,
    to_rate: u32,
    filter: resample::LowPass,
) -> AudioBuffer {
    if from_rate == to_rate || from_rate == 0 || to_rate == 0 || buffer.frames() == 0 {
        return buffer.clone();
    }
    let in_frames = buffer.frames();
    let out_frames = target_frames(in_frames as u64, from_rate, to_rate) as usize;
    let channels = buffer.channels() as usize;
    let mut data = vec![0.0_f32; channels * out_frames];
    let step = from_rate as f64 / to_rate as f64;
    for frame in 0..out_frames {
        let pos = frame as f64 * step;
        let i0 = pos.floor() as usize;
        let frac = (pos - i0 as f64) as f32;
        if i0 >= in_frames {
            break;
        }
        for channel in 0..channels {
            data[channel * out_frames + frame] = filter.sample(buffer.channel(channel), i0, frac);
        }
    }
    AudioBuffer::from_planar(buffer.channels(), out_frames, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;
    use std::io::Write;

    fn write_wav_bytes(sample_rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels,
                sample_rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
            for frame in 0..frames {
                let sample = (2.0 * PI * 440.0 * frame as f32 / sample_rate as f32).sin();
                let value = (sample * 0.5 * i16::MAX as f32) as i16;
                for _ in 0..channels {
                    writer.write_sample(value).unwrap();
                }
            }
            writer.finalize().unwrap();
        }
        cursor.get_ref().clone()
    }

    #[test]
    fn decodes_wav_from_memory() {
        let bytes = write_wav_bytes(44_100, 2, 4_410);
        let decoded = decode_bytes(&bytes, Some("wav")).unwrap();
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.buffer.channels(), 2);
        assert_eq!(decoded.frames(), 4_410);
        assert!(decoded.duration_seconds() > 0.09);
        assert!(decoded.buffer.peak() > 0.4);
        assert!((decoded.buffer.channel(0)[100] - decoded.buffer.channel(1)[100]).abs() < 1e-6);
    }

    #[test]
    fn decode_file_matches_memory_decode() {
        let bytes = write_wav_bytes(48_000, 1, 4_800);
        let dir = std::env::temp_dir();
        let path = dir.join(format!("kokoro_decoder_test_{}.wav", std::process::id()));
        let mut file = File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        drop(file);
        let decoded = decode_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.buffer.channels(), 1);
        assert_eq!(decoded.frames(), 4_800);
    }

    #[test]
    fn resample_changes_length_and_preserves_pitch() {
        let frames = 4_410;
        let mut data = Vec::with_capacity(frames);
        for i in 0..frames {
            data.push((2.0 * PI * 440.0 * i as f32 / 44_100.0).sin());
        }
        let buffer = AudioBuffer::from_planar(1, frames, data);
        let resampled = resample_linear(&buffer, 44_100, 48_000);
        assert_eq!(resampled.frames(), 4_800);
        // A 440 Hz sine resampled to 48 kHz keeps roughly the same RMS.
        let ratio = resampled.rms() / buffer.rms();
        assert!((ratio - 1.0).abs() < 0.05, "rms ratio was {ratio}");
        // Zero crossings of a 440Hz sine over 0.1s should be ~88.
        let zero_crossings = resampled
            .channel(0)
            .windows(2)
            .filter(|w| (w[0] <= 0.0) != (w[1] <= 0.0))
            .count();
        assert!(
            (zero_crossings as i32 - 88).abs() <= 2,
            "unexpected zero crossings: {zero_crossings}"
        );
    }
}
