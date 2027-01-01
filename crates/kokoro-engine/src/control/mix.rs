//! Compile one sparse layer per command. The renderer owns its envelope.
use super::*;
use kokoro_types::MixLayerId;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct MixLayers {
    next: u64,
    layers: BTreeMap<MixLayerId, Layer>,
}

#[derive(Clone)]
struct Layer {
    slot: u8,
    offsets: BTreeMap<BusId, f32>,
    priority: Option<(i32, u64)>,
    weight: f32,
}

pub(crate) struct MixUpdate {
    pub slot: u8,
    pub snapshot: Option<(i32, u64, f32)>,
    pub remove: bool,
    pub gains: Vec<(BusId, f32)>,
    pub fade_ms: f32,
}

impl EngineControl {
    /// Momentary master LUFS and linear true peak estimate of last block.
    pub fn master_levels(&self) -> (f32, f32) {
        let bits = self.inner.shared.loudness.load(Ordering::Relaxed);
        (
            f32::from_bits((bits >> 32) as u32),
            f32::from_bits(bits as u32),
        )
    }
    /// Player preference (linear 0..1), post-FX, unaffected by snapshot restores.
    pub fn set_user_volume(&self, bus: BusId, volume: f32) -> EngineResult<()> {
        if !(0.0..=1.0).contains(&volume) {
            return Err(EngineError::InvalidValue("user volume outside 0..1"));
        }
        if !self.lock_state().buses.contains_key(&bus) {
            return Err(EngineError::BusNotFound(format!("{bus:?}")));
        }
        self.send(AudioCommand::SetUserGain(bus, volume))
    }

    /// Maps a normalized settings slider to a dB range, with true silence at zero.
    pub fn set_volume_slider(&self, bus: BusId, value: f32, range_db: f32) -> EngineResult<()> {
        if !(0.0..=1.0).contains(&value) || !(0.0..=144.0).contains(&range_db) {
            return Err(EngineError::InvalidValue("invalid volume slider"));
        }
        self.set_user_volume(
            bus,
            if value == 0.0 {
                0.0
            } else {
                10.0f32.powf((value - 1.0) * range_db / 20.0)
            },
        )
    }

    /// Adds a sparse layer of per-bus offsets. Each bus may appear once.
    pub fn push_mix_layer(
        &self,
        offsets: &[(BusId, f32)],
        fade_ms: f32,
    ) -> EngineResult<MixLayerId> {
        let mut state = self.lock_state();
        let mut map = BTreeMap::new();
        if offsets.is_empty() || offsets.len() > state.buses.len() {
            return Err(EngineError::InvalidValue("invalid mix size"));
        }
        for &(bus, db) in offsets {
            if !state.buses.contains_key(&bus)
                || !(-144.0..=24.0).contains(&db)
                || map.insert(bus, db).is_some()
            {
                return Err(EngineError::InvalidValue(
                    "invalid or repeated mix bus/offset",
                ));
            }
        }
        self.insert_layer(&mut state.mix, map, None, 1., fade_ms)
    }

