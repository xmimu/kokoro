use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use crossbeam_queue::ArrayQueue;
use kokoro_assets::{AssetError, AssetManager, AudioAsset, LoadMode, StreamingSource};
use kokoro_decoder::{DecodeError, decode_bytes, decode_file};
use kokoro_dsp::AudioEffect;
use kokoro_spatial::Listener;
use kokoro_types::{AssetId, AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle};

use crate::command::{AudioCommand, PlayOptions};
use crate::config::EngineConfig;
use crate::error::{EngineError, EngineResult};
use crate::event::{EventDefinition, SelectionMode};
use crate::parameters::{ShortName, shuffle_step};
use crate::renderer::Garbage;
use crate::rng::XorShift64;
use crate::shared::{EngineShared, EngineStats};
use crate::snapshot::{BusSendState, BusState, EffectParamState, Snapshot};
use crate::stream::{StreamControl, spawn_stream};

#[allow(dead_code)]
struct BusRecord {
    name: Arc<str>,
    parent: Option<BusId>,
    volume: f32,
    muted: bool,
    solo: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct ControlSelectionState {
    sequence: u64,
    shuffle_offset: u64,
}

/// Handle for an asynchronous asset load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AssetLoadHandle(pub u64);

impl AssetLoadHandle {
    /// Returns the raw load handle value.
    pub fn raw(self) -> u64 {
        self.0
    }
}

struct AsyncLoadEntry {
    receiver: Receiver<Result<(AudioBuffer, u32), DecodeError>>,
    name: String,
    path: Option<PathBuf>,
}

struct VoiceStream {
    stream_id: u64,
    source: Arc<StreamingSource>,
    looping: bool,
}

struct ControlState {
    assets: AssetManager,
    events: HashMap<EventId, Arc<EventDefinition>>,
    event_names: HashMap<String, EventId>,
    buses: HashMap<BusId, BusRecord>,
    bus_names: HashMap<String, BusId>,
    bus_sends: HashMap<(BusId, BusId), f32>,
    snapshots: HashMap<String, Snapshot>,
    effect_params: HashMap<(BusId, String, String), f32>,
    switches: HashMap<String, String>,
    states: HashMap<String, String>,
    selection_states: HashMap<EventId, ControlSelectionState>,
    streams: HashMap<u64, StreamControl>,
    voice_streams: HashMap<VoiceHandle, VoiceStream>,
    async_loads: HashMap<u64, AsyncLoadEntry>,
    next_event_id: u64,
    next_bus_id: u32,
    next_stream_id: u64,
    next_load_id: u64,
    emitter_count: u32,
    rng: XorShift64,
}

struct ControlInner {
    config: EngineConfig,
    commands: Arc<ArrayQueue<AudioCommand>>,
    garbage: Arc<ArrayQueue<Garbage>>,
    shared: Arc<EngineShared>,
    state: Mutex<ControlState>,
    next_voice: AtomicU64,
    next_emitter: AtomicU64,
}

/// Control-thread handle to a Kokoro engine.
///
/// `EngineControl` is cheap to clone, `Send + Sync`, and safe to share between
/// control threads. It never touches audio-thread state directly; all runtime
/// mutations are delivered through a bounded lock-free command queue.
#[derive(Clone)]
pub struct EngineControl {
    inner: Arc<ControlInner>,
}

impl EngineControl {
    pub(crate) fn new(
        config: EngineConfig,
        commands: Arc<ArrayQueue<AudioCommand>>,
        shared: Arc<EngineShared>,
        garbage: Arc<ArrayQueue<Garbage>>,
    ) -> Self {
        let mut buses = HashMap::new();
        let mut bus_names = HashMap::new();
        buses.insert(
            BusId::MASTER,
            BusRecord {
                name: Arc::from("Master"),
                parent: None,
                volume: 1.0,
                muted: false,
                solo: false,
            },
        );
        bus_names.insert("Master".to_string(), BusId::MASTER);

        let state = ControlState {
            assets: AssetManager::new(config.audio.sample_rate),
            events: HashMap::new(),
            event_names: HashMap::new(),
            buses,
            bus_names,
            bus_sends: HashMap::new(),
            snapshots: HashMap::new(),
            effect_params: HashMap::new(),
            switches: HashMap::new(),
            states: HashMap::new(),
            selection_states: HashMap::new(),
            streams: HashMap::new(),
            voice_streams: HashMap::new(),
            async_loads: HashMap::new(),
            next_event_id: 1,
            next_bus_id: 1,
            next_stream_id: 1,
            next_load_id: 1,
            emitter_count: 0,
            rng: XorShift64::new(0x9e37_79b9_7f4a_7c15),
        };

        Self {
            inner: Arc::new(ControlInner {
                config,
                commands,
                garbage,
                shared,
                state: Mutex::new(state),
                next_voice: AtomicU64::new(1),
                next_emitter: AtomicU64::new(1),
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn send(&self, command: AudioCommand) -> EngineResult<()> {
        match self.inner.commands.push(command) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.inner
                    .shared
                    .dropped_commands
                    .fetch_add(1, Ordering::Relaxed);
                Err(EngineError::CommandQueueFull)
            }
        }
    }

    /// Engine configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.inner.config
    }

    /// Audio format used by the engine and renderer.
    pub fn audio_config(&self) -> AudioConfig {
        self.inner.config.audio
    }

    /// Drains garbage returned by the audio thread. Call from the control
    /// thread periodically (for example once per frame).
    ///
    /// Garbage is also drained by [`EngineControl::stats`].
    pub fn maintain(&self) {
        self.drain_garbage();
    }

    fn drain_garbage(&self) {
        let mut streams = Vec::new();
        while let Some(item) = self.inner.garbage.pop() {
            if let Garbage::Stream(handle) = item {
                let id = handle.id;
                drop(handle);
                let mut state = self.lock_state();
                state.voice_streams.retain(|_, info| info.stream_id != id);
                if let Some(control) = state.streams.remove(&id) {
                    streams.push(control);
                }
            }
        }
        for mut control in streams {
            control.stop_and_join();
        }
    }

    fn stop_stream(&self, id: u64) {
        let control = self.lock_state().streams.remove(&id);
        if let Some(mut control) = control {
            control.stop_and_join();
        }
    }

    /// Returns a snapshot of engine statistics and the audio clock.
    pub fn stats(&self) -> EngineStats {
        self.drain_garbage();
        self.inner
            .shared
            .snapshot(self.inner.config.audio.sample_rate)
    }

    /// Current audio clock in sample frames.
    pub fn sample_position(&self) -> u64 {
        self.inner.shared.sample_position.load(Ordering::Relaxed)
    }

    /// Current audio clock in seconds.
    pub fn audio_time_seconds(&self) -> f64 {
        let sr = self.inner.config.audio.sample_rate;
        if sr == 0 {
            0.0
        } else {
            self.sample_position() as f64 / sr as f64
        }
    }

    // ------------------------------------------------------------------
    // Assets
    // ------------------------------------------------------------------

    /// Loads an asset file using the requested [`LoadMode`].
    pub fn load_asset_file_with_mode(
        &self,
        path: impl AsRef<Path>,
        mode: LoadMode,
    ) -> EngineResult<AssetId> {
        match mode {
            LoadMode::DecompressOnLoad => self.load_asset_file(path),
            LoadMode::Streaming => self.load_asset_file_streaming(path),
        }
    }

    /// Loads asset bytes using the requested [`LoadMode`].
    pub fn load_asset_bytes_with_mode(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> EngineResult<AssetId> {
        match mode {
            LoadMode::DecompressOnLoad => self.load_asset_bytes(key, bytes, extension),
            LoadMode::Streaming => self.load_asset_bytes_streaming(key, bytes, extension),
        }
    }

    /// Loads and decodes an audio file, caching by path.
    pub fn load_asset_file(&self, path: impl AsRef<Path>) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.assets.load_file(path)?)
    }

