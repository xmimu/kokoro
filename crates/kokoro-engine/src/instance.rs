//! Control-side object context and render-side state of a posted event.
use crate::{EventDefinition, PlayOptions, VoiceRejectReason, parameters::ShortName};
use kokoro_types::{AudioObjectId, EventInstanceId, VoiceHandle};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU32, Ordering},
};

/// Captured atomically with clip selection. Instance overrides shadow object
/// values, which shadow event and then global values. Selectors affect selection only.
#[derive(Default, Clone, Debug)]
pub struct EventParameters {
    pub options: PlayOptions,
    /// One-shot clip selectors. GlobalOnly conditions bypass these values.
    pub selectors: HashMap<String, String>,
    /// Initial continuous overrides for the new instance.
    pub parameters: HashMap<String, f32>,
}
impl EventParameters {
    pub fn with_selector(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.selectors.insert(name.into(), value.into());
        self
    }
    pub fn with_parameter(mut self, name: impl Into<String>, value: f32) -> Self {
        self.parameters.insert(name.into(), value);
        self
    }
    pub fn with_options(mut self, options: PlayOptions) -> Self {
        self.options = options;
        self
    }
}

#[derive(Default)]
pub(crate) struct AudioObject {
    pub selectors: HashMap<String, String>,
    pub parameters: HashMap<String, f32>,
    pub importance: i16,
}

/// Terminal states remain readable even when the notification ring overflows.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceState {
    Submitted,
    Scheduled,
    Playing,
    Finished,
    Stolen,
    Rejected,
    Cancelled,
}

impl InstanceState {
    /// Terminal states never transition again and can be evicted from the
    /// control-side registry in FIFO order.
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Submitted | Self::Scheduled | Self::Playing)
    }
}

#[derive(Clone, Debug)]
pub struct EventInstance {
    pub id: EventInstanceId,
    pub object: AudioObjectId,
    pub voice: VoiceHandle,
    pub(crate) generation: u64,
    pub(crate) names: Arc<[ShortName]>,
    status: Arc<AtomicU8>,
    reason: Arc<AtomicU32>,
}
impl EventInstance {
    pub(crate) fn new(
        id: EventInstanceId,
        generation: u64,
        object: AudioObjectId,
        voice: VoiceHandle,
        event: &EventDefinition,
    ) -> Self {
        Self {
            id,
            object,
            voice,
            generation,
            names: event
                .parameter_mappings
                .iter()
                .map(|b| ShortName::new(&b.parameter).unwrap())
                .collect(),
            status: Arc::new(AtomicU8::new(InstanceState::Submitted as u8)),
            reason: Arc::new(AtomicU32::new(0)),
        }
    }
    pub fn state(&self) -> InstanceState {
        use InstanceState::*;
        [
            Submitted, Scheduled, Playing, Finished, Stolen, Rejected, Cancelled,
        ][self.status.load(Ordering::Acquire) as usize]
    }
    /// Reason recorded with a `Rejected` state. Stays readable after the
    /// notification queue overflows.
    pub fn reject_reason(&self) -> Option<VoiceRejectReason> {
        if self.state() != InstanceState::Rejected {
            return None;
        }
        use VoiceRejectReason::*;
        match self.reason.load(Ordering::Acquire) {
            1 => Some(Conditions),
            2 => Some(Cooldown),
            3 => Some(Concurrency),
            4 => Some(Priority),
            5 => Some(SourceUnavailable),
            6 => Some(UnknownVoice),
            7 => Some(EffectCapacity),
            8 => Some(ScheduleCapacity),
            9 => Some(MissedStart),
            10 => Some(LogicalCapacity),
            11 => Some(BelowThreshold),
            12 => Some(RadiusBudget),
            13 => Some(MusicBudget),
            14 => Some(NotReady),
            15 => Some(Stopped),
            16 => Some(Superseded),
            _ => None,
        }
    }
    pub(crate) fn snapshot(&self) -> (InstanceState, Option<VoiceRejectReason>) {
        let state = self.state();
        let reason = if state == InstanceState::Rejected {
            self.reject_reason()
        } else {
            None
        };
        (state, reason)
    }
    pub(crate) fn reject(&self, reason: VoiceRejectReason) {
        // Publish the reason before the state so observers that see `Rejected`
        // can always read the cause.
        self.reason.store(reason as u32, Ordering::Release);
    }
    pub(crate) fn reject_with(&self, reason: VoiceRejectReason) {
        self.reject(reason);
        self.transition(InstanceState::Rejected);
    }
    pub(crate) fn transition(&self, state: InstanceState) {
        self.status.store(state as u8, Ordering::Release);
    }
}

pub(crate) struct ScopedValue {
    name: ShortName,
    object: Option<f32>,
    local: Option<f32>,
    parent: Option<f32>,
}

/// All storage for parameter overrides is compiled before publishing Play.
pub(crate) struct InstanceData {
    pub ticket: EventInstance,
    pub importance: i16,
    values: Vec<ScopedValue>,
    pub music: Option<crate::music::MusicPart>,
}
impl InstanceData {
    pub fn compile(ticket: EventInstance, object: &AudioObject, params: &EventParameters) -> Self {
        let values = ticket
            .names
            .iter()
            .map(|&name| ScopedValue {
                name,
                object: object.parameters.get(name.as_str()).copied(),
                local: params.parameters.get(name.as_str()).copied(),
                parent: None,
            })
            .collect();
        Self {
            ticket,
            importance: object.importance,
            values,
            music: None,
        }
    }
    pub fn attach_music(&mut self, part: crate::music::MusicPart) {
        // The container supplies initial overrides. A later child override
        // can shadow them without losing the parent's current value.
        for v in &mut self.values {
            v.parent = v.local.take();
        }
        self.music = Some(part);
    }
    pub fn belongs_to(&self, id: EventInstanceId) -> bool {
        self.ticket.id == id || self.music.as_ref().is_some_and(|m| m.parent == id)
    }
    pub fn value(&self, index: usize) -> Option<f32> {
        let v = &self.values[index];
        v.local.or(v.parent).or(v.object)
    }
    pub fn update(&mut self, name: ShortName, value: Option<f32>, scope: ParameterScope) {
        for v in &mut self.values {
            if v.name == name {
                match scope {
                    ParameterScope::Instance(id) if id == self.ticket.id => v.local = value,
                    ParameterScope::Instance(_) => v.parent = value,
                    ParameterScope::Object(_) => v.object = value,
                    ParameterScope::Event(_) => unreachable!(),
                }
            }
        }
    }
}

impl Drop for InstanceData {
    fn drop(&mut self) {
        if matches!(
            self.ticket.state(),
            InstanceState::Submitted | InstanceState::Scheduled | InstanceState::Playing
        ) {
            self.ticket.transition(InstanceState::Cancelled);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ParameterScope {
    Event(kokoro_types::EventId),
    Object(AudioObjectId),
    Instance(EventInstanceId),
}
pub(crate) struct ParameterBatch {
    pub scope: ParameterScope,
    pub event: Option<Arc<crate::event::RegisteredEvent>>,
    pub changes: Vec<(ShortName, Option<f32>)>,
}
