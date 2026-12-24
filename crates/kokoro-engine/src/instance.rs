//! Control-side object context and render-side state of a posted event.
use crate::{EventDefinition, PlayOptions, parameters::ShortName};
use kokoro_types::{AudioObjectId, EventInstanceId, VoiceHandle};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// Captured atomically with clip selection. Instance overrides shadow object
/// values, which in turn shadow global values. Switches affect selection only.
#[derive(Default, Clone, Debug)]
pub struct EventParameters {
    pub options: PlayOptions,
    pub switches: HashMap<String, String>,
    pub rtpcs: HashMap<String, f32>,
}
impl EventParameters {
    pub fn with_switch(mut self, group: impl Into<String>, value: impl Into<String>) -> Self {
        self.switches.insert(group.into(), value.into());
        self
    }
    pub fn with_rtpc(mut self, name: impl Into<String>, value: f32) -> Self {
        self.rtpcs.insert(name.into(), value);
        self
    }
    pub fn with_options(mut self, options: PlayOptions) -> Self {
        self.options = options;
        self
    }
}

#[derive(Default)]
pub(crate) struct AudioObject {
    pub switches: HashMap<String, String>,
    pub rtpcs: HashMap<String, f32>,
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

#[derive(Clone, Debug)]
pub struct EventInstance {
    pub id: EventInstanceId,
    pub object: AudioObjectId,
    pub voice: VoiceHandle,
    status: Arc<AtomicU8>,
}
impl EventInstance {
    pub(crate) fn new(id: EventInstanceId, object: AudioObjectId, voice: VoiceHandle) -> Self {
        Self {
            id,
            object,
            voice,
            status: Arc::new(AtomicU8::new(InstanceState::Submitted as u8)),
        }
    }
    pub fn state(&self) -> InstanceState {
        use InstanceState::*;
        [
            Submitted, Scheduled, Playing, Finished, Stolen, Rejected, Cancelled,
        ][self.status.load(Ordering::Acquire) as usize]
    }
    pub(crate) fn transition(&self, state: InstanceState) {
        self.status.store(state as u8, Ordering::Release);
    }
}

pub(crate) struct ScopedValue {
    name: ShortName,
    object: Option<f32>,
    local: Option<f32>,
}

/// All storage for parameter overrides is compiled before publishing Play.
pub(crate) struct InstanceData {
    pub ticket: EventInstance,
    pub importance: i16,
    values: Vec<ScopedValue>,
}
impl InstanceData {
    pub fn compile(
        ticket: EventInstance,
        object: &AudioObject,
        params: &EventParameters,
        event: &EventDefinition,
    ) -> Self {
        let values = event
            .rtpc_bindings
            .iter()
            .map(|b| ScopedValue {
                name: ShortName::new(&b.parameter).expect("validated binding"),
                object: object.rtpcs.get(&b.parameter).copied(),
                local: params.rtpcs.get(&b.parameter).copied(),
            })
            .collect();
        Self {
            ticket,
            importance: object.importance,
            values,
        }
    }
    pub fn value(&self, index: usize) -> Option<f32> {
        let v = &self.values[index];
        v.local.or(v.object)
    }
    pub fn update(&mut self, name: ShortName, value: Option<f32>, local: bool) {
        for v in &mut self.values {
            if v.name == name {
                if local {
                    v.local = value;
                } else {
                    v.object = value;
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
