use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use kokoro_assets::{AssetError, AssetManager, AudioAsset, LoadMode, PreparedPcm, StreamingSource};
use kokoro_decoder::StreamSource;
use kokoro_dsp::AudioEffect;
use kokoro_spatial::Listener;
use kokoro_types::{AssetId, AudioBuffer, AudioConfig, BusId, EmitterId, EventId, VoiceHandle};
use rtrb::{Consumer, Producer};

use crate::command::{AudioCommand, LatePolicy, PlayOptions};
use crate::config::EngineConfig;
use crate::error::{EngineError, EngineResult};
use crate::event::{EventDefinition, RealizePolicy, RegisteredEvent, SelectionMode, VoicePolicy};
use crate::plan::{LogicPlanEntry, LogicPlanMailbox};
use crate::{
    AudioObjectId, EventInstance, EventInstanceId, EventParameters, VoiceManagementConfig,
    instance::{AudioObject, InstanceData},
};
pub(crate) mod automation;
mod bank;
mod convolution;
pub(crate) mod mix;
mod objects;
pub(crate) mod routing;
mod spatial;
use crate::loader::{AssetLoader, LoadedAudio, MAX_LOADS};
use crate::parameters::{ShortName, shuffle_step};
use crate::renderer::Garbage;
use crate::rng::XorShift64;
use crate::shared::{EngineShared, EngineStats, VoiceManagementDiagnostics};
use crate::snapshot::{BusSendState, BusState, EffectParamState, Snapshot};
use crate::stream::{StreamControl, StreamHandle, StreamManager};
use automation::BusRtpcTarget;
pub use bank::{BankDiagnostic, BankUpdate};

#[allow(dead_code)]
struct BusRecord {
    name: Arc<str>,
    parent: Option<BusId>,
    volume: f32,
    muted: bool,
    solo: bool,
    effects: Vec<EffectRecord>,
}

struct EffectRecord {
    name: String,
    latency: usize,
    params: &'static [kokoro_dsp::ParamDesc],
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

enum AsyncLoadEntry {
    Cached(AssetId),
    Pending(PendingLoad),
}

struct PendingLoad {
    receiver: Receiver<Result<LoadedAudio, AssetError>>,
    cancel: Arc<AtomicBool>,
    name: String,
    path: Option<PathBuf>,
}

struct VoiceStream {
    stream_id: u64,
    source: Arc<StreamingSource>,
    looping: bool,
    loop_start: u64,
    loop_end: Option<u64>,
    estimated_end: Option<u64>,
}

struct Restore {
    handle: VoiceHandle,
    generation: u64,
    target_frame: u64,
    preparing: Option<(StreamHandle, StreamControl)>,
}

struct InstanceRecord {
    ticket: EventInstance,
    base_priority: u8,
}

struct ControlState {
    mix: mix::MixStates,
    positions: HashMap<EmitterId, ([f32; 3], [f32; 3])>,
    last_listener: Option<(Listener, [f32; 3])>,
    assets: AssetManager,
    events: HashMap<EventId, Arc<RegisteredEvent>>,
    objects: HashMap<AudioObjectId, AudioObject>,
    next_object: u64,
    next_instance: u64,
    next_generation: u64,
    instances: VecDeque<InstanceRecord>,
    event_names: HashMap<String, EventId>,
    buses: HashMap<BusId, BusRecord>,
    bus_names: HashMap<String, BusId>,
    bus_sends: HashMap<(BusId, BusId), f32>,
    sidechains: HashMap<BusId, crate::Sidechain>,
    latency_groups: HashMap<BusId, usize>,
    latency_budget: kokoro_mixer::LatencyBudget,
    snapshots: HashMap<String, Snapshot>,
    effect_params: HashMap<(BusId, usize, String), f32>,
    switches: HashMap<String, String>,
    states: HashMap<String, String>,
    rtpcs: HashMap<String, f32>,
    bindings: automation::Bindings,
    selection_states: HashMap<EventId, ControlSelectionState>,
    streams: HashMap<u64, StreamControl>,
    restores: VecDeque<Restore>,
    resident_effect_bytes: usize,
    binaural_pools: usize,
    binaural_max_taps: usize,
    voice_streams: HashMap<VoiceHandle, VoiceStream>,
    async_loads: HashMap<u64, AsyncLoadEntry>,
    loader: Option<AssetLoader>,
    next_event_id: u64,
    next_bus_id: u32,
    next_stream_id: u64,
    next_load_id: u64,
    emitters: HashSet<EmitterId>,
    rng: XorShift64,
}

impl ControlState {
    /// Checks whether a new instance record can be inserted without mutating
    /// the registry, so a failed submission cannot evict an existing record.
    fn ensure_instance_capacity(&self, capacity: usize) -> EngineResult<()> {
        if self.instances.len() < capacity
            || self
                .instances
                .iter()
                .any(|record| record.ticket.state().is_terminal())
        {
            Ok(())
        } else {
            Err(EngineError::CapacityExceeded("event instances"))
        }
    }

    fn register_instance(
        &mut self,
        capacity: usize,
        ticket: EventInstance,
        base_priority: u8,
    ) -> EngineResult<()> {
        if self.instances.len() >= capacity {
            // Terminal records are immutable; evict the oldest one. Live
            // instances are never dropped from the registry.
            if let Some(pos) = self
                .instances
                .iter()
                .position(|record| record.ticket.state().is_terminal())
            {
                self.instances.remove(pos);
            } else {
                return Err(EngineError::CapacityExceeded("event instances"));
            }
        }
        self.instances.push_back(InstanceRecord {
            ticket,
            base_priority,
        });
        Ok(())
    }

    fn find_instance(&self, id: EventInstanceId) -> Option<&EventInstance> {
        self.instances
            .iter()
            .find(|record| record.ticket.id == id)
            .map(|record| &record.ticket)
    }
}

struct ControlInner {
    stream_manager: OnceLock<StreamManager>,
    stream_init: Mutex<()>,
    config: EngineConfig,
    // Control callers serialize access to their ends of the SPSC rings.
    // Renderer teardown shares the command lock to close the producer.
    commands: Mutex<Producer<AudioCommand>>,
    garbage: Mutex<Consumer<Garbage>>,
    notifications: Mutex<Consumer<crate::shared::Notification>>,
    shared: Arc<EngineShared>,
    logic_plan: Arc<LogicPlanMailbox>,
    object_version: AtomicU64,
    route_version: AtomicU64,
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

/// Used only when the renderer is destroyed, outside the audio callback.
/// A weak link keeps the control side free to shut down first.
pub(crate) struct RendererShutdown(Weak<ControlInner>);

impl RendererShutdown {
    pub(crate) fn close(&self) {
        let Some(inner) = self.0.upgrade() else {
            return;
        };
        {
            // Wait for in-flight publishers and prevent new submissions.
            let _guard = inner.commands.lock().unwrap_or_else(|e| e.into_inner());
            inner.shared.renderer_alive.store(false, Ordering::Release);
        }
        // Retired custom effects may hold the last control handles. Drain
        // them outside the producer lock so their destructors can re-enter.
        EngineControl { inner }.maintain();
    }
}

impl EngineControl {
    pub(crate) fn renderer_shutdown(&self) -> RendererShutdown {
        RendererShutdown(Arc::downgrade(&self.inner))
    }

    pub(crate) fn new(
        config: EngineConfig,
        commands: Producer<AudioCommand>,
        shared: Arc<EngineShared>,
        logic_plan: Arc<LogicPlanMailbox>,
        garbage: Consumer<Garbage>,
        notifications: Consumer<crate::shared::Notification>,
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
                effects: Vec::new(),
            },
        );
        bus_names.insert("Master".to_string(), BusId::MASTER);

        let state = ControlState {
            mix: Default::default(),
            positions: HashMap::new(),
            last_listener: None,
            assets: AssetManager::new(config.audio.sample_rate),
            events: HashMap::new(),
            objects: HashMap::new(),
            next_object: 1,
            next_instance: 1,
            next_generation: 1,
            instances: VecDeque::new(),
            event_names: HashMap::new(),
            buses,
            bus_names,
            bus_sends: HashMap::new(),
            sidechains: HashMap::new(),
            latency_groups: HashMap::new(),
            latency_budget: Default::default(),
            snapshots: HashMap::new(),
            effect_params: HashMap::new(),
            switches: HashMap::new(),
            states: HashMap::new(),
            rtpcs: HashMap::new(),
            bindings: Default::default(),
            selection_states: HashMap::new(),
            streams: HashMap::new(),
            restores: VecDeque::new(),
            resident_effect_bytes: 0,
            binaural_pools: 0,
            binaural_max_taps: 0,
            voice_streams: HashMap::new(),
            async_loads: HashMap::new(),
            loader: None,
            next_event_id: 1,
            next_bus_id: 1,
            next_stream_id: 1,
            next_load_id: 1,
            emitters: HashSet::new(),
            rng: XorShift64::new(0x9e37_79b9_7f4a_7c15),
        };

