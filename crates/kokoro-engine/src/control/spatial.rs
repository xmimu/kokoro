use super::{AudioCommand, BusId, EmitterId, EngineControl, EngineError, EngineResult};
use crate::binaural::{DEFAULT_BINAURAL_TAP_BUDGET, PreparedBinaural};
use crate::spatial::{Listeners, MAX_REVERB_ZONES, Occlusion};
use kokoro_spatial::{BinauralMode, MAX_LISTENERS, ReverbZone, SpatialListener, Vec3};

impl EngineControl {
    /// Change Doppler policy at the next internal block. Pitch retargets over 5 ms.
    pub fn set_motion_config(&self, config: kokoro_spatial::MotionConfig) -> EngineResult<()> {
        if !config.is_valid() {
            return Err(EngineError::InvalidValue("invalid motion config"));
        }
        self.send(AudioCommand::SetMotionConfig(config))
    }
    /// Track one positioned voice. None disables timing and clears the probe.
    pub fn probe_motion(&self, voice: Option<kokoro_types::VoiceHandle>) -> EngineResult<()> {
        if voice.is_some_and(|v| v.0 == 0) {
            return Err(EngineError::InvalidValue("invalid probe voice"));
        }
        self.send(AudioCommand::ProbeMotion(voice))
    }
    /// Latest rendered span, or None if paused, virtual, inactive or being updated.
    pub fn motion_sample(&self) -> Option<crate::MotionSample> {
        self.inner.shared.motion.read()
    }

    /// Replace listener regions. Empty disables sends while reverb tails decay.
    pub fn set_environments(&self, zones: &[crate::EnvironmentZone]) -> EngineResult<()> {
        let state = self.lock_state();
        if zones.len() > MAX_REVERB_ZONES
            || zones
                .iter()
                .any(|z| !z.valid() || z.bus == BusId::MASTER || !state.buses.contains_key(&z.bus))
        {
            return Err(EngineError::InvalidValue("invalid listener environment"));
        }
        let mut plan = zones.to_vec();
        plan.sort_by_key(|z| std::cmp::Reverse(z.priority));
        self.send(AudioCommand::Environments(plan.into_boxed_slice()))
    }

    /// Change a playing, scheduled or virtual voice. None restores its original
    /// event definition. As for position commands, a stale handle has no effect.
    pub fn set_voice_spatial_profile(
        &self,
        handle: kokoro_types::VoiceHandle,
        profile: Option<crate::SpatialProfile>,
    ) -> EngineResult<()> {
        self.send(AudioCommand::SetVoiceSpatialProfile { handle, profile })
    }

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
    /// playback position and effects. Existing owners win ties. A one-point
    /// advantage needs 50 ms to displace them, larger differences act immediately.
    /// Otherwise ties use physical slot order. Transitions still pay full budgets.
    pub fn set_binaural_with_voice_limit(
        &self,
        mode: BinauralMode,
        tap_pairs_per_frame: usize,
        limit: usize,
    ) -> EngineResult<()> {
        self.install_binaural(mode, tap_pairs_per_frame, limit, None)
    }

    /// Opt into render-time feedback. Start at max_voices, lower the priority
    /// limit after sustained pressure, then slowly restore it with headroom.
    /// target_percent (10..=90) budgets Kokoro rendering, excluding host work.
    pub fn set_adaptive_binaural(
        &self,
        mode: BinauralMode,
        tap_pairs_per_frame: usize,
        min_voices: usize,
        max_voices: usize,
        target_percent: u8,
    ) -> EngineResult<()> {
        if min_voices == 0
            || min_voices > max_voices
            || max_voices > self.config().max_voices
            || !(10..=90).contains(&target_percent)
            || cfg!(all(target_family = "wasm", target_os = "unknown"))
        {
            return Err(EngineError::InvalidValue("adaptive binaural settings"));
        }
        self.install_binaural(
            mode,
            tap_pairs_per_frame,
            max_voices,
            Some(crate::binaural::Adaptive::new(
                min_voices,
                max_voices,
                target_percent,
            )),
        )
    }

