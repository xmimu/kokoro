//! Audio asset registry and loading for Kokoro.
//!
//! Assets are decoded and resampled on the control thread to the engine's
//! output sample rate, then shared immutably with the audio thread through
//! [`Arc`]. The audio thread never reads files, allocates or locks.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kokoro_decoder::{DecodeError, decode_bytes, decode_file, resample_linear};
use kokoro_types::{AssetId, AudioBuffer};

/// Error returned while loading or registering an asset.
#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    /// Decoding failed.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// No asset with the requested id or name exists.
    #[error("asset not found: {0}")]
    NotFound(String),
    /// The engine configuration has an invalid sample rate.
    #[error("invalid target sample rate: {0}")]
    InvalidSampleRate(u32),
}

/// Immutable metadata of a decoded asset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioMetadata {
    /// Sample rate of the source file before resampling.
    pub original_sample_rate: u32,
    /// Sample rate of the stored buffer (always the engine sample rate).
    pub sample_rate: u32,
    /// Channel count of the stored buffer.
    pub channels: u16,
    /// Number of frames in the stored buffer.
    pub frames: usize,
    /// Duration in seconds.
    pub duration_seconds: f32,
}

/// A decoded, engine-rate audio asset shared with the audio thread.
#[derive(Debug)]
pub struct AudioAsset {
    /// Unique identifier assigned by the [`AssetManager`].
    pub id: AssetId,
    /// Optional logical name (file stem or cache key).
    pub name: Option<Arc<str>>,
    /// Asset metadata.
    pub metadata: AudioMetadata,
    /// Planar PCM buffer at the engine sample rate.
    pub buffer: Arc<AudioBuffer>,
}

impl AudioAsset {
    /// Number of frames in the stored buffer.
    pub fn frames(&self) -> usize {
        self.buffer.frames()
    }

    /// Duration in seconds at the engine sample rate.
    pub fn duration_seconds(&self) -> f32 {
        if self.metadata.sample_rate == 0 {
            0.0
        } else {
            self.buffer.frames() as f32 / self.metadata.sample_rate as f32
        }
    }
}

/// Loads and owns audio assets on the control thread.
///
/// `AssetManager` is not shared with the audio thread. It is owned by the
/// engine's control side and protected by a control-only mutex.
pub struct AssetManager {
    next_id: u64,
    target_sample_rate: u32,
    assets: HashMap<AssetId, Arc<AudioAsset>>,
    by_name: HashMap<String, AssetId>,
    by_path: HashMap<PathBuf, AssetId>,
}

impl AssetManager {
    /// Creates a manager that resamples every loaded asset to `target_sample_rate`.
    pub fn new(target_sample_rate: u32) -> Self {
        Self {
            next_id: 1,
            target_sample_rate,
            assets: HashMap::new(),
            by_name: HashMap::new(),
            by_path: HashMap::new(),
        }
    }

    /// Target sample rate for stored buffers.
    pub fn target_sample_rate(&self) -> u32 {
        self.target_sample_rate
    }

    /// Changes the target sample rate. Existing assets are not re-resampled.
    pub fn set_target_sample_rate(&mut self, sample_rate: u32) {
        self.target_sample_rate = sample_rate;
    }

    /// Number of registered assets.
    pub fn len(&self) -> usize {
        self.assets.len()
    }

