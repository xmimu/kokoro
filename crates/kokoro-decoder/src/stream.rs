use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use kokoro_types::AudioBuffer;
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::{FORMAT_ID_FLAC, FORMAT_ID_OGG, FORMAT_ID_WAVE};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};

use crate::DecodeError;

/// Source input for a streaming decoder.
#[derive(Clone, Debug)]
pub enum StreamSource {
    /// Read from a file path on demand.
    File(PathBuf),
    /// Read from an immutable encoded byte buffer (for example a Godot PackedByteArray).
    Bytes {
        /// Encoded container bytes.
        data: Arc<[u8]>,
        /// Optional format hint such as `"ogg"`.
        extension: Option<String>,
    },
}

/// A planar decoded chunk at the target sample rate.
#[derive(Clone, Debug)]
pub struct StreamChunk {
    /// Channel count (1 or 2).
    pub channels: u16,
    /// Number of frames in this chunk.
    pub frames: usize,
    /// Planar channel-major samples (`channels * frames`).
    pub data: Vec<f32>,
}

impl StreamChunk {
    /// Returns one channel's samples.
    pub fn channel(&self, channel: usize) -> &[f32] {
        let start = channel * self.frames;
        &self.data[start..start + self.frames]
    }

    /// Converts this chunk into a planar [`AudioBuffer`] (useful for tests).
    pub fn to_buffer(&self) -> AudioBuffer {
        AudioBuffer::from_planar(self.channels, self.frames, self.data.clone())
    }
}

/// Incremental, resampled audio stream decoder.
///
/// `StreamDecoder` is created on the control thread (which probes format and
/// validates metadata) and then moved to a background thread. Each
/// [`StreamDecoder::read_chunk`] call decodes as many packets as needed to
/// produce up to `max_frames` frames at the target sample rate.
pub struct StreamDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    channels: u16,
    source_rate: u32,
    target_rate: u32,
    pending: Vec<Vec<f32>>,
    scratch: Vec<Vec<f32>>,
    source_offset: u64,
    output_frames: u64,
    eof: bool,
    total_frames: Option<u64>,
    filter: crate::resample::LowPass,
}

impl StreamDecoder {
    /// Opens a streaming decoder for `source`, resampling to `target_sample_rate`.
    pub fn open(source: &StreamSource, target_sample_rate: u32) -> Result<Self, DecodeError> {
        if target_sample_rate == 0 {
            return Err(DecodeError::InvalidSampleRate(0));
        }
        let (mss, hint) = match source {
            StreamSource::File(path) => {
                let file = File::open(path)?;
                let mss = MediaSourceStream::new(Box::new(file), Default::default());
                let mut hint = Hint::new();
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    hint.with_extension(ext);
                }
                (mss, hint)
            }
            StreamSource::Bytes { data, extension } => {
                let cursor = Cursor::new(data.clone());
                let mss = MediaSourceStream::new(Box::new(cursor), Default::default());
                let mut hint = Hint::new();
                if let Some(ext) = extension {
                    hint.with_extension(ext);
                }
                (mss, hint)
            }
        };

        let fmt_opts: FormatOptions = Default::default();
        let meta_opts: MetadataOptions = Default::default();
        let dec_opts: AudioDecoderOptions = Default::default();

        let format = symphonia::default::get_probe()
            .probe(&hint, mss, fmt_opts, meta_opts)
            .map_err(|e| DecodeError::UnsupportedFormat(e.to_string()))?;
        let (track_id, total_frames, codec_params): (u32, Option<u64>, AudioCodecParameters) = {
            let track = format
                .default_track(TrackType::Audio)
                .or_else(|| format.first_track_known_codec(TrackType::Audio))
                .ok_or(DecodeError::NoAudioTrack)?;
            let codec_params = track
                .codec_params
                .as_ref()
                .and_then(|params| params.audio())
                .cloned()
                .ok_or(DecodeError::NoAudioTrack)?;
            (track.id, track.num_frames, codec_params)
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&codec_params, &dec_opts)
            .map_err(|e| DecodeError::UnsupportedFormat(e.to_string()))?;