    /// Registers a streaming audio asset from a file path, caching by path.
    pub fn load_asset_file_streaming(&self, path: impl AsRef<Path>) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.assets.load_file_streaming(path)?)
    }

    /// Registers a streaming audio asset from memory, caching by `key`.
    pub fn load_asset_bytes_streaming(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.assets.load_bytes_streaming(key, bytes, extension)?)
    }

    /// Starts decoding a file on a background thread.
    ///
    /// Poll with [`EngineControl::poll_asset_load`] until it returns
    /// `Some(result)`. The file is decoded and resampled in the background;
    /// registration into the asset manager happens on the polling control thread.
    pub fn load_asset_file_async(&self, path: impl AsRef<Path>) -> EngineResult<AssetLoadHandle> {
        let path = path.as_ref().to_path_buf();
        let target_rate = self.inner.config.audio.sample_rate;
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let (sender, receiver) = std::sync::mpsc::channel();
        let thread_path = path.clone();
        std::thread::Builder::new()
            .name("kokoro-asset-load".to_string())
            .spawn(move || {
                let result = decode_file(&thread_path)
                    .and_then(|decoded| decoded.resampled(target_rate))
                    .map(|decoded| (decoded.buffer, decoded.sample_rate));
                let _ = sender.send(result);
            })
            .map_err(|err| EngineError::Stream(format!("failed to spawn asset loader: {err}")))?;
        let mut state = self.lock_state();
        let id = state.next_load_id;
        state.next_load_id += 1;
        state.async_loads.insert(
            id,
            AsyncLoadEntry {
                receiver,
                name,
                path: Some(path),
            },
        );
        Ok(AssetLoadHandle(id))
    }

    /// Starts decoding audio from memory on a background thread.
    pub fn load_asset_bytes_async(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetLoadHandle> {
        let target_rate = self.inner.config.audio.sample_rate;
        let name = key.to_string();
        let data = bytes.to_vec();
        let extension = extension.map(str::to_string);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("kokoro-asset-load".to_string())
            .spawn(move || {
                let result = decode_bytes(&data, extension.as_deref())
                    .and_then(|decoded| decoded.resampled(target_rate))
                    .map(|decoded| (decoded.buffer, decoded.sample_rate));
                let _ = sender.send(result);
            })
            .map_err(|err| EngineError::Stream(format!("failed to spawn asset loader: {err}")))?;
        let mut state = self.lock_state();
        let id = state.next_load_id;
        state.next_load_id += 1;
        state.async_loads.insert(
            id,
            AsyncLoadEntry {
                receiver,
                name,
                path: None,
            },
        );
        Ok(AssetLoadHandle(id))
    }

    /// Polls an asynchronous load. Returns `None` while still running.
    pub fn poll_asset_load(&self, handle: AssetLoadHandle) -> Option<EngineResult<AssetId>> {
        let mut state = self.lock_state();
        let result = match state.async_loads.get(&handle.0) {
            Some(entry) => entry.receiver.try_recv(),
            None => {
                return Some(Err(EngineError::InvalidValue("unknown asset load handle")));
            }
        };
        match result {
            Ok(load_result) => {
                let entry = state.async_loads.remove(&handle.0)?;
                match load_result {
                    Ok((buffer, sample_rate)) => {
                        let inserted = if let Some(path) = entry.path {
                            state.assets.insert_decoded_file(path, buffer, sample_rate)
                        } else {
                            state
                                .assets
                                .insert_buffer(Some(entry.name), buffer, sample_rate)
                        };
                        Some(inserted.map_err(EngineError::from))
                    }
                    Err(err) => Some(Err(EngineError::Asset(AssetError::Decode(err)))),
                }
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                state.async_loads.remove(&handle.0);
                Some(Err(EngineError::Stream(
                    "asset load thread disconnected".to_string(),
                )))
            }
        }
    }

    /// Sets the asset memory budget in bytes (`None` = unlimited).
    pub fn set_memory_budget(&self, budget_bytes: Option<usize>) {
        self.lock_state().assets.set_memory_budget(budget_bytes);
    }

    /// Returns current counted asset memory usage in bytes.
    pub fn memory_usage_bytes(&self) -> usize {
        self.lock_state().assets.memory_usage_bytes()
    }

    /// Loads and decodes audio from memory, caching by `key`.
    pub fn load_asset_bytes(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.assets.load_bytes(key, bytes, extension)?)
    }

    /// Registers an already-decoded buffer, resampling to the engine rate.
    pub fn register_asset_buffer(
        &self,
        name: Option<String>,
        buffer: AudioBuffer,
        original_sample_rate: u32,
    ) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state
            .assets
            .insert_buffer(name, buffer, original_sample_rate)?)
    }

    /// Returns an asset by id.
    pub fn asset(&self, id: AssetId) -> Option<Arc<AudioAsset>> {
        self.lock_state().assets.get(id)
    }

    /// Returns an asset id by logical name or cache key.
    pub fn asset_id(&self, name: &str) -> Option<AssetId> {
        self.lock_state().assets.get_by_name(name)
    }

    /// Removes an asset from the registry.
    pub fn unload_asset(&self, id: AssetId) -> Option<Arc<AudioAsset>> {
        self.lock_state().assets.unload(id)
    }

    // ------------------------------------------------------------------
    // Events
    // ------------------------------------------------------------------

    /// Registers an event definition and returns its id.
    ///
    /// The event inherits the bus specified in the definition, which must
    /// already exist.
    pub fn register_event(&self, mut event: EventDefinition) -> EngineResult<EventId> {
        if event.name.trim().is_empty() {
            return Err(EngineError::InvalidValue("event name must not be empty"));
        }
        if event.clips.is_empty() {
            return Err(EngineError::EmptyEvent(event.name));
        }
        if !event.volume.is_finite() || event.volume < 0.0 {
            return Err(EngineError::InvalidValue(
                "event volume must be finite and >= 0",
            ));
        }
        if !event.pitch.is_finite() || event.pitch <= 0.0 {
            return Err(EngineError::InvalidValue(
                "event pitch must be finite and > 0",
            ));
        }
        if !event.fade_in_ms.is_finite() || event.fade_in_ms < 0.0 {
            return Err(EngineError::InvalidValue(
                "fade_in_ms must be finite and >= 0",
            ));
        }
        if !event.fade_out_ms.is_finite() || event.fade_out_ms < 0.0 {
            return Err(EngineError::InvalidValue(
                "fade_out_ms must be finite and >= 0",
            ));
        }
        if event.volume_randomization < 0.0 || event.volume_randomization > 1.0 {
            return Err(EngineError::InvalidValue(
                "volume_randomization must be in [0, 1]",
            ));
        }
        if event.pitch_randomization < 0.0 {
            return Err(EngineError::InvalidValue(
                "pitch_randomization must be >= 0",
            ));
        }
        if !event.cooldown_ms.is_finite() || event.cooldown_ms < 0.0 {
            return Err(EngineError::InvalidValue(
                "cooldown_ms must be finite and >= 0",
            ));
        }
        for clip in &event.clips {
            if !clip.weight.is_finite() || clip.weight < 0.0 {
                return Err(EngineError::InvalidValue(
                    "clip weight must be finite and >= 0",
                ));
            }
            if !clip.volume.is_finite() || clip.volume < 0.0 {
                return Err(EngineError::InvalidValue(
                    "clip volume must be finite and >= 0",
                ));
            }
            if !clip.pitch.is_finite() || clip.pitch <= 0.0 {
                return Err(EngineError::InvalidValue(
                    "clip pitch must be finite and > 0",
                ));
            }
            for requirement in &clip.switch_requirements {
                if ShortName::new(&requirement.group).is_none() {
                    return Err(EngineError::InvalidValue(
                        "switch group must be 1..=32 bytes",
                    ));
                }
                if ShortName::new(&requirement.switch).is_none() {
                    return Err(EngineError::InvalidValue(
                        "switch value must be 1..=32 bytes",
                    ));
                }
            }
            for requirement in &clip.state_requirements {
                if ShortName::new(&requirement.group).is_none() {
                    return Err(EngineError::InvalidValue(
                        "state group must be 1..=32 bytes",
                    ));
                }
                if ShortName::new(&requirement.state).is_none() {
                    return Err(EngineError::InvalidValue(
                        "state value must be 1..=32 bytes",
                    ));
                }
            }
            if let Some(end) = clip.loop_end_frames
                && clip.loop_start_frames >= end
            {
                return Err(EngineError::InvalidValue(
                    "clip loop_start_frames must be < loop_end_frames",
                ));
            }
            if !clip.asset.is_streaming() && clip.asset.metadata.frames > 0 {
                let total = clip.asset.metadata.frames as u64;
                if clip.loop_start_frames >= total {
                    return Err(EngineError::InvalidValue(
                        "clip loop_start_frames is outside the asset",
                    ));
                }
                if let Some(end) = clip.loop_end_frames
                    && end > total
                {
                    return Err(EngineError::InvalidValue(
                        "clip loop_end_frames is outside the asset",
                    ));
                }
            }
        }
        for binding in &event.rtpc_bindings {
            if ShortName::new(&binding.parameter).is_none() {
                return Err(EngineError::InvalidValue(
                    "RTPC parameter name must be 1..=32 bytes",
                ));
            }
            if !binding.input_min.is_finite()
                || !binding.input_max.is_finite()
                || (binding.input_max - binding.input_min).abs() <= f32::EPSILON
            {
                return Err(EngineError::InvalidValue(
                    "RTPC input range must be finite and non-empty",
                ));
            }
            if !binding.output_min.is_finite() || !binding.output_max.is_finite() {
                return Err(EngineError::InvalidValue(
                    "RTPC output range must be finite",
                ));
            }
        }
        if matches!(event.selection, SelectionMode::WeightedRandom) {
            let total: f32 = event.clips.iter().map(|clip| clip.weight).sum();
            if !total.is_finite() || total <= 0.0 {
                return Err(EngineError::InvalidValue(
                    "weighted random event needs positive total weight",
                ));
            }
        }

        let mut state = self.lock_state();
        if state.event_names.contains_key(&event.name) {
            return Err(EngineError::DuplicateEvent(event.name));
        }
        if !state.buses.contains_key(&event.bus) {
            return Err(EngineError::BusNotFound(format!("{:?}", event.bus)));
        }
        let id = EventId(state.next_event_id);
        state.next_event_id += 1;
        event.id = id;
        let arc = Arc::new(event);
        state.event_names.insert(arc.name.clone(), id);
        state.events.insert(id, arc);
        Ok(id)
    }

    /// Removes an event from the registry by name.
    ///
    /// Voices already playing keep their own `Arc`, so they finish normally.
    pub fn unregister_event(&self, name: &str) -> bool {
        let mut state = self.lock_state();
        let Some(id) = state.event_names.remove(name) else {
            return false;
        };
        state.events.remove(&id).is_some()
    }

    /// Returns the id of a registered event name.
    pub fn event_id(&self, name: &str) -> Option<EventId> {
        self.lock_state().event_names.get(name).copied()
    }

    /// Returns a registered event definition by id.
    pub fn event(&self, id: EventId) -> Option<Arc<EventDefinition>> {
        self.lock_state().events.get(&id).cloned()
    }

    // ------------------------------------------------------------------
    // Buses
    // ------------------------------------------------------------------

    /// Creates a mixer bus. `parent` defaults to the master bus.
    pub fn create_bus(&self, name: &str, parent: Option<BusId>) -> EngineResult<BusId> {
        if name.trim().is_empty() {
            return Err(EngineError::InvalidValue("bus name must not be empty"));
        }
        let mut state = self.lock_state();
        if state.bus_names.contains_key(name) {
            return Err(EngineError::DuplicateBus(name.to_string()));
        }
        let parent = parent.unwrap_or(BusId::MASTER);
        if !state.buses.contains_key(&parent) {
            return Err(EngineError::BusNotFound(format!("{parent:?}")));
        }
        if state.buses.len() >= self.inner.config.max_buses {
            return Err(EngineError::InvalidValue("too many buses"));
        }
        let id = BusId(state.next_bus_id);
        let name_arc: Arc<str> = Arc::from(name);
        self.send(AudioCommand::AddBus {
            id,
            name: name_arc.clone(),
            parent: Some(parent),
        })?;
        state.next_bus_id += 1;
        state.buses.insert(
            id,
            BusRecord {
                name: name_arc,
                parent: Some(parent),
                volume: 1.0,
                muted: false,
                solo: false,
            },
        );
        state.bus_names.insert(name.to_string(), id);
        Ok(id)
    }

    /// Returns the id of a bus by name.
    pub fn bus_id(&self, name: &str) -> Option<BusId> {
        self.lock_state().bus_names.get(name).copied()
    }

    /// Number of registered buses including master.
    pub fn bus_count(&self) -> usize {
        self.lock_state().buses.len()
    }

    /// Sets the smoothed target volume of a bus.
    pub fn set_bus_volume(&self, bus: BusId, volume: f32) -> EngineResult<()> {
        if !volume.is_finite() || volume < 0.0 {
            return Err(EngineError::InvalidValue(
                "bus volume must be finite and >= 0",
            ));
        }
        let volume = volume.clamp(0.0, 16.0);
        let mut state = self.lock_state();
        if !state.buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        self.send(AudioCommand::SetBusVolume { bus, volume })?;
        if let Some(record) = state.buses.get_mut(&bus) {
            record.volume = volume;
        }
        Ok(())
    }

    /// Mutes or unmutes a bus.
    pub fn set_bus_mute(&self, bus: BusId, muted: bool) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        self.send(AudioCommand::SetBusMute { bus, muted })?;
        if let Some(record) = state.buses.get_mut(&bus) {
            record.muted = muted;
        }
        Ok(())
    }

    /// Solos or unsolos a bus.
    pub fn set_bus_solo(&self, bus: BusId, solo: bool) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        self.send(AudioCommand::SetBusSolo { bus, solo })?;
        if let Some(record) = state.buses.get_mut(&bus) {
            record.solo = solo;
        }
        Ok(())
    }

    /// Adds or updates a post-fader send from `source` to `target`.
    ///
    /// Return buses must be created before the buses that send to them. Master
    /// cannot be a source and self-sends are rejected. Send gain is smoothed
    /// over 5 ms on the audio thread.
    pub fn set_bus_send(&self, source: BusId, target: BusId, gain: f32) -> EngineResult<()> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(EngineError::InvalidValue(
                "send gain must be finite and >= 0",
            ));
        }
        let gain = gain.clamp(0.0, 16.0);
        let mut state = self.lock_state();
        if !state.buses.contains_key(&source) {
            return Err(EngineError::BusNotFound(format!("{source:?}")));
        }
        if !state.buses.contains_key(&target) {
            return Err(EngineError::BusNotFound(format!("{target:?}")));
        }
        if source == BusId::MASTER || source == target || target.raw() >= source.raw() {
            return Err(EngineError::InvalidValue(
                "send target must be created before source bus and differ from it",
            ));
        }
        self.send(AudioCommand::SetBusSend {
            bus: source,
            target,
            gain,
        })?;
        state.bus_sends.insert((source, target), gain);
        Ok(())
    }

    /// Saves the current bus volumes/mute/solo and send gains as a named snapshot.
    ///
    /// Saving with an existing name overwrites the previous snapshot.
    pub fn save_snapshot(&self, name: &str) -> EngineResult<()> {
        if name.trim().is_empty() {
            return Err(EngineError::InvalidValue("snapshot name must not be empty"));
        }
        let mut state = self.lock_state();
        let mut buses: Vec<BusState> = state
            .buses
            .iter()
            .map(|(bus, record)| BusState {
                bus: *bus,
                volume: record.volume,
                muted: record.muted,
                solo: record.solo,
            })
            .collect();
        buses.sort_by_key(|entry| entry.bus.raw());
        let mut sends: Vec<BusSendState> = state
            .bus_sends
            .iter()
            .map(|((source, target), gain)| BusSendState {
                source: *source,
                target: *target,
                gain: *gain,
            })
            .collect();
        sends.sort_by_key(|entry| (entry.source.raw(), entry.target.raw()));
        let mut effect_params: Vec<EffectParamState> = state
            .effect_params
            .iter()
            .map(|((bus, effect, param), value)| EffectParamState {
                bus: *bus,
                effect: effect.clone(),
                param: param.clone(),
                value: *value,
            })
            .collect();
        effect_params.sort_by(|a, b| {
            (a.bus.raw(), &a.effect, &a.param).cmp(&(b.bus.raw(), &b.effect, &b.param))
        });
        state.snapshots.insert(
            name.to_string(),
            Snapshot {
                name: name.to_string(),
                buses,
                sends,
                effect_params,
            },
        );
        Ok(())
    }

    /// Applies a named snapshot, queuing commands for bus volumes/mute/solo and sends.
    ///
    /// Sends that exist now but are absent from the snapshot are muted by
    /// setting their gain to zero.
    pub fn apply_snapshot(&self, name: &str) -> EngineResult<()> {
        let mut state = self.lock_state();
        let Some(snapshot) = state.snapshots.get(name).cloned() else {
            return Err(EngineError::SnapshotNotFound(name.to_string()));
        };
        for entry in &snapshot.buses {
            if !state.buses.contains_key(&entry.bus) {
                continue;
            }
            self.send(AudioCommand::SetBusVolume {
                bus: entry.bus,
                volume: entry.volume,
            })?;
            self.send(AudioCommand::SetBusMute {
                bus: entry.bus,
                muted: entry.muted,
            })?;
            self.send(AudioCommand::SetBusSolo {
                bus: entry.bus,
                solo: entry.solo,
            })?;
            if let Some(record) = state.buses.get_mut(&entry.bus) {
                record.volume = entry.volume;
                record.muted = entry.muted;
                record.solo = entry.solo;
            }
        }
        let saved_sends: Vec<(BusId, BusId)> = snapshot
            .sends
            .iter()
            .map(|entry| (entry.source, entry.target))
            .collect();
        let extra_sends: Vec<(BusId, BusId)> = state
            .bus_sends
            .keys()
            .filter(|key| !saved_sends.contains(key))
            .copied()
            .collect();
        for (source, target) in extra_sends {
            self.send(AudioCommand::SetBusSend {
                bus: source,
                target,
                gain: 0.0,
            })?;
            state.bus_sends.remove(&(source, target));
        }
        for entry in &snapshot.sends {
            if !state.buses.contains_key(&entry.source) || !state.buses.contains_key(&entry.target)
            {
                continue;
            }
            self.send(AudioCommand::SetBusSend {
                bus: entry.source,
                target: entry.target,
                gain: entry.gain,
            })?;
            state
                .bus_sends
                .insert((entry.source, entry.target), entry.gain);
        }
        for entry in &snapshot.effect_params {
            if !state.buses.contains_key(&entry.bus) {
                continue;
            }
            let (Some(effect), Some(param)) =
                (ShortName::new(&entry.effect), ShortName::new(&entry.param))
            else {
                continue;
            };
            self.send(AudioCommand::SetBusEffectParam {
                bus: entry.bus,
                effect,
                param,
                value: entry.value,
            })?;
            state.effect_params.insert(
                (entry.bus, entry.effect.clone(), entry.param.clone()),
                entry.value,
            );
        }
        Ok(())
    }

    /// Removes a saved snapshot by name.
    pub fn remove_snapshot(&self, name: &str) -> bool {
        self.lock_state().snapshots.remove(name).is_some()
    }

    /// Returns a saved snapshot by name.
    pub fn snapshot(&self, name: &str) -> Option<Snapshot> {
        self.lock_state().snapshots.get(name).cloned()
    }

    /// Prepares and adds an effect to a bus's effect chain.
    ///
    /// `prepare` runs on the calling control thread; the audio thread only
    /// processes the prepared effect.
    pub fn add_bus_effect(&self, bus: BusId, mut effect: Box<dyn AudioEffect>) -> EngineResult<()> {
        if !self.lock_state().buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        effect.prepare(&self.inner.config.audio);
        self.send(AudioCommand::AddBusEffect { bus, effect })
    }

    /// Updates a parameter of a bus effect at runtime.
    ///
    /// `effect_name` and `param_name` match [`kokoro_dsp::AudioEffect::name`]
    /// and [`kokoro_dsp::AudioEffect::set_param`]. Names are limited to 32
    /// bytes. Unknown effect/parameter names are ignored on the audio thread;
    /// the bus must exist on the control side.
    pub fn set_bus_effect_param(
        &self,
        bus: BusId,
        effect_name: &str,
        param_name: &str,
        value: f32,
    ) -> EngineResult<()> {
        if !value.is_finite() {
            return Err(EngineError::InvalidValue(
                "effect parameter value must be finite",
            ));
        }
        if !self.lock_state().buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        let Some(effect) = ShortName::new(effect_name) else {
            return Err(EngineError::InvalidValue(
                "effect name must be 1..=32 bytes",
            ));
        };
        let Some(param) = ShortName::new(param_name) else {
            return Err(EngineError::InvalidValue(
                "parameter name must be 1..=32 bytes",
            ));
        };
        self.send(AudioCommand::SetBusEffectParam {
            bus,
            effect,
            param,
            value,
        })?;
        self.lock_state().effect_params.insert(
            (bus, effect_name.to_string(), param_name.to_string()),
            value,
        );
        Ok(())
    }

    /// Prepares and adds an effect to a specific voice.
    ///
    /// The effect is prepared on the calling control thread and inserted into
    /// the voice's effect chain before the next rendered block. If the voice
    /// has already finished, the effect is discarded safely.
    pub fn add_voice_effect(
        &self,
        handle: VoiceHandle,
        mut effect: Box<dyn AudioEffect>,
    ) -> EngineResult<()> {
        effect.prepare(&self.inner.config.audio);
        self.send(AudioCommand::AddVoiceEffect { handle, effect })
    }

    /// Convenience helper to update a master bus effect parameter.
    pub fn set_master_effect_param(
        &self,
        effect_name: &str,
        param_name: &str,
        value: f32,
    ) -> EngineResult<()> {
        self.set_bus_effect_param(BusId::MASTER, effect_name, param_name, value)
    }

    /// Convenience helper to set the master bus volume.
    pub fn set_master_volume(&self, volume: f32) -> EngineResult<()> {
        self.set_bus_volume(BusId::MASTER, volume)
    }

    // ------------------------------------------------------------------
    // RTPC / Switch / State
    // ------------------------------------------------------------------

    /// Sets a global RTPC (real-time parameter) value.
    ///
    /// RTPC values are clamped by each event's [`RtpcBinding`] input range.
    /// Parameter names are limited to 32 bytes.
    pub fn set_rtpc(&self, name: &str, value: f32) -> EngineResult<()> {
        if !value.is_finite() {
            return Err(EngineError::InvalidValue("RTPC value must be finite"));
        }
        let Some(name) = ShortName::new(name) else {
            return Err(EngineError::InvalidValue("RTPC name must be 1..=32 bytes"));
        };
        self.send(AudioCommand::SetRtpc { name, value })
    }

    /// Sets the active value of a global switch group.
    ///
    /// Switches are evaluated when an event is played and select clips with
    /// matching [`crate::SwitchRequirement`]s.
    pub fn set_switch(&self, group: &str, switch_name: &str) -> EngineResult<()> {
        let Some(group_name) = ShortName::new(group) else {
            return Err(EngineError::InvalidValue(
                "switch group must be 1..=32 bytes",
            ));
        };
        let Some(value) = ShortName::new(switch_name) else {
            return Err(EngineError::InvalidValue(
                "switch value must be 1..=32 bytes",
            ));
        };
        let mut state = self.lock_state();
        self.send(AudioCommand::SetSwitch {
            group: group_name,
            value,
        })?;
        state
            .switches
            .insert(group.to_string(), switch_name.to_string());
        Ok(())
    }

    /// Sets the active value of a global state group.
    ///
    /// States are evaluated when an event is played and select clips with
    /// matching [`crate::StateRequirement`]s.
    pub fn set_state(&self, group: &str, state_name: &str) -> EngineResult<()> {
        let Some(group_name) = ShortName::new(group) else {
            return Err(EngineError::InvalidValue(
                "state group must be 1..=32 bytes",
            ));
        };
        let Some(state) = ShortName::new(state_name) else {
            return Err(EngineError::InvalidValue(
                "state value must be 1..=32 bytes",
            ));
        };
        let mut guard = self.lock_state();
        self.send(AudioCommand::SetState {
            group: group_name,
            state,
        })?;
        guard
            .states
            .insert(group.to_string(), state_name.to_string());
        Ok(())
    }

    // ------------------------------------------------------------------
    // Spatial
    // ------------------------------------------------------------------

    /// Updates the listener pose used for spatialization.
    pub fn set_listener(&self, listener: Listener) -> EngineResult<()> {
        self.send(AudioCommand::SetListener { listener })
    }

    /// Convenience setter for listener position and orientation.
    pub fn set_listener_pose(
        &self,
        position: [f32; 3],
        forward: [f32; 3],
        up: [f32; 3],
    ) -> EngineResult<()> {
        self.set_listener(Listener {
            position,
            forward,
            up,
        })
    }

    /// Allocates a new spatial emitter id.
    pub fn create_emitter(&self) -> EngineResult<EmitterId> {
        let mut state = self.lock_state();
        if state.emitter_count as usize >= self.inner.config.max_emitters {
            return Err(EngineError::TooManyEmitters);
        }
        state.emitter_count += 1;
        let id = self.inner.next_emitter.fetch_add(1, Ordering::Relaxed);
        Ok(EmitterId(id as u32))
    }

    /// Updates the world-space position of an emitter.
    pub fn set_emitter_position(&self, emitter: EmitterId, position: [f32; 3]) -> EngineResult<()> {
        if !position.iter().all(|v| v.is_finite()) {
            return Err(EngineError::InvalidValue("emitter position must be finite"));
        }
        self.send(AudioCommand::SetEmitterPosition { emitter, position })
    }

    // ------------------------------------------------------------------
    // Playback
    // ------------------------------------------------------------------

    /// Plays an event by name with default options.
    pub fn play_event(&self, name: &str) -> EngineResult<VoiceHandle> {
        self.play_event_with(name, PlayOptions::default())
    }

    /// Plays an event by name with options.
    pub fn play_event_with(&self, name: &str, options: PlayOptions) -> EngineResult<VoiceHandle> {
        let event = {
            let state = self.lock_state();
            let Some(&id) = state.event_names.get(name) else {
                return Err(EngineError::EventNotFound(name.to_string()));
            };
            let Some(event) = state.events.get(&id) else {
                return Err(EngineError::EventNotFound(name.to_string()));
            };
            event.clone()
        };
        self.start_event(event, options, None)
    }

    /// Plays an event by id with options.
    pub fn play_event_id(&self, id: EventId, options: PlayOptions) -> EngineResult<VoiceHandle> {
        let event = {
            let state = self.lock_state();
            state
                .events
                .get(&id)
                .cloned()
                .ok_or_else(|| EngineError::EventNotFound(format!("{id:?}")))?
        };
        self.start_event(event, options, None)
    }

    /// Schedules an event to start at an absolute sample position.
    ///
    /// The voice occupies a slot immediately; it renders silence until the
    /// audio clock reaches `at_sample` (sample-accurate start within a block).
    pub fn schedule_event(&self, name: &str, at_sample: u64) -> EngineResult<VoiceHandle> {
        self.schedule_event_with(name, at_sample, PlayOptions::default())
    }

    /// Schedules an event with options at an absolute sample position.
    pub fn schedule_event_with(
        &self,
        name: &str,
        at_sample: u64,
        options: PlayOptions,
    ) -> EngineResult<VoiceHandle> {
        let event = {
            let state = self.lock_state();
            let Some(&id) = state.event_names.get(name) else {
                return Err(EngineError::EventNotFound(name.to_string()));
            };
            let Some(event) = state.events.get(&id) else {
                return Err(EngineError::EventNotFound(name.to_string()));
            };
            event.clone()
        };
        self.start_event(event, options, Some(at_sample))
    }

    /// Schedules an event by id at an absolute sample position.
    pub fn schedule_event_id(
        &self,
        id: EventId,
        at_sample: u64,
        options: PlayOptions,
    ) -> EngineResult<VoiceHandle> {
        let event = {
            let state = self.lock_state();
            state
                .events
                .get(&id)
                .cloned()
                .ok_or_else(|| EngineError::EventNotFound(format!("{id:?}")))?
        };
        self.start_event(event, options, Some(at_sample))
    }

    /// Schedules an event `delay_seconds` after the current audio clock.
    pub fn schedule_event_after(
        &self,
        name: &str,
        delay_seconds: f32,
    ) -> EngineResult<VoiceHandle> {
        self.schedule_event_after_with(name, delay_seconds, PlayOptions::default())
    }

    /// Schedules an event with options `delay_seconds` after the current audio clock.
    pub fn schedule_event_after_with(
        &self,
        name: &str,
        delay_seconds: f32,
        options: PlayOptions,
    ) -> EngineResult<VoiceHandle> {
        if !delay_seconds.is_finite() || delay_seconds < 0.0 {
            return Err(EngineError::InvalidValue(
                "schedule delay must be finite and >= 0",
            ));
        }
        let delay_frames =
            (delay_seconds as f64 * self.inner.config.audio.sample_rate as f64).round() as u64;
        let at_sample = self.sample_position().saturating_add(delay_frames);
        self.schedule_event_with(name, at_sample, options)
    }

    /// Schedules an event at the next grid boundary strictly after the current
    /// audio clock. `quantum_frames` can represent a beat or bar length.
    pub fn schedule_event_quantized(
        &self,
        name: &str,
        quantum_frames: u64,
    ) -> EngineResult<VoiceHandle> {
        if quantum_frames == 0 {
            return Err(EngineError::InvalidValue(
                "quantum_frames must be greater than zero",
            ));
        }
        let now = self.sample_position();
        let at_sample = (now / quantum_frames + 1).saturating_mul(quantum_frames);
        self.schedule_event(name, at_sample)
    }

    /// Restarts a streaming voice at `position_seconds` from the start of its source.
    ///
    /// Returns `InvalidValue` for non-streaming/unknown voices or invalid
    /// positions. The new stream is pre-filled before the seek command is sent;
    /// looping streams continue to loop from the source start after reaching EOF.
    pub fn seek_voice(&self, handle: VoiceHandle, position_seconds: f32) -> EngineResult<()> {
        if !position_seconds.is_finite() || position_seconds < 0.0 {
            return Err(EngineError::InvalidValue(
                "seek position must be finite and >= 0",
            ));
        }
        let (source, looping, old_stream_id) = {
            let state = self.lock_state();
            let Some(info) = state.voice_streams.get(&handle) else {
                return Err(EngineError::InvalidValue("voice is not a streaming voice"));
            };
            (Arc::clone(&info.source), info.looping, info.stream_id)
        };
        let target_frame =
            (position_seconds as f64 * source.target_sample_rate as f64).round() as u64;
        let new_stream_id = {
            let mut state = self.lock_state();
            let id = state.next_stream_id;
            state.next_stream_id += 1;
            id
        };
        let (new_stream, new_control) =
            spawn_stream(new_stream_id, Arc::clone(&source), looping, target_frame)
                .map_err(EngineError::Stream)?;
        if let Err(err) = self.send(AudioCommand::SeekStream {
            handle,
            stream: new_stream,
        }) {
            let mut control = Some(new_control);
            if let Some(control) = control.as_mut() {
                control.stop_and_join();
            }
            return Err(err);
        }
        {
            let mut state = self.lock_state();
            state.streams.insert(new_stream_id, new_control);
            state.voice_streams.insert(
                handle,
                VoiceStream {
                    stream_id: new_stream_id,
                    source,
                    looping,
                },
            );
        }
        self.stop_stream(old_stream_id);
        Ok(())
    }

    fn start_event(
        &self,
        event: Arc<EventDefinition>,
        options: PlayOptions,
        scheduled_at: Option<u64>,
    ) -> EngineResult<VoiceHandle> {
        if !options.volume.is_finite() || options.volume < 0.0 {
            return Err(EngineError::InvalidValue(
                "play volume must be finite and >= 0",
            ));
        }
        if !options.pitch.is_finite() || options.pitch <= 0.0 {
            return Err(EngineError::InvalidValue(
                "play pitch must be finite and > 0",
            ));
        }
        if let Some(position) = options.position
            && !position.iter().all(|v| v.is_finite())
        {
            return Err(EngineError::InvalidValue("play position must be finite"));
        }
        if let Some(bus) = options.bus
            && !self.lock_state().buses.contains_key(&bus)
        {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }

        let has_streaming = event.clips.iter().any(|clip| clip.asset.is_streaming());
        let mut stream = None;
        let mut stream_id_created = None;
        let mut stream_session = None;
        let mut preselected_clip = None;
        if has_streaming && let Some(index) = self.select_clip_for_play(&event) {
            preselected_clip = Some(index);
            if event.clips[index].asset.is_streaming() {
                let Some(streaming) = event.clips[index].asset.streaming_source() else {
                    return Err(EngineError::Stream(
                        "streaming asset has no streaming source".to_string(),
                    ));
                };
                let stream_id = {
                    let mut state = self.lock_state();
                    let id = state.next_stream_id;
                    state.next_stream_id += 1;
                    id
                };
                let looping = event.loop_mode == crate::event::LoopMode::Loop;
                let (handle, control) = spawn_stream(stream_id, streaming.clone(), looping, 0)
                    .map_err(EngineError::Stream)?;
                self.lock_state().streams.insert(stream_id, control);
                stream_id_created = Some(stream_id);
                stream_session = Some((streaming, looping));
                stream = Some(handle);
            }
        }

        let handle = VoiceHandle(self.inner.next_voice.fetch_add(1, Ordering::Relaxed));
        if let Err(err) = self.send(AudioCommand::Play {
            handle,
            event,
            options,
            stream,
            preselected_clip,
            scheduled_at,
        }) {
            if let Some(id) = stream_id_created {
                self.stop_stream(id);
            }
            return Err(err);
        }
        if let (Some(stream_id), Some((source, looping))) = (stream_id_created, stream_session) {
            self.lock_state().voice_streams.insert(
                handle,
                VoiceStream {
                    stream_id,
                    source,
                    looping,
                },
            );
        }
        Ok(handle)
    }

    fn select_clip_for_play(&self, event: &EventDefinition) -> Option<usize> {
        let mut guard = self.lock_state();
        let clips = &event.clips;
        if clips.is_empty() {
            return None;
        }
        let state = &mut *guard;
        let ControlState {
            switches,
            states,
            rng,
            selection_states,
            ..
        } = state;
        match event.selection {
            SelectionMode::Single => clips
                .iter()
                .position(|clip| control_clip_matches(clip, switches, states)),
            SelectionMode::Random => {
                let count = clips
                    .iter()
                    .filter(|clip| control_clip_matches(clip, switches, states))
                    .count();
                if count == 0 {
                    return None;
                }
                let target = rng.next_bounded(count);
                clips
                    .iter()
                    .enumerate()
                    .filter(|(_, clip)| control_clip_matches(clip, switches, states))
                    .nth(target)
                    .map(|(index, _)| index)
            }
            SelectionMode::WeightedRandom => {
                if !clips
                    .iter()
                    .any(|clip| control_clip_matches(clip, switches, states))
                {
                    return None;
                }
                let total: f32 = clips
                    .iter()
                    .filter(|clip| control_clip_matches(clip, switches, states))
                    .map(|clip| clip.weight.max(0.0))
                    .sum();
                if total <= 0.0 {
                    return clips
                        .iter()
                        .position(|clip| control_clip_matches(clip, switches, states));
                }
                let mut pick = rng.next_f32() * total;
                for (index, clip) in clips.iter().enumerate() {
                    if !control_clip_matches(clip, switches, states) {
                        continue;
                    }
                    pick -= clip.weight.max(0.0);
                    if pick < 0.0 {
                        return Some(index);
                    }
                }
                clips
                    .iter()
                    .rposition(|clip| control_clip_matches(clip, switches, states))
            }
            SelectionMode::Sequential => {
                let count = clips
                    .iter()
                    .filter(|clip| control_clip_matches(clip, switches, states))
                    .count();
                if count == 0 {
                    return None;
                }
                let state = selection_states.entry(event.id).or_default();
                let target = (state.sequence as usize) % count;
                state.sequence = state.sequence.wrapping_add(1);
                clips
                    .iter()
                    .enumerate()
                    .filter(|(_, clip)| control_clip_matches(clip, switches, states))
                    .nth(target)
                    .map(|(index, _)| index)
            }
            SelectionMode::Shuffle => {
                let count = clips
                    .iter()
                    .filter(|clip| control_clip_matches(clip, switches, states))
                    .count();
                if count == 0 {
                    return None;
                }
                let state = selection_states.entry(event.id).or_default();
                if state.sequence % count as u64 == 0 {
                    state.shuffle_offset = rng.next_bounded(count) as u64;
                }
                let step = shuffle_step(count, event.id.0);
                let position = (state.shuffle_offset as usize
                    + (state.sequence as usize % count) * step)
                    % count;
                state.sequence = state.sequence.wrapping_add(1);
                clips
                    .iter()
                    .enumerate()
                    .filter(|(_, clip)| control_clip_matches(clip, switches, states))
                    .nth(position)
                    .map(|(index, _)| index)
            }
        }
    }

    /// Stops a voice using the event's default fade-out time.
    pub fn stop(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.send(AudioCommand::Stop {
            handle,
            fade_ms: None,
        })
    }

    /// Stops a voice with a custom fade-out time in milliseconds.
    ///
    /// A fade of `0` stops immediately.
    pub fn stop_with_fade(&self, handle: VoiceHandle, fade_ms: f32) -> EngineResult<()> {
        if !fade_ms.is_finite() || fade_ms < 0.0 {
            return Err(EngineError::InvalidValue("fade_ms must be finite and >= 0"));
        }
        self.send(AudioCommand::Stop {
            handle,
            fade_ms: Some(fade_ms),
        })
    }

    /// Stops a voice immediately without a fade.
    pub fn stop_immediately(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.send(AudioCommand::Stop {
            handle,
            fade_ms: Some(0.0),
        })
    }

    /// Stops every active voice using each event's default fade-out time.
    pub fn stop_all(&self) -> EngineResult<()> {
        self.send(AudioCommand::StopAll { fade_ms: None })
    }

    /// Stops every active voice with a custom fade time.
    pub fn stop_all_with_fade(&self, fade_ms: f32) -> EngineResult<()> {
        if !fade_ms.is_finite() || fade_ms < 0.0 {
            return Err(EngineError::InvalidValue("fade_ms must be finite and >= 0"));
        }
        self.send(AudioCommand::StopAll {
            fade_ms: Some(fade_ms),
        })
    }

    /// Pauses a voice.
    pub fn pause(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.send(AudioCommand::SetPaused {
            handle,
            paused: true,
        })
    }

    /// Resumes a paused voice.
    pub fn resume(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.send(AudioCommand::SetPaused {
            handle,
            paused: false,
        })
    }

    /// Sets the user volume of a voice (smoothed on the audio thread).
    pub fn set_voice_volume(&self, handle: VoiceHandle, volume: f32) -> EngineResult<()> {
        if !volume.is_finite() || volume < 0.0 {
            return Err(EngineError::InvalidValue(
                "voice volume must be finite and >= 0",
            ));
        }
        self.send(AudioCommand::SetVoiceVolume { handle, volume })
    }

    /// Sets the pitch multiplier of a voice (multiplied with event/clip pitch).
    pub fn set_voice_pitch(&self, handle: VoiceHandle, pitch: f32) -> EngineResult<()> {
        if !pitch.is_finite() || pitch <= 0.0 {
            return Err(EngineError::InvalidValue(
                "voice pitch must be finite and > 0",
            ));
        }
        self.send(AudioCommand::SetVoicePitch { handle, pitch })
    }

    /// Moves a voice to a fixed world-space position and enables spatialization.
    pub fn set_voice_position(&self, handle: VoiceHandle, position: [f32; 3]) -> EngineResult<()> {
        if !position.iter().all(|v| v.is_finite()) {
            return Err(EngineError::InvalidValue("voice position must be finite"));
        }
        self.send(AudioCommand::SetVoicePosition { handle, position })
    }
}

impl std::fmt::Debug for EngineControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineControl")
            .field("config", &self.inner.config)
            .finish()
    }
}

fn control_clip_matches(
    clip: &crate::event::ClipDefinition,
    switches: &HashMap<String, String>,
    states: &HashMap<String, String>,
) -> bool {
    clip.switch_requirements.iter().all(|requirement| {
        switches
            .get(&requirement.group)
            .is_some_and(|value| value == &requirement.switch)
    }) && clip.state_requirements.iter().all(|requirement| {
        states
            .get(&requirement.group)
            .is_some_and(|value| value == &requirement.state)
    })
}

impl Drop for ControlInner {
    fn drop(&mut self) {
        let controls: Vec<StreamControl> = if let Ok(mut state) = self.state.lock() {
            state.streams.drain().map(|(_, control)| control).collect()
        } else {
            Vec::new()
        };
        for mut control in controls {
            control.stop_and_join();
        }
    }
}