        Self {
            inner: Arc::new(ControlInner {
                stream_manager: OnceLock::new(),
                stream_init: Mutex::new(()),
                config,
                commands: Mutex::new(commands),
                garbage: Mutex::new(garbage),
                notifications: Mutex::new(notifications),
                shared,
                logic_plan,
                object_version: AtomicU64::new(0),
                route_version: AtomicU64::new(0),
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
        self.try_send(command).map_err(|(error, _)| error)
    }

    // Keep rejected user effects alive until the caller releases its registry lock.
    #[allow(clippy::result_large_err)] // Returning the original command avoids an extra allocation.
    fn try_send(&self, command: AudioCommand) -> Result<(), (EngineError, AudioCommand)> {
        let mut sender = self
            .inner
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Renderer teardown closes submissions under this same lock.
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            return Err((EngineError::Closed, command));
        }
        let reserve = if command.lifecycle() {
            0
        } else {
            self.inner.config.lifecycle_reserve()
        };
        if sender.slots() <= reserve {
            self.inner
                .shared
                .dropped_commands
                .fetch_add(1, Ordering::Relaxed);
            return Err((EngineError::CommandQueueFull, command));
        }
        // This producer is serialized. A concurrent pop can only increase space.
        let changes_objects = command.changes_objects();
        let changes_routes = command.changes_routes();
        self.publish(&mut sender, command)?;
        if changes_objects {
            self.inner.object_version.fetch_add(1, Ordering::Release);
        }
        if changes_routes {
            self.inner.route_version.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    #[allow(clippy::result_large_err)]
    fn publish(
        &self,
        sender: &mut Producer<AudioCommand>,
        command: AudioCommand,
    ) -> Result<(), (EngineError, AudioCommand)> {
        // Reserve the count before the ring publishes the entry to its consumer.
        let pending = &self.inner.shared.pending_commands;
        pending.fetch_add(1, Ordering::Relaxed);
        sender
            .push(command)
            .map_err(|rtrb::PushError::Full(command)| {
                pending.fetch_sub(1, Ordering::Relaxed);
                (EngineError::CommandQueueFull, command)
            })
    }

    /// Engine configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.inner.config
    }

    fn pool_size(&self) -> usize {
        self.inner
            .shared
            .management
            .as_ref()
            .map_or(self.config().max_voices, |m| m.max_logical_voices)
    }

    fn instance_capacity(&self) -> usize {
        self.config()
            .clone()
            .with_max_voices(self.pool_size())
            .instance_capacity()
    }

    /// Audio format used by the engine and renderer.
    pub fn audio_config(&self) -> AudioConfig {
        self.inner.config.audio
    }

    /// Drains garbage and services managed stream requests. Call from the control
    /// thread periodically (for example once per frame).
    ///
    /// Statistics reads never perform maintenance.
    pub fn maintain(&self) {
        self.drain_garbage();
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            // No consumer remains to return queued or active stream handles.
            let mut state = self.lock_state();
            state.voice_streams.clear();
            state.streams.clear();
            state.restores.clear();
            // Queued and active effects are dropped directly during shutdown.
            state.resident_effect_bytes = 0;
            state.binaural_pools = 0;
            state.binaural_max_taps = 0;
        } else if self.inner.shared.management.is_some()
            && let Some(manager) = self.inner.stream_manager.get()
        {
            self.service_restores(manager);
        }
    }

    fn service_restores(&self, manager: &StreamManager) {
        let mut state = self.lock_state();
        for _ in 0..state.restores.len() {
            let mut request = state.restores.pop_front().unwrap();
            let Some(info) = state.voice_streams.get(&request.handle) else {
                continue;
            };
            if request.preparing.is_none() {
                // Non-waiting open only enqueues a job. Workers do all I/O and prefill.
                let id = state.next_stream_id;
                let Ok(pair) = manager.open(
                    id,
                    info.source.clone(),
                    info.looping,
                    (info.loop_start, info.loop_end),
                    request.target_frame,
                    false,
                ) else {
                    state.restores.push_back(request);
                    continue;
                };
                state.next_stream_id += 1;
                request.preparing = Some(pair);
            }
            if request.preparing.as_ref().unwrap().0.preparing() {
                state.restores.push_back(request);
                continue;
            }
            // Preserve both ends across backpressure, including lifecycle reserve.
            let mut sender = self
                .inner
                .commands
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
                return;
            }
            if sender.slots() <= self.config().lifecycle_reserve() {
                state.restores.push_front(request);
                break;
            }
            let (stream, owner) = request.preparing.take().unwrap();
            state
                .voice_streams
                .get_mut(&request.handle)
                .unwrap()
                .stream_id = stream.id;
            state.streams.insert(stream.id, owner);
            assert!(
                self.publish(
                    &mut sender,
                    AudioCommand::RestoreStream {
                        handle: request.handle,
                        generation: request.generation,
                        target_frame: request.target_frame,
                        stream
                    }
                )
                .is_ok()
            );
        }
    }

    /// Enable stream and route transitions in the existing notification ring.
    /// Off by default; sampled at the beginning of each internal block.
    pub fn set_playback_diagnostics(&self, enabled: bool) {
        self.inner
            .shared
            .playback_diagnostics
            .store(enabled, Ordering::Relaxed);
    }

    /// Polls an execution result produced by the audio thread.
    /// Monitor `EngineStats::dropped_notifications` if notifications are not polled regularly.
    pub fn poll_voice_event(&self) -> Option<crate::VoiceEvent> {
        self.poll_voice_event_with_instance()
            .map(|(event, _)| event)
    }

    /// Pops from the same queue as `poll_voice_event`, also returning the
    /// scoped instance ID when known. Legacy plays have no instance ID.
    pub fn poll_voice_event_with_instance(
        &self,
    ) -> Option<(crate::VoiceEvent, Option<EventInstanceId>)> {
        self.poll_voice_trace()
            .map(|trace| (trace.event, trace.instance))
    }

    /// Consume one record from the same bounded notification queue, including
    /// the original schedule and asset revision even after a reload or unload.
    pub fn poll_voice_trace(&self) -> Option<crate::VoiceTrace> {
        self.inner
            .notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .ok()
    }

    fn drain_garbage(&self) {
        // Serialize dequeue and registry mutation, even with concurrent maintainers.
        loop {
            let mut state = self.lock_state();
            let item = self
                .inner
                .garbage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop();
            let Ok(item) = item else {
                break;
            };
            match &item {
                Garbage::Stream(stream) => {
                    if self.inner.shared.management.is_none() {
                        state
                            .voice_streams
                            .retain(|_, info| info.stream_id != stream.id);
                    }
                    let owner = state.streams.remove(&stream.id);
                    drop(state);
                    drop(item);
                    drop(owner);
                    continue;
                }
                Garbage::Event(handle, _) if self.inner.shared.management.is_some() => {
                    state.voice_streams.remove(handle);
                    state.restores.retain(|r| r.handle != *handle);
                }
                Garbage::Binaural(prepared) => {
                    state.binaural_pools = state.binaural_pools.saturating_sub(1);
                    if state.binaural_pools == 0 {
                        state.binaural_max_taps = 0;
                    }
                    state.resident_effect_bytes =
                        state.resident_effect_bytes.saturating_sub(prepared.bytes);
                }
                Garbage::VoiceEffect { bytes, .. } => {
                    state.resident_effect_bytes =
                        state.resident_effect_bytes.saturating_sub(*bytes);
                }
                Garbage::RestoreStream {
                    handle,
                    generation,
                    target_frame,
                } => {
                    state
                        .restores
                        .retain(|r| r.handle != *handle || r.generation != *generation);
                    if let Some(target_frame) = target_frame {
                        state.restores.push_back(Restore {
                            handle: *handle,
                            generation: *generation,
                            target_frame: *target_frame,
                            preparing: None,
                        });
                    }
                }
                _ => {}
            }
            drop(state);
            drop(item);
        }
    }

    /// Configure the session limit before the first stream is prepared.
    /// Worker startup failures leave the engine available for another attempt.
    pub fn configure_streams(&self, limit: usize) -> EngineResult<()> {
        let bandwidth = u64::from(self.audio_config().sample_rate).saturating_mul(limit as u64);
        self.configure_streams_with_bandwidth(limit, bandwidth)
    }

    /// Configure stream sessions and the aggregate decoded-frame bandwidth.
    /// The bandwidth is shared by the stream workers and defaults to one
    /// source-rate worth of frames per configured session.
    pub fn configure_streams_with_bandwidth(
        &self,
        limit: usize,
        bandwidth_frames_per_second: u64,
    ) -> EngineResult<()> {
        self.validate_stream_budget(limit, bandwidth_frames_per_second)?;
        self.init_stream_manager(Some((limit, bandwidth_frames_per_second)))
            .map(|_| ())
    }

    /// Check configuration bounds without initializing workers or acquiring permits.
    pub fn validate_stream_budget(
        &self,
        limit: usize,
        bandwidth_frames_per_second: u64,
    ) -> EngineResult<()> {
        if limit == 0 || bandwidth_frames_per_second == 0 {
            return Err(EngineError::InvalidValue(
                "stream session and bandwidth limits must be greater than zero",
            ));
        }
        if limit > self.config().max_voices * 2 + self.config().max_commands {
            return Err(EngineError::InvalidValue(
                "stream budget exceeds handle capacity",
            ));
        }
        Ok(())
    }

    /// Number of reserved sessions and their PCM ring payload bytes.
    pub fn stream_usage(&self) -> (usize, usize) {
        self.inner
            .stream_manager
            .get()
            .map_or((0, 0), StreamManager::usage)
    }

    fn streams(&self) -> EngineResult<&StreamManager> {
        self.inner
            .stream_manager
            .get()
            .map_or_else(|| self.init_stream_manager(None), Ok)
    }