    /// Returns `true` when no assets are registered.
    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    /// Loads an audio file from disk, caching by canonical path.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<AssetId, AssetError> {
        let path = path.as_ref();
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.by_path.get(&key) {
            return Ok(id);
        }
        let decoded = decode_file(path)?;
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.to_string_lossy().into_owned());
        let id = self.insert_decoded(Some(name.clone()), decoded.buffer, decoded.sample_rate)?;
        self.by_name.insert(name, id);
        self.by_path.insert(key, id);
        Ok(id)
    }

    /// Loads an audio asset from memory, caching by `key`.
    ///
    /// `extension` is an optional format hint such as `"wav"` or `"ogg"`.
    pub fn load_bytes(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> Result<AssetId, AssetError> {
        if let Some(&id) = self.by_name.get(key) {
            return Ok(id);
        }
        let decoded = decode_bytes(bytes, extension)?;
        let id = self.insert_decoded(Some(key.to_string()), decoded.buffer, decoded.sample_rate)?;
        self.by_name.insert(key.to_string(), id);
        Ok(id)
    }

    /// Registers an already-decoded buffer, resampling it if necessary.
    ///
    /// Useful for generated audio or tests.
    pub fn insert_buffer(
        &mut self,
        name: Option<String>,
        buffer: AudioBuffer,
        original_sample_rate: u32,
    ) -> Result<AssetId, AssetError> {
        let id = self.insert_decoded(name.clone(), buffer, original_sample_rate)?;
        if let Some(name) = name {
            self.by_name.insert(name, id);
        }
        Ok(id)
    }

    fn insert_decoded(
        &mut self,
        name: Option<String>,
        buffer: AudioBuffer,
        original_sample_rate: u32,
    ) -> Result<AssetId, AssetError> {
        if self.target_sample_rate == 0 {
            return Err(AssetError::InvalidSampleRate(self.target_sample_rate));
        }
        if original_sample_rate == 0 {
            return Err(AssetError::InvalidSampleRate(original_sample_rate));
        }
        let buffer = if original_sample_rate == self.target_sample_rate {
            buffer
        } else {
            resample_linear(&buffer, original_sample_rate, self.target_sample_rate)
        };
        let frames = buffer.frames();
        let channels = buffer.channels();
        let metadata = AudioMetadata {
            original_sample_rate,
            sample_rate: self.target_sample_rate,
            channels,
            frames,
            duration_seconds: frames as f32 / self.target_sample_rate as f32,
        };
        let id = AssetId(self.next_id);
        self.next_id += 1;
        let asset = Arc::new(AudioAsset {
            id,
            name: name.map(|n| Arc::<str>::from(n.as_str())),
            metadata,
            buffer: Arc::new(buffer),
        });
        self.assets.insert(id, asset);
        Ok(id)
    }

    /// Returns an asset by id.
    pub fn get(&self, id: AssetId) -> Option<Arc<AudioAsset>> {
        self.assets.get(&id).cloned()
    }

    /// Returns an asset id by logical name or cache key.
    pub fn get_by_name(&self, name: &str) -> Option<AssetId> {
        self.by_name.get(name).copied()
    }

    /// Removes an asset from the registry.
    ///
    /// Voices already playing an event that references the asset keep their
    /// own `Arc` clone, so playback stays valid until they finish.
    pub fn unload(&mut self, id: AssetId) -> Option<Arc<AudioAsset>> {
        let asset = self.assets.remove(&id)?;
        if let Some(name) = &asset.name {
            self.by_name.remove(name.as_ref());
        }
        self.by_path.retain(|_, value| *value != id);
        Some(asset)
    }

    /// Removes all assets.
    pub fn clear(&mut self) {
        self.assets.clear();
        self.by_name.clear();
        self.by_path.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn make_sine(frames: usize, sample_rate: u32) -> AudioBuffer {
        let mut data = Vec::with_capacity(frames);
        for i in 0..frames {
            data.push((2.0 * PI * 440.0 * i as f32 / sample_rate as f32).sin());
        }
        AudioBuffer::from_planar(1, frames, data)
    }

    #[test]
    fn resamples_on_insert() {
        let mut manager = AssetManager::new(48_000);
        let buffer = make_sine(4_410, 44_100);
        let id = manager
            .insert_buffer(Some("tone".into()), buffer, 44_100)
            .unwrap();
        let asset = manager.get(id).unwrap();
        assert_eq!(asset.metadata.original_sample_rate, 44_100);
        assert_eq!(asset.metadata.sample_rate, 48_000);
        assert_eq!(asset.frames(), 4_800);
        assert_eq!(manager.get_by_name("tone"), Some(id));
    }

    #[test]
    fn unload_removes_name_mapping() {
        let mut manager = AssetManager::new(48_000);
        let id = manager
            .insert_buffer(Some("tone".into()), make_sine(100, 48_000), 48_000)
            .unwrap();
        assert!(manager.unload(id).is_some());
        assert!(manager.get(id).is_none());
        assert!(manager.get_by_name("tone").is_none());
    }
}
