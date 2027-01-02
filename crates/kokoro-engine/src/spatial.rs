mod emission;
use crate::voice::{SpatialPosition, Voice};
pub(crate) use emission::Cone;
pub use emission::Directivity;
use kokoro_dsp::SmoothedValue;
use kokoro_mixer::Mixer;
use kokoro_spatial::{
    MAX_LISTENERS, ReverbZone, SpatialListener, SpatialMix, Vec3, spatialize_from,
    spatialize_transmitted,
};
use kokoro_types::{AudioBuffer, BusId, EmitterId};

/// Maximum number of spherical regions sharing one wet return.
pub const MAX_REVERB_ZONES: usize = 8;

/// A host ray-test result, timestamped when the measurement was taken.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Occlusion {
    /// Engine sample clock (`EngineControl::sample_position`), not wall time.
    pub sample_frame: u64,
    /// Linear obstruction: 0 is clear, 1 fully blocks the signal.
    pub amount: f32,
}

/// Three linear transmission coefficients in low, mid, high order.
/// Expires on the engine clock even if the emitter is paused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Propagation {
    pub sample_frame: u64,
    pub valid_frames: u32,
    pub blocked: f32,
    pub transmission: [f32; 3],
}

impl Propagation {
    /// Timestamp a control-side solution at the start of the host's ray measurement.
    pub fn from_solution(
        sample_frame: u64,
        valid_frames: u32,
        solution: &kokoro_spatial::rooms::AcousticSolution,
    ) -> Self {
        Self {
            sample_frame,
            valid_frames,
            blocked: solution.blocked,
            transmission: solution.transmission,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Spectrum {
    pub bands: [f32; 3],
    pub expires: u64,
}
impl Default for Spectrum {
    fn default() -> Self {
        Self {
            bands: [1.; 3],
            expires: u64::MAX,
        }
    }
}
pub(crate) struct Listeners {
    pub views: [SpatialListener; MAX_LISTENERS],
    pub count: usize,
}

impl Listeners {
    pub fn new(listeners: &[SpatialListener]) -> Self {
        let mut views = [SpatialListener::default(); MAX_LISTENERS];
        views[..listeners.len()].copy_from_slice(listeners);
        Self {
            views,
            count: listeners.len(),
        }
    }
}

#[derive(Default)]
struct Emitter {
    position: Option<Vec3>,
    velocity: Vec3,
    occlusion: [Occlusion; MAX_LISTENERS],
    poles: [f32; MAX_LISTENERS],
    spectra: [Spectrum; MAX_LISTENERS],
    emission: emission::Emission,
    paths: [PathGain; MAX_LISTENERS],
}

#[derive(Clone, Copy)]
struct PathGain {
    level: f32,
    bands: [f32; 3],
}
impl Default for PathGain {
    fn default() -> Self {
        Self {
            level: 1.,
            bands: [1.; 3],
        }
    }
}
impl Emitter {
    fn refresh(&mut self, listeners: &Listeners, slot: usize) {
        let view = &listeners.views[slot];
        let bands = self.spectra[slot].bands;
        let (gain, bands) = if self.emission.active() {
            self.emission.response(
                self.position.unwrap_or(listeners.views[0].camera.position),
                view.attenuation_position.unwrap_or(view.camera.position),
                bands,
            )
        } else {
            (1., bands)
        };
        self.paths[slot] = PathGain {
            level: (1. - self.occlusion[slot].amount) * gain,
            bands,
        };
    }
    fn refresh_all(&mut self, listeners: &Listeners) {
        // On disable also clear inactive slots: a later split-screen expansion
        // needs no geometric refresh for an omnidirectional dry emitter.
        let count = if self.emission.active() {
            listeners.count
        } else {
            MAX_LISTENERS
        };
        for slot in 0..count {
            self.refresh(listeners, slot);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Direction {
    pub local: Vec3,
    pub weight: f32,
}

pub(crate) struct AcousticPaths {
    pub directions: [Direction; MAX_LISTENERS],
    pub poles: [f32; 2],
    pub bands: [[f32; 3]; 2],
}

pub(crate) struct SpatialScene {
    pub motion: kokoro_spatial::MotionConfig,
    pub listeners: Listeners,
    // Dense and sorted: IDs are monotonic but can outgrow capacity after churn.
    emitters: Vec<(EmitterId, Emitter)>,
    pub environment: crate::environment::Environment,
    pub zones: Box<[ReverbZone]>,
    pub return_bus: Option<BusId>,
    pub moved: usize,
    next_expiry: u64,
}

impl SpatialScene {
    pub fn new(capacity: usize, rate: u32, buses: usize) -> Self {
        Self {
            motion: Default::default(),
            listeners: Listeners::new(&[SpatialListener::default()]),
            emitters: Vec::with_capacity(capacity),
            environment: crate::environment::Environment::new(rate, buses),
            zones: Box::default(),
            return_bus: None,
            moved: 0,
            next_expiry: u64::MAX,
        }
    }

    fn index(&self, id: EmitterId) -> Result<usize, usize> {
        self.emitters.binary_search_by_key(&id, |entry| entry.0)
    }

    fn emitter_mut(&mut self, id: EmitterId) -> (&mut Emitter, &Listeners) {
        let i = self.index(id).unwrap_or_else(|i| {
            // Control validates capacity and publishes removals before reuse.
            assert!(self.emitters.len() < self.emitters.capacity());
            self.emitters.insert(i, (id, Emitter::default()));
            i
        });
        (&mut self.emitters[i].1, &self.listeners)
    }

    pub fn refresh_listeners(&mut self) {
        self.environment.invalidate();
        for (_, e) in &mut self.emitters {
            if e.emission.active() {
                e.refresh_all(&self.listeners);
            }
        }
    }

    pub fn set_directivity(&mut self, id: EmitterId, cone: Option<Cone>) {
        let (emitter, listeners) = self.emitter_mut(id);
        emitter.emission.cone = cone;
        emitter.refresh_all(listeners);
    }

    pub fn set_air(&mut self, id: EmitterId, loss: [f32; 3]) {
        let (emitter, listeners) = self.emitter_mut(id);
        emitter.emission.air = loss;
        emitter.refresh_all(listeners);
    }

    pub fn set_motion(&mut self, id: EmitterId, position: Vec3, velocity: Vec3) {
        let (emitter, listeners) = self.emitter_mut(id);
        let different = emitter.position.is_some_and(|p| p != position);
        emitter.position = Some(position);
        emitter.velocity = velocity;
        if emitter.emission.active() {
            emitter.refresh_all(listeners);
        }
        self.moved += usize::from(different);
    }

    pub fn set_occlusion(
        &mut self,
        id: EmitterId,
        listener: usize,
        mut result: Occlusion,
        mut pole: f32,
        mut spectrum: Spectrum,
        now: u64,
    ) {
        let (emitter, listeners) = self.emitter_mut(id);
        let current = &mut emitter.occlusion[listener];
        if result.sample_frame >= current.sample_frame {
            // A delayed packet can already be stale at command consumption.
            // Preserve its watermark without scheduling another scene scan.
            if spectrum.expires <= now {
                result.amount = 0.;
                pole = 0.;
                spectrum = Spectrum::default();
            }
            *current = result;
            emitter.poles[listener] = pole;
            emitter.spectra[listener] = spectrum;
            emitter.refresh(listeners, listener);
            self.next_expiry = self.next_expiry.min(spectrum.expires);
        }
    }

    /// Keep the timestamp watermark after expiry so delayed results cannot revive a wall.
    pub fn expire_propagation(&mut self, now: u64) {
        if self.next_expiry <= now {
            self.next_expiry = u64::MAX;
            for (_, e) in &mut self.emitters {
                for i in 0..MAX_LISTENERS {
                    if e.spectra[i].expires <= now {
                        e.spectra[i] = Spectrum::default();
                        e.occlusion[i].amount = 0.;
                        e.poles[i] = 0.;
                        e.refresh(&self.listeners, i);
                    }
                    self.next_expiry = self.next_expiry.min(e.spectra[i].expires);
                }
            }
        }
    }
    pub fn propagation_span(&mut self, now: u64, frames: usize) -> usize {
        self.expire_propagation(now);
        frames.min(
            self.next_expiry
                .saturating_sub(now)
                .max(1)
                .min(usize::MAX as u64) as usize,
        )
    }
    /// Resolve directional cues only for real rendering, never during scoring
    /// or virtual clock advancement. The source gain is already in SpatialMix.
    pub fn acoustic_paths(&self, voice: &Voice, stereo: bool, binaural: bool) -> AcousticPaths {
        let mut paths = AcousticPaths {
            directions: Default::default(),
            poles: [0.; 2],
            bands: [[1.; 3]; 2],
        };
        let (position, emitter) = match voice.spatial_position {
            SpatialPosition::None => return paths,
            SpatialPosition::Fixed(p) => (p, None),
            SpatialPosition::Emitter(id) => {
                let e = self.emitter(id);
                (
                    e.and_then(|e| e.position)
                        .unwrap_or(self.listeners.views[0].camera.position),
                    e,
                )
            }
        };
        if !binaural
            && emitter.is_none_or(|e| {
                e.poles == [0.; MAX_LISTENERS] && e.paths.iter().all(|s| s.bands == [1.; 3])
            })
        {
            return paths;
        }
        let config = &voice.event.as_ref().expect("active voice").spatial.config;
        let mut powers = [0f64; MAX_LISTENERS];
        let mut total = 0.;
        let mut energy = [0.; 2];
        let mut filtered = [0.; 2];
        let mut bands = [[0f64; 3]; 2];
        for (i, view) in self.listeners.views[..self.listeners.count]
            .iter()
            .enumerate()
        {
            if view.weight == 0. {
                continue;
            }
            let anchor = view.attenuation_position.unwrap_or(view.camera.position);
            let output = spatialize_from(&view.camera, anchor, position, config);
            let transmission = emitter.map_or(1., |e| e.paths[i].level);
            let w = f64::from(view.weight) * f64::from(transmission).powi(2);
            powers[i] = w * f64::from(output.gain).powi(2);
            total += powers[i];
            if binaural {
                paths.directions[i].local = view.camera.local_direction(position);
            }
            let pole = emitter.map_or(0., |e| e.poles[i]);
            // Both binaural ears hear the same mono input. Equal-power pan
            // cannot predict the far-ear energy of an arbitrary measured HRIR.
            let gains = if stereo && !binaural {
                [output.left_gain, output.right_gain]
            } else {
                [output.gain; 2]
            };
            for ch in 0..2 {
                let power = w * f64::from(gains[ch]).powi(2);
                energy[ch] += power;
                filtered[ch] += power * f64::from(pole);
                if let Some(e) = emitter {
                    for (sum, b) in bands[ch].iter_mut().zip(e.paths[i].bands) {
                        *sum += power * f64::from(b).powi(2);
                    }
                }
            }
        }
        if total > 0. {
            for (path, p) in paths.directions.iter_mut().zip(powers) {
                path.weight = (p / total) as f32;
            }
        }
        for ch in 0..2 {
            if energy[ch] > 0. {
                paths.poles[ch] = (filtered[ch] / energy[ch]) as f32;
                if emitter.is_some() {
                    paths.bands[ch] = bands[ch].map(|s| (s / energy[ch]).sqrt() as f32);
                }
            }
        }
        paths
    }

    pub fn remove(&mut self, id: EmitterId) -> Vec3 {
        self.index(id)
            .ok()
            .and_then(|i| self.emitters.remove(i).1.position)
            .unwrap_or(self.listeners.views[0].camera.position)
    }

    fn emitter(&self, id: EmitterId) -> Option<&Emitter> {
        self.index(id).ok().map(|i| &self.emitters[i].1)
    }

    pub fn position(&self, id: EmitterId) -> Vec3 {
        self.emitter(id)
            .and_then(|e| e.position)
            .unwrap_or(self.listeners.views[0].camera.position)
    }

    pub fn target(&self, voice: &Voice) -> SpatialTarget {
        let (position, velocity, transmission) = match voice.spatial_position {
            SpatialPosition::None => return SpatialTarget::UNITY,
            SpatialPosition::Fixed(p) => (p, [0.; 3], [1.; MAX_LISTENERS]),
            SpatialPosition::Emitter(id) => {
                let e = self.emitter(id);
                (
                    e.and_then(|e| e.position)
                        .unwrap_or(self.listeners.views[0].camera.position),
                    e.map_or([0.; 3], |e| e.velocity),
                    e.map_or([1.; MAX_LISTENERS], |e| e.paths.map(|p| p.level)),
                )
            }
        };
        let result = kokoro_spatial::spatialize_motion(
            &self.listeners.views[..self.listeners.count],
            position,
            velocity,
            &transmission,
            &voice.event.as_ref().expect("active voice").spatial.config,
            self.motion,
        );
        let mix = result.mix;
        let wet = self
            .zones
            .iter()
            .map(|z| z.send_at(position))
            .fold(0., f32::max);
        let reflection = if !self.environment.active {
            0.
        } else if transmission == [1.; MAX_LISTENERS] {
            mix.gain
        } else {
            spatialize_transmitted(
                &self.listeners.views[..self.listeners.count],
                position,
                velocity,
                &[1.; MAX_LISTENERS],
                &voice.event.as_ref().unwrap().spatial.config,
            )
            .gain
        };
        SpatialTarget {
            dominant: result.dominant,
            distance: result.distance,
            flags: result.flags,
            mix,
            wet,
            reflection,
        }
    }

    pub fn wet_bus(&self, voice: &Voice) -> Option<BusId> {
        self.return_bus
            .filter(|&bus| voice.spatial_enabled && bus != voice.bus)
    }

    pub fn gains(&self, voice: &Voice, virtualized: bool) -> SpatialGains {
        voice
            .spatial_gains
            .retarget(self.target(voice), virtualized || !voice.has_started)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SpatialTarget {
    pub dominant: Option<u8>,
    pub distance: f32,
    pub flags: u8,
    pub mix: SpatialMix,
    reflection: f32,
    wet: f32,
}

impl SpatialTarget {
    const UNITY: Self = Self {
        dominant: None,
        distance: 0.,
        flags: 0,
        mix: SpatialMix {
            gain: 1.,
            left_gain: 1.,
            right_gain: 1.,
            pitch: 1.,
        },
        reflection: 0.,
        wet: 0.,
    };
}

/// Pre-pan amplitude bounds the power of the two interpolated ear gains.
/// The wet send is post-voice, so both routes share that attenuation.
#[derive(Clone, Copy)]
pub(crate) struct SpatialGains {
    pub reflection: SmoothedValue,
    pub direct: SmoothedValue,
    wet: SmoothedValue,
}

impl SpatialGains {
    pub fn new(rate: u32) -> Self {
        Self {
            reflection: SmoothedValue::new(0., rate, 5.),
            direct: SmoothedValue::new(1., rate, 5.),
            wet: SmoothedValue::new(0., rate, 5.),
        }
    }

    pub fn retarget(mut self, target: SpatialTarget, immediate: bool) -> Self {
        if immediate {
            self.reflection.set_immediate(target.reflection);
            self.direct.set_immediate(target.mix.gain);
            self.wet.set_immediate(target.wet);
        } else {
            self.reflection.set_target(target.reflection);
            self.direct.set_target(target.mix.gain);
            self.wet.set_target(target.wet);
        }
        self
    }

    pub fn reflected(&self, scene: &SpatialScene, mixer: &Mixer, after: usize) -> f32 {
        let reflection = self.reflection.upper_bound_after(after);
        if reflection > 0. {
            reflection * scene.environment.route(mixer, after)
        } else {
            0.
        }
    }
    pub fn route(&self, mixer: &Mixer, dry: BusId, wet: Option<BusId>, after: usize) -> f32 {
        let dry = mixer.estimated_route_gain_after(dry, after);
        let send = self.wet.upper_bound_after(after);
        if let Some(bus) = wet
            && send > 0.
        {
            return dry + send * mixer.estimated_route_gain_after(bus, after);
        }
        dry
    }

    /// The dry signal has already been consumed; reuse the scratch in place.
    pub fn send(&mut self, buffer: &mut AudioBuffer, frames: usize, mixer: &mut Mixer, bus: BusId) {
        if self.wet.upper_bound_after(0) == 0. {
            return;
        }
        for frame in 0..frames {
            let gain = self.wet.next();
            for ch in 0..buffer.channels() as usize {
                *buffer.sample_mut(ch, frame) *= gain;
            }
        }
        mixer.add_to_bus(bus, buffer, frames);
    }
}