        let channels = codec_params
            .channels
            .as_ref()
            .map(|channels| channels.count())
            .unwrap_or(0);
        if channels == 0 || channels > 2 {
            return Err(DecodeError::UnsupportedChannels(channels));
        }
        let source_rate = codec_params.sample_rate.unwrap_or(0);
        if source_rate == 0 {
            return Err(DecodeError::InvalidSampleRate(source_rate));
        }

        let pending = vec![Vec::new(); channels];
        Ok(Self {
            format,
            decoder,
            track_id,
            channels: channels as u16,
            source_rate,
            target_rate: target_sample_rate,
            pending,
            scratch: Vec::new(),
            source_offset: 0,
            output_frames: 0,
            eof: false,
            total_frames,
            filter: crate::resample::LowPass::new(source_rate, target_sample_rate),
        })
    }

    /// Returns the stream's source channel count.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Returns the stream's source sample rate.
    pub fn source_sample_rate(&self) -> u32 {
        self.source_rate
    }

    /// Returns the target (engine) sample rate.
    pub fn target_sample_rate(&self) -> u32 {
        self.target_rate
    }

    /// Source container frame count if the container reports it.
    pub fn total_source_frames(&self) -> Option<u64> {
        self.total_frames
    }

    /// Estimated frame count at the target sample rate (rounded), if known.
    pub fn estimated_target_frames(&self) -> Option<u64> {
        self.total_frames
            .map(|frames| crate::target_frames(frames, self.source_rate, self.target_rate))
    }

    /// Reposition a single-track reader in output frames. The demuxer can land
    /// on an earlier packet. Keep that packet and evaluate the absolute phase
    /// of the requested output frame, including both wings of the low-pass.
    /// On failure the caller must reopen before using a sequential fallback.
    pub fn seek_to_frame(&mut self, frame: u64) -> Result<(), DecodeError> {
        let format = self.format.format_info().format;
        let native = matches!(format, FORMAT_ID_WAVE | FORMAT_ID_FLAC | FORMAT_ID_OGG)
            && self.format.tracks().len() == 1
            && self.format.tracks().iter().any(|track| {
                track.id == self.track_id
                    && track.start_ts.get() == -i64::from(track.delay.unwrap_or_default())
                    && track.time_base == TimeBase::try_from_recip(self.source_rate)
            });
        if !native
            || self
                .estimated_target_frames()
                .is_some_and(|end| frame >= end)
        {
            return Err(DecodeError::Decode(
                "no exact frame seek for this source or position".into(),
            ));
        }
        let source =
            u128::from(frame) * u128::from(self.source_rate) / u128::from(self.target_rate);
        // Ogg timestamps may begin before the first playable frame. Include
        // encoder delay so that seeks near EOF stay within the track interval.
        let delay = self.format.tracks()[0].delay.unwrap_or_default();
        let pre_roll = self.filter.radius() as u128 + 1 + u128::from(delay);
        let ts = i64::try_from(source.saturating_sub(pre_roll))
            .map_err(|_| DecodeError::Decode("seek timestamp overflow".into()))?;
        let pos = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: Timestamp::new(ts),
                    track_id: self.track_id,
                },
            )
            .map_err(|e| DecodeError::Decode(e.to_string()))?;
        if pos.actual_ts.get() > ts || pos.track_id != self.track_id {
            return Err(DecodeError::Decode("inexact decoder seek".into()));
        }
        self.decoder.reset();
        self.pending.iter_mut().for_each(Vec::clear);
        // Vorbis may consume the first packet to rebuild overlap history.
        // Anchor to the first packet that actually yielded playable PCM.
        let first = if format == FORMAT_ID_OGG {
            self.decode_more()?
                .ok_or_else(|| DecodeError::Decode("no PCM at seek position".into()))?
        } else {
            pos.actual_ts
        };
        if first.is_negative() || first.get() > ts {
            return Err(DecodeError::Decode("insufficient seek preroll".into()));
        }
        self.source_offset = first.get() as u64;
        self.output_frames = frame;
        self.eof = false;
        Ok(())
    }

    /// Reads up to `max_frames` frames at the target sample rate.
    ///
    /// Returns `Ok(None)` once the stream has ended and no frames remain.
    pub fn read_chunk(&mut self, max_frames: usize) -> Result<Option<StreamChunk>, DecodeError> {
        let max_frames = max_frames.max(1);
        let channels = self.channels as usize;
        let mut out = vec![vec![0.0_f32; max_frames]; channels];
        let mut out_frames = 0usize;
        let step = self.source_rate as f64 / self.target_rate as f64;

        loop {
            let len = self.pending[0].len();
            // Do not emit an extra fractional frame even when a downsampled
            // chunk ends exactly at the packet boundary before EOF is known.
            let available = crate::target_frames(
                self.source_offset + len as u64,
                self.source_rate,
                self.target_rate,
            );
            while out_frames < max_frames && self.output_frames < available {
                let pos = self.output_frames as f64 * step - self.source_offset as f64;
                let i0 = pos.floor() as usize;
                if i0 >= len || (!self.eof && i0 + 1 + self.filter.radius() >= len) {
                    break;
                }
                let frac = (pos - i0 as f64) as f32;
                for (plane, out_plane) in self.pending.iter().zip(&mut out) {
                    out_plane[out_frames] = self.filter.sample(plane, i0, frac);
                }
                out_frames += 1;
                self.output_frames += 1;
            }

            if out_frames == max_frames {
                self.trim_pending();
                return Ok(Some(self.finish_chunk(channels, out_frames, out)));
            }
            if self.eof {
                if out_frames == 0 {
                    return Ok(None);
                }
                self.pending.iter_mut().for_each(|plane| plane.clear());
                return Ok(Some(self.finish_chunk(channels, out_frames, out)));
            }
            if self.decode_more()?.is_none() {
                self.eof = true;
            }
        }
    }

    fn finish_chunk(
        &self,
        channels: usize,
        frames: usize,
        mut planes: Vec<Vec<f32>>,
    ) -> StreamChunk {
        let mut data = Vec::with_capacity(channels * frames);
        for plane in planes.iter_mut() {
            plane.truncate(frames);
            data.append(plane);
        }
        StreamChunk {
            channels: self.channels,
            frames,
            data,
        }
    }

    fn trim_pending(&mut self) {
        let len = self.pending[0].len();
        let step = self.source_rate as f64 / self.target_rate as f64;
        let next = (self.output_frames as f64 * step).floor() as u64;
        let drop = next
            .saturating_sub(self.filter.radius() as u64)
            .saturating_sub(self.source_offset)
            .min(len as u64) as usize;
        if drop > 0 {
            for plane in &mut self.pending {
                plane.drain(..drop);
            }
            self.source_offset += drop as u64;
        }
    }

    fn decode_more(&mut self) -> Result<Option<Timestamp>, DecodeError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(SymphoniaError::ResetRequired) => return Ok(None),
                Err(err) => return Err(DecodeError::Decode(err.to_string())),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    append_decoded(
                        &decoded,
                        &mut self.pending,
                        &mut self.scratch,
                        self.channels as usize,
                        self.source_rate,
                    )?;
                    if !self.pending[0].is_empty() {
                        return Ok(Some(packet.pts.saturating_add(packet.trim_start)));
                    }
                }
                Err(SymphoniaError::IoError(_)) | Err(SymphoniaError::DecodeError(_)) => {
                    continue;
                }
                Err(err) => return Err(DecodeError::Decode(err.to_string())),
            }
        }
    }
}

