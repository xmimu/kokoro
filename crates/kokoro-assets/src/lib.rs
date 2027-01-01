//! Audio asset registry and loading for Kokoro.
//!
//! Assets are decoded and resampled on the control thread to the engine's
//! output sample rate, then shared immutably with the audio thread through
//! [`Arc`]. The audio thread never reads files, allocates or locks.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use kokoro_decoder::{
    DecodeError, StreamDecoder, StreamSource, decode_bytes, decode_file, resample, sanitize_pcm,
};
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
    /// The cache entry was loaded using another mode.
    #[error("asset is already cached with a different load mode: {0}")]
    LoadModeMismatch(String),
    /// Loading this asset would exceed the configured memory budget.
    #[error(
        "memory budget exceeded: used {used_bytes} + requested {requested_bytes} > budget {budget_bytes} bytes"
    )]
    MemoryBudgetExceeded {
        /// Bytes currently used by registered assets.
        used_bytes: usize,
        /// Bytes requested by this asset.
        requested_bytes: usize,
        /// Configured budget in bytes.
        budget_bytes: usize,
    },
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

/// How an asset should be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoadMode {
    /// Decode and resample the entire asset into memory.
    DecompressOnLoad,
    /// Keep the encoded source and decode on background threads during playback.
    Streaming,
}

/// How an asset produces audio.
#[derive(Debug)]
pub enum AssetSource {
    /// Fully decoded planar PCM at the engine sample rate.
    Decoded(Arc<AudioBuffer>),
    /// Streaming source; a background thread decodes and resamples into a ring buffer.
    Streaming(Arc<StreamingSource>),
}

/// Input and target rate for a streaming asset.
#[derive(Debug)]
pub struct StreamingSource {
    /// Encoded input source (file or immutable bytes).
    pub source: StreamSource,
    /// Engine sample rate the stream is resampled to.
    pub target_sample_rate: u32,
}

/// PCM with non-finite samples silenced. Convert on the decoding worker to
/// keep publication under the registry lock independent of the clip length.
pub struct PreparedPcm(AudioBuffer);

impl From<AudioBuffer> for PreparedPcm {
    fn from(mut buffer: AudioBuffer) -> Self {
        sanitize_pcm(buffer.samples_mut());
        Self(buffer)
    }
}

/// An audio asset shared with the audio thread.
#[derive(Debug)]
pub struct AudioAsset {
    /// Monotonic version at this asset ID. Playing voices retain their own version.
    pub revision: u64,
    /// Unique identifier assigned by the [`AssetManager`].
    pub id: AssetId,
    /// Optional logical name (file stem or cache key).
    pub name: Option<Arc<str>>,
    /// Asset metadata.
    pub metadata: AudioMetadata,
    /// Decoded buffer or streaming source.
    pub source: AssetSource,
}

impl AudioAsset {
    /// Number of frames (for decoded assets) or estimated frames (for streaming assets).
    pub fn frames(&self) -> usize {
        self.metadata.frames
    }

    /// Duration in seconds.
    pub fn duration_seconds(&self) -> f32 {
        self.metadata.duration_seconds
    }

    /// Returns the decoded buffer for `DecompressOnLoad` assets.
    pub fn decoded_buffer(&self) -> Option<Arc<AudioBuffer>> {
        match &self.source {
            AssetSource::Decoded(buffer) => Some(buffer.clone()),
            AssetSource::Streaming(_) => None,
        }
    }

    /// Returns the streaming source for `Streaming` assets.
    pub fn streaming_source(&self) -> Option<Arc<StreamingSource>> {
        match &self.source {
            AssetSource::Decoded(_) => None,
            AssetSource::Streaming(source) => Some(source.clone()),
        }
    }

    /// Returns `true` when this asset is streamed from a background decoder.
    pub fn is_streaming(&self) -> bool {
        matches!(self.source, AssetSource::Streaming(_))
    }
}

/// Loads and owns audio assets on the control thread.
///
/// `AssetManager` is not shared with the audio thread. It is owned by the
/// engine's control side and protected by a control-only mutex.
#[derive(Clone)]
pub struct AssetManager {
    next_id: u64,
    target_sample_rate: u32,
    assets: HashMap<AssetId, Arc<AudioAsset>>,
    // File stems and named PCM are display aliases, never keys for encoded data.
    by_name: HashMap<String, AssetId>,
    by_bytes: HashMap<String, AssetId>,
    by_path: HashMap<PathBuf, AssetId>,
    memory_budget: Option<usize>,
    retired: Vec<Weak<AudioAsset>>,
}

