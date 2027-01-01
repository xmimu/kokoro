//! Core types shared by every crate in the Kokoro audio middleware.
//!
//! This crate is intentionally dependency-free and does not know about any
//! game engine. It defines identifiers, handles, audio configuration and the
//! planar [`AudioBuffer`] used across the runtime.

#![forbid(unsafe_code)]

use std::fmt;

/// Identifier of a decoded audio asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId(pub u64);

/// Identifier of an audio event (for example `SFX.Gun.Fire`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventId(pub u64);

/// Identifier of a mixer bus.
///
/// [`BusId::MASTER`] (`0`) is always reserved for the master bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BusId(pub u32);

impl BusId {
    /// The identifier of the master bus.
    pub const MASTER: BusId = BusId(0);

    /// Returns the raw numeric id.
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Identifier of a spatial emitter that can move independently of its voices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EmitterId(pub u32);

/// Stable identity of a gameplay owner, independent of its emitter positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AudioObjectId(pub u64);

/// Handle for an independent dynamic mix layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MixLayerId(pub u64);

/// Monotonic handle to a playing voice.
///
/// Handles are never reused, which eliminates the classic ABA problem where an
/// old handle accidentally controls a newly allocated voice. Control-side APIs
/// accept a handle and translate it into a command for the audio thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VoiceHandle(pub u64);

impl VoiceHandle {
    /// Returns the raw numeric id.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identity of a posted event, distinct from its current voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EventInstanceId(pub u64);

/// Global audio processing configuration.
///
/// The runtime never hard-codes a sample rate. The backend decides the actual
/// output format and the engine is configured to match it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// Output sample rate in Hz (for example `44_100` or `48_000`).
    pub sample_rate: u32,
    /// Number of output channels. Kokoro 0.1 supports mono (`1`) and stereo (`2`).
    pub channels: u16,
    /// Maximum number of frames rendered in a single internal block.
    ///
    /// All realtime buffers are sized from this value. Backends may hand the
    /// renderer larger callbacks; the renderer splits them into blocks of at
    /// most this size without allocating.
    pub max_block_size: usize,
}

impl AudioConfig {
    /// Creates a stereo `48 kHz` configuration with a `512` frame block size.
    pub const fn stereo_48k() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            max_block_size: 512,
        }
    }

    /// Creates a stereo `44.1 kHz` configuration with a `512` frame block size.
    pub const fn stereo_44k() -> Self {
        Self {
            sample_rate: 44_100,
            channels: 2,
            max_block_size: 512,
        }
    }

    /// Returns an error message if the configuration is invalid.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.sample_rate == 0 {
            return Err("sample_rate must be greater than zero");
        }
        if self.channels == 0 || self.channels > 2 {
            return Err("channels must be 1 (mono) or 2 (stereo)");
        }
        if self.max_block_size == 0 {
            return Err("max_block_size must be greater than zero");
        }
        Ok(())
    }

    /// Converts milliseconds to frames at this configuration's sample rate.
    pub fn ms_to_frames(&self, ms: f32) -> usize {
        ms_to_frames(self.sample_rate, ms)
    }

    /// Converts frames to milliseconds at this configuration's sample rate.
    pub fn frames_to_ms(&self, frames: usize) -> f32 {
        frames_to_ms(self.sample_rate, frames)
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self::stereo_48k()
    }
}

/// Converts milliseconds to a number of frames, clamped to zero.
pub fn ms_to_frames(sample_rate: u32, ms: f32) -> usize {
    if ms <= 0.0 || sample_rate == 0 {
        return 0;
    }
    ((ms as f64 / 1000.0) * sample_rate as f64).round() as usize
}

/// Converts a number of frames to milliseconds.
pub fn frames_to_ms(sample_rate: u32, frames: usize) -> f32 {
    if sample_rate == 0 {
        return 0.0;
    }
    (frames as f64 / sample_rate as f64 * 1000.0) as f32
}

/// Planar audio buffer holding `f32` samples.
///
/// Layout is **planar**: all frames of channel 0 are stored first, followed by
/// all frames of channel 1 (`[L0, L1, ..., R0, R1, ...]`). Planar buffers make
/// most DSP operations simpler and avoid per-sample de-interleaving.
///
/// # Realtime safety
///
/// `AudioBuffer` owns a `Vec<f32>`. In the audio thread it must be preallocated
/// during engine construction and only mutated through the allocation-free
/// methods on this type. Never create an `AudioBuffer` inside `render`.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBuffer {
    channels: u16,
    frames: usize,
    data: Vec<f32>,
}

impl AudioBuffer {
    /// Creates a silent buffer with `channels` channels and `frames` frames.
    pub fn new(channels: u16, frames: usize) -> Self {
        assert!(channels > 0, "channels must be greater than zero");
        let samples = channels as usize * frames;
        Self {
            channels,
            frames,
            data: vec![0.0; samples],
        }
    }