    fn init_stream_manager(
        &self,
        configured: Option<(usize, u64)>,
    ) -> EngineResult<&StreamManager> {
        // Serialize construction and cleanup of partially started pools without
        // holding the registry lock. Only a successful pool is published.
        let _init = self
            .inner
            .stream_init
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(manager) = self.inner.stream_manager.get() {
            return match configured {
                Some(_) => Err(EngineError::InvalidValue(
                    "stream manager already initialized",
                )),
                None => Ok(manager),
            };
        }
        let (limit, bandwidth) = configured.unwrap_or_else(|| {
            let limit = self.config().max_voices + 1;
            (
                limit,
                u64::from(self.audio_config().sample_rate).saturating_mul(limit as u64),
            )
        });
        let manager = StreamManager::new(self.audio_config().sample_rate, limit, bandwidth)
            .map_err(EngineError::Stream)?;
        self.inner
            .shared
            .stream_limit
            .store(limit, Ordering::Release);
        Ok(self.inner.stream_manager.get_or_init(|| manager))
    }

    /// Returns a snapshot of engine statistics and the audio clock.
    pub fn stats(&self) -> EngineStats {
        self.inner
            .shared
            .snapshot(self.inner.config.audio.sample_rate)
    }

    /// Returns the opt-in voice-management configuration, if enabled.
    pub fn voice_management_config(&self) -> Option<VoiceManagementConfig> {
        self.inner.shared.management.clone()
    }

    /// Returns real/virtual occupancy and radius work diagnostics.
    pub fn voice_management_diagnostics(&self) -> VoiceManagementDiagnostics {
        let mut diagnostics = self
            .inner
            .shared
            .diagnostics(self.inner.config.audio.sample_rate);
        let state = self.lock_state();
        if self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            diagnostics.resident_effect_bytes = state.resident_effect_bytes as u64;
        }
        diagnostics
    }

    /// Forces a voice to virtualize (`virtualized = true`) or return to normal
    /// realization policy (`false`). This is a best-effort control command; the
    /// renderer still enforces hard real-slot, group and radius budgets.
    pub fn set_voice_virtual(&self, handle: VoiceHandle, virtualized: bool) -> EngineResult<()> {
        self.send(AudioCommand::SetVoiceVirtual {
            handle,
            virtualized,
        })
    }

    /// Requests virtualization. Finite Restart/Resume voices require a timeout
    /// at registration, including when only the host will virtualize them.
    pub fn virtualize_voice(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.set_voice_virtual(handle, true)
    }

    /// Clears forced virtualization and requests prompt realization when eligible.
    pub fn realize_voice(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.set_voice_virtual(handle, false)
    }

    /// Rebuilds and publishes a complete low-frequency logic plan for all
    /// non-terminal instances. Call synchronously from the host or from an
    /// offline driver using the same sample clock. Returns the plan version.
    ///
    /// The renderer adopts the newest complete plan at a block boundary and
    /// keeps its previous choice if the snapshot cannot be taken or its
    /// object/route versions are stale.
    pub fn tick_logic(&self) -> u64 {
        let sample = self.inner.shared.sample_position.load(Ordering::Relaxed);
        let budget = self.pool_size() * 2;
        let state = self.lock_state();
        let mut plan = self.inner.logic_plan.lock_control();
        let version = plan.version.wrapping_add(1).max(1);
        plan.entries.clear();
        let mut complete = true;
        for record in &state.instances {
            let ticket = &record.ticket;
            if ticket.state().is_terminal() {
                continue;
            }
            if plan.entries.len() >= budget {
                complete = false;
                break;
            }
            let importance = state
                .objects
                .get(&ticket.object)
                .map_or(0, |object| object.importance);
            let priority =
                (i32::from(record.base_priority) + i32::from(importance)).clamp(0, 255) as u8;
            plan.entries.push(LogicPlanEntry {
                instance: ticket.id,
                generation: ticket.generation,
                handle: ticket.voice,
                priority,
                effective_at: sample,
            });
        }
        plan.version = version;
        plan.sample = sample;
        plan.object_version = self.inner.object_version.load(Ordering::Acquire);
        plan.route_version = self.inner.route_version.load(Ordering::Acquire);
        plan.complete = complete;
        plan.publish(version);
        version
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
        Ok(state.with_assets(|assets| assets.load_file(path))?)
    }

