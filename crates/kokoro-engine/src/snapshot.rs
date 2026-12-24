use kokoro_types::BusId;

/// Captured state of one mixer bus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BusState {
    /// Bus identifier.
    pub bus: BusId,
    /// Linear volume.
    pub volume: f32,
    /// Mute flag.
    pub muted: bool,
    /// Solo flag.
    pub solo: bool,
}

/// Captured state of one send route.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BusSendState {
    /// Source bus.
    pub source: BusId,
    /// Target (return) bus.
    pub target: BusId,
    /// Linear send gain.
    pub gain: f32,
}

/// Captured bus effect parameter value.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectParamState {
    /// Stable insertion index of this effect within the bus chain.
    pub index: usize,
    /// Bus owning the effect.
    pub bus: BusId,
    /// Effect name (matches `AudioEffect::name`).
    pub effect: String,
    /// Parameter name (matches `AudioEffect::set_param`).
    pub param: String,
    /// Last value set through the control API.
    pub value: f32,
}

/// Named snapshot of mixer state (bus volumes/mute/solo, send gains and
/// tracked effect parameters).
///
/// Snapshots are stored on the control side. Applying one publishes a single
/// prepared transaction; existing bus and send gains use 5 ms smoothing.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// Snapshot name.
    pub name: String,
    /// Saved bus states, sorted by bus id.
    pub buses: Vec<BusState>,
    /// Saved send routes, sorted by (source, target).
    pub sends: Vec<BusSendState>,
    /// Saved effect parameter values, sorted by bus/effect/param.
    pub effect_params: Vec<EffectParamState>,
}
