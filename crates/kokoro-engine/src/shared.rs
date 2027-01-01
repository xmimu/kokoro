use crate::VoiceManagementConfig;
use crate::control::trace::TraceWriter;
use kokoro_types::{AssetId, AudioObjectId, BusId, EventId, EventInstanceId, VoiceHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// An audio-thread execution result. Queue acceptance alone does not imply playback.
/// Cause attached to Virtualized/Realized transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceTransitionCause {
    BelowThreshold,
    OverLimit,
    Radius,
    HostControl,
    Recovered,
    /// Insufficient neighborhood work budget to decide admission safely.
    RadiusBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceEvent {
    pub handle: VoiceHandle,
    pub kind: VoiceEventKind,
    pub reason: Option<VoiceRejectReason>,
    pub sample_position: u64,
    pub transition: Option<VoiceTransitionCause>,
}

/// Reason why a submitted voice operation could not be applied.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceRejectReason {
    Conditions = 1,
    Cooldown = 2,
    Concurrency = 3,
    Priority = 4,
    SourceUnavailable = 5,
    UnknownVoice = 6,
    EffectCapacity = 7,
    ScheduleCapacity = 8,
    MissedStart = 9,
    LogicalCapacity = 10,
    BelowThreshold = 11,
    RadiusBudget = 12,
    MusicBudget = 13,
    NotReady = 14,
    Stopped = 15,
    Superseded = 16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceEventKind {
    Started,
    Rejected,
    Finished,
    Stolen,
    EffectAdded,
    EffectRejected,
    StreamFailed,
    Scheduled,
    Cancelled,
    Virtualized,
    Realized,
    /// A due start or managed restore is waiting for a decoder or prefill.
    StreamWaiting,
    /// A real voice ran out of input during rendering.
    StreamStarved,
    /// A pending reader became ready or source samples resumed.
    StreamReady,
    /// A pending restore was withdrawn, e.g. after losing a slot.
    StreamWaitCancelled,
    /// All estimated routes from this voice to the output have zero gain.
    RouteMuted,
    /// A previously silent route has positive estimated gain again.
    RouteRestored,
    /// The entire sync group moved to a later grid point.
    Deferred,
}

/// Shared statistics and clock between control thread and audio thread.
///
/// Clone once during backend setup. A device error callback only calls
/// [Self::report], never the logger or a host callback.
#[derive(Clone, Debug, Default)]
pub struct DeviceErrors(Arc<AtomicU64>);

impl DeviceErrors {
    pub fn report(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    pub fn count(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Only atomics live here. No locks, no heap allocations on the audio thread.
#[derive(Debug)]
pub(crate) struct EngineShared {
    pub(crate) session_id: u64,
    pub(crate) dropped_details: AtomicU64,
    pub(crate) stream_failures: AtomicU64,
    pub(crate) device_errors: DeviceErrors,
    pub(crate) management: Option<VoiceManagementConfig>,
    pub(crate) meters: Vec<AtomicU64>,
    pub(crate) renderer_alive: AtomicBool,
    pub(crate) playback_diagnostics: AtomicBool,
    pub(crate) dropped_notifications: AtomicU64,
    pub(crate) stream_underruns: AtomicU64,
    pub(crate) active_voices: AtomicU32,
    pub(crate) scheduled_voices: AtomicU32,
    pub(crate) virtual_voices: AtomicU32,
    pub(crate) late_plays: AtomicU64,
    revision: AtomicU64,
    published: [Published; 2],
    pub(crate) peak_voices: AtomicU32,
    pub(crate) total_plays: AtomicU64,
    pub(crate) completed_voices: AtomicU64,
    pub(crate) stolen_voices: AtomicU64,
    pub(crate) rejected_plays: AtomicU64,
    pub(crate) dropped_commands: AtomicU64,
    pub(crate) pending_commands: AtomicU64,
    /// Reserved until every bus has completed the release envelope.
    pub(crate) mix_slots: AtomicU64,
    pub(crate) commands_processed: AtomicU64,
    pub(crate) sample_position: AtomicU64,
    pub(crate) last_block_frames: AtomicU32,
    pub(crate) motion: crate::motion::MotionProbe,
    pub(crate) binaural_stats: AtomicU64,
    pub(crate) loudness: AtomicU64,
    pub(crate) master_peak_bits: AtomicU32,
    pub(crate) peak_real_voices: AtomicU32,
    pub(crate) peak_virtual_voices: AtomicU32,
    pub(crate) virtualizations: AtomicU64,
    pub(crate) realizations: AtomicU64,
    pub(crate) radius_checks: AtomicU64,
    pub(crate) radius_deferred: AtomicU64,
    pub(crate) radius_bucket_overflows: AtomicU64,
    pub(crate) source_frames_read: AtomicU64,
    pub(crate) rendered_voice_blocks: AtomicU64,
    pub(crate) dsp_calls: AtomicU64,
    pub(crate) paused_voices: AtomicU32,
    pub(crate) draining_voices: AtomicU32,
    pub(crate) preparing_streams: AtomicU32,
    /// Published before the first stream submission; the scheduler owns actual permits.
    pub(crate) stream_limit: AtomicUsize,
}

/// Snapshot of engine statistics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineStats {
    /// Monotonic completed-block number.
    pub block_number: u64,
    /// Execution notifications lost because the host did not poll them.
    pub dropped_notifications: u64,
    /// Voice render segments with insufficient decoded stream input.
    pub stream_underruns: u64,
    /// Voices currently active.
    pub active_voices: u32,
    /// Subset of active handles waiting for admission.
    pub scheduled_voices: u32,
    /// Admitted loops waiting for a real render slot.
    pub virtual_voices: u32,
    /// Schedules received after their requested sample time.
    pub late_plays: u64,
    /// Highest number of simultaneously active voices observed.
    pub peak_voices: u32,
    /// Total voices started (including ones later stolen).
    pub total_plays: u64,
    /// Voices that finished, were faded out or stopped.
    pub completed_voices: u64,
    /// Admitted voices terminated by stealing.
    pub stolen_voices: u64,
    /// Play requests rejected at the renderer, including missed deadlines.
    pub rejected_plays: u64,
    /// Commands rejected because the queue was full.
    pub dropped_commands: u64,
    /// Live command count, including producer reservations and excluding
    /// commands claimed by the consumer. Bounded by the physical capacity.
    pub pending_commands: u64,
    /// Commands processed by the audio thread.
    pub commands_processed: u64,
    /// Total frames rendered since engine start.
    pub sample_position: u64,
    /// Current audio clock in seconds.
    pub audio_time_seconds: f64,
    /// Peak absolute master output level observed since engine start.
    pub master_peak: f32,
    /// Number of frames in the last rendered block.
    pub last_block_frames: u32,
}

/// Voice-management diagnostics exposed to host adapters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoiceManagementDiagnostics {
    /// Active voices currently holding a real render slot.
    pub real_voices: u32,
    /// Active logical voices waiting for a real slot or stream handoff.
    pub virtual_voices: u32,
    /// Voices waiting for their scheduled start time.
    pub scheduled_voices: u32,
    /// Highest simultaneous real slot occupancy.
    pub peak_real_voices: u32,
    /// Highest simultaneous virtual voice count.
    pub peak_virtual_voices: u32,
    /// Successful real-to-virtual transitions, including direct virtual starts.
    pub virtualizations: u64,
    /// Successful virtual-to-real transitions.
    pub realizations: u64,
    /// Spatial bucket entries examined by radius checks.
    pub radius_checks: u64,
    /// Candidates left unchanged because the radius work budget was exhausted.
    pub radius_deferred: u64,
    /// Evaluation passes that exceeded a bucket or neighbor work budget.
    pub radius_bucket_overflows: u64,
    /// Output frames with a source sample, excluding tails and underrun silence.
    pub source_frames_read: u64,
    /// Render calls of real voices; virtual voices are skipped.
    pub rendered_voice_blocks: u64,
    /// Voice-effect process invocations.
    pub dsp_calls: u64,
    /// Resident bytes reported by active per-voice effects.
    pub resident_effect_bytes: u64,
    /// Active voices currently paused (cross-category).
    pub paused_voices: u32,
    /// Active voices consuming effect tail after source end (cross-category).
    pub draining_voices: u32,
    /// Active streaming voices waiting for asynchronous restore prefill.
    pub preparing_streams: u32,
}

impl EngineShared {
    pub(crate) fn new(max_buses: usize, management: Option<VoiceManagementConfig>) -> Self {
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
        Self {
            session_id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            dropped_details: AtomicU64::new(0),
            stream_failures: AtomicU64::new(0),
            device_errors: DeviceErrors::default(),
            management,
            meters: (0..max_buses).map(|_| AtomicU64::new(0)).collect(),
            renderer_alive: AtomicBool::new(true),
            dropped_notifications: AtomicU64::new(0),
            playback_diagnostics: AtomicBool::new(false),
            stream_underruns: AtomicU64::new(0),
            active_voices: AtomicU32::new(0),
            scheduled_voices: AtomicU32::new(0),
            virtual_voices: AtomicU32::new(0),
            late_plays: AtomicU64::new(0),
            revision: AtomicU64::new(0),
            published: Default::default(),
            peak_voices: AtomicU32::new(0),
            total_plays: AtomicU64::new(0),
            completed_voices: AtomicU64::new(0),
            stolen_voices: AtomicU64::new(0),
            rejected_plays: AtomicU64::new(0),
            dropped_commands: AtomicU64::new(0),
            pending_commands: AtomicU64::new(0),
            mix_slots: AtomicU64::new(0),
            commands_processed: AtomicU64::new(0),
            sample_position: AtomicU64::new(0),
            last_block_frames: AtomicU32::new(0),
            motion: Default::default(),
            binaural_stats: AtomicU64::new(0),
            loudness: AtomicU64::new(((-120f32).to_bits() as u64) << 32),
            master_peak_bits: AtomicU32::new(0),
            peak_real_voices: AtomicU32::new(0),
            peak_virtual_voices: AtomicU32::new(0),
            virtualizations: AtomicU64::new(0),
            realizations: AtomicU64::new(0),
            radius_checks: AtomicU64::new(0),
            radius_deferred: AtomicU64::new(0),
            radius_bucket_overflows: AtomicU64::new(0),
            source_frames_read: AtomicU64::new(0),
            rendered_voice_blocks: AtomicU64::new(0),
            dsp_calls: AtomicU64::new(0),
            paused_voices: AtomicU32::new(0),
            draining_voices: AtomicU32::new(0),
            preparing_streams: AtomicU32::new(0),
            stream_limit: AtomicUsize::new(0),
        }
    }

    pub(crate) fn diagnostics(&self, sample_rate: u32) -> VoiceManagementDiagnostics {
        let stats = self.snapshot(sample_rate);
        VoiceManagementDiagnostics {
            real_voices: stats
                .active_voices
                .saturating_sub(stats.scheduled_voices)
                .saturating_sub(stats.virtual_voices),
            virtual_voices: stats.virtual_voices,
            scheduled_voices: stats.scheduled_voices,
            peak_real_voices: self.peak_real_voices.load(Ordering::Relaxed),
            peak_virtual_voices: self.peak_virtual_voices.load(Ordering::Relaxed),
            virtualizations: self.virtualizations.load(Ordering::Relaxed),
            realizations: self.realizations.load(Ordering::Relaxed),
            radius_checks: self.radius_checks.load(Ordering::Relaxed),
            radius_deferred: self.radius_deferred.load(Ordering::Relaxed),
            radius_bucket_overflows: self.radius_bucket_overflows.load(Ordering::Relaxed),
            source_frames_read: self.source_frames_read.load(Ordering::Relaxed),
            rendered_voice_blocks: self.rendered_voice_blocks.load(Ordering::Relaxed),
            dsp_calls: self.dsp_calls.load(Ordering::Relaxed),
            resident_effect_bytes: 0,
            paused_voices: self.paused_voices.load(Ordering::Relaxed),
            draining_voices: self.draining_voices.load(Ordering::Relaxed),
            preparing_streams: self.preparing_streams.load(Ordering::Relaxed),
        }
    }
}

/// Copy-only playback diagnostics captured at the time of the notification.
/// Unknown handles have no origin. Conditions can reject before a clip is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceTrace {
    /// Process-local engine session and renderer order (including dropped rows).
    pub session_id: u64,
    pub sequence: u64,
    pub event: VoiceEvent,
    pub instance: Option<EventInstanceId>,
    pub parent: Option<EventInstanceId>,
    pub sync_group: Option<u64>,
    /// Effective music deadline, including any deferral.
    pub target_sample: Option<u64>,
    pub object: Option<AudioObjectId>,
    pub event_id: Option<EventId>,
    pub bus: Option<BusId>,
    pub asset_id: Option<AssetId>,
    pub asset_revision: u64,
    /// Original absolute schedule, before any NextGrid or late adjustment.
    pub requested_sample: Option<u64>,
}

impl VoiceTrace {
    /// Export one JSON Lines record from a host thread. Only integer IDs,
    /// fixed enum names and nulls are written; no registry lookup is needed.
    pub fn write_json_line(&self, mut out: impl std::io::Write) -> std::io::Result<()> {
        let id = |value: Option<u64>| value.map_or_else(|| "null".into(), |n| n.to_string());
        let e = self.event;
        let reason = e
            .reason
            .map_or_else(|| "null".into(), |r| format!("\"{r:?}\""));
        let cause = e
            .transition
            .map_or_else(|| "null".into(), |t| format!("\"{t:?}\""));
        writeln!(
            out,
            concat!(
                "{{\"session_id\":{},\"sequence\":{},\"kind\":\"{:?}\",\"reason\":{},\"transition\":{},\"handle\":{},",
                "\"instance_id\":{},\"object_id\":{},\"event_id\":{},\"bus_id\":{},",
                "\"parent_id\":{},\"sync_group\":{},\"target_sample\":{},",
                "\"asset_id\":{},\"asset_revision\":{},\"requested_sample\":{},\"sample_position\":{}}}"
            ),
            self.session_id,
            self.sequence,
            e.kind,
            reason,
            cause,
            e.handle.raw(),
            id(self.instance.map(|v| v.0)),
            id(self.object.map(|v| v.0)),
            id(self.event_id.map(|v| v.0)),
            id(self.bus.map(|v| u64::from(v.0))),
            id(self.parent.map(|v| v.0)),
            id(self.sync_group),
            id(self.target_sample),
            id(self.asset_id.map(|v| v.0)),
            self.asset_revision,
            id(self.requested_sample),
            e.sample_position
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TraceSource {
    pub clip: Option<usize>,
    pub bus: BusId,
    pub requested_sample: Option<u64>,
}

pub(crate) struct Notifications {
    pub(crate) sample_position: u64,
    pub(crate) detailed: bool,
    pub(crate) notifications: TraceWriter,
    pub(crate) shared: Arc<EngineShared>,
}

impl Notifications {
    pub(crate) fn route(&mut self, voice: &mut crate::voice::Voice, muted: bool) {
        if voice.route_muted != muted {
            voice.route_muted = muted;
            self.notify(
                voice,
                if muted {
                    VoiceEventKind::RouteMuted
                } else {
                    VoiceEventKind::RouteRestored
                },
            );
        }
    }

    pub(crate) fn stream(
        &mut self,
        voice: &mut crate::voice::Voice,
        kind: VoiceEventKind,
        at: u64,
    ) {
        use VoiceEventKind::*;
        let wait = matches!(kind, StreamWaiting | StreamStarved).then_some(kind);
        if self.detailed && voice.stream_wait != wait {
            voice.stream_wait = wait;
            let saved = self.sample_position;
            self.sample_position = at;
            self.notify(voice, kind);
            self.sample_position = saved;
        }
    }

    pub(crate) fn notify(&mut self, voice: &crate::voice::Voice, kind: VoiceEventKind) {
        self.notify_voice(voice, kind, None, None);
    }

    pub(crate) fn notify_transition(
        &mut self,
        voice: &crate::voice::Voice,
        kind: VoiceEventKind,
        cause: VoiceTransitionCause,
    ) {
        self.notify_voice(voice, kind, None, Some(cause));
    }

    pub(crate) fn notify_voice(
        &mut self,
        voice: &crate::voice::Voice,
        kind: VoiceEventKind,
        reason: Option<VoiceRejectReason>,
        transition: Option<VoiceTransitionCause>,
    ) {
        let source = TraceSource {
            clip: Some(voice.clip_index),
            bus: voice.bus,
            requested_sample: voice.requested_sample,
        };
        self.emit(
            voice.handle,
            voice.instance.as_deref(),
            voice.event.as_deref().map(|e| (e, source)),
            kind,
            reason,
            transition,
        );
    }

    pub(crate) fn emit(
        &mut self,
        handle: VoiceHandle,
        instance: Option<&crate::instance::InstanceData>,
        source: Option<(&crate::event::RegisteredEvent, TraceSource)>,
        kind: VoiceEventKind,
        reason: Option<VoiceRejectReason>,
        transition: Option<VoiceTransitionCause>,
    ) {
        let asset =
            source.and_then(|(event, origin)| event.clips.get(origin.clip?).map(|c| &c.asset));
        let music = instance.and_then(|ctx| ctx.music.as_ref());
        let trace = VoiceTrace {
            session_id: self.shared.session_id,
            sequence: 0,
            event: VoiceEvent {
                handle,
                kind,
                reason,
                sample_position: self.sample_position,
                transition,
            },
            instance: instance.map(|ctx| ctx.ticket.id),
            parent: music.map(|m| m.parent),
            sync_group: music.map(|m| m.group),
            target_sample: music.map(|m| m.target()),
            object: instance.map(|ctx| ctx.ticket.object),
            event_id: source.map(|(e, _)| e.id),
            bus: source.map(|(_, s)| s.bus),
            asset_id: asset.map(|a| a.id),
            asset_revision: asset.map_or(0, |a| a.revision),
            requested_sample: source.and_then(|(_, s)| s.requested_sample),
        };
        if kind == VoiceEventKind::StreamFailed {
            self.shared.stream_failures.fetch_add(1, Ordering::Relaxed);
        }
        self.notifications.push(trace, &self.shared);
    }
}

#[derive(Debug, Default)]
struct Published {
    dropped_notifications: AtomicU64,
    stream_underruns: AtomicU64,
    late_plays: AtomicU64,
    active_voices: AtomicU32,
    scheduled_voices: AtomicU32,
    virtual_voices: AtomicU32,
    peak_voices: AtomicU32,
    total_plays: AtomicU64,
    completed_voices: AtomicU64,
    stolen_voices: AtomicU64,
    rejected_plays: AtomicU64,
    commands_processed: AtomicU64,
    sample_position: AtomicU64,
    master_peak_bits: AtomicU32,
    last_block_frames: AtomicU32,
}

impl EngineShared {
    /// Only the renderer publishes. An interrupted writer leaves the last
    /// complete block readable; no retry path ever runs on the audio thread.
    pub(crate) fn publish(&self) {
        let next = self.revision.load(Ordering::Relaxed).wrapping_add(1);
        let dst = &self.published[(next & 1) as usize];
        std::sync::atomic::fence(Ordering::Release);
        macro_rules! copy {($($field:ident),*) => {$(dst.$field.store(self.$field.load(Ordering::Relaxed),Ordering::Relaxed);)*}}
        copy!(
            dropped_notifications,
            stream_underruns,
            active_voices,
            scheduled_voices,
            virtual_voices,
            late_plays,
            peak_voices,
            total_plays,
            completed_voices,
            stolen_voices,
            rejected_plays,
            commands_processed,
            sample_position,
            master_peak_bits,
            last_block_frames
        );
        self.revision.store(next, Ordering::Release);
    }

    pub(crate) fn snapshot(&self, sample_rate: u32) -> EngineStats {
        loop {
            let start = self.revision.load(Ordering::Acquire);
            let stats = self.published[(start & 1) as usize].read_stats(
                sample_rate,
                start,
                self.dropped_commands.load(Ordering::Relaxed),
                self.pending_commands.load(Ordering::Relaxed),
            );
            std::sync::atomic::fence(Ordering::Acquire);
            if start == self.revision.load(Ordering::Relaxed) {
                return stats;
            }
        }
    }
}
impl Published {
    fn read_stats(
        &self,
        sample_rate: u32,
        block_number: u64,
        dropped_commands: u64,
        pending_commands: u64,
    ) -> EngineStats {
        let sample_position = self.sample_position.load(Ordering::Relaxed);
        let master_peak = f32::from_bits(self.master_peak_bits.load(Ordering::Relaxed));
        EngineStats {
            block_number,
            dropped_notifications: self.dropped_notifications.load(Ordering::Relaxed),
            stream_underruns: self.stream_underruns.load(Ordering::Relaxed),
            active_voices: self.active_voices.load(Ordering::Relaxed),
            scheduled_voices: self.scheduled_voices.load(Ordering::Relaxed),
            virtual_voices: self.virtual_voices.load(Ordering::Relaxed),
            late_plays: self.late_plays.load(Ordering::Relaxed),
            peak_voices: self.peak_voices.load(Ordering::Relaxed),
            total_plays: self.total_plays.load(Ordering::Relaxed),
            completed_voices: self.completed_voices.load(Ordering::Relaxed),
            stolen_voices: self.stolen_voices.load(Ordering::Relaxed),
            rejected_plays: self.rejected_plays.load(Ordering::Relaxed),
            dropped_commands,
            pending_commands,
            commands_processed: self.commands_processed.load(Ordering::Relaxed),
            sample_position,
            audio_time_seconds: if sample_rate == 0 {
                0.0
            } else {
                sample_position as f64 / sample_rate as f64
            },
            master_peak,
            last_block_frames: self.last_block_frames.load(Ordering::Relaxed),
        }
    }
}