    /// Registers a streaming audio asset from a file path, caching by path.
    pub fn load_asset_file_streaming(&self, path: impl AsRef<Path>) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.with_assets(|assets| assets.load_file_streaming(path))?)
    }

    /// Registers a streaming audio asset from memory, caching by `key`.
    pub fn load_asset_bytes_streaming(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.with_assets(|assets| assets.load_bytes_streaming(key, bytes, extension))?)
    }

    /// Starts decoding a file on a background thread.
    ///
    /// Poll with [`EngineControl::poll_asset_load`] until it returns
    /// `Some(result)`. The file is decoded and resampled in the background;
    /// registration into the asset manager happens on the polling control thread.
    pub fn load_asset_file_async(&self, path: impl AsRef<Path>) -> EngineResult<AssetLoadHandle> {
        let path = path.as_ref().to_path_buf();
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        // Open the same file key that we checked, even if an alias changes
        // while the request waits in the decoder queue.
        let path = path.canonicalize().unwrap_or(path);
        self.submit_load(name, Some(path.clone()), 0, || StreamSource::File(path))
    }

    /// Starts decoding audio from memory on a background thread.
    pub fn load_asset_bytes_async(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetLoadHandle> {
        self.submit_load(key.to_string(), None, bytes.len(), || StreamSource::Bytes {
            data: Arc::from(bytes),
            extension: extension.map(str::to_string),
        })
    }

    fn submit_load(
        &self,
        name: String,
        path: Option<PathBuf>,
        encoded_bytes: usize,
        make_source: impl FnOnce() -> StreamSource,
    ) -> EngineResult<AssetLoadHandle> {
        // Cache hits use the same bounded handle table, without a payload
        // copy or worker job.
        let mut state = self.lock_state();
        if state.async_loads.len() >= MAX_LOADS {
            return Err(EngineError::CapacityExceeded("asset loads"));
        }
        let cached = match &path {
            Some(key) => state.assets.cached_file(key, LoadMode::DecompressOnLoad)?,
            None => state
                .assets
                .cached_bytes(&name, LoadMode::DecompressOnLoad)?,
        };
        let entry = if let Some(id) = cached {
            AsyncLoadEntry::Cached(id)
        } else {
            if state.loader.is_none() {
                state.loader =
                    Some(AssetLoader::new().map_err(|err| EngineError::Stream(err.to_string()))?);
            }
            state.update_load_limit();
            let (receiver, cancel) = state.loader.as_ref().expect("initialized loader").submit(
                encoded_bytes,
                make_source,
                self.audio_config().sample_rate,
            )?;
            AsyncLoadEntry::Pending(PendingLoad {
                receiver,
                cancel,
                name,
                path,
            })
        };
        let id = state.next_load_id;
        state.next_load_id += 1;
        state.async_loads.insert(id, entry);
        Ok(AssetLoadHandle(id))
    }

    /// Cancels a queued/running load or discards a completed unpolled result.
    pub fn cancel_asset_load(&self, handle: AssetLoadHandle) -> bool {
        let mut state = self.lock_state();
        if let Some(entry) = state.async_loads.remove(&handle.0) {
            if let AsyncLoadEntry::Pending(entry) = entry
                && let Some(loader) = &state.loader
            {
                loader.cancel(&entry.cancel);
            }
            true
        } else {
            false
        }
    }

    /// Polls an asynchronous load. Returns `None` while still running.
    pub fn poll_asset_load(&self, handle: AssetLoadHandle) -> Option<EngineResult<AssetId>> {
        let mut state = self.lock_state();
        let std::collections::hash_map::Entry::Occupied(slot) = state.async_loads.entry(handle.0)
        else {
            return Some(Err(EngineError::InvalidValue("unknown asset load handle")));
        };
        let result = match slot.get() {
            AsyncLoadEntry::Cached(id) => {
                let id = *id;
                slot.remove();
                return Some(match state.assets.get(id) {
                    Some(a) if !a.is_streaming() => Ok(id),
                    Some(_) => Err(AssetError::LoadModeMismatch(format!("{id:?}")).into()),
                    None => Err(AssetError::NotFound(format!("{id:?}")).into()),
                });
            }
            AsyncLoadEntry::Pending(entry) => entry.receiver.try_recv(),
        };
        match result {
            Ok(load_result) => {
                let AsyncLoadEntry::Pending(entry) = slot.remove() else {
                    unreachable!()
                };
                match load_result {
                    Ok(LoadedAudio {
                        buffer,
                        original_rate,
                        mut permit,
                    }) => {
                        let ControlState { assets, loader, .. } = &mut *state;
                        let mut loading = loader.as_ref().expect("load owns a pool").budget();
                        permit.release_locked(&mut loading);
                        let budget = assets.memory_budget();
                        assets.set_memory_budget(
                            budget.map(|limit| limit.saturating_sub(loading.used)),
                        );
                        let inserted =
                            assets.insert_resampled(entry.name, entry.path, buffer, original_rate);
                        assets.set_memory_budget(budget);
                        loading.limit = budget.map_or(usize::MAX, |limit| {
                            limit.saturating_sub(assets.memory_usage_bytes())
                        });
                        Some(inserted.map_err(EngineError::from))
                    }
                    Err(err) => Some(Err(EngineError::Asset(err))),
                }
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                slot.remove();
                Some(Err(EngineError::Stream(
                    "asset load thread disconnected".to_string(),
                )))
            }
        }
    }

    /// Sets the asset memory budget in bytes (`None` = unlimited).
    pub fn set_memory_budget(&self, budget_bytes: Option<usize>) {
        let mut state = self.lock_state();
        state.assets.set_memory_budget(budget_bytes);
        state.update_load_limit();
    }

    /// Returns current counted asset memory usage in bytes.
    pub fn memory_usage_bytes(&self) -> usize {
        let state = self.lock_state();
        state
            .assets
            .memory_usage_bytes()
            .saturating_add(state.pending_load_bytes())
    }

    /// Loads and decodes audio from memory, caching by `key`.
    pub fn load_asset_bytes(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
    ) -> EngineResult<AssetId> {
        let mut state = self.lock_state();
        Ok(state.with_assets(|assets| assets.load_bytes(key, bytes, extension))?)
    }

    /// Registers an already-decoded buffer. Non-finite samples become silence
    /// before resampling to the engine rate.
    pub fn register_asset_buffer(
        &self,
        name: Option<String>,
        buffer: AudioBuffer,
        original_sample_rate: u32,
    ) -> EngineResult<AssetId> {
        let buffer = PreparedPcm::from(buffer);
        let mut state = self.lock_state();
        Ok(state.with_assets(|assets| assets.insert_buffer(name, buffer, original_sample_rate))?)
    }

    /// Returns an asset by id.
    pub fn asset(&self, id: AssetId) -> Option<Arc<AudioAsset>> {
        self.lock_state().assets.get(id)
    }

    /// Resolve an encoded byte key first, then a file stem or PCM name.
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
    /// The bus must exist. Clips must reference the current asset revision
    /// from this engine. Existing definitions keep their clips across unloads
    /// and reloads, but new registrations cannot reuse retired revisions.
    pub fn register_event(&self, event: EventDefinition) -> EngineResult<EventId> {
        self.register_event_inner(event, false)
    }

    /// Atomically registers or replaces a definition. The same asset checks as
    /// [`Self::register_event`] apply. Existing voices keep the old definition.
    pub fn replace_event(&self, event: EventDefinition) -> EngineResult<EventId> {
        self.register_event_inner(event, true)
    }

    fn register_event_inner(
        &self,
        mut event: EventDefinition,
        replace: bool,
    ) -> EngineResult<EventId> {
        let mut state = self.lock_state();
        self.check_event_capacity(&state, std::slice::from_ref(&event))?;
        event.on_realize =
            self.validate_definition(&state, &state.assets, &event, replace, |_, _, err, _| {
                Err(err)
            })?;
        Ok(Self::publish_definition(&mut state, event))
    }

    // The caller has already ensured that the batch contains distinct names.
    fn check_event_capacity(
        &self,
        state: &ControlState,
        definitions: &[EventDefinition],
    ) -> EngineResult<()> {
        let added = definitions.iter().filter(|e| stateful_event(e)).count();
        if added == 0 {
            return Ok(());
        }
        let replaced = definitions
            .iter()
            .filter_map(|e| state.event_names.get(&e.name))
            .filter(|id| stateful_event(&state.events[id]))
            .count();
        let current = state.events.values().filter(|e| stateful_event(e)).count();
        if current - replaced + added > self.config().max_event_states {
            return Err(EngineError::CapacityExceeded("stateful events"));
        }
        Ok(())
    }

    fn validate_definition(
        &self,
        state: &ControlState,
        assets: &AssetManager,
        event: &EventDefinition,
        replace: bool,
        mut report: impl FnMut(
            Option<usize>,
            &'static str,
            EngineError,
            &'static str,
        ) -> EngineResult<()>,
    ) -> EngineResult<RealizePolicy> {
        // Registration and publication stop at the first error. An offline
        // inspection can instead collect independent issues in source order.
        if event.name.trim().is_empty() {
            report(
                None,
                "name",
                EngineError::InvalidValue("event name must not be empty"),
                "Give the event a unique name",
            )?;
        }
        if event.clips.is_empty() {
            report(
                None,
                "clips",
                EngineError::EmptyEvent(event.name.clone()),
                "Add at least one playable clip",
            )?;
        }
        let mut invalid =
            |field, message, fix| report(None, field, EngineError::InvalidValue(message), fix);
        if !event.volume.is_finite() || event.volume < 0.0 {
            invalid(
                "volume",
                "event volume must be finite and >= 0",
                "Use a nonnegative gain",
            )?;
        }
        if !event.pitch.is_finite() || event.pitch <= 0.0 {
            invalid(
                "pitch",
                "event pitch must be finite and > 0",
                "Use a positive rate, e.g. 1",
            )?;
        }
        if !event.fade_in_ms.is_finite() || event.fade_in_ms < 0.0 {
            invalid(
                "fade_in_ms",
                "fade_in_ms must be finite and >= 0",
                "Use a nonnegative duration",
            )?;
        }
        if !event.fade_out_ms.is_finite() || event.fade_out_ms < 0.0 {
            invalid(
                "fade_out_ms",
                "fade_out_ms must be finite and >= 0",
                "Use a nonnegative duration",
            )?;
        }
        if !event.volume_randomization.is_finite()
            || event.volume_randomization < 0.0
            || event.volume_randomization > 1.0
        {
            invalid(
                "volume_randomization",
                "volume_randomization must be in [0, 1]",
                "Use a fraction between 0 and 1",
            )?;
        }
        if !event.pitch_randomization.is_finite() || event.pitch_randomization < 0.0 {
            invalid(
                "pitch_randomization",
                "pitch_randomization must be >= 0",
                "Use a nonnegative semitone range",
            )?;
        }
        if !event.cooldown_ms.is_finite() || event.cooldown_ms < 0.0 {
            invalid(
                "cooldown_ms",
                "cooldown_ms must be finite and >= 0",
                "Use a nonnegative duration",
            )?;
        }
        let mut on_realize = event.on_realize;
        if on_realize == RealizePolicy::Auto
            && let Some(first) = event.clips.first()
        {
            let streaming = first.asset.is_streaming();
            on_realize = if event.loop_mode == crate::event::LoopMode::Loop {
                if event
                    .clips
                    .iter()
                    .any(|clip| clip.asset.is_streaming() != streaming)
                {
                    // The concrete default depends on the clip selected at play time.
                    RealizePolicy::Auto
                } else if streaming {
                    RealizePolicy::Resume
                } else {
                    RealizePolicy::Restart
                }
            } else {
                RealizePolicy::PlayFromElapsedTime
            };
        }
        if event.over_limit == VoicePolicy::ContinueToPlay {
            invalid(
                "over_limit",
                "over_limit policy cannot be ContinueToPlay",
                "Choose Kill or Virtualize",
            )?;
        }
        if let Some(ms) = event.max_virtual_ms
            && (!ms.is_finite() || ms <= 0.0)
        {
            invalid(
                "max_virtual_ms",
                "max_virtual_ms must be finite and > 0",
                "Specify a positive timeout",
            )?;
        }
        let finite_virtualizes = event.loop_mode != crate::event::LoopMode::Loop
            && (self.inner.shared.management.is_some()
                || event.below_threshold.resolve(false) == VoicePolicy::Virtualize
                || event.over_limit.resolve(false) == VoicePolicy::Virtualize);
        if finite_virtualizes
            && !event.clips.is_empty()
            && on_realize != RealizePolicy::PlayFromElapsedTime
            && event.max_virtual_ms.is_none()
        {
            invalid(
                "max_virtual_ms",
                "finite Restart/Resume virtualization requires max_virtual_ms",
                "Specify a positive timeout",
            )?;
        }
        for (index, clip) in event.clips.iter().enumerate() {
            let mut invalid = |field, message, fix| {
                report(Some(index), field, EngineError::InvalidValue(message), fix)
            };
            if !assets.is_current(&clip.asset) {
                invalid(
                    "asset",
                    "event references stale or foreign asset",
                    "Use the current asset from this engine or bank update",
                )?;
            }
            if clip.switch_requirements.iter().enumerate().any(|(i, r)| {
                clip.switch_requirements[..i]
                    .iter()
                    .any(|p| p.group == r.group && p.switch != r.switch)
            }) {
                invalid(
                    "switches",
                    "contradictory clip switch/state requirements",
                    "Keep one value per switch group",
                )?;
            }
            if clip.state_requirements.iter().enumerate().any(|(i, r)| {
                clip.state_requirements[..i]
                    .iter()
                    .any(|p| p.group == r.group && p.state != r.state)
            }) {
                invalid(
                    "states",
                    "contradictory clip switch/state requirements",
                    "Keep one value per state group",
                )?;
            }
            if !clip.weight.is_finite() || clip.weight < 0.0 {
                invalid(
                    "weight",
                    "clip weight must be finite and >= 0",
                    "Use a nonnegative weight",
                )?;
            }
            if !clip.volume.is_finite() || clip.volume < 0.0 {
                invalid(
                    "volume",
                    "clip volume must be finite and >= 0",
                    "Use a nonnegative gain",
                )?;
            }
            if !clip.pitch.is_finite() || clip.pitch <= 0.0 {
                invalid(
                    "pitch",
                    "clip pitch must be finite and > 0",
                    "Use a positive rate, e.g. 1",
                )?;
            }
            for requirement in &clip.switch_requirements {
                if ShortName::new(&requirement.group).is_none() {
                    invalid(
                        "switches",
                        "switch group must be 1..=32 bytes",
                        "Use a short nonempty group name",
                    )?;
                }
                if ShortName::new(&requirement.switch).is_none() {
                    invalid(
                        "switches",
                        "switch value must be 1..=32 bytes",
                        "Use a short nonempty switch value",
                    )?;
                }
            }
            for requirement in &clip.state_requirements {
                if ShortName::new(&requirement.group).is_none() {
                    invalid(
                        "states",
                        "state group must be 1..=32 bytes",
                        "Use a short nonempty group name",
                    )?;
                }
                if ShortName::new(&requirement.state).is_none() {
                    invalid(
                        "states",
                        "state value must be 1..=32 bytes",
                        "Use a short nonempty state value",
                    )?;
                }
            }
            // Both modes use engine-rate frame coordinates. A streaming source
            // with no reported duration is checked by the worker at EOF.
            let frames = clip.asset.frames() as u64;
            if let Err((field, reason)) = clip.validate_loop_region((frames > 0).then_some(frames))
            {
                invalid(
                    field,
                    reason,
                    "Use engine frames with 0 <= start < end <= duration",
                )?;
            }
        }
        let mut invalid =
            |field, message, fix| report(None, field, EngineError::InvalidValue(message), fix);
        if event.rtpc_bindings.len() > self.config().max_rtpcs {
            invalid(
                "rtpc_bindings",
                "Too many voice bindings",
                "Increase max_rtpcs",
            )?;
        }
        for binding in &event.rtpc_bindings {
            if ShortName::new(&binding.parameter).is_none() {
                invalid(
                    "rtpc_bindings.parameter",
                    "RTPC parameter name must be 1..=32 bytes",
                    "Use a short nonempty parameter name",
                )?;
            }
            if !binding.input_min.is_finite()
                || !binding.input_max.is_finite()
                || binding.input_max <= binding.input_min
            {
                invalid(
                    "rtpc_bindings.input",
                    "RTPC input range must be finite and non-empty",
                    "Specify distinct finite boundaries",
                )?;
            }
            if binding
                .validate_range(
                    binding.target.bounds(),
                    binding.target == crate::RtpcTarget::Gain,
                )
                .is_err()
            {
                invalid(
                    "rtpc_bindings.output",
                    "Invalid voice mapping",
                    "Check target range, curve and smoothing",
                )?;
            }
        }
        if matches!(event.selection, SelectionMode::WeightedRandom) && !event.clips.is_empty() {
            let total: f32 = event.clips.iter().map(|clip| clip.weight).sum();
            if !total.is_finite() || total <= 0.0 {
                invalid(
                    "selection",
                    "weighted random event needs positive total weight",
                    "Give at least one clip positive weight and keep the sum finite",
                )?;
            }
        }

        if !replace && state.event_names.contains_key(&event.name) {
            return Err(EngineError::DuplicateEvent(event.name.clone()));
        }
        if !state.buses.contains_key(&event.bus) {
            report(
                None,
                "bus",
                EngineError::BusNotFound(format!("{:?}", event.bus)),
                "Register the destination bus first",
            )?;
        }
        let spatial = event.spatial.config;
        let rolloff = match spatial.attenuation {
            kokoro_spatial::AttenuationModel::InverseDistance { rolloff }
            | kokoro_spatial::AttenuationModel::Exponential { rolloff } => rolloff,
            _ => 0.0,
        };
        if ![
            spatial.min_distance,
            spatial.max_distance,
            spatial.gain,
            rolloff,
        ]
        .iter()
        .all(|value| value.is_finite() && *value >= 0.0)
            || spatial.max_distance < spatial.min_distance
        {
            report(
                None,
                "spatial",
                EngineError::InvalidValue("invalid spatial configuration"),
                "Use nonnegative values and min_distance <= max_distance",
            )?;
        }
        Ok(on_realize)
    }

    fn publish_definition(state: &mut ControlState, mut event: EventDefinition) -> EventId {
        // A replacement is another definition of the same logical event. Live
        // voices keep their original definition but share the admission history.
        let id = if let Some(&id) = state.event_names.get(&event.name) {
            state.selection_states.remove(&id);
            id
        } else {
            let id = EventId(state.next_event_id);
            state.next_event_id += 1;
            id
        };
        let playback_state = state
            .events
            .get(&id)
            .and_then(|old| old.playback_state.clone())
            .or_else(|| {
                (event.cooldown_ms > 0.0)
                    .then(|| Arc::new(crate::event::EventPlaybackState::default()))
            });
        event.id = id;
        let arc = Arc::new(RegisteredEvent {
            parameters: event
                .rtpc_bindings
                .iter()
                .map(|_| std::sync::atomic::AtomicU32::new(f32::NAN.to_bits()))
                .collect(),
            definition: Arc::new(event),
            playback_state,
        });
        state.event_names.insert(arc.name.clone(), id);
        state.events.insert(id, arc);
        id
    }

    /// Removes an event from the registry by name.
    ///
    /// Voices already playing keep their own `Arc`, so they finish normally.
    pub fn unregister_event(&self, name: &str) -> bool {
        let mut state = self.lock_state();
        let Some(id) = state.event_names.remove(name) else {
            return false;
        };
        state.selection_states.remove(&id);
        state.events.remove(&id).is_some()
    }

    /// Returns the id of a registered event name.
    pub fn event_id(&self, name: &str) -> Option<EventId> {
        self.lock_state().event_names.get(name).copied()
    }

    /// Returns a registered event definition by id.
    pub fn event(&self, id: EventId) -> Option<Arc<EventDefinition>> {
        self.registered_event(id).map(|e| e.definition.clone())
    }

    pub(crate) fn registered_event(&self, id: EventId) -> Option<Arc<RegisteredEvent>> {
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
            return Err(EngineError::CapacityExceeded("buses"));
        }
        let id = BusId(state.next_bus_id);
        let name_arc: Arc<str> = Arc::from(name);
        self.send(AudioCommand::AddBus {
            id,
            name: name_arc.clone(),
            parent: Some(parent),
            routes: self.plan_for_addition(&state, routing::Addition::Bus(parent))?,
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
                effects: Vec::new(),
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
        let (value, smoothing_ms) = state.automated(BusRtpcTarget::Volume { bus }, volume);
        self.send(AudioCommand::SetBusVolume {
            bus,
            volume: value,
            smoothing_ms,
        })?;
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
    /// Master cannot be a source and routing cycles are rejected. Gain is smoothed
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
        if source == BusId::MASTER || source == target || state.reaches(target, source) {
            return Err(EngineError::InvalidValue(
                "send would create a cycle or originate from Master",
            ));
        }
        if !state.bus_sends.contains_key(&(source, target))
            && state
                .bus_sends
                .keys()
                .filter(|(bus, _)| *bus == source)
                .count()
                >= self.inner.config.max_sends_per_bus
        {
            return Err(EngineError::CapacityExceeded("bus sends"));
        }
        if (!state.latency_groups.is_empty() || !state.sidechains.is_empty())
            && !state.bus_sends.contains_key(&(source, target))
        {
            let mut sends = state.send_states();
            sends.push(BusSendState {
                source,
                target,
                gain,
            });
            self.submit_routing_plan(&state, &sends, &[], &[])?;
        } else {
            let (value, smoothing_ms) =
                state.automated(BusRtpcTarget::SendGain { source, target }, gain);
            self.send(AudioCommand::SetBusSend {
                bus: source,
                target,
                gain: value,
                smoothing_ms,
            })?;
        }
        state.bus_sends.insert((source, target), gain);
        Ok(())
    }

    /// Removes a send and releases its route slot.
    pub fn remove_bus_send(&self, source: BusId, target: BusId) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.latency_groups.is_empty() {
            let mut sends = state.send_states();
            sends.retain(|edge| (edge.source, edge.target) != (source, target));
            self.submit_routing_plan(&state, &sends, &[], &[])?;
        } else {
            self.send(AudioCommand::RemoveBusSend {
                bus: source,
                target,
            })?;
        }
        state.bus_sends.remove(&(source, target));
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
        let mut sends = state.send_states();
        sends.sort_by_key(|entry| (entry.source.raw(), entry.target.raw()));
        let mut effect_params: Vec<EffectParamState> = state
            .effect_params
            .iter()
            .map(|((bus, index, param), value)| EffectParamState {
                bus: *bus,
                index: *index,
                effect: state.buses[bus].effects[*index].name.clone(),
                param: param.clone(),
                value: *value,
            })
            .collect();
        effect_params.sort_by(|a, b| {
            (a.bus.raw(), a.index, &a.param).cmp(&(b.bus.raw(), b.index, &b.param))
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

    /// Applies a named snapshot as one atomic command at a block boundary.
    ///
    /// Sends absent from the snapshot are removed, releasing their route slots.
    pub fn apply_snapshot(&self, name: &str) -> EngineResult<()> {
        let mut state = self.lock_state();
        let Some(snapshot) = state.snapshots.get(name).cloned() else {
            return Err(EngineError::SnapshotNotFound(name.to_string()));
        };
        self.submit_routing_plan(
            &state,
            &snapshot.sends,
            &snapshot.buses,
            &snapshot.effect_params,
        )?;
        for entry in &snapshot.buses {
            if let Some(record) = state.buses.get_mut(&entry.bus) {
                record.volume = entry.volume;
                record.muted = entry.muted;
                record.solo = entry.solo;
            }
        }
        state.bus_sends.clear();
        for entry in &snapshot.sends {
            if !state.buses.contains_key(&entry.source) || !state.buses.contains_key(&entry.target)
            {
                continue;
            }
            state
                .bus_sends
                .insert((entry.source, entry.target), entry.gain);
        }
        for entry in &snapshot.effect_params {
            if !state.buses.contains_key(&entry.bus) {
                continue;
            }
            state
                .effect_params
                .insert((entry.bus, entry.index, entry.param.clone()), entry.value);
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
    pub fn add_bus_effect(&self, bus: BusId, effect: Box<dyn AudioEffect>) -> EngineResult<()> {
        self.add_bus_effect_with_id(bus, effect).map(|_| ())
    }

    /// Adds an effect and returns its stable insertion index for instance-specific updates.
    pub fn add_bus_effect_with_id(
        &self,
        bus: BusId,
        mut effect: Box<dyn AudioEffect>,
    ) -> EngineResult<usize> {
        effect.prepare(&self.inner.config.audio);
        let latency = effect.latency_frames();
        let name = effect.name().to_string();
        let params = effect.params();
        if ShortName::new(&name).is_none()
            || params
                .iter()
                .any(|param| ShortName::new(param.name).is_none())
        {
            return Err(EngineError::InvalidValue(
                "effect and parameter names must be 1..=32 bytes",
            ));
        }
        let initial: Vec<_> = params
            .iter()
            .filter_map(|param| {
                effect
                    .param_value(param.name)
                    .map(|value| (param.name.to_string(), value))
            })
            .collect();
        let mut state = self.lock_state();
        let record = state
            .buses
            .get(&bus)
            .ok_or_else(|| EngineError::BusNotFound(format!("{bus:?}")))?;
        let index = record.effects.len();
        if index >= self.inner.config.max_effects_per_bus {
            return Err(EngineError::CapacityExceeded("bus effects"));
        }
        let routes = self.plan_for_addition(&state, routing::Addition::Effect(bus, latency))?;
        if let Err((error, rejected)) = self.try_send(AudioCommand::AddBusEffect {
            bus,
            effect,
            routes,
        }) {
            drop(state);
            drop(rejected);
            return Err(error);
        }
        state
            .buses
            .get_mut(&bus)
            .unwrap()
            .effects
            .push(EffectRecord {
                name,
                params,
                latency,
            });
        for (param, value) in initial {
            state.effect_params.insert((bus, index, param), value);
        }
        Ok(index)
    }

    /// Updates a parameter of a bus effect at runtime.
    ///
    /// `effect_name` and `param_name` match [`kokoro_dsp::AudioEffect::name`]
    /// and [`kokoro_dsp::AudioEffect::set_param`]. Names are limited to 32
    /// bytes. Unknown effect/parameter names return `InvalidValue`;
    /// the bus must exist on the control side. Updates the first matching instance.
    pub fn set_bus_effect_param(
        &self,
        bus: BusId,
        effect_name: &str,
        param_name: &str,
        value: f32,
    ) -> EngineResult<()> {
        // Bus effect indices are stable because chains are append-only.
        let index = self
            .lock_state()
            .buses
            .get(&bus)
            .ok_or_else(|| EngineError::BusNotFound(format!("{bus:?}")))?
            .effects
            .iter()
            .position(|effect| effect.name == effect_name)
            .ok_or(EngineError::InvalidValue("unknown effect"))?;
        self.set_bus_effect_param_at(bus, index, param_name, value)
    }

    /// Updates one bus effect by its insertion index (zero based).
    pub fn set_bus_effect_param_at(
        &self,
        bus: BusId,
        index: usize,
        param: &str,
        value: f32,
    ) -> EngineResult<()> {
        let mut state = self.lock_state();
        let record = state
            .buses
            .get(&bus)
            .ok_or_else(|| EngineError::BusNotFound(format!("{bus:?}")))?;
        if index >= record.effects.len() || !value.is_finite() {
            return Err(EngineError::InvalidValue(
                "invalid effect index or parameter value",
            ));
        }
        let descriptor = record.effects[index]
            .params
            .iter()
            .find(|descriptor| descriptor.name == param)
            .ok_or(EngineError::InvalidValue("unknown effect parameter"))?;
        if let kokoro_dsp::ParamKind::Bounded { min, max } = descriptor.kind
            && !(min..=max).contains(&value)
        {
            return Err(EngineError::InvalidValue("effect parameter out of bounds"));
        }
        let short = ShortName::new(param).ok_or(EngineError::InvalidValue(
            "parameter name must be 1..=32 bytes",
        ))?;
        let (resolved, smoothing_ms) = state.effect_value(bus, index, param, value);
        self.send(AudioCommand::SetBusEffectParamAt {
            bus,
            index,
            param: short,
            value: resolved,
            smoothing_ms,
        })?;
        state
            .effect_params
            .insert((bus, index, param.to_string()), value);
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
        let bytes = effect.resident_bytes();
        let mut state = self.lock_state();
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            return Err(EngineError::Closed);
        }
        let total = state
            .resident_effect_bytes
            .checked_add(bytes)
            .filter(|&total| total <= self.inner.config.max_effect_memory_bytes)
            .ok_or(EngineError::CapacityExceeded("voice effect memory"))?;
        if let Err((error, rejected)) =
            self.try_send(AudioCommand::AddVoiceEffect { handle, effect })
        {
            drop(state);
            drop(rejected);
            return Err(error);
        }
        state.resident_effect_bytes = total;
        Ok(())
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

    /// Change pitch quality for existing and new voices at the next internal
    /// block boundary. Preserves fractional cursors and stream history.
    pub fn set_resampling_quality(&self, quality: crate::ResamplingQuality) -> EngineResult<()> {
        self.send(AudioCommand::SetResamplingQuality(quality.prepare()))
    }

    /// Sets the active value of a global switch group.
    ///
    /// Switches are evaluated when an event is played and select clips with
    /// matching [`crate::SwitchRequirement`]s.
    pub fn set_switch(&self, group: &str, switch_name: &str) -> EngineResult<()> {
        if ShortName::new(group).is_none() {
            return Err(EngineError::InvalidValue(
                "switch group must be 1..=32 bytes",
            ));
        };
        if ShortName::new(switch_name).is_none() {
            return Err(EngineError::InvalidValue(
                "switch value must be 1..=32 bytes",
            ));
        };
        let mut state = self.lock_state();
        if !state.switches.contains_key(group)
            && state.switches.len() >= self.inner.config.max_switches
        {
            return Err(EngineError::CapacityExceeded("switch groups"));
        }
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            return Err(EngineError::Closed);
        }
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
        if ShortName::new(group).is_none() {
            return Err(EngineError::InvalidValue(
                "state group must be 1..=32 bytes",
            ));
        };
        if ShortName::new(state_name).is_none() {
            return Err(EngineError::InvalidValue(
                "state value must be 1..=32 bytes",
            ));
        };
        let mut guard = self.lock_state();
        if !guard.states.contains_key(group) && guard.states.len() >= self.inner.config.max_states {
            return Err(EngineError::CapacityExceeded("state groups"));
        }
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            return Err(EngineError::Closed);
        }
        guard
            .states
            .insert(group.to_string(), state_name.to_string());
        Ok(())
    }

    // ------------------------------------------------------------------
    // Spatial
    // ------------------------------------------------------------------

    /// Returns to one stationary listener, retaining the first distance anchor.
    pub fn set_listener(&self, listener: Listener) -> EngineResult<()> {
        self.set_listener_motion(listener, [0.; 3])
    }
    /// Single camera and explicit velocity of the distance anchor, in m/s.
    /// Keeps slot zero's attenuation position, just like set_listener.
    pub fn set_listener_motion(&self, listener: Listener, velocity: [f32; 3]) -> EngineResult<()> {
        if !listener
            .position
            .iter()
            .chain(&listener.forward)
            .chain(&listener.up)
            .chain(&velocity)
            .all(|value| value.is_finite())
        {
            return Err(EngineError::InvalidValue("listener pose must be finite"));
        }
        let mut state = self.lock_state();
        if state.last_listener == Some((listener, velocity)) {
            return Ok(());
        }
        self.send(AudioCommand::SetListener { listener, velocity })?;
        state.last_listener = Some((listener, velocity));
        Ok(())
    }

    /// Independent distance reference for camera zero. `None` follows the camera.
    pub fn set_attenuation_position(&self, position: Option<[f32; 3]>) -> EngineResult<()> {
        if position.is_some_and(|p| p.iter().any(|v| !v.is_finite())) {
            return Err(EngineError::InvalidValue("invalid attenuation position"));
        }
        self.send(AudioCommand::SetAttenuationPosition(position))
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
        if state.emitters.len() >= self.inner.config.max_emitters {
            return Err(EngineError::TooManyEmitters);
        }
        let id = self.inner.next_emitter.fetch_add(1, Ordering::Relaxed);
        let id = u32::try_from(id)
            .map(EmitterId)
            .map_err(|_| EngineError::TooManyEmitters)?;
        state.emitters.insert(id);
        Ok(id)
    }

    /// Releases an emitter. Existing voices are detached at its last known position.
    pub fn destroy_emitter(&self, emitter: EmitterId) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        self.send(AudioCommand::RemoveEmitter(emitter))?;
        state.emitters.remove(&emitter);
        state.positions.remove(&emitter);
        Ok(())
    }

    /// Updates the world-space position of an emitter and clears its velocity.
    pub fn set_emitter_position(&self, emitter: EmitterId, position: [f32; 3]) -> EngineResult<()> {
        self.set_emitter_motion(emitter, position, [0.; 3])
    }

    /// Coalesce a simulation tick's poses, clearing their velocities. Validates
    /// every ID before publishing one batch.
    pub fn set_emitter_positions(
        &self,
        updates: impl IntoIterator<Item = (EmitterId, [f32; 3])>,
    ) -> EngineResult<()> {
        let mut changed = std::collections::BTreeMap::new();
        for (id, p) in updates {
            if p.iter().any(|v| !v.is_finite()) {
                return Err(EngineError::InvalidValue("invalid emitter update"));
            }
            changed.insert(id, p);
            if changed.len() > self.config().max_emitters {
                return Err(EngineError::CapacityExceeded("emitter batch"));
            }
        }
        // User iterators may themselves consult the registry.
        let mut state = self.lock_state();
        if changed.keys().any(|id| !state.emitters.contains(id)) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        changed.retain(|id, p| state.positions.get(id) != Some(&(*p, [0.; 3])));
        if changed.is_empty() {
            return Ok(());
        }
        self.send(AudioCommand::EmitterBatch(
            changed.iter().map(|(&id, &p)| (id, p)).collect(),
        ))?;
        state
            .positions
            .extend(changed.into_iter().map(|(id, p)| (id, (p, [0.; 3]))));
        Ok(())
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
    /// Scheduling occupies a pending slot. Admission and stealing happen at
    /// the start sample, so cancellation cannot evict a playing voice.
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
        self.schedule_event_with_policy(name, at_sample, options, LatePolicy::PlayImmediately)
    }

    /// Schedules playback with an explicit late-arrival policy.
    pub fn schedule_event_with_policy(
        &self,
        name: &str,
        at_sample: u64,
        options: PlayOptions,
        late: LatePolicy,
    ) -> EngineResult<VoiceHandle> {
        if late == LatePolicy::NextGrid(0) {
            return Err(EngineError::InvalidValue("grid must be positive"));
        }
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
        self.start_event(event, options, Some((at_sample, late)))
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
        self.start_event(
            event,
            options,
            Some((at_sample, LatePolicy::PlayImmediately)),
        )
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
        self.schedule_event_with_policy(
            name,
            at_sample,
            PlayOptions::default(),
            LatePolicy::NextGrid(quantum_frames),
        )
    }

    /// Restarts a streaming voice at `position_seconds` from the start of its source.
    ///
    /// Returns `InvalidValue` for non-streaming/unknown voices or invalid
    /// positions. Managed voices reopen asynchronously via `maintain()`; the
    /// default engine pre-fills before sending the seek command. In both modes
    /// targets past a known loop end preserve their offset modulo loop length.
    /// Success means queued. A stop can win before consumption; the mapping
    /// for a retired voice is removed by `maintain()`.
    pub fn seek_voice(&self, handle: VoiceHandle, position_seconds: f32) -> EngineResult<()> {
        if !position_seconds.is_finite() || position_seconds < 0.0 {
            return Err(EngineError::InvalidValue(
                "seek position must be finite and >= 0",
            ));
        }
        let (source, looping, loop_start, loop_end, old_stream_id, target_frame) = {
            let state = self.lock_state();
            let Some(info) = state.voice_streams.get(&handle) else {
                return Err(EngineError::InvalidValue("voice is not a streaming voice"));
            };
            // Normalize once, before either the worker or the logical cursor
            // sees the seek. Preserve the intro for targets before loop_end.
            let mut frame =
                (position_seconds as f64 * info.source.target_sample_rate as f64).round() as u64;
            if info.looping
                && let Some(end) = info.loop_end.or(info.estimated_end)
                && end > info.loop_start
                && frame >= end
            {
                frame = info.loop_start + (frame - info.loop_start) % (end - info.loop_start);
            }
            if self.inner.shared.management.is_some() {
                return self.send(AudioCommand::SeekManaged(handle, frame));
            }
            (
                Arc::clone(&info.source),
                info.looping,
                info.loop_start,
                info.loop_end,
                info.stream_id,
                frame,
            )
        };
        let new_stream_id = {
            let mut state = self.lock_state();
            let id = state.next_stream_id;
            state.next_stream_id += 1;
            id
        };
        let (new_stream, new_control) = self.streams()?.open(
            new_stream_id,
            Arc::clone(&source),
            looping,
            (loop_start, loop_end),
            target_frame,
            true,
        )?;
        let mut state = self.lock_state();
        if state.voice_streams.get(&handle).map(|info| info.stream_id) != Some(old_stream_id) {
            drop(state);
            drop(new_control);
            return Err(EngineError::InvalidValue(
                "voice changed while preparing seek",
            ));
        }
        state.streams.insert(new_stream_id, new_control);
        if let Err(err) = self.send(AudioCommand::SeekStream {
            handle,
            target_frame,
            stream: new_stream,
        }) {
            let control = state
                .streams
                .remove(&new_stream_id)
                .expect("inserted above");
            drop(state);
            drop(control);
            return Err(err);
        }
        state
            .voice_streams
            .get_mut(&handle)
            .expect("validated stream")
            .stream_id = new_stream_id;
        // The old producer stays alive until the renderer has actually replaced
        // its consumer; maintenance then releases the old session.
        Ok(())
    }

    fn start_event(
        &self,
        event: Arc<RegisteredEvent>,
        options: PlayOptions,
        scheduled_at: Option<(u64, LatePolicy)>,
    ) -> EngineResult<VoiceHandle> {
        self.validate_options(&options)?;
        self.prepare_play(event, options, scheduled_at, None, |id, s, l, ls, le, f| {
            self.streams()?.open(id, s, l, (ls, le), f, true)
        })
        .map(|(handle, _)| handle)
    }

    fn validate_options(&self, options: &PlayOptions) -> EngineResult<()> {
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

        Ok(())
    }

    fn prepare_play(
        &self,
        event: Arc<RegisteredEvent>,
        options: PlayOptions,
        scheduled_at: Option<(u64, LatePolicy)>,
        scope: Option<(AudioObjectId, &EventParameters)>,
        open: impl Fn(
            u64,
            Arc<StreamingSource>,
            bool,
            u64,
            Option<u64>,
            u64,
        ) -> EngineResult<(crate::stream::StreamHandle, StreamControl)>,
    ) -> EngineResult<(VoiceHandle, Option<EventInstance>)> {
        // Preview selection on private copies. Never roll back another caller's
        // progress, and never hold the registry lock across I/O, prefill or join.
        let mut prepared = None;
        let mut deferred = None;
        let looping = event.loop_mode == crate::event::LoopMode::Loop;
        let mut attempts = 0;
        loop {
            let mut state = self.lock_state();
            if !state
                .events
                .get(&event.id)
                .is_some_and(|current| Arc::ptr_eq(current, &event))
            {
                return Err(EngineError::EventNotFound(event.name.clone()));
            }
            if options
                .emitter
                .is_some_and(|id| !state.emitters.contains(&id))
            {
                return Err(EngineError::InvalidValue("unknown emitter"));
            }
            let mut rng = state.rng.clone();
            let mut selection = state
                .selection_states
                .get(&event.id)
                .copied()
                .unwrap_or_default();
            let object = scope
                .map(|(id, _)| {
                    state
                        .objects
                        .get(&id)
                        .ok_or(EngineError::InvalidValue("unknown audio object"))
                })
                .transpose()?;
            let matches = |clip: &crate::ClipDefinition| {
                clip.matches_conditions(
                    |group| {
                        scope
                            .and_then(|(_, p)| p.switches.get(group))
                            .or_else(|| object.and_then(|o| o.switches.get(group)))
                            .or_else(|| state.switches.get(group))
                            .map(String::as_str)
                    },
                    |group| state.states.get(group).map(String::as_str),
                )
            };
            let index = Self::select_clip_for_play(&event, &mut rng, &mut selection, matches);
            let source = index.and_then(|i| event.clips[i].asset.streaming_source());
            if source.is_some() && matches!(scheduled_at, Some((_, LatePolicy::CatchUp))) {
                return Err(EngineError::InvalidValue(
                    "streaming catch-up needs a seekable source",
                ));
            }
            if let Some((old_index, _, _)) = &prepared
                && Some(*old_index) != index
            {
                drop(state);
                drop(prepared.take());
                continue;
            }
            let managed_loop =
                looping && scheduled_at.is_none() && self.inner.shared.management.is_some();
            if let (Some(i), Some(source), None) = (index, source.as_ref(), prepared.as_ref())
                && deferred != Some(i)
            {
                // Continuous switch changes or other concurrent submissions must
                // not keep the caller opening streams forever.
                if attempts == 3 {
                    return Err(EngineError::Stream(
                        "clip selection changed repeatedly during prefill".into(),
                    ));
                }
                attempts += 1;
                let stream_id = state.next_stream_id;
                state.next_stream_id += 1;
                drop(state);
                let clip = &event.clips[i];
                if managed_loop && options.volume == 0.0 {
                    self.streams()?;
                    deferred = Some(i);
                    continue;
                }
                match open(
                    stream_id,
                    source.clone(),
                    looping,
                    clip.loop_start_frames,
                    clip.loop_end_frames,
                    0,
                ) {
                    Ok((stream, owner)) => prepared = Some((i, stream, owner)),
                    Err(EngineError::CapacityExceeded("stream sessions")) if managed_loop => {
                        deferred = Some(i)
                    }
                    Err(err) => return Err(err),
                }
                continue;
            }
            let handle = VoiceHandle(self.inner.next_voice.fetch_add(1, Ordering::Relaxed));
            let instance = match scope {
                Some((id, params)) => {
                    let object = state
                        .objects
                        .get(&id)
                        .ok_or(EngineError::InvalidValue("unknown audio object"))?;
                    let ticket = EventInstance::new(
                        EventInstanceId(state.next_instance),
                        state.next_generation,
                        id,
                        handle,
                        &event,
                    );
                    Some(Box::new(InstanceData::compile(
                        ticket, object, params, &event,
                    )))
                }
                None => None,
            };
            let ticket = instance.as_ref().map(|ctx| ctx.ticket.clone());
            let base_priority = options.priority.unwrap_or(event.priority);
            if ticket.is_some() {
                state.ensure_instance_capacity(self.instance_capacity())?;
                state.next_instance += 1;
                state.next_generation += 1;
            }
            let stream = prepared.take().map(|(_, stream, owner)| {
                state.streams.insert(stream.id, owner);
                stream
            });
            if let Some(source) = source {
                let (loop_start, loop_end) = index.map_or((0, None), |i| {
                    let clip = &event.clips[i];
                    (clip.loop_start_frames, clip.loop_end_frames)
                });
                state.voice_streams.insert(
                    handle,
                    VoiceStream {
                        stream_id: stream.as_ref().map_or(0, |s| s.id),
                        estimated_end: index.map(|i| event.clips[i].asset.frames() as u64),
                        source,
                        looping,
                        loop_start,
                        loop_end,
                    },
                );
            }
            let id = event.id;
            let sequential = matches!(
                event.selection,
                SelectionMode::Sequential | SelectionMode::Shuffle
            );
            if let Err(err) = self.send(AudioCommand::Play {
                handle,
                instance,
                event,
                options,
                stream,
                preselected_clip: index,
                scheduled_at: scheduled_at.map(|(at, _)| at),
                late: scheduled_at.map(|(_, policy)| policy).unwrap_or_default(),
            }) {
                let owner = state
                    .voice_streams
                    .remove(&handle)
                    .and_then(|info| state.streams.remove(&info.stream_id));
                drop(state);
                drop(owner);
                return Err(err);
            }
            if let Some(ref ticket) = ticket {
                state.register_instance(self.instance_capacity(), ticket.clone(), base_priority)?;
            }
            state.rng = rng;
            if sequential {
                state.selection_states.insert(id, selection);
            }
            return Ok((handle, ticket));
        }
    }

    fn select_clip_for_play(
        event: &EventDefinition,
        rng: &mut XorShift64,
        selection: &mut ControlSelectionState,
        matches: impl Fn(&crate::ClipDefinition) -> bool,
    ) -> Option<usize> {
        let clips = &event.clips;
        if clips.is_empty() {
            return None;
        }
        let eligible = || clips.iter().enumerate().filter(|(_, clip)| matches(clip));
        let nth = |i| eligible().nth(i).map(|(index, _)| index);
        match event.selection {
            SelectionMode::Single => nth(0),
            SelectionMode::Random => {
                let count = eligible().count();
                if count == 0 {
                    return None;
                }
                nth(rng.next_bounded(count))
            }
            SelectionMode::WeightedRandom => {
                let total: f32 = eligible().map(|(_, clip)| clip.weight).sum();
                if total <= 0.0 {
                    return nth(0);
                }
                let mut pick = rng.next_f32() * total;
                for (index, clip) in eligible() {
                    pick -= clip.weight.max(0.0);
                    if pick < 0.0 {
                        return Some(index);
                    }
                }
                eligible()
                    .rfind(|(_, clip)| clip.weight > 0.0)
                    .map(|(i, _)| i)
            }
            SelectionMode::Sequential => {
                let count = eligible().count();
                if count == 0 {
                    return None;
                }
                let state = selection;
                let target = (state.sequence as usize) % count;
                state.sequence = state.sequence.wrapping_add(1);
                nth(target)
            }
            SelectionMode::Shuffle => {
                let count = eligible().count();
                if count == 0 {
                    return None;
                }
                let state = selection;
                if state.sequence.is_multiple_of(count as u64) {
                    state.shuffle_offset = rng.next_bounded(count) as u64;
                }
                let step = shuffle_step(count, event.id.0);
                let position = (state.shuffle_offset as usize
                    + (state.sequence as usize % count) * step)
                    % count;
                state.sequence = state.sequence.wrapping_add(1);
                nth(position)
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
        self.set_paused(handle, true)
    }

    /// Resumes a paused voice.
    pub fn resume(&self, handle: VoiceHandle) -> EngineResult<()> {
        self.set_paused(handle, false)
    }

    fn set_paused(&self, handle: VoiceHandle, paused: bool) -> EngineResult<()> {
        let command = AudioCommand::SetPaused { handle, paused };
        if self.inner.stream_manager.get().is_none() {
            return self.send(command);
        }
        // Serialize with Seek so the hint always reaches the session selected
        // by the command FIFO. Never change decoder state on failed enqueue.
        let state = self.lock_state();
        self.send(command)?;
        if let Some(stream) = state.voice_streams.get(&handle)
            && let Some(owner) = state.streams.get(&stream.stream_id)
        {
            owner.request_prefetch(!paused);
        }
        Ok(())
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

fn stateful_event(event: &EventDefinition) -> bool {
    event.cooldown_ms > 0.0
        || matches!(
            event.selection,
            SelectionMode::Sequential | SelectionMode::Shuffle
        )
}

impl ControlState {
    fn reaches(&self, from: BusId, destination: BusId) -> bool {
        let mut seen = HashSet::new();
        let mut pending = vec![from];
        while let Some(bus) = pending.pop() {
            if bus == destination {
                return true;
            }
            if !seen.insert(bus) {
                continue;
            }
            pending.extend(self.buses[&bus].parent);
            pending.extend(
                self.bus_sends
                    .keys()
                    .filter(|(source, _)| *source == bus)
                    .map(|(_, target)| *target),
            );
        }
        false
    }
    fn pending_load_bytes(&self) -> usize {
        self.loader.as_ref().map_or(0, AssetLoader::used_bytes)
    }

    fn update_load_limit(&self) {
        if let Some(loader) = &self.loader {
            loader.set_limit(self.assets.memory_budget().map_or(usize::MAX, |budget| {
                budget.saturating_sub(self.assets.memory_usage_bytes())
            }));
        }
    }

    fn with_assets<T>(
        &mut self,
        operation: impl FnOnce(&mut AssetManager) -> Result<T, AssetError>,
    ) -> Result<T, AssetError> {
        let budget = self.assets.memory_budget();
        let mut loading = self.loader.as_ref().map(AssetLoader::budget);
        let pending = loading.as_ref().map_or(0, |budget| budget.used);
        self.assets
            .set_memory_budget(budget.map(|limit| limit.saturating_sub(pending)));
        let result = operation(&mut self.assets);
        self.assets.set_memory_budget(budget);
        if let Some(loading) = loading.as_mut() {
            loading.limit = budget.map_or(usize::MAX, |limit| {
                limit.saturating_sub(self.assets.memory_usage_bytes())
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipDefinition, create_engine};

    #[test]
    fn opening_stream_releases_registry_and_rechecks_definition_identity() {
        let (c, mut r) = create_engine(EngineConfig::default()).unwrap();
        let asset = c
            .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
            .unwrap();
        let event = EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()));
        let id = c.register_event(event.clone()).unwrap();
        let result = c.prepare_play(
            c.registered_event(id).unwrap(),
            PlayOptions::default(),
            None,
            None,
            |sid, source, looping, loop_start, loop_end, start| {
                assert!(c.inner.state.try_lock().is_ok());
                assert_eq!(c.replace_event(event.clone()).unwrap(), id);
                c.streams()?
                    .open(sid, source, looping, (loop_start, loop_end), start, true)
            },
        );
        assert!(result.is_err());
        r.render_block(64);
        assert_eq!(c.stats().total_plays, 0);
        assert!(c.lock_state().streams.is_empty());
    }

    #[test]
    fn held_control_locks_do_not_block_audio_endpoints() {
        let (c, mut r) = create_engine(EngineConfig::default()).unwrap();
        let id = c
            .register_asset_buffer(None, AudioBuffer::new(1, 1), 48000)
            .unwrap();
        c.register_event(
            EventDefinition::new("a", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
        c.play_event("a").unwrap();
        let _commands = c.inner.commands.lock().unwrap();
        let garbage = c.inner.garbage.lock().unwrap();
        let events = c.inner.notifications.lock().unwrap();
        let _registry = c.lock_state();
        r.render_block(8);
        assert_eq!(c.sample_position(), 8);
        assert_eq!(events.slots(), 2);
        assert_eq!(garbage.slots(), 1);
    }
}
