use super::*;

fn checked_name(name: &str) -> EngineResult<ShortName> {
    ShortName::new(name).ok_or(EngineError::InvalidValue(
        "names and selector values must be 1..=32 bytes",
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

    /// Sets the default for inherited selectors and the sole value for global conditions.
    pub fn set_selector(&self, name: &str, value: &str) -> EngineResult<()> {
        self.update_selector(None, name, Some(value))
    }

    pub fn clear_selector(&self, name: &str) -> EngineResult<()> {
        self.update_selector(None, name, None)
    }

    pub fn set_object_selector(
        &self,
        id: AudioObjectId,
        name: &str,
        value: &str,
    ) -> EngineResult<()> {
        self.update_selector(Some(id), name, Some(value))
    }

    /// Return future inherited selections to the global value.
    pub fn clear_object_selector(&self, id: AudioObjectId, name: &str) -> EngineResult<()> {
        self.update_selector(Some(id), name, None)
    }

    fn update_selector(
        &self,
        object: Option<AudioObjectId>,
        name: &str,
        value: Option<&str>,
    ) -> EngineResult<()> {
        checked_name(name)?;
        if let Some(value) = value {
            checked_name(value)?;
        }
        let mut state = self.lock_state();
        if !self.inner.shared.renderer_alive.load(Ordering::Acquire) {
            return Err(EngineError::Closed);
        }
        let selectors = if let Some(id) = object {
            let owner = state
                .objects
                .get_mut(&id)
                .ok_or(EngineError::InvalidValue("unknown audio object"))?;
            &mut owner.selectors
        } else {
            &mut state.selectors
        };
        match value {
            None => {
                selectors.remove(name);
            }
            Some(value) => {
                if let Some(old) = selectors.get_mut(name) {
                    old.clear();
                    old.push_str(value);
                } else {
                    if selectors.len() >= self.config().max_selectors {
                        return Err(EngineError::CapacityExceeded("selectors"));
                    }
                    selectors.insert(name.into(), value.into());
                }
            }
        }
        Ok(())
    }

    /// Overrides a continuous parameter for all existing and future instances.
    pub fn set_object_parameter(
        &self,
        id: AudioObjectId,
        name: &str,
        value: f32,
    ) -> EngineResult<()> {
        self.update_object_parameter(id, name, Some(value))
    }
    pub fn clear_object_parameter(&self, id: AudioObjectId, name: &str) -> EngineResult<()> {
        self.update_object_parameter(id, name, None)
    }
    fn update_object_parameter(
        &self,
        id: AudioObjectId,
        name: &str,
        value: Option<f32>,
    ) -> EngineResult<()> {
        self.set_parameters(crate::ParameterScope::Object(id), &[(name, value)])
    }
    /// Apply one FIFO transaction. None removes an override.
    pub fn set_parameters(
        &self,
        scope: crate::ParameterScope,
        changes: &[(&str, Option<f32>)],
    ) -> EngineResult<()> {
        use crate::ParameterScope::*;
        if changes.is_empty() {
            return Ok(());
        }
        let limit = self.config().max_parameters;
        if changes.len() > limit {
            return Err(EngineError::CapacityExceeded("parameter batch"));
        }
        let requested = changes;
        let changes = changes
            .iter()
            .map(|&(n, v)| Ok((validate_value(n, v)?, v)))
            .collect::<EngineResult<Vec<_>>>()?;
        let mut state = self.lock_state();
        let mut parent = None;
        let mut object = None;
        let mut event = None;
        let invalid = EngineError::InvalidValue("unknown parameter scope or mapping");
        match scope {
            Event(id) => {
                let Some(e) = state.events.get(&id) else {
                    return Err(invalid);
                };
                if changes.iter().any(|(n, _)| {
                    !e.parameter_mappings
                        .iter()
                        .any(|b| b.parameter == n.as_str())
                }) {
                    return Err(invalid);
                }
                event = Some(e.clone());
            }
            Object(id) => {
                let Some(o) = state.objects.get_mut(&id) else {
                    return Err(invalid);
                };
                let mut next = o.parameters.clone();
                for (n, v) in &changes {
                    if let Some(v) = v {
                        next.insert(n.as_str().into(), *v);
                    } else {
                        next.remove(n.as_str());
                    }
                }
                if next.len() > limit {
                    return Err(EngineError::CapacityExceeded("object parameters"));
                }
                object = Some((o, next));
            }
            Instance(id) if state.music.iter().any(|p| p.id == id) => {
                let p = state.music.iter().find(|p| p.id == id).unwrap();
                if p.closed
                    || p.status().0.is_terminal()
                    || !state.objects.contains_key(&p.object)
                    || changes.iter().any(|(name, _)| {
                        !p.parameters.contains_key(name.as_str())
                            && !p.children.iter().any(|t| t.names.contains(name))
                    })
                {
                    return Err(invalid);
                }
                let mut next = p.parameters.clone();
                for (name, value) in &changes {
                    if let Some(v) = value {
                        next.insert(name.as_str().to_owned(), *v);
                    } else {
                        next.remove(name.as_str());
                    }
                }
                if next.len() > limit {
                    return Err(EngineError::CapacityExceeded("parent parameters"));
                }
                parent = Some((id, next));
            }
            Instance(id) => {
                let Some(t) = state.find_instance(id) else {
                    return Err(invalid);
                };
                if t.state().is_terminal()
                    || !state.objects.contains_key(&t.object)
                    || changes.iter().any(|(n, _)| !t.names.contains(n))
                {
                    return Err(invalid);
                }
            }
        }
        self.send(AudioCommand::Parameters(Box::new(
            crate::instance::ParameterBatch {
                scope,
                event,
                changes,
            },
        )))?;
        if self.tracing_inputs() {
            for &(name, value) in requested {
                self.report_diagnostic(
                    LogCode::ParameterChanged,
                    &format!("{scope:?}"),
                    name,
                    None,
                    &format!("value={value:?}"),
                );
            }
        }
        if let Some((o, next)) = object {
            o.parameters = next;
        }
        if let Some((id, next)) = parent {
            state
                .music
                .iter_mut()
                .find(|p| p.id == id)
                .unwrap()
                .parameters = next;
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

    /// Atomically selects a clip with local selector and parameter overrides.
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
        inputs: EventParameters,
        at: Option<(u64, LatePolicy)>,
    ) -> EngineResult<EventInstance> {
        self.validate_options(&inputs.options)?;
        if inputs.selectors.len() > self.config().max_selectors
            || inputs.parameters.len() > self.config().max_parameters
        {
            return Err(EngineError::CapacityExceeded("instance inputs"));
        }
        for (key, value) in &inputs.selectors {
            checked_name(key)?;
            checked_name(value)?;
        }
        for (name, value) in &inputs.parameters {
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
        if inputs
            .parameters
            .keys()
            .any(|key| !event.parameter_mappings.iter().any(|b| b.parameter == *key))
        {
            return Err(EngineError::InvalidValue(
                "unknown instance parameter mapping",
            ));
        }
        let (_, ticket) = self.prepare_play(
            event,
            inputs.options,
            at,
            Some((object, &inputs)),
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
        self.set_parameters(crate::ParameterScope::Instance(id), &[(name, Some(value))])
    }
    pub fn clear_instance_parameter(&self, id: EventInstanceId, name: &str) -> EngineResult<()> {
        self.set_parameters(crate::ParameterScope::Instance(id), &[(name, None)])
    }
    pub fn stop_instance(&self, id: EventInstanceId) -> EngineResult<()> {
        let mut state = self.lock_state();
        self.send(AudioCommand::StopInstance(id))?;
        if let Some(p) = state.music.iter_mut().find(|p| p.id == id) {
            p.closed = true;
        }
        Ok(())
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
        let state = self.lock_state();
        state
            .find_instance(id)
            .map(EventInstance::snapshot)
            .or_else(|| state.music.iter().find(|p| p.id == id).map(|p| p.status()))
    }
}