impl AssetManager {
    /// Creates a manager that resamples every loaded asset to `target_sample_rate`.
    pub fn new(target_sample_rate: u32) -> Self {
        Self {
            next_id: 1,
            target_sample_rate,
            assets: HashMap::new(),
            by_name: HashMap::new(),
            by_bytes: HashMap::new(),
            by_path: HashMap::new(),
            memory_budget: None,
            retired: Vec::new(),
        }
    }

    /// Sets a payload budget for registered and still-referenced unloaded assets.
    /// `None` means unlimited. Decoder temporaries and external PCM clones are excluded.
    ///
    /// The budget counts decoded PCM buffers and encoded Streaming byte sources.
    /// Existing assets are not evicted; new loads that would exceed the budget
    /// fail with [`AssetError::MemoryBudgetExceeded`].
    pub fn set_memory_budget(&mut self, budget_bytes: Option<usize>) {
        self.memory_budget = budget_bytes;
    }

    /// Returns the configured memory budget, if any.
    pub fn memory_budget(&self) -> Option<usize> {
        self.memory_budget
    }

    /// Returns the current memory usage in bytes counted against the budget.
    pub fn memory_usage_bytes(&self) -> usize {
        self.assets
            .values()
            .map(|asset| asset_bytes(asset))
            .chain(
                self.retired
                    .iter()
                    .filter_map(Weak::upgrade)
                    .map(|asset| asset_bytes(&asset)),
            )
            .fold(0usize, usize::saturating_add)
    }