    /// Creates a buffer from planar sample data.
    ///
    /// Panics if `data.len()` is not `channels * frames`.
    pub fn from_planar(channels: u16, frames: usize, data: Vec<f32>) -> Self {
        assert!(channels > 0, "channels must be greater than zero");
        assert_eq!(
            data.len(),
            channels as usize * frames,
            "planar data length must equal channels * frames"
        );
        Self {
            channels,
            frames,
            data,
        }
    }

    /// Number of channels.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Number of frames currently addressable in the buffer.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Number of samples (`channels * frames`).
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns `true` when the buffer contains no frames.
    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }

    /// All samples in planar order.
    pub fn samples(&self) -> &[f32] {
        &self.data
    }

    /// All samples in planar order, mutable.
    pub fn samples_mut(&mut self) -> &mut [f32] {
        &mut self.data
    }

    /// Returns the samples of channel `channel`.
    ///
    /// Panics if `channel >= channels`.
    pub fn channel(&self, channel: usize) -> &[f32] {
        let stride = self.frames;
        &self.data[channel * stride..(channel + 1) * stride]
    }

    /// Returns the samples of channel `channel`, mutable.
    pub fn channel_mut(&mut self, channel: usize) -> &mut [f32] {
        let stride = self.frames;
        &mut self.data[channel * stride..(channel + 1) * stride]
    }

    /// Returns one sample by channel and frame.
    ///
    /// Panics if the channel or frame is out of bounds.
    pub fn sample(&self, channel: usize, frame: usize) -> f32 {
        self.data[channel * self.frames + frame]
    }

    /// Returns a mutable reference to one sample by channel and frame.
    ///
    /// Panics if the channel or frame is out of bounds.
    pub fn sample_mut(&mut self, channel: usize, frame: usize) -> &mut f32 {
        &mut self.data[channel * self.frames + frame]
    }

    /// Returns the first `frames` samples of channel `channel`.
    pub fn channel_prefix(&self, channel: usize, frames: usize) -> &[f32] {
        let start = channel * self.frames;
        &self.data[start..start + frames.min(self.frames)]
    }

    /// Returns the first `frames` samples of channel `channel`, mutable.
    pub fn channel_prefix_mut(&mut self, channel: usize, frames: usize) -> &mut [f32] {
        let start = channel * self.frames;
        let len = frames.min(self.frames);
        &mut self.data[start..start + len]
    }

    /// Sets every sample to zero.
    pub fn clear(&mut self) {
        self.data.fill(0.0);
    }

    /// Zeroes the first `frames` frames of every channel, leaving the rest
    /// untouched. Allocation-free.
    pub fn clear_prefix(&mut self, frames: usize) {
        let frames = frames.min(self.frames);
        for channel in 0..self.channels as usize {
            let start = channel * self.frames;
            self.data[start..start + frames].fill(0.0);
        }
    }

    /// Copies `src` into `self`, starting at frame 0.
    ///
    /// Both buffers must have the same channel count, and `src.frames()` must
    /// not exceed `self.frames()`.
    pub fn copy_from(&mut self, src: &AudioBuffer) {
        assert_eq!(self.channels, src.channels, "channel count mismatch");
        assert!(
            src.frames <= self.frames,
            "source has more frames than destination"
        );
        let frames = src.frames;
        for channel in 0..self.channels as usize {
            let dst_start = channel * self.frames;
            let src_start = channel * src.frames;
            self.data[dst_start..dst_start + frames]
                .copy_from_slice(&src.data[src_start..src_start + frames]);
        }
    }

    /// Adds `src * gain` into `self` frame by frame.
    ///
    /// Channel counts must match and `src.frames()` must not exceed
    /// `self.frames()`. Allocation-free.
    pub fn add_from_scaled(&mut self, src: &AudioBuffer, gain: f32) {
        if gain == 0.0 {
            return;
        }
        assert_eq!(self.channels, src.channels, "channel count mismatch");
        assert!(
            src.frames <= self.frames,
            "source has more frames than destination"
        );
        let frames = src.frames;
        for channel in 0..self.channels as usize {
            let dst_start = channel * self.frames;
            let src_start = channel * src.frames;
            for i in 0..frames {
                self.data[dst_start + i] += src.data[src_start + i] * gain;
            }
        }
    }

    /// Copies the first `frames` frames of `src` into `self`.
    ///
    /// Channel counts must match. Allocation-free.
    pub fn copy_prefix_from(&mut self, src: &AudioBuffer, frames: usize) {
        assert_eq!(self.channels, src.channels, "channel count mismatch");
        let frames = frames.min(self.frames).min(src.frames);
        for channel in 0..self.channels as usize {
            let dst_start = channel * self.frames;
            let src_start = channel * src.frames;
            self.data[dst_start..dst_start + frames]
                .copy_from_slice(&src.data[src_start..src_start + frames]);
        }
    }

    /// Adds the first `frames` frames of `src * gain` into `self`.
    ///
    /// Channel counts must match. Allocation-free.
    pub fn add_prefix_from_scaled(&mut self, src: &AudioBuffer, frames: usize, gain: f32) {
        if gain == 0.0 {
            return;
        }
        assert_eq!(self.channels, src.channels, "channel count mismatch");
        let frames = frames.min(self.frames).min(src.frames);
        for channel in 0..self.channels as usize {
            let dst_start = channel * self.frames;
            let src_start = channel * src.frames;
            for i in 0..frames {
                self.data[dst_start + i] += src.data[src_start + i] * gain;
            }
        }
    }

    /// Copies the first `frames` frames of `src` into `self` starting at
    /// `dst_frame`. Channel counts must match. Allocation-free.
    pub fn copy_prefix_into_at(&mut self, dst_frame: usize, src: &AudioBuffer, frames: usize) {
        assert_eq!(self.channels, src.channels, "channel count mismatch");
        if dst_frame >= self.frames {
            return;
        }
        let frames = frames.min(self.frames - dst_frame).min(src.frames);
        for channel in 0..self.channels as usize {
            let dst_start = channel * self.frames + dst_frame;
            let src_start = channel * src.frames;
            self.data[dst_start..dst_start + frames]
                .copy_from_slice(&src.data[src_start..src_start + frames]);
        }
    }

    /// Returns the maximum absolute sample value in the first `frames` frames.
    pub fn peak_prefix(&self, frames: usize) -> f32 {
        let frames = frames.min(self.frames);
        let mut peak = 0.0_f32;
        for channel in 0..self.channels as usize {
            let start = channel * self.frames;
            for &s in &self.data[start..start + frames] {
                peak = peak.max(s.abs());
            }
        }
        peak
    }

    /// Copies a single channel slice into `channel`, starting at `dst_frame`.
    ///
    /// The slice is truncated if it does not fit. Allocation-free.
    pub fn write_channel_prefix(&mut self, channel: usize, dst_frame: usize, src: &[f32]) {
        if channel >= self.channels as usize || dst_frame >= self.frames {
            return;
        }
        let available = self.frames - dst_frame;
        let len = src.len().min(available);
        let start = channel * self.frames + dst_frame;
        self.data[start..start + len].copy_from_slice(&src[..len]);
    }

    /// Returns the maximum absolute sample value in the buffer.
    pub fn peak(&self) -> f32 {
        self.data.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()))
    }

    /// Returns the root-mean-square level of the buffer.
    pub fn rms(&self) -> f32 {
        if self.data.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.data.iter().map(|s| s * s).sum();
        (sum / self.data.len() as f32).sqrt()
    }

    /// Returns `true` when every sample is below `epsilon` in absolute value.
    pub fn is_silent(&self, epsilon: f32) -> bool {
        self.data.iter().all(|s| s.abs() <= epsilon)
    }

    /// Ensures every sample is within `[-1.0, 1.0]`.
    pub fn clamp(&mut self) {
        for sample in &mut self.data {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }

    /// Interleaves the first `frames` frames into `out` (`channels` interleaved).
    ///
    /// `out.len()` must be at least `frames * channels`; extra values are left
    /// untouched. Allocation-free.
    pub fn interleave_prefix_into(&self, frames: usize, out: &mut [f32]) {
        let frames = frames.min(self.frames);
        debug_assert!(out.len() >= frames * self.channels as usize);
        let channels = self.channels as usize;
        for i in 0..frames {
            for channel in 0..channels {
                out[i * channels + channel] = self.data[channel * self.frames + i];
            }
        }
    }
}

