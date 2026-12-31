use kokoro_spatial::Vec3;

/// World-space emission axis and half angles in degrees. The outer gain
/// is a linear amplitude. None on the emitter selects an omnidirectional source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Directivity {
    pub forward: Vec3,
    pub inner_degrees: f32,
    pub outer_degrees: f32,
    pub outer_gain: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct Cone {
    axis: [f64; 3],
    outer_cos: f64,
    width: f64,
    gain: f64,
}

impl Directivity {
    pub(crate) fn prepare(self) -> Option<Cone> {
        let v = self.forward.map(f64::from);
        let len = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        let outer_cos = f64::from(self.outer_degrees).to_radians().cos();
        let width = f64::from(self.inner_degrees).to_radians().cos() - outer_cos;
        if !(len.is_finite()
            && len > 0.
            && self.inner_degrees >= 0.
            && self.outer_degrees <= 180.
            && self.inner_degrees < self.outer_degrees
            && width > 0.
            && (0.0..=1.).contains(&self.outer_gain))
        {
            return None;
        }
        Some(Cone {
            axis: v.map(|x| x / len),
            outer_cos,
            width,
            gain: f64::from(self.outer_gain),
        })
    }
}

/// Per-emitter settings persist independently of finite-lived ray measurements.
#[derive(Default)]
pub(crate) struct Emission {
    pub cone: Option<Cone>,
    pub air: [f32; 3],
}

impl Emission {
    pub fn active(&self) -> bool {
        self.cone.is_some() || self.air != [0.; 3]
    }

    // Executed on pose, material or model changes, never per sample or per voice.
    pub fn response(&self, source: Vec3, anchor: Vec3, mut bands: [f32; 3]) -> (f32, [f32; 3]) {
        let delta: [f64; 3] = std::array::from_fn(|i| f64::from(anchor[i]) - f64::from(source[i]));
        let distance = delta.iter().map(|x| x * x).sum::<f64>().sqrt();
        if distance == 0. {
            return (1., bands);
        }
        let direct = self.cone.map_or(1., |cone| {
            let cos = delta.iter().zip(cone.axis).map(|(x, y)| x * y).sum::<f64>() / distance;
            let t = ((cos - cone.outer_cos) / cone.width).clamp(0., 1.);
            cone.gain + (1. - cone.gain) * t * t * (3. - 2. * t)
        }) as f32;
        if self.air == [0.; 3] {
            return (direct, bands);
        }
        for (band, loss) in bands.iter_mut().zip(self.air) {
            *band *= 10f64.powf(-distance * f64::from(loss) / 20.) as f32;
        }
        let peak = bands.into_iter().fold(0., f32::max);
        if peak == 0. {
            return (0., [1.; 3]);
        }
        (peak * direct, bands.map(|b| b / peak))
    }
}