    fn check_budget(&self, requested_bytes: usize) -> Result<(), AssetError> {
        if let Some(budget) = self.memory_budget
            && self.memory_usage_bytes().saturating_add(requested_bytes) > budget
        {
            return Err(AssetError::MemoryBudgetExceeded {
                used_bytes: self.memory_usage_bytes(),
                requested_bytes,
                budget_bytes: budget,
            });
        }
        Ok(())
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

    /// Loads a file using the requested [`LoadMode`].
    pub fn load_file_with_mode(
        &mut self,
        path: impl AsRef<Path>,
        mode: LoadMode,
    ) -> Result<AssetId, AssetError> {
        match mode {
            LoadMode::DecompressOnLoad => self.load_file(path),
            LoadMode::Streaming => self.load_file_streaming(path),
        }
    }

    /// Look up a canonical file key without opening or decoding the source.
    pub fn cached_file(
        &self,
        canonical_path: &Path,
        mode: LoadMode,
    ) -> Result<Option<AssetId>, AssetError> {
        self.by_path
            .get(canonical_path)
            .map(|&id| self.cached(id, mode))
            .transpose()
    }

    /// Check an explicit encoded byte key, independent of file and PCM names.
    pub fn cached_bytes(&self, key: &str, mode: LoadMode) -> Result<Option<AssetId>, AssetError> {
        self.by_bytes
            .get(key)
            .map(|&id| self.cached(id, mode))
            .transpose()
    }

    /// Loads encoded bytes using the requested [`LoadMode`].
    pub fn load_bytes_with_mode(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> Result<AssetId, AssetError> {
        match mode {
            LoadMode::DecompressOnLoad => self.load_bytes(key, bytes, extension),
            LoadMode::Streaming => self.load_bytes_streaming(key, bytes, extension),
        }
    }

    /// Loads an audio file from disk, caching by canonical path.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<AssetId, AssetError> {
        let path = path.as_ref();
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.by_path.get(&key) {
            return self.cached(id, LoadMode::DecompressOnLoad);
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

    /// Registers a streaming asset from a file path, caching by canonical path.
    ///
    /// The file is only probed on the control thread; audio frames are decoded
    /// on a background thread when an event referencing this asset is played.
    pub fn load_file_streaming(&mut self, path: impl AsRef<Path>) -> Result<AssetId, AssetError> {
        let path = path.as_ref();
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.by_path.get(&key) {
            return self.cached(id, LoadMode::Streaming);
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.to_string_lossy().into_owned());
        let id = self.insert_streaming(Some(name.clone()), StreamSource::File(key.clone()))?;
        self.by_name.insert(name, id);
        self.by_path.insert(key, id);
        Ok(id)
    }

    /// Registers a streaming asset from encoded bytes, caching by `key`.
    pub fn load_bytes_streaming(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> Result<AssetId, AssetError> {
        if let Some(id) = self.cached_bytes(key, LoadMode::Streaming)? {
            return Ok(id);
        }
        self.check_budget(bytes.len())?;
        let data: Arc<[u8]> = Arc::from(bytes);
        let source = StreamSource::Bytes {
            data,
            extension: extension.map(str::to_string),
        };
        let id = self.insert_streaming(Some(key.to_string()), source)?;
        self.by_bytes.insert(key.to_string(), id);
        Ok(id)
    }

    /// Loads and decodes an audio asset from memory, caching by `key`.
    ///
    /// `extension` is an optional format hint such as `"wav"` or `"ogg"`.
    pub fn load_bytes(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> Result<AssetId, AssetError> {
        if let Some(id) = self.cached_bytes(key, LoadMode::DecompressOnLoad)? {
            return Ok(id);
        }
        let decoded = decode_bytes(bytes, extension)?;
        let id = self.insert_decoded(Some(key.to_string()), decoded.buffer, decoded.sample_rate)?;
        self.by_bytes.insert(key.to_string(), id);
        Ok(id)
    }

    /// Decode/probe a replacement before publishing. Existing readers keep the
    /// old Arc. The budget must cover overlapping revisions during a reload.
    pub fn reload_bytes(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> Result<AssetId, AssetError> {
        let Some(&id) = self.by_bytes.get(key) else {
            return self.load_bytes_with_mode(key, bytes, extension, mode);
        };
        let fresh = match mode {
            LoadMode::Streaming => {
                self.check_budget(bytes.len())?;
                self.insert_streaming(
                    Some(key.into()),
                    StreamSource::Bytes {
                        data: Arc::from(bytes),
                        extension: extension.map(str::to_owned),
                    },
                )?
            }
            LoadMode::DecompressOnLoad => {
                let decoded = decode_bytes(bytes, extension)?;
                self.insert_decoded(Some(key.into()), decoded.buffer, decoded.sample_rate)?
            }
        };
        let mut next = self.assets.remove(&fresh).expect("new asset");
        let asset = Arc::get_mut(&mut next).expect("not published yet");
        asset.id = id;
        asset.revision = self.assets[&id].revision.saturating_add(1);
        let old = self.assets.insert(id, next).expect("cached id");
        self.retired.push(Arc::downgrade(&old));
        Ok(id)
    }

    /// Optimistic validation for an off-lock bank build.
    pub fn same_registry(&self, other: &Self) -> bool {
        self.next_id == other.next_id
            && self.assets.len() == other.assets.len()
            && self.assets.iter().all(|(id, asset)| {
                other
                    .assets
                    .get(id)
                    .is_some_and(|other| Arc::ptr_eq(asset, other))
            })
    }

    /// Registers an already-decoded file buffer under its canonical path.
    ///
    /// Supply the original rate. For PCM already converted to the target rate,
    /// use [`Self::insert_resampled`] to retain the original rate as metadata.
    pub fn insert_decoded_file(
        &mut self,
        path: impl AsRef<Path>,
        buffer: impl Into<PreparedPcm>,
        original_sample_rate: u32,
    ) -> Result<AssetId, AssetError> {
        let path = path.as_ref();
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(&id) = self.by_path.get(&key) {
            return self.cached(id, LoadMode::DecompressOnLoad);
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.to_string_lossy().into_owned());
        let id = self.insert_decoded(Some(name.clone()), buffer.into().0, original_sample_rate)?;
        self.by_name.insert(name, id);
        self.by_path.insert(key, id);
        Ok(id)
    }

    /// Registers an already-decoded buffer, resampling it if necessary.
    ///
    /// Non-finite samples are silenced before resampling. The optional name
    /// is a lookup alias and does not reserve an encoded byte key.
    pub fn insert_buffer(
        &mut self,
        name: Option<String>,
        buffer: impl Into<PreparedPcm>,
        original_sample_rate: u32,
    ) -> Result<AssetId, AssetError> {
        let id = self.insert_decoded(name.clone(), buffer.into().0, original_sample_rate)?;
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
            resample(&buffer, original_sample_rate, self.target_sample_rate)
        };
        self.store_pcm(name, buffer, original_sample_rate)
    }

    fn store_pcm(
        &mut self,
        name: Option<String>,
        buffer: AudioBuffer,
        original_sample_rate: u32,
    ) -> Result<AssetId, AssetError> {
        let frames = buffer.frames();
        let channels = buffer.channels();
        let bytes = buffer.len() * std::mem::size_of::<f32>();
        self.check_budget(bytes)?;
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
            revision: 1,
            id,
            name: name.map(|n| Arc::<str>::from(n.as_str())),
            metadata,
            source: AssetSource::Decoded(Arc::new(buffer)),
        });
        self.retired.retain(|asset| asset.strong_count() > 0);
        self.assets.insert(id, asset);
        Ok(id)
    }

    fn insert_streaming(
        &mut self,
        name: Option<String>,
        source: StreamSource,
    ) -> Result<AssetId, AssetError> {
        if self.target_sample_rate == 0 {
            return Err(AssetError::InvalidSampleRate(self.target_sample_rate));
        }
        let decoder = StreamDecoder::open(&source, self.target_sample_rate)?;
        let bytes = match &source {
            StreamSource::File(_) => 0,
            StreamSource::Bytes { data, .. } => data.len(),
        };
        self.check_budget(bytes)?;
        let original_sample_rate = decoder.source_sample_rate();
        let channels = decoder.channels();
        let frames = decoder.estimated_target_frames().unwrap_or(0) as usize;
        drop(decoder);
        let metadata = AudioMetadata {
            original_sample_rate,
            sample_rate: self.target_sample_rate,
            channels,
            frames,
            duration_seconds: if frames == 0 {
                0.0
            } else {
                frames as f32 / self.target_sample_rate as f32
            },
        };
        let id = AssetId(self.next_id);
        self.next_id += 1;
        let asset = Arc::new(AudioAsset {
            revision: 1,
            id,
            name: name.map(|n| Arc::<str>::from(n.as_str())),
            metadata,
            source: AssetSource::Streaming(Arc::new(StreamingSource {
                source,
                target_sample_rate: self.target_sample_rate,
            })),
        });
        self.retired.retain(|asset| asset.strong_count() > 0);
        self.assets.insert(id, asset);
        Ok(id)
    }

    /// Returns an asset by id.
    pub fn get(&self, id: AssetId) -> Option<Arc<AudioAsset>> {
        self.assets.get(&id).cloned()
    }

    /// Check identity and target rate. Asset IDs and revisions are local to a registry.
    pub fn is_current(&self, asset: &Arc<AudioAsset>) -> bool {
        asset.metadata.sample_rate == self.target_sample_rate
            && self
                .assets
                .get(&asset.id)
                .is_some_and(|a| Arc::ptr_eq(a, asset))
    }

    /// Resolve an encoded byte key first, then a file stem or PCM name.
    pub fn get_by_name(&self, name: &str) -> Option<AssetId> {
        self.by_bytes
            .get(name)
            .or_else(|| self.by_name.get(name))
            .copied()
    }

    /// Removes an asset from the registry.
    ///
    /// Voices already playing an event that references the asset keep their
    /// own `Arc` clone, so playback stays valid until they finish.
    pub fn unload(&mut self, id: AssetId) -> Option<Arc<AudioAsset>> {
        let asset = self.assets.remove(&id)?;
        self.retired.push(Arc::downgrade(&asset));
        if let Some(name) = &asset.name {
            for index in [&mut self.by_name, &mut self.by_bytes] {
                if index.get(name.as_ref()) == Some(&id) {
                    index.remove(name.as_ref());
                }
            }
        }
        self.by_path.retain(|_, value| *value != id);
        Some(asset)
    }

    /// Removes all assets.
    pub fn clear(&mut self) {
        self.retired
            .extend(self.assets.values().map(Arc::downgrade));
        self.assets.clear();
        self.by_name.clear();
        self.by_bytes.clear();
        self.by_path.clear();
        self.retired.retain(|asset| asset.strong_count() > 0);
    }

    fn cached(&self, id: AssetId, mode: LoadMode) -> Result<AssetId, AssetError> {
        let asset = &self.assets[&id];
        if asset.is_streaming() == (mode == LoadMode::Streaming) {
            Ok(id)
        } else {
            Err(AssetError::LoadModeMismatch(
                asset.name.as_deref().unwrap_or("").to_string(),
            ))
        }
    }

    /// Registers PCM already converted to the target rate, preserving source metadata.
    pub fn insert_resampled(
        &mut self,
        name: String,
        path: Option<PathBuf>,
        buffer: impl Into<PreparedPcm>,
        original_rate: u32,
    ) -> Result<AssetId, AssetError> {
        // A concurrent load can have published a different revision by now.
        // Never edit metadata on a cache hit, even if its Arc is unique.
        let path = path.map(|p| p.canonicalize().unwrap_or(p));
        let cached = match &path {
            Some(key) => self.cached_file(key, LoadMode::DecompressOnLoad)?,
            None => self.cached_bytes(&name, LoadMode::DecompressOnLoad)?,
        };
        if let Some(id) = cached {
            return Ok(id);
        }
        if self.target_sample_rate == 0 || original_rate == 0 {
            return Err(AssetError::InvalidSampleRate(0));
        }
        let id = self.store_pcm(Some(name.clone()), buffer.into().0, original_rate)?;
        if let Some(key) = path {
            self.by_name.insert(name, id);
            self.by_path.insert(key, id);
        } else {
            self.by_bytes.insert(name, id);
        }
        Ok(id)
    }
}

fn asset_bytes(asset: &AudioAsset) -> usize {
    match &asset.source {
        AssetSource::Decoded(buffer) => buffer.len() * std::mem::size_of::<f32>(),
        AssetSource::Streaming(source) => match &source.source {
            StreamSource::File(_) => 0,
            StreamSource::Bytes { data, .. } => data.len(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn file_stems_and_byte_keys_remain_independent_on_load_reload_and_unload() {
        let path = kokoro_testdata::path("tone_440_1s.wav");
        let key = "tone_440_1s";
        let bytes = kokoro_testdata::STEREO_WAV;
        for mode in [LoadMode::DecompressOnLoad, LoadMode::Streaming] {
            for file_first in [false, true] {
                let mut assets = AssetManager::new(48_000);
                if file_first {
                    assets.load_file_with_mode(&path, mode).unwrap();
                    assert_eq!(assets.cached_bytes(key, mode).unwrap(), None);
                }
                let memory = assets
                    .load_bytes_with_mode(key, bytes, Some("wav"), mode)
                    .unwrap();
                let disk = assets.load_file_with_mode(&path, mode).unwrap();
                assert_ne!(disk, memory);
                assert_eq!(assets.get_by_name(key), Some(memory));
                assert_eq!(assets.cached_bytes(key, mode).unwrap(), Some(memory));
                assert_eq!(
                    assets.reload_bytes(key, bytes, Some("wav"), mode).unwrap(),
                    memory
                );
                assert_eq!(assets.get(memory).unwrap().revision, 2);
                assert_eq!(assets.get(memory).unwrap().metadata.channels, 2);
                assert_eq!(assets.load_file_with_mode(&path, mode).unwrap(), disk);
                assert_eq!(assets.get(disk).unwrap().revision, 1);
                assert_eq!(assets.get(disk).unwrap().metadata.channels, 1);
                assets.unload(memory);
                assert_eq!(assets.cached_bytes(key, mode).unwrap(), None);
                assert_eq!(assets.get_by_name(key), Some(disk));
                assets.clear();
                assert!(assets.get_by_name(key).is_none());
            }
        }
    }

    #[test]
    fn raw_pcm_is_sanitized_before_resampling_and_has_no_encoded_key() {
        let mut assets = AssetManager::new(48_000);
        let raw = || {
            AudioBuffer::from_planar(
                1,
                5,
                vec![1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25],
            )
        };
        let clean = AudioBuffer::from_planar(1, 5, vec![1.5, 0., 0., 0., -0.25]);
        for rate in [24_000, 48_000, 96_000] {
            let id = assets
                .insert_buffer(Some("tone".into()), raw(), rate)
                .unwrap();
            let expected = resample(&clean, rate, 48_000);
            let pcm = assets.get(id).unwrap().decoded_buffer().unwrap();
            assert_eq!(pcm.samples(), expected.samples());
            assert_eq!(
                assets
                    .cached_bytes("tone", LoadMode::DecompressOnLoad)
                    .unwrap(),
                None
            );
        }
        let disk = assets
            .insert_decoded_file("tone.wav", raw(), 48_000)
            .unwrap();
        let memory = assets
            .insert_resampled("tone".into(), None, raw(), 48_000)
            .unwrap();
        assert_ne!(disk, memory);
        for id in [disk, memory] {
            let pcm = assets.get(id).unwrap().decoded_buffer().unwrap();
            assert_eq!(pcm.samples(), clean.samples());
        }
        assets.unload(disk);
        assert_eq!(assets.get_by_name("tone"), Some(memory));
        assets.clear();
        assert_eq!(assets.get_by_name("tone"), None);
    }

    #[test]
    fn reloading_without_readers_keeps_only_the_current_payload_charged() {
        let bytes = kokoro_testdata::TONE_WAV;
        for mode in [LoadMode::DecompressOnLoad, LoadMode::Streaming] {
            let mut assets = AssetManager::new(48000);
            let id = assets
                .reload_bytes("tone", bytes, Some("wav"), mode)
                .unwrap();
            let used = assets.memory_usage_bytes();
            assets.set_memory_budget(Some(used * 2));
            for revision in 2..=10 {
                assert_eq!(
                    assets
                        .reload_bytes("tone", bytes, Some("wav"), mode)
                        .unwrap(),
                    id
                );
                assert_eq!(assets.get(id).unwrap().revision, revision);
                assert_eq!(assets.memory_usage_bytes(), used);
            }
        }
    }

    #[test]
    fn late_decode_cannot_modify_metadata_on_a_file_cache_hit() {
        let mut assets = AssetManager::new(48000);
        let path = PathBuf::from("same-file.wav");
        let id = assets
            .insert_decoded_file(&path, AudioBuffer::new(1, 441), 44100)
            .unwrap();
        let old = assets.get(id).unwrap().metadata;
        let second = assets
            .insert_resampled(
                "same-file".into(),
                Some(path),
                AudioBuffer::new(1, 12),
                32000,
            )
            .unwrap();
        assert_eq!(second, id);
        assert_eq!(assets.get(id).unwrap().metadata, old);
    }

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
    fn registers_streaming_asset_from_bytes() {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 44_100,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
            for _ in 0..4_410 {
                writer.write_sample(1000_i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        let bytes = cursor.into_inner();
        let mut manager = AssetManager::new(48_000);
        let id = manager
            .load_bytes_streaming("stream.wav", &bytes, Some("wav"))
            .unwrap();
        let asset = manager.get(id).unwrap();
        assert!(asset.is_streaming());
        assert!(asset.decoded_buffer().is_none());
        assert!(asset.streaming_source().is_some());
        assert_eq!(asset.metadata.original_sample_rate, 44_100);
        assert_eq!(asset.metadata.sample_rate, 48_000);
        assert_eq!(asset.metadata.channels, 1);
        assert_eq!(manager.get_by_name("stream.wav"), Some(id));
    }

    #[test]
    fn enforces_memory_budget() {
        let mut manager = AssetManager::new(48_000);
        manager.set_memory_budget(Some(500));
        let buffer = make_sine(100, 48_000); // 400 bytes
        let id = manager
            .insert_buffer(Some("small".into()), buffer, 48_000)
            .unwrap();
        assert_eq!(manager.memory_usage_bytes(), 400);
        let too_big = make_sine(100, 48_000);
        assert!(matches!(
            manager.insert_buffer(Some("big".into()), too_big, 48_000),
            Err(AssetError::MemoryBudgetExceeded { .. })
        ));
        manager.unload(id);
        assert_eq!(manager.memory_usage_bytes(), 0);
        manager.set_memory_budget(None);
        manager
            .insert_buffer(Some("unlimited".into()), make_sine(1_000, 48_000), 48_000)
            .unwrap();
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

    #[test]
    fn unloading_a_shadowed_name_preserves_the_new_mapping_and_live_budget() {
        let mut manager = AssetManager::new(48_000);
        let old = manager
            .insert_buffer(Some("same".into()), make_sine(100, 48_000), 48_000)
            .unwrap();
        let pinned = manager.get(old).unwrap();
        let new = manager
            .insert_buffer(Some("same".into()), make_sine(100, 48_000), 48_000)
            .unwrap();
        manager.unload(old);
        assert_eq!(manager.get_by_name("same"), Some(new));
        assert_eq!(manager.memory_usage_bytes(), 800);
        drop(pinned);
        assert_eq!(manager.memory_usage_bytes(), 400);
    }

    #[test]
    fn requesting_another_load_mode_is_an_explicit_error() {
        let bytes = kokoro_testdata::TONE_WAV;
        let mut manager = AssetManager::new(48_000);
        manager.load_bytes("same", bytes, Some("wav")).unwrap();
        assert!(matches!(
            manager.load_bytes_streaming("same", bytes, Some("wav")),
            Err(AssetError::LoadModeMismatch(_))
        ));
        manager
            .load_bytes_streaming("other", bytes, Some("wav"))
            .unwrap();
        assert!(matches!(
            manager.load_bytes("other", bytes, Some("wav")),
            Err(AssetError::LoadModeMismatch(_))
        ));
    }
}
