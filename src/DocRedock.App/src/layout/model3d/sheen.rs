use std::{f64::consts::TAU, sync::OnceLock};

use super::Point;

const MIN_ROUGHNESS: f64 = 0.08;
const MIN_COSINE: f64 = 0.000_1;
const ROUGHNESS_STEPS: usize = 16;
const ANGLE_STEPS: usize = 32;
const INTEGRATION_ELEVATIONS: usize = 32;
const INTEGRATION_AZIMUTHS: usize = 64;

pub(super) struct Layer {
    color: Point,
    strength: f64,
    roughness: f64,
    view_cosine: f64,
    view_lambda: f64,
    view_albedo: f64,
    lobe: Charlie,
}

impl Layer {
    pub(super) fn new(color: Point, roughness: f64, view_cosine: f64) -> Option<Self> {
        let strength = color.into_iter().fold(0.0, f64::max);
        if strength == 0.0 {
            return None;
        }
        let roughness = roughness.clamp(MIN_ROUGHNESS, 1.0);
        let view_cosine = view_cosine.clamp(MIN_COSINE, 1.0);
        let lobe = Charlie::new(roughness);
        Some(Self {
            color,
            strength,
            roughness,
            view_cosine,
            view_lambda: lobe.lambda(view_cosine),
            view_albedo: directional_albedo(roughness, view_cosine),
            lobe,
        })
    }

    pub(super) fn ambient_scale(&self) -> f64 {
        1.0 - self.strength * self.view_albedo.min(1.0)
    }

    pub(super) fn direct(&self, light_cosine: f64, halfway_cosine: f64) -> (f64, Point) {
        let light_cosine = light_cosine.clamp(MIN_COSINE, 1.0);
        let albedo = self
            .view_albedo
            .max(directional_albedo(self.roughness, light_cosine));
        let scale = 1.0 - self.strength * albedo.min(1.0);
        let denominator = 4.0
            * self.view_cosine
            * light_cosine
            * (1.0 + self.view_lambda + self.lobe.lambda(light_cosine));
        // The fitted visibility can integrate above one for very smooth,
        // nearly tangent views. Bound its energy in both directions where
        // the approximation overshoots, while retaining reciprocity.
        let reflection = self.lobe.distribution(halfway_cosine) / (denominator * albedo.max(1.0));
        (scale, self.color.map(|channel| channel * reflection))
    }
}

// Charlie distribution and visibility from the implementation notes of
// KHR_materials_sheen. Use the same lobe both for direct light and for albedo.
struct Charlie {
    inverse_alpha: f64,
    visibility: [f64; 5],
    half_log_lambda: f64,
}

impl Charlie {
    fn new(roughness: f64) -> Self {
        let alpha = roughness * roughness;
        let blend = (1.0 - alpha).powi(2);
        let coarse = [21.5473, 3.82987, 0.19823, -1.97760, -4.32054];
        let smooth = [25.3245, 3.32435, 0.16801, -1.27393, -4.85967];
        let visibility = std::array::from_fn(|i| interpolate(coarse[i], smooth[i], blend));
        let mut lobe = Self {
            inverse_alpha: 1.0 / alpha,
            visibility,
            half_log_lambda: 0.0,
        };
        lobe.half_log_lambda = lobe.log_lambda(0.5);
        lobe
    }

    fn log_lambda(&self, cosine: f64) -> f64 {
        let [a, b, exponent, slope, offset] = self.visibility;
        a / (1.0 + b * cosine.powf(exponent)) + slope * cosine + offset
    }

    fn lambda(&self, cosine: f64) -> f64 {
        if cosine < 0.5 {
            self.log_lambda(cosine).exp()
        } else {
            (2.0 * self.half_log_lambda - self.log_lambda(1.0 - cosine)).exp()
        }
    }

    fn distribution(&self, cosine: f64) -> f64 {
        let sine_squared = (1.0 - cosine * cosine).max(0.0);
        (2.0 + self.inverse_alpha) / TAU * sine_squared.powf(0.5 * self.inverse_alpha)
    }
}

