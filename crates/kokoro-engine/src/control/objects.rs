use super::*;

fn checked_name(name: &str) -> EngineResult<ShortName> {
    ShortName::new(name).ok_or(EngineError::InvalidValue(
        "parameter names must be 1..=32 bytes",
    ))
}

fn validate_value(name: &str, value: Option<f32>) -> EngineResult<ShortName> {
    if value.is_some_and(|v| !v.is_finite()) {
        return Err(EngineError::InvalidValue("non-finite parameter"));
    }
    checked_name(name)
}

impl EngineControl {
    /// Creates a gameplay owner. Several emitters may post events for this owner.
    pub fn create_audio_object(&self) -> EngineResult<AudioObjectId> {
        let mut state = self.lock_state();
        if state.objects.len() >= self.config().max_emitters {
            return Err(EngineError::CapacityExceeded("audio objects"));
        }
        let id = AudioObjectId(state.next_object);
        state.next_object = state
            .next_object
            .checked_add(1)
            .ok_or(EngineError::CapacityExceeded("audio object ids"))?;
        state.objects.insert(id, AudioObject::default());
        Ok(id)
    }

    /// Stops this object's pending and live instances. Emitters have separate lifetimes.
    pub fn destroy_audio_object(&self, id: AudioObjectId) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.objects.contains_key(&id) {
            return Err(EngineError::InvalidValue("unknown audio object"));
        }
        self.send(AudioCommand::DestroyObject(id))?;
        state.objects.remove(&id);
        Ok(())
    }

    pub fn set_object_switch(
        &self,
        id: AudioObjectId,
        group: &str,
        value: &str,
    ) -> EngineResult<()> {
        checked_name(group)?;
        checked_name(value)?;
        let mut state = self.lock_state();
        let object = state
            .objects
            .get_mut(&id)
            .ok_or(EngineError::InvalidValue("unknown audio object"))?;
        if !object.switches.contains_key(group)
            && object.switches.len() >= self.config().max_switches
        {
            return Err(EngineError::CapacityExceeded("object switches"));
        }
        object.switches.insert(group.into(), value.into());
        Ok(())
    }

    /// Return future clip selections to the global Switch value.
    pub fn clear_object_switch(&self, id: AudioObjectId, group: &str) -> EngineResult<()> {
        checked_name(group)?;
        self.lock_state()
            .objects
            .get_mut(&id)
            .ok_or(EngineError::InvalidValue("unknown audio object"))?
            .switches
            .remove(group);
        Ok(())
    }

    /// Overrides a continuous parameter for all existing and future instances.
    pub fn set_object_rtpc(&self, id: AudioObjectId, name: &str, value: f32) -> EngineResult<()> {
        self.update_object_rtpc(id, name, Some(value))
    }
    pub fn clear_object_rtpc(&self, id: AudioObjectId, name: &str) -> EngineResult<()> {
        self.update_object_rtpc(id, name, None)
    }
    fn update_object_rtpc(
        &self,
        id: AudioObjectId,
        name: &str,
        value: Option<f32>,
    ) -> EngineResult<()> {
        let key = validate_value(name, value)?;
        let mut state = self.lock_state();
        let object = state
            .objects
            .get_mut(&id)
            .ok_or(EngineError::InvalidValue("unknown audio object"))?;
        if value.is_some()
            && !object.rtpcs.contains_key(name)
            && object.rtpcs.len() >= self.config().max_rtpcs
        {
            return Err(EngineError::CapacityExceeded("object RTPCs"));
        }
        self.send(AudioCommand::ObjectRtpc(id, key, value))?;
        if let Some(value) = value {
            object.rtpcs.insert(name.into(), value);
        } else {
            object.rtpcs.remove(name);
        }
        Ok(())
    }
    /// Signed priority offset for this object; application saturates to 0..=255.
    pub fn set_object_importance(&self, id: AudioObjectId, bias: i16) -> EngineResult<()> {
        let mut state = self.lock_state();
        let object = state
            .objects
            .get_mut(&id)
            .ok_or(EngineError::InvalidValue("unknown audio object"))?;
        self.send(AudioCommand::ObjectImportance(id, bias))?;
        object.importance = bias;
        Ok(())
    }

    /// Atomically selects a clip with local Switch/RTPC overrides.
    pub fn post_event(
        &self,
        name: &str,
        object: AudioObjectId,
        parameters: EventParameters,
    ) -> EngineResult<EventInstance> {
        self.post_inner(name, object, parameters, None)
    }
    pub fn schedule_instance(
        &self,
        name: &str,
        object: AudioObjectId,
        parameters: EventParameters,
        at: u64,
        policy: LatePolicy,
    ) -> EngineResult<EventInstance> {
        if policy == LatePolicy::NextGrid(0) {
            return Err(EngineError::InvalidValue("grid must be positive"));
        }
        self.post_inner(name, object, parameters, Some((at, policy)))
    }
    fn post_inner(
        &self,
        name: &str,
        object: AudioObjectId,
        parameters: EventParameters,
        at: Option<(u64, LatePolicy)>,
    ) -> EngineResult<EventInstance> {
        self.validate_options(&parameters.options)?;
        if parameters.switches.len() > self.config().max_switches
            || parameters.rtpcs.len() > self.config().max_rtpcs
        {
            return Err(EngineError::CapacityExceeded("instance parameters"));
        }
        for (group, value) in &parameters.switches {
            checked_name(group)?;
            checked_name(value)?;
        }
        for (name, value) in &parameters.rtpcs {
            validate_value(name, Some(*value))?;
        }
        let event = {
            let state = self.lock_state();
            state
                .event_names
                .get(name)
                .and_then(|id| state.events.get(id))
                .cloned()
                .ok_or_else(|| EngineError::EventNotFound(name.into()))?
        };
        let (_, ticket) = self.prepare_play(
            event,
            parameters.options,
            at,
            Some((object, &parameters)),
            |id, s, l, ls, le, f| self.streams()?.open(id, s, l, (ls, le), f, false),
        )?;
        Ok(ticket.expect("scoped play creates an instance"))
    }

    pub fn set_instance_parameter(
        &self,
        id: EventInstanceId,
        name: &str,
        value: f32,
    ) -> EngineResult<()> {
        self.send(AudioCommand::InstanceRtpc(
            id,
            validate_value(name, Some(value))?,
            Some(value),
        ))
    }
    pub fn clear_instance_parameter(&self, id: EventInstanceId, name: &str) -> EngineResult<()> {
        self.send(AudioCommand::InstanceRtpc(id, checked_name(name)?, None))
    }
    pub fn stop_instance(&self, id: EventInstanceId) -> EngineResult<()> {
        self.send(AudioCommand::StopInstance(id))
    }

    /// Returns the last recorded state of a posted instance. Terminal states
    /// remain readable after notification loss until the bounded registry
    /// evicts the oldest terminal record.
    pub fn instance_state(&self, id: EventInstanceId) -> Option<crate::InstanceState> {
        self.instance_status(id).map(|(state, _)| state)
    }

    /// Returns the rejection reason recorded with a `Rejected` instance.
    pub fn instance_reject_reason(&self, id: EventInstanceId) -> Option<crate::VoiceRejectReason> {
        self.instance_status(id).and_then(|(_, reason)| reason)
    }

    /// Reads state and rejection reason from a single registry lookup so the
    /// pair stays consistent while the renderer updates the ticket.
    pub fn instance_status(
        &self,
        id: EventInstanceId,
    ) -> Option<(crate::InstanceState, Option<crate::VoiceRejectReason>)> {
        self.lock_state()
            .find_instance(id)
            .map(EventInstance::snapshot)
    }
}