    /// Blend absolute bus faders from a frozen snapshot. Higher priorities
    /// overlay lower ones. Equal priorities use insertion order.
    pub fn push_snapshot(
        &self,
        name: &str,
        priority: i32,
        weight: f32,
        fade_ms: f32,
    ) -> EngineResult<MixLayerId> {
        if !(0.0..=1.).contains(&weight) {
            return Err(EngineError::InvalidValue("invalid weight"));
        }
        let mut state = self.lock_state();
        let map = state
            .snapshots
            .get(name)
            .ok_or_else(|| EngineError::SnapshotNotFound(name.into()))?
            .buses
            .iter()
            .map(|v| (v.bus, v.volume))
            .collect();
        self.insert_layer(&mut state.mix, map, Some(priority), weight, fade_ms)
    }
    fn insert_layer(
        &self,
        mix: &mut MixLayers,
        map: BTreeMap<BusId, f32>,
        priority: Option<i32>,
        weight: f32,
        fade_ms: f32,
    ) -> EngineResult<MixLayerId> {
        let id = MixLayerId(
            mix.next
                .checked_add(1)
                .ok_or(EngineError::CapacityExceeded("mix ids"))?,
        );
        // Writers are serialized by the registry lock. The renderer can only
        // free a slot, and only after processing a corresponding removal.
        let slots = &self.inner.shared.mix_slots;
        let slot = slots.load(Ordering::Acquire).trailing_ones();
        if slot == u64::BITS {
            return Err(EngineError::CapacityExceeded("mix layers"));
        }
        slots.fetch_or(1 << slot, Ordering::AcqRel);
        let result = self.change_layer(
            mix,
            id,
            Some(Layer {
                slot: slot as u8,
                offsets: map,
                priority: priority.map(|p| (p, id.0)),
                weight,
            }),
            fade_ms,
        );
        if let Err(err) = result {
            slots.fetch_and(!(1 << slot), Ordering::Release);
            return Err(err);
        }
        mix.next = id.0;
        Ok(id)
    }

    pub fn set_mix_layer_weight(
        &self,
        id: MixLayerId,
        weight: f32,
        fade_ms: f32,
    ) -> EngineResult<()> {
        if !(0.0..=1.0).contains(&weight) {
            return Err(EngineError::InvalidValue("invalid mix weight"));
        }
        let mut state = self.lock_state();
        let mut layer = state
            .mix
            .layers
            .get(&id)
            .cloned()
            .ok_or(EngineError::InvalidValue("unknown mix layer"))?;
        layer.weight = weight;
        self.change_layer(&mut state.mix, id, Some(layer), fade_ms)
    }

    pub fn pop_mix_layer(&self, id: MixLayerId, fade_ms: f32) -> EngineResult<()> {
        self.change_layer(&mut self.lock_state().mix, id, None, fade_ms)
    }

    fn change_layer(
        &self,
        mix: &mut MixLayers,
        id: MixLayerId,
        next: Option<Layer>,
        fade_ms: f32,
    ) -> EngineResult<()> {
        if !fade_ms.is_finite() || fade_ms < 0.0 {
            return Err(EngineError::InvalidValue("invalid fade"));
        }
        let touched = next
            .as_ref()
            .or_else(|| mix.layers.get(&id))
            .ok_or(EngineError::InvalidValue("unknown mix layer"))?;
        let gains = touched
            .offsets
            .iter()
            .map(|(&bus, db)| {
                (
                    bus,
                    if touched.priority.is_some() {
                        *db
                    } else {
                        10.0f32.powf(db * touched.weight / 20.0)
                    },
                )
            })
            .collect();
        self.send(AudioCommand::SetMix(Box::new(MixUpdate {
            slot: touched.slot,
            snapshot: touched.priority.map(|(p, i)| (p, i, touched.weight)),
            remove: next.is_none(),
            gains,
            fade_ms,
        })))?;
        let action = if next.is_none() {
            "pop"
        } else if mix.layers.contains_key(&id) {
            "weight"
        } else {
            "push"
        };
        self.report_diagnostic(
            LogCode::MixLayerChanged,
            &id.0.to_string(),
            "mix_layer",
            None,
            action,
        );
        if let Some(layer) = next {
            mix.layers.insert(id, layer);
        } else {
            mix.layers.remove(&id);
        }
        Ok(())
    }

    /// Post-FX peak and RMS for the last internal block, including all scheduled segments.
    pub fn bus_meter(&self, bus: BusId) -> Option<kokoro_mixer::BusMeter> {
        if !self.lock_state().buses.contains_key(&bus) {
            return None;
        }
        let bits = self
            .inner
            .shared
            .meters
            .get(bus.raw() as usize)?
            .load(Ordering::Relaxed);
        Some(kokoro_mixer::BusMeter {
            peak: f32::from_bits((bits >> 32) as u32),
            rms: f32::from_bits(bits as u32),
        })
    }
}