fn directional_albedo(roughness: f64, cosine: f64) -> f64 {
    static ALBEDO: OnceLock<[[f64; ANGLE_STEPS + 1]; ROUGHNESS_STEPS + 1]> = OnceLock::new();
    let table = ALBEDO.get_or_init(|| {
        let azimuths = std::array::from_fn(|i| {
            (0.5 * TAU * (i as f64 + 0.5) / INTEGRATION_AZIMUTHS as f64).cos()
        });
        std::array::from_fn(|row| {
            let roughness =
                MIN_ROUGHNESS + (1.0 - MIN_ROUGHNESS) * row as f64 / ROUGHNESS_STEPS as f64;
            let lobe = Charlie::new(roughness);
            std::array::from_fn(|column| {
                let position = (column as f64 / ANGLE_STEPS as f64).powi(2);
                let cosine = interpolate(MIN_COSINE, 1.0, position);
                integrate(&lobe, cosine, &azimuths)
            })
        })
    });
    let x = ((cosine - MIN_COSINE) / (1.0 - MIN_COSINE)).sqrt() * ANGLE_STEPS as f64;
    let y = (roughness - MIN_ROUGHNESS) / (1.0 - MIN_ROUGHNESS) * ROUGHNESS_STEPS as f64;
    let column = (x as usize).min(ANGLE_STEPS - 1);
    let row = (y as usize).min(ROUGHNESS_STEPS - 1);
    let sample_row = |row: usize| {
        interpolate(
            table[row][column],
            table[row][column + 1],
            x - column as f64,
        )
    };
    interpolate(sample_row(row), sample_row(row + 1), y - row as f64)
}

fn interpolate(first: f64, last: f64, position: f64) -> f64 {
    first + (last - first) * position
}

fn integrate(lobe: &Charlie, view: f64, azimuths: &[f64; INTEGRATION_AZIMUTHS]) -> f64 {
    let view_sine = (1.0 - view * view).sqrt();
    let view_lambda = lobe.lambda(view);
    let mut sum = 0.0;
    for step in 0..INTEGRATION_ELEVATIONS {
        // Sample the cosine more densely at grazing angles. Multiply by the
        // derivative of t² so this still integrates over the hemisphere.
        let t = (step as f64 + 0.5) / INTEGRATION_ELEVATIONS as f64;
        let light = t * t;
        let light_sine = (1.0 - light * light).sqrt();
        let visibility = (2.0 * t) / (4.0 * view * (1.0 + view_lambda + lobe.lambda(light)));
        let dot_z = view * light;
        let dot_xy = view_sine * light_sine;
        for azimuth in azimuths {
            let halfway_length = (2.0 * (1.0 + dot_z + dot_xy * azimuth)).sqrt();
            let halfway_cosine = (view + light) / halfway_length;
            // Light cosine cancels out of the cosine-weighted BRDF integral.
            sum += lobe.distribution(halfway_cosine) * visibility;
        }
    }
    sum * TAU / (INTEGRATION_ELEVATIONS * INTEGRATION_AZIMUTHS) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directional_albedo_matches_integrated_charlie_lobe() {
        // Numbers from a 512 x 1024 midpoint integration of the cosine-
        // weighted BRDF. Exercise interpolation between lookup nodes.
        for (roughness, cosine, expected) in [
            (0.25, 0.2, 0.317731),
            (0.4, 0.5, 0.138850),
            (0.7, 1.0, 0.085190),
            (1.0, 0.085, 0.748350),
        ] {
            let actual = directional_albedo(roughness, cosine);
            assert!((actual - expected).abs() < 0.012, "{actual} vs {expected}");
        }
    }

    #[test]
    fn smooth_grazing_layer_is_finite_reciprocal_and_caps_attenuation() {
        let facing = Layer::new([1.0, 0.3, 0.0], 0.0, 0.21).unwrap();
        let grazing = Layer::new([1.0, 0.3, 0.0], 0.0, MIN_COSINE).unwrap();
        assert_eq!(grazing.ambient_scale(), 0.0);
        let (scale, reflected) = grazing.direct(0.21, 0.15);
        let (reverse_scale, reversed) = facing.direct(MIN_COSINE, 0.15);
        assert_eq!(scale, 0.0);
        assert_eq!(scale, reverse_scale);
        assert!(reflected[0].is_finite() && reflected[0] > 0.0);
        for (a, b) in reflected.into_iter().zip(reversed) {
            assert!((a - b).abs() < 1e-12);
        }
        assert!(Layer::new([0.0; 3], 1.0, 0.2).is_none());
    }
}
