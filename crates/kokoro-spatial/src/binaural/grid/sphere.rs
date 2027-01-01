//! Radial projection onto the convex hull of a nonuniform directional bank.
use super::{HrirBank, MAX_HRIR_TAPS, Point, Vec3, mix, prepare, refine};
use std::collections::BTreeMap;

type V = [f64; 3];
type Face = [usize; 3];
// At most one mirror per measurement and 2n-4 faces per hull.
const _: () = assert!(4 * crate::MAX_HRIR_DIRECTIONS - 4 <= u16::MAX as usize);
const SIDE: usize = 8;
const CELLS: usize = 6 * SIDE * SIDE;

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross([x, y, z]: V, [u, v, w]: V) -> V {
    [y * w - z * v, z * u - x * w, x * v - y * u]
}
fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}
fn norm2(v: V) -> f64 {
    dot(v, v)
}

fn normal(v: &[V], [a, b, c]: Face) -> V {
    cross(sub(v[b], v[a]), sub(v[c], v[a]))
}

// Grow an oriented tetrahedron. Visible faces cancel in opposite pairs
// along internal edges; only their horizon needs new triangles.
fn hull(v: &[V]) -> Result<Vec<Face>, &'static str> {
    if v.len() < 4 {
        return Err("spherical HRIR needs four or more directions");
    }
    let farthest = |score: &dyn Fn(V) -> f64| {
        (0..v.len())
            .max_by(|&i, &j| score(v[i]).total_cmp(&score(v[j])))
            .unwrap()
    };
    let a = 0;
    let b = farthest(&|p| norm2(sub(p, v[a])));
    let c = farthest(&|p| norm2(cross(sub(p, v[a]), sub(v[b], v[a]))));
    let n = normal(v, [a, b, c]);
    let d = farthest(&|p| dot(n, sub(p, v[a])).abs());
    if dot(n, sub(v[d], v[a])).abs() < 1e-12 {
        return Err("coplanar HRIR directions");
    }
    let seed = [a, b, c, d];
    let center = std::array::from_fn(|i| seed.iter().map(|&j| v[j][i]).sum::<f64>() * 0.25);
    let mut faces = vec![[a, b, c], [a, b, d], [a, c, d], [b, c, d]];
    for f in &mut faces {
        if dot(normal(v, *f), sub(center, v[f[0]])) > 0. {
            f.swap(1, 2);
        }
    }
    for (i, &p) in v.iter().enumerate() {
        if seed.contains(&i) {
            continue;
        }
        let mut horizon = BTreeMap::new();
        faces.retain(|&f| {
            let n = normal(v, f);
            if dot(n, sub(p, v[f[0]])) <= 1e-12 * norm2(n).sqrt() {
                return true;
            }
            for k in 0..3 {
                let (x, y) = (f[k], f[(k + 1) % 3]);
                if horizon.remove(&(y, x)).is_none() {
                    horizon.insert((x, y), ());
                }
            }
            false
        });
        faces.extend(horizon.into_keys().map(|(x, y)| [x, y, i]));
        if faces.len() > 2 * v.len() {
            return Err("unstable HRIR hull");
        }
    }
    if faces.len() != 2 * v.len() - 4
        || faces.iter().any(|&f| {
            let n = normal(v, f);
            dot(n, v[f[0]]) <= 1e-8 * norm2(n).sqrt()
        })
    {
        return Err("spherical HRIR must surround the listener");
    }
    Ok(faces)
}

