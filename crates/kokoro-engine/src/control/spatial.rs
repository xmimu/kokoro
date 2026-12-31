use super::{AudioCommand, BusId, EmitterId, EngineControl, EngineError, EngineResult};
use crate::binaural::{DEFAULT_BINAURAL_TAP_BUDGET, PreparedBinaural};
use crate::spatial::{Listeners, MAX_REVERB_ZONES, Occlusion};
use kokoro_spatial::{BinauralMode, MAX_LISTENERS, ReverbZone, SpatialListener, Vec3};

impl EngineControl {
    /// Set the global headphone mode. Off by default. Only spatial voices on
    /// stereo engines are processed; the host supplies already decoded HRIRs.
    pub fn set_binaural(&self, mode: BinauralMode) -> EngineResult<()> {
        self.set_binaural_with_budget(mode, DEFAULT_BINAURAL_TAP_BUDGET)
    }

    /// Reject a bank whose longest response times the real slot count exceeds
    /// `tap_pairs_per_frame`. Paused voices can retain earlier kernels: the
    /// high-water mark resets only after Off and reclamation. Both pools count
    /// against the voice effect memory budget until `maintain` reclaims them.
    pub fn set_binaural_with_budget(
        &self,
        mode: BinauralMode,
        tap_pairs_per_frame: usize,
    ) -> EngineResult<()> {
        self.set_binaural_with_voice_limit(mode, tap_pairs_per_frame, usize::MAX)
    }

    /// Limit simultaneous binaural sources. Overflow retains stereo panning,
    /// playback position and effects. Higher priorities win, then physical slot
    /// order. The full tap and memory budgets still apply during transitions.
    pub fn set_binaural_with_voice_limit(
        &self,
        mode: BinauralMode,
        tap_pairs_per_frame: usize,
        limit: usize,
    ) -> EngineResult<()> {
        if limit == 0 {
            return Err(EngineError::InvalidValue("zero binaural voice limit"));
        }
        let mut state = self.lock_state();
        if matches!(mode, BinauralMode::Off) {
            return self.send(AudioCommand::SetBinaural(None));
        }
        let config = self.config();
        if config.audio.channels != 2 {
            return Err(EngineError::InvalidValue("binaural output requires stereo"));
        }
        let cost = mode
            .max_taps(config.audio.sample_rate)
            .map_err(EngineError::InvalidValue)?
            .max(state.binaural_max_taps);
        if config.max_voices > tap_pairs_per_frame / cost {
            return Err(EngineError::CapacityExceeded("binaural tap budget"));
        }
        let bytes = PreparedBinaural::resident_bytes(&mode, config.max_voices);
        let total = state
            .resident_effect_bytes
            .checked_add(bytes)
            .filter(|&n| n <= config.max_effect_memory_bytes)
            .ok_or(EngineError::CapacityExceeded("voice effect memory"))?;
        let prepared = PreparedBinaural::new(mode, config, bytes, limit);
        self.send(AudioCommand::SetBinaural(Some(prepared)))?;
        state.binaural_max_taps = cost;
        state.binaural_pools += 1;
        state.resident_effect_bytes = total;
        Ok(())
    }

    /// Replace the full split-screen mix atomically. The indices are stable
    /// occlusion slots. `set_listener` returns to one stationary camera and
    /// keeps slot zero's independent attenuation anchor.
    pub fn set_listeners(&self, listeners: &[SpatialListener]) -> EngineResult<()> {
        if listeners.len() > MAX_LISTENERS
            || !listeners.iter().all(SpatialListener::is_valid)
            || !listeners.iter().any(|v| v.weight > 0.)
        {
            return Err(EngineError::InvalidValue("invalid spatial listeners"));
        }
        let mut state = self.lock_state();
        self.send(AudioCommand::SetListeners(Listeners::new(listeners)))?;
        state.last_listener = None;
        Ok(())
    }

    /// Publish a position and velocity (metres per second) together. No speed
    /// is inferred from position changes. Position-only APIs reset velocity.
    pub fn set_emitter_motion(
        &self,
        emitter: EmitterId,
        position: Vec3,
        velocity: Vec3,
    ) -> EngineResult<()> {
        if !position.iter().chain(&velocity).all(|v| v.is_finite()) {
            return Err(EngineError::InvalidValue("emitter motion must be finite"));
        }
        let mut state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        if state.positions.get(&emitter) == Some(&(position, velocity)) {
            return Ok(());
        }
        self.send(AudioCommand::SetEmitterPosition {
            emitter,
            position,
            velocity,
        })?;
        state.positions.insert(emitter, (position, velocity));
        Ok(())
    }

    /// Submit a host measurement for one emitter and listener slot. Older
    /// results are ignored; the last command wins for equal sample frames.
    pub fn set_emitter_occlusion(
        &self,
        emitter: EmitterId,
        listener: usize,
        result: Occlusion,
    ) -> EngineResult<()> {
        self.set_emitter_occlusion_filtered(emitter, listener, result, None)
    }

    /// Publish obstruction and an optional one-pole low-pass cutoff together.
    /// `None` restores the gain-only path. Both APIs share one timestamp per slot.
    pub fn set_emitter_occlusion_filtered(
        &self,
        emitter: EmitterId,
        listener: usize,
        result: Occlusion,
        cutoff_hz: Option<f32>,
    ) -> EngineResult<()> {
        if listener >= MAX_LISTENERS
            || !(0.0..=1.0).contains(&result.amount)
            || result.sample_frame > self.sample_position()
        {
            return Err(EngineError::InvalidValue("invalid occlusion measurement"));
        }
        let rate = self.audio_config().sample_rate as f32;
        let pole = match cutoff_hz {
            None => 0.,
            Some(hz) if (20.0..=rate * 0.5).contains(&hz) => {
                (-std::f32::consts::TAU * hz / rate).exp().min(0.9999)
            }
            Some(_) => return Err(EngineError::InvalidValue("invalid occlusion cutoff")),
        };
        let state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        self.send(AudioCommand::SetOcclusion(emitter, listener, result, pole))
    }

    /// Replace the emitter regions feeding a dedicated wet-only return bus.
    /// The send taps the voice after its effects, before its dry bus fader.
    /// Use a common parent for volume/mute. An empty list fades out all sends.
    pub fn set_reverb_zones(&self, return_bus: BusId, zones: &[ReverbZone]) -> EngineResult<()> {
        if zones.len() > MAX_REVERB_ZONES || !zones.iter().all(ReverbZone::is_valid) {
            return Err(EngineError::InvalidValue("invalid reverb zones"));
        }
        let state = self.lock_state();
        if return_bus == BusId::MASTER || !state.buses.contains_key(&return_bus) {
            return Err(EngineError::InvalidValue(
                "expected a dedicated reverb return bus",
            ));
        }
        self.send(AudioCommand::SetReverbZones(return_bus, zones.into()))
    }
}