    /// Last published settings and measured load, without taking a lock.
    pub fn binaural_stats(&self) -> crate::BinauralStats {
        crate::BinauralStats::unpack(
            self.inner
                .shared
                .binaural_stats
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    fn install_binaural(
        &self,
        mode: BinauralMode,
        tap_pairs_per_frame: usize,
        limit: usize,
        adaptive: Option<crate::binaural::Adaptive>,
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
        // A voice can switch to the synthetic model while an HRIR bank
        // is live. Reserve the longer kernel across all slots, including
        // paused history, only if it fits this installation's tap budget.
        let parametric = BinauralMode::Parametric
            .max_taps(config.audio.sample_rate)
            .ok()
            .filter(|&cost| config.max_voices <= tap_pairs_per_frame / cost);
        let cost = mode
            .max_taps(config.audio.sample_rate)
            .map_err(EngineError::InvalidValue)?
            .max(parametric.unwrap_or(0))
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
        let mut prepared = PreparedBinaural::new(mode, config, bytes, limit, parametric.is_some());
        prepared.adaptive = adaptive;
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

    /// Persistent source cone in world space. None restores omnidirectional output.
    pub fn set_emitter_directivity(
        &self,
        emitter: EmitterId,
        model: Option<crate::Directivity>,
    ) -> EngineResult<()> {
        let cone = match model {
            Some(m) => Some(
                m.prepare()
                    .ok_or(EngineError::InvalidValue("invalid emission cone"))?,
            ),
            None => None,
        };
        let state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        self.send(AudioCommand::SetDirectivity(emitter, cone))
    }

    /// Positive dB loss per metre in low/middle/high bands. Zero disables
    /// absorption. This setting is independent of ray measurement expiry.
    pub fn set_emitter_air_absorption(
        &self,
        emitter: EmitterId,
        loss_db_per_m: [f32; 3],
    ) -> EngineResult<()> {
        if !loss_db_per_m.iter().all(|v| (0.0..=12.).contains(v)) {
            return Err(EngineError::InvalidValue("invalid air absorption"));
        }
        let state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        self.send(AudioCommand::SetAirAbsorption(emitter, loss_db_per_m))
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
        self.send(AudioCommand::SetOcclusion(
            emitter,
            listener,
            result,
            pole,
            Default::default(),
        ))
    }

    /// Publish a finite-lived visibility and material measurement for one listener.
    pub fn set_emitter_propagation(
        &self,
        emitter: EmitterId,
        listener: usize,
        result: crate::Propagation,
    ) -> EngineResult<()> {
        let crate::Propagation {
            sample_frame,
            valid_frames,
            blocked,
            transmission,
        } = result;
        let expires = sample_frame
            .checked_add(u64::from(valid_frames))
            .ok_or(EngineError::InvalidValue("propagation timestamp overflow"))?;
        if valid_frames == 0
            || sample_frame > self.sample_position()
            || listener >= MAX_LISTENERS
            || !std::iter::once(blocked)
                .chain(transmission)
                .all(|v| (0.0..=1.).contains(&v))
        {
            return Err(EngineError::InvalidValue("invalid propagation measurement"));
        }
        let state = self.lock_state();
        if !state.emitters.contains(&emitter) {
            return Err(EngineError::InvalidValue("unknown emitter"));
        }
        let gains = transmission.map(|t| 1. - blocked * (1. - t));
        let peak = gains.into_iter().fold(0., f32::max);
        let bands = if peak > 0. {
            gains.map(|g| g / peak)
        } else {
            [1.; 3]
        };
        self.send(AudioCommand::SetOcclusion(
            emitter,
            listener,
            Occlusion {
                sample_frame,
                amount: 1. - peak,
            },
            0.,
            crate::spatial::Spectrum { bands, expires },
        ))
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