// A long edge bordering an empty cap can bypass closer measurements
// just inside the sampled region. Where the two onset estimates disagree
// with the waveform lag, extend those nearby responses across the edge.
// Only geometry is mirrored: both vertices reference the same measured FIR.
fn extend_boundary(
    bank: &HrirBank,
    points: &[Point],
    v: &mut Vec<V>,
    faces: &mut Vec<Face>,
) -> Vec<usize> {
    let count = v.len();
    let mut sources: Vec<_> = (0..count).collect();
    let mut mirrored = vec![false; count];
    for &face in faces.iter() {
        let n = normal(v, face);
        let height = dot(n, v[face[0]]);
        // Squared chord radius of the face's empty spherical cap.
        let radius2 = 2. * (1. - height / norm2(n).sqrt());
        if radius2 < 0.2 {
            continue;
        }
        for k in 0..3 {
            let (a, b) = (face[k], face[(k + 1) % 3]);
            let width2 = norm2(sub(v[a], v[b]));
            if radius2 < 2. * width2 {
                continue;
            }
            let mid = std::array::from_fn(|i| (v[a][i] + v[b][i]) * 0.5);
            let axis = cross(v[a], v[b]);
            let mut checked_lag = false;
            for c in 0..count {
                // Opposite side of the oriented edge, closer to the
                // midpoint than either endpoint, with a margin for noise.
                if mirrored[c] || norm2(sub(v[c], mid)) > 0.2 * width2 || dot(axis, v[c]) >= 0. {
                    continue;
                }
                if !checked_lag {
                    if !(0..2).any(|ear| {
                        refine(bank, &points[a], &points[b], ear, true).abs()
                            > bank.sample_rate as f64 * 0.0001
                    }) {
                        break;
                    }
                    checked_lag = true;
                }
                let shift = 2. * dot(axis, v[c]) / norm2(axis);
                let ghost = sub(v[c], axis.map(|x| x * shift));
                if dot(n, ghost) <= height
                    || v.iter().any(|&p| norm2(sub(p, ghost)) < 0.04 * width2)
                {
                    continue;
                }
                v.push(ghost);
                sources.push(c);
                mirrored[c] = true;
            }
        }
    }
    if v.len() > count {
        // A numerically degenerate extension must not invalidate a valid bank.
        if let Ok(extended) = hull(v) {
            *faces = extended;
        } else {
            v.truncate(count);
            sources.truncate(count);
        }
    }
    sources
}

#[derive(Debug)]
struct Triangle {
    vertices: Face,
    // Cofactors of the three columns. The determinant cancels when
    // normalizing the three ray coordinates to a sum of one.
    planes: [V; 3],
    correction: [[f64; 2]; 3],
}

#[derive(Debug)]
pub(crate) struct Sphere {
    points: Box<[Point]>,
    triangles: Box<[Triangle]>,
    cells: Box<[Box<[u16]>]>,
}

// Project onto the dominant cube face. An edge half-space can reject a
// cell only if even its supporting corner is outside. Edges and corners
// on different cube faces therefore share all necessary candidates.
fn intersects(planes: &[V; 3], cell: usize) -> bool {
    let axis = cell / (2 * SIDE * SIDE);
    let sign = if (cell / (SIDE * SIDE)).is_multiple_of(2) {
        1.
    } else {
        -1.
    };
    let u = cell / SIDE % SIDE;
    let v = cell % SIDE;
    let support = |x: f64, k: usize| x * ((2 * k + 1) as f64 - SIDE as f64) + x.abs();
    planes.iter().all(|p| {
        sign * p[axis] * SIDE as f64 + support(p[(axis + 1) % 3], u) + support(p[(axis + 2) % 3], v)
            >= -1e-12
    })
}

fn cell(d: V) -> usize {
    let axis = (0..3)
        .max_by(|&i, &j| d[i].abs().total_cmp(&d[j].abs()))
        .unwrap();
    let bin = |i| (((d[i] / d[axis].abs() + 1.) * 0.5 * SIDE as f64) as usize).min(SIDE - 1);
    ((2 * axis + usize::from(d[axis] < 0.)) * SIDE + bin((axis + 1) % 3)) * SIDE
        + bin((axis + 2) % 3)
}