fn append_decoded(
    decoded: &GenericAudioBufferRef<'_>,
    planes: &mut [Vec<f32>],
    scratch: &mut Vec<Vec<f32>>,
    expected_channels: usize,
    expected_rate: u32,
) -> Result<(), DecodeError> {
    if decoded.is_unused() {
        return Ok(());
    }
    let spec = decoded.spec();
    let channels = spec.channels().count();
    if channels != expected_channels {
        return Err(DecodeError::UnsupportedChannels(channels));
    }
    let rate = spec.rate();
    if rate == 0 {
        return Err(DecodeError::InvalidSampleRate(rate));
    }
    if rate != expected_rate {
        return Err(DecodeError::Decode(format!(
            "sample rate changed mid-stream from {expected_rate} to {rate}"
        )));
    }
    crate::append_pcm(decoded, planes, scratch);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_bytes;
    use std::f32::consts::PI;

    fn wav_bytes(sample_rate: u32, channels: u16, frames: usize) -> Vec<u8> {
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
        cursor.into_inner()
    }

    #[test]
    fn nonfinite_samples_are_silenced_before_both_resamplers() {
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for x in [
            1.5,
            f32::NAN,
            f32::INFINITY,
            -2.,
            f32::NEG_INFINITY,
            0.25,
            -0.5,
            0.,
        ] {
            writer.write_sample(x).unwrap();
        }
        writer.finalize().unwrap();
        let clean = AudioBuffer::from_planar(2, 4, vec![1.5, 0., 0., -0.5, 0., -2., 0.25, 0.]);
        let decoded = decode_bytes(bytes.get_ref(), Some("wav")).unwrap();
        assert_eq!(decoded.buffer.samples(), clean.samples());
        let source = StreamSource::Bytes {
            data: bytes.into_inner().into(),
            extension: Some("wav".into()),
        };
        for rate in [24_000, 48_000, 96_000] {
            let mut decoder = StreamDecoder::open(&source, rate).unwrap();
            let expected = crate::resample(&clean, 48_000, rate);
            for frame in 0..expected.frames() {
                let chunk = decoder.read_chunk(1).unwrap().unwrap();
                assert_eq!(
                    chunk.data,
                    [expected.sample(0, frame), expected.sample(1, frame)]
                );
            }
            assert!(decoder.read_chunk(1).unwrap().is_none());
        }
    }

    #[test]
    fn streams_wav_with_resampling_and_small_chunks() {
        let bytes = wav_bytes(44_100, 1, 4_410);
        let source = StreamSource::Bytes {
            data: Arc::from(bytes),
            extension: Some("wav".to_string()),
        };
        let mut decoder = StreamDecoder::open(&source, 48_000).unwrap();
        assert_eq!(decoder.channels(), 1);
        assert_eq!(decoder.source_sample_rate(), 44_100);
        assert_eq!(decoder.target_sample_rate(), 48_000);

        let mut frames = 0usize;
        let mut peak = 0.0_f32;
        while let Some(chunk) = decoder.read_chunk(127).unwrap() {
            assert!(chunk.frames <= 127);
            frames += chunk.frames;
            peak = peak.max(chunk.data.iter().fold(0.0_f32, |acc, &v| acc.max(v.abs())));
        }
        assert!((frames as i32 - 4_800).abs() <= 2, "frames={frames}");
        assert!(peak > 0.4);
    }

    #[test]
    fn streamed_output_matches_offline_decode() {
        let bytes = wav_bytes(48_000, 2, 4_800);
        let offline = decode_bytes(&bytes, Some("wav")).unwrap();
        let source = StreamSource::Bytes {
            data: Arc::from(bytes),
            extension: Some("wav".to_string()),
        };
        let mut decoder = StreamDecoder::open(&source, 48_000).unwrap();
        let mut planes = [Vec::new(), Vec::new()];
        while let Some(chunk) = decoder.read_chunk(256).unwrap() {
            assert_eq!(chunk.channels, 2);
            for (channel, plane) in planes.iter_mut().enumerate() {
                plane.extend_from_slice(chunk.channel(channel));
            }
        }
        for (channel, plane) in planes.iter().enumerate() {
            let expected = offline.buffer.channel(channel);
            assert_eq!(plane.len(), expected.len());
            for (a, b) in plane.iter().zip(expected.iter()) {
                assert!((a - b).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn invalid_source_returns_io_error() {
        let source = StreamSource::File(PathBuf::from("/definitely/missing/kokoro.wav"));
        assert!(matches!(
            StreamDecoder::open(&source, 48_000),
            Err(DecodeError::Io(_))
        ));
    }
}
