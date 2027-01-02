//! Control-side room routing. Positions are in metres. Rooms are convex and
//! connected by axis-aligned rectangular apertures supplied by the host.
use crate::Vec3;

mod propagation;
pub use propagation::{AcousticSolution, MAX_LAYERS, MAX_RAYS, SlidingPanel};

pub const MAX_PORTALS: usize = 32;
const STATES: usize = MAX_PORTALS * 2;
const SOUND_SPEED: f32 = 343.;

#[derive(Clone, Copy, Debug)]
pub struct Portal {
    pub rooms: [u32; 2],
    pub center: Vec3,
    /// Exactly one zero axis (the normal). Other axes are half lengths.
    pub extent: Vec3,
    /// Fraction of transmitted power. Zero removes the edge.
    pub open: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct PortalPath {
    pub hops: usize,
    /// Virtual emitter at the acoustic distance along the first segment.
    pub apparent: Vec3,
    pub distance: f32,
    pub excess_seconds: f32,
    /// Linear low, mid and high pressure transmission exclusive of distance.
    pub bands: Vec3,
}

fn valid(p: Vec3) -> bool {
    p.into_iter().all(|x| x.abs() <= 1e6)
}
fn length(a: Vec3, b: Vec3) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).powi(2))
        .sum::<f32>()
        .sqrt()
}

impl Portal {
    fn valid(self) -> bool {
        self.rooms[0] != self.rooms[1]
            && valid(self.center)
            && valid(self.extent)
            && self.extent.iter().all(|&x| x >= 0.)
            && self.extent.iter().filter(|&&x| x == 0.).count() == 1
            && (0.0..=1.).contains(&self.open)
    }
    fn cross(self, a: Vec3, b: Vec3) -> Vec3 {
        let axis = self.extent.iter().position(|&x| x == 0.).unwrap();
        let u = (self.center[axis] - a[axis]).abs();
        let v = (self.center[axis] - b[axis]).abs();
        let t = if u + v > 1e-6 { u / (u + v) } else { 0.5 };
        std::array::from_fn(|i| {
            (a[i] + t * (b[i] - a[i])).clamp(
                self.center[i] - self.extent[i],
                self.center[i] + self.extent[i],
            )
        })
    }
}

struct Route {
    ids: [usize; STATES],
    len: usize,
}

impl PortalPath {
    /// Find a single dominant path from ear to source. No allocation. A closed
    /// graph returns None; wall transmission remains an independent host path.
    pub fn find(
        portals: &[Portal],
        ear_room: u32,
        ear: Vec3,
        source_room: u32,
        source: Vec3,
    ) -> Option<Self> {
        if portals.len() > MAX_PORTALS
            || !valid(ear)
            || !valid(source)
            || !portals.iter().all(|p| p.valid())
        {
            return None;
        }
        let direct = length(ear, source);
        if ear_room == source_room {
            return Some(Self {
                hops: 0,
                apparent: source,
                distance: direct,
                excess_seconds: 0.,
                bands: [1.; 3],
            });
        }
        Some(Route::find(portals, ear_room, ear, source_room, source)?.trace(portals, ear, source))
    }
}

impl Route {
    fn find(
        portals: &[Portal],
        ear_room: u32,
        ear: Vec3,
        source_room: u32,
        source: Vec3,
    ) -> Option<Self> {
        // Dijkstra over directed apertures, not room IDs. Two entrances to the
        // same room may have substantially different costs to the next exit.
        let mut cost = [f32::INFINITY; STATES];
        let mut prev = [STATES; STATES];
        let mut seen = [false; STATES];
        let mut winner = STATES;
        let mut best = f32::INFINITY;
        let mut current = STATES;
        let mut room = ear_room;
        let mut pos = ear;
        let mut distance = 0.;
        loop {
            for (i, p) in portals.iter().enumerate() {
                if p.open == 0. {
                    continue;
                }
                let Some(side) = p.rooms.iter().position(|&r| r == room) else {
                    continue;
                };
                let next = 2 * i + side;
                if seen[next] {
                    continue;
                }
                // A half-open aperture adds about one metre of route cost.
                let d = distance + length(pos, p.center) - p.open.log2();
                if d < cost[next] {
                    cost[next] = d;
                    prev[next] = current;
                }
            }
            current = STATES;
            distance = best;
            for i in 0..portals.len() * 2 {
                if !seen[i] && cost[i] < distance {
                    distance = cost[i];
                    current = i;
                }
            }
            if current == STATES {
                break;
            }
            seen[current] = true;
            let p = portals[current / 2];
            room = p.rooms[1 - current % 2];
            pos = p.center;
            if room == source_room && distance + length(pos, source) < best {
                best = distance + length(pos, source);
                winner = current;
            }
        }
        if winner == STATES {
            return None;
        }
        let mut ids = [0; STATES];
        let mut n = 0;
        while winner != STATES {
            ids[n] = winner / 2;
            winner = prev[winner];
            n += 1;
        }
        ids[..n].reverse();
        Some(Self { ids, len: n })
    }