impl Sphere {
    pub(crate) fn build(bank: &HrirBank) -> Result<Self, &'static str> {
        let mut v: Vec<_> = bank
            .measurements()
            .map(|(dir, _)| {
                let x = dir.map(f64::from);
                let length = norm2(x).sqrt();
                x.map(|c| c / length)
            })
            .collect();
        let mut faces = hull(&v)?;
        let points = prepare(bank, false);
        let sources = extend_boundary(bank, &points, &mut v, &mut faces);
        let mut triangles = Vec::with_capacity(faces.len());
        let mut cells = vec![Vec::new(); CELLS];
        let mut edges = BTreeMap::new();
        for vertices in faces {
            let planes =
                std::array::from_fn(|k| cross(v[vertices[(k + 1) % 3]], v[vertices[(k + 2) % 3]]));
            for (id, list) in cells.iter_mut().enumerate() {
                if intersects(&planes, id) {
                    list.push(triangles.len() as u16);
                }
            }
            let correction = std::array::from_fn(|k| {
                let (a, b) = (vertices[k], vertices[(k + 1) % 3]);
                let key = (a.min(b), a.max(b));
                let delta = edges.entry(key).or_insert_with(|| {
                    let (x, y) = (&points[sources[key.0]], &points[sources[key.1]]);
                    if x.index == y.index {
                        return [0.; 2];
                    }
                    std::array::from_fn(|ear| {
                        refine(
                            bank,
                            x,
                            y,
                            ear,
                            (x.elevation - y.elevation).abs() > super::ANGLE_EPS,
                        )
                    })
                });
                if a < b { *delta } else { delta.map(|x| -x) }
            });
            triangles.push(Triangle {
                vertices: vertices.map(|i| sources[i]),
                planes,
                correction,
            });
        }
        if edges.len() != 3 * v.len() - 6 || cells.iter().any(Vec::is_empty) {
            return Err("incomplete spherical HRIR index");
        }
        Ok(Self {
            points: points.into_boxed_slice(),
            triangles: triangles.into_boxed_slice(),
            cells: cells.into_iter().map(Vec::into_boxed_slice).collect(),
        })
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        size_of_val(&*self.points)
            + size_of_val(&*self.triangles)
            + size_of_val(&*self.cells)
            + self.cells.iter().map(|c| size_of_val(&**c)).sum::<usize>()
    }

    pub(crate) fn add_response(
        &self,
        bank: &HrirBank,
        direction: Vec3,
        weight: f32,
        dst: &mut [[f32; 2]; MAX_HRIR_TAPS],
    ) {
        let d = direction.map(f64::from);
        let length = norm2(d).sqrt();
        if length > 0. && length.is_finite() {
            let unit = d.map(|x| x / length);
            for &idx in &self.cells[cell(unit)] {
                let f = &self.triangles[idx as usize];
                let coords = f.planes.map(|p| dot(unit, p));
                if coords.iter().any(|&x| x < -1e-12) {
                    continue;
                }
                let mut weights = coords.map(|x| x.max(0.));
                let total = weights.iter().sum::<f64>();
                if total == 0. {
                    continue;
                }
                weights = weights.map(|x| x / total);
                for (k, &index) in f.vertices.iter().enumerate() {
                    if norm2(sub(unit, bank.points[index].direction.map(f64::from))) < 1e-12 {
                        weights = [0.; 3];
                        weights[k] = 1.;
                        break;
                    }
                }
                let mut neighbors = f.vertices.map(|i| (&self.points[i], 0., [0.; 2]));
                for k in 0..3 {
                    neighbors[k].1 = weights[k] as f32;
                    let next = (k + 1) % 3;
                    for ear in 0..2 {
                        let delta = f.correction[k][ear];
                        neighbors[k].2[ear] += weights[next] * delta;
                        neighbors[next].2[ear] -= weights[k] * delta;
                    }
                }
                mix(bank, neighbors, [1.; 3], weight, dst);
                return;
            }
        }
        for (out, tap) in dst.iter_mut().zip(bank.nearest(direction)) {
            for ear in 0..2 {
                out[ear] += weight * tap[ear];
            }
        }
    }
}
