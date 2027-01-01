use super::*;
use kokoro_mixer::{MixerError, PreparedRouting, RoutingPlan};

pub(crate) struct MixPlan {
    pub routes: PreparedRouting,
    pub buses: Vec<(BusState, f32)>,
    pub params: Vec<(EffectParamState, f32)>,
}

pub(super) enum Addition {
    Bus(BusId),
    Effect(BusId, usize),
}

impl ControlState {
    pub(super) fn send_states(&self) -> Vec<BusSendState> {
        self.bus_sends
            .iter()
            .map(|(&(source, target), &gain)| BusSendState {
                source,
                target,
                gain,
            })
            .collect()
    }
}

impl EngineControl {
    /// Replace or disconnect an independent detector. Validate the entire graph
    /// before publishing. Nothing flows from key to target on the audio path.
    pub fn set_sidechain(&self, target: BusId, key: Option<crate::Sidechain>) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.buses.contains_key(&target) {
            return Err(EngineError::BusNotFound(format!("{target:?}")));
        }
        let mut next = state.sidechains.clone();
        if let Some(key) = key {
            next.insert(target, key);
        } else {
            next.remove(&target);
        }
        let routes = self.compile_routes(
            &state,
            &state.send_states(),
            &state.latency_groups,
            None,
            &next,
        )?;
        self.send(AudioCommand::ApplyMixPlan(Box::new(MixPlan {
            routes,
            buses: Vec::new(),
            params: Vec::new(),
        })))?;
        state.sidechains = next;
        Ok(())
    }
    /// Align direct inputs, child buses, sends and effect bypasses feeding this
    /// bus. `max_frames` bounds total declared bus-effect latency on each path,
    /// including this bus. Zero disables this group's request. Defaults to off.
    ///
    /// A budget error leaves both the previous graph and all limits unchanged.
    pub fn set_bus_latency_compensation(&self, bus: BusId, max_frames: usize) -> EngineResult<()> {
        let mut state = self.lock_state();
        if !state.buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        if max_frames > kokoro_mixer::MAX_GROUP_LATENCY {
            return Err(EngineError::CapacityExceeded("bus latency compensation"));
        }
        let mut groups = state.latency_groups.clone();
        if max_frames == 0 {
            groups.remove(&bus);
        } else {
            groups.insert(bus, max_frames);
        }
        let routes = self.compile_routes(
            &state,
            &state.send_states(),
            &groups,
            None,
            &state.sidechains,
        )?;
        self.send(AudioCommand::ApplyMixPlan(Box::new(MixPlan {
            routes,
            buses: Vec::new(),
            params: Vec::new(),
        })))?;
        state.latency_groups = groups;
        Ok(())
    }

    pub(super) fn plan_for_addition(
        &self,
        state: &ControlState,
        addition: Addition,
    ) -> EngineResult<Option<Box<PreparedRouting>>> {
        if state.latency_groups.is_empty() {
            return Ok(None);
        }
        self.compile_routes(
            state,
            &state.send_states(),
            &state.latency_groups,
            Some(addition),
            &state.sidechains,
        )
        .map(|p| Some(Box::new(p)))
    }

    /// Atomically replace all sends at a block boundary, keeping bus parents,
    /// effects, mix layers, user settings and global parameter mappings intact.
    /// Existing edges retain smoothing; new edges start at the resolved gain.
    pub fn replace_bus_sends(&self, sends: &[BusSendState]) -> EngineResult<()> {
        let mut state = self.lock_state();
        self.submit_routing_plan(&state, sends, &[], &[])?;
        state.bus_sends.clear();
        for send in sends {
            state
                .bus_sends
                .insert((send.source, send.target), send.gain.min(16.));
        }
        Ok(())
    }

    fn compile_routes(
        &self,
        state: &ControlState,
        sends: &[BusSendState],
        groups: &HashMap<BusId, usize>,
        addition: Option<Addition>,
        keys: &HashMap<BusId, crate::Sidechain>,
    ) -> EngineResult<PreparedRouting> {
        let mut parents = vec![None; state.buses.len()];
        let mut effects = if groups.is_empty() {
            Vec::new()
        } else {
            vec![Vec::new(); parents.len()]
        };
        for (&id, bus) in &state.buses {
            parents[id.raw() as usize] = bus.parent;
            if !groups.is_empty() {
                effects[id.raw() as usize] = bus.effects.iter().map(|e| e.latency).collect();
            }
        }
        match addition {
            Some(Addition::Bus(parent)) => {
                parents.push(Some(parent));
                effects.push(Vec::new());
            }
            Some(Addition::Effect(bus, frames)) => effects[bus.raw() as usize].push(frames),
            None => {}
        }
        // Validate base gains even if a binding masks them right now.
        if sends.iter().any(|s| !s.gain.is_finite() || s.gain < 0.) {
            return Err(EngineError::InvalidValue(
                "send gain must be finite and >= 0",
            ));
        }
        let edges = sends.iter().map(
            |&BusSendState {
                 source,
                 target,
                 gain,
             }| {
                let (gain, ms) = state.automated(
                    BusParameterTarget::SendGain { source, target },
                    gain.min(16.),
                );
                (source, target, gain, ms)
            },
        );
        let routes = RoutingPlan::compile_with_sidechains(
            parents,
            edges,
            self.config().max_sends_per_bus,
            keys.iter().map(|(&id, &key)| (id, key)),
        )
        .map_err(|e| match e {
            MixerError::TooManySends(_) => EngineError::CapacityExceeded("bus sends"),
            MixerError::UnknownBus(bus) => EngineError::BusNotFound(format!("{bus:?}")),
            _ => EngineError::InvalidValue("invalid, duplicate or cyclic send or sidechain"),
        })?;
        let groups: Vec<_> = groups.iter().map(|(&id, &frames)| (id, frames)).collect();
        routes
            .prepare_latency(&groups, &effects, &state.latency_budget)
            .ok_or(EngineError::CapacityExceeded("bus latency compensation"))
    }

    pub(super) fn submit_routing_plan(
        &self,
        state: &ControlState,
        sends: &[BusSendState],
        buses: &[BusState],
        params: &[EffectParamState],
    ) -> EngineResult<()> {
        let routes =
            self.compile_routes(state, sends, &state.latency_groups, None, &state.sidechains)?;
        let buses = buses
            .iter()
            .cloned()
            .map(|mut entry| {
                let (volume, ms) =
                    state.automated(BusParameterTarget::Volume { bus: entry.bus }, entry.volume);
                entry.volume = volume;
                (entry, ms)
            })
            .collect();
        let params = params
            .iter()
            .cloned()
            .map(|mut entry| {
                let (value, ms) =
                    state.effect_value(entry.bus, entry.index, &entry.param, entry.value);
                entry.value = value;
                (entry, ms)
            })
            .collect();
        self.send(AudioCommand::ApplyMixPlan(Box::new(MixPlan {
            routes,
            buses,
            params,
        })))
    }
}