    fn trace(&self, portals: &[Portal], ear: Vec3, source: Vec3) -> PortalPath {
        let n = self.len;
        let ids = &self.ids[..n];
        let power: f32 = ids.iter().map(|&i| portals[i].open).product();
        let direct = length(ear, source);
        let mut points = [[0.; 3]; STATES + 2];
        points[0] = ear;
        points[n + 1] = source;
        for i in 0..n {
            points[i + 1] = portals[ids[i]].cross(ear, source);
        }
        // Relax the string through the apertures. A straight visible ray is
        // a fixed point, even for an off-centre source.
        for _ in 0..4 {
            for i in 1..=n {
                points[i] = portals[ids[i - 1]].cross(points[i - 1], points[i + 1]);
            }
        }
        let distance = points[..n + 2]
            .windows(2)
            .map(|p| length(p[0], p[1]))
            .sum::<f32>()
            .max(direct);
        let excess = distance - direct;
        let first = points[1..n + 2]
            .iter()
            .find(|&&p| length(ear, p) > 0.001)
            .copied()
            .unwrap_or(source);
        let d = length(first, ear);
        let apparent = if d < 1e-6 || excess < 1e-5 {
            source
        } else {
            std::array::from_fn(|i| ear[i] + (first[i] - ear[i]) * distance / d)
        };
        // Smooth excess-path (Fresnel number) approximation. Normalize at
        // grazing incidence to avoid a step as a ray clears the door frame.
        let excess_seconds = excess / SOUND_SPEED;
        let bands = [250., 1000., 4000.].map(|hz| (power / (1. + 4. * hz * excess_seconds)).sqrt());
        PortalPath {
            hops: n,
            apparent,
            distance,
            excess_seconds,
            bands,
        }
    }
}

/// Offline shoebox image-source model. Coordinates start at the negative
/// corner, coefficients are pressure reflections on -X,+X,-Y,+Y,-Z,+Z.
/// The interleaved stereo result is wet-only, facing -Z. Arrival times are
/// relative to the dry ray and do not include the convolution block delay.
#[derive(Clone, Copy, Debug)]
pub struct RoomBake {
    pub size: Vec3,
    pub source: Vec3,
    pub ear: Vec3,
    pub surfaces: [f32; 6],
    pub order: u32,
    pub rate: u32,
}
impl RoomBake {
    /// Returns None for invalid geometry or an IR exceeding 131072 frames.
    pub fn bake(&self) -> Option<Vec<f32>> {
        let Self {
            size,
            source,
            ear,
            surfaces,
            order,
            rate,
        } = *self;
        if !(1..=12).contains(&order)
            || !(8000..=192000).contains(&rate)
            || !surfaces.into_iter().all(|v| (0.0..=1.).contains(&v))
            || !(0..3).all(|i| {
                (0.1..=1000.).contains(&size[i])
                    && [source[i], ear[i]].iter().all(|&x| x > 0. && x < size[i])
            })
        {
            return None;
        }
        let direct = length(ear, source);
        let mut out = vec![0.; 2];
        let limit = order as i32;
        for x in -limit..=limit {
            for y in -limit..=limit {
                for z in -limit..=limit {
                    let count = x.abs() + y.abs() + z.abs();
                    if count == 0 || count > limit {
                        continue;
                    }
                    let mut gain = 1.;
                    let mut image = [0.; 3];
                    for (i, k) in [x, y, z].into_iter().enumerate() {
                        let odd = k & 1;
                        image[i] = k as f32 * size[i]
                            + if odd == 0 {
                                source[i]
                            } else {
                                size[i] - source[i]
                            };
                        let mut hits = [k.abs() / 2; 2];
                        hits[usize::from(k > 0)] += odd;
                        for side in 0..2 {
                            gain *= surfaces[2 * i + side].powi(hits[side]);
                        }
                    }
                    if gain == 0. {
                        continue;
                    }
                    let d = length(image, ear);
                    let delay = (d - direct).max(0.) * rate as f32 / SOUND_SPEED;
                    let frame = delay.floor() as usize;
                    if frame + 2 > 131072 {
                        return None;
                    }
                    out.resize(out.len().max(2 * (frame + 2)), 0.);
                    let pan = ((image[0] - ear[0]) / d.max(1e-6)).clamp(-1., 1.);
                    for (c, w) in [1. - pan, 1. + pan].into_iter().enumerate() {
                        let v = (w * 0.5).sqrt() * gain * direct.max(1.) / d.max(1.);
                        out[2 * frame + c] += v * (1. - delay.fract());
                        out[2 * frame + 2 + c] += v * delay.fract();
                    }
                }
            }
        }
        Some(out)
    }
}