impl fmt::Display for AudioConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} Hz, {} ch, block {}",
            self.sample_rate, self.channels, self.max_block_size
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_layout_is_planar() {
        let mut buffer = AudioBuffer::new(2, 3);
        buffer.channel_mut(0).copy_from_slice(&[1.0, 2.0, 3.0]);
        buffer.channel_mut(1).copy_from_slice(&[4.0, 5.0, 6.0]);
        assert_eq!(buffer.samples(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(buffer.channel(0), &[1.0, 2.0, 3.0]);
        assert_eq!(buffer.channel(1), &[4.0, 5.0, 6.0]);

        let mut interleaved = [0.0; 6];
        buffer.interleave_prefix_into(3, &mut interleaved);
        assert_eq!(interleaved, [1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
    }

    #[test]
    fn add_from_scaled_mixes() {
        let mut dst = AudioBuffer::new(1, 2);
        dst.channel_mut(0).copy_from_slice(&[1.0, 2.0]);
        let src = AudioBuffer::from_planar(1, 2, vec![0.5, 0.5]);
        dst.add_from_scaled(&src, 2.0);
        assert_eq!(dst.channel(0), &[2.0, 3.0]);
    }

    #[test]
    fn ms_frames_round_trip() {
        assert_eq!(ms_to_frames(48_000, 10.0), 480);
        assert!((frames_to_ms(48_000, 480) - 10.0).abs() < 1e-4);
    }

    #[test]
    fn config_validation() {
        assert!(AudioConfig::default().validate().is_ok());
        let bad = AudioConfig {
            sample_rate: 0,
            ..AudioConfig::default()
        };
        assert!(bad.validate().is_err());
    }
}
