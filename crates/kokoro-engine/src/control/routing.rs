use super::*;
use kokoro_mixer::{MixerError, RoutingPlan};

pub(crate) struct MixPlan {
    pub routes: RoutingPlan,
    pub buses: Vec<BusState>,
    pub params: Vec<EffectParamState>,
}

impl EngineControl {
    /// Atomically replace all sends at a block boundary, keeping bus parents,
    /// effects, mix layers, user settings and global RTPC bindings intact.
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

    pub(super) fn submit_routing_plan(
        &self,
        state: &ControlState,
        sends: &[BusSendState],
        buses: &[BusState],
        params: &[EffectParamState],
    ) -> EngineResult<()> {
        let mut parents = vec![None; state.buses.len()];
        for (&id, bus) in &state.buses {
            parents[id.raw() as usize] = bus.parent;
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
                let gain = state
                    .automated(BusRtpcTarget::SendGain { source, target })
                    .unwrap_or(gain);
                (source, target, gain)
            },
        );
        let routes = RoutingPlan::compile(parents, edges, self.config().max_sends_per_bus)
            .map_err(|e| match e {
                MixerError::TooManySends(_) => EngineError::CapacityExceeded("bus sends"),
                MixerError::UnknownBus(bus) => EngineError::BusNotFound(format!("{bus:?}")),
                _ => EngineError::InvalidValue("invalid, duplicate or cyclic send"),
            })?;
        let mut params = params.to_vec();
        for entry in &mut params {
            entry.value = state.effect_value(entry.bus, entry.index, &entry.param, entry.value);
        }
        self.send(AudioCommand::ApplyMixPlan(Box::new(MixPlan {
            routes,
            buses: buses.to_vec(),
            params,
        })))
    }
}
