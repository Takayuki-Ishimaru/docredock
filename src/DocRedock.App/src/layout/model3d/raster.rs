use std::{num::NonZeroU32, sync::OnceLock};

use image::{Rgba, RgbaImage};

use super::{
    add, cross, dot, gltf::Model, scale, sheen, sub, unit, Alpha, Camera, Material, Point,
    Reflectance, Scene, Texture, Vertex, ANISOTROPY, BASE_COLOR, CLEARCOAT_INTENSITY,
    CLEARCOAT_NORMAL, CLEARCOAT_ROUGHNESS, EMISSION, MATERIAL_TEXTURES, NORMAL, OCCLUSION,
    REFLECTANCE, SHEEN_COLOR, SHEEN_ROUGHNESS, SPECULAR_COLOR, SPECULAR_STRENGTH,
    TRANSMISSION_FACTOR, VOLUME_THICKNESS,
};
use crate::{cancellation, model::BoxError};

mod refraction;

const MAX_EDGE: f64 = 1024.0;
const MAX_SAMPLES: usize = 16_000_000;
const MAX_BLEND_FRAGMENTS: usize = 1_500_000;
const NEAR: f64 = 1e-6;

pub(super) fn linear(value: u8) -> f64 {
    static LUT: OnceLock<[f64; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = i as f64 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        })
    })[value as usize]
}

fn srgb(value: f64) -> u8 {
    let v = value.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (255.0 * s).round() as u8
}

impl Texture {
    fn sample(&self, [u, v]: [f64; 2], srgb_color: bool, linear_filter: bool) -> [f64; 4] {
        let (width, height) = self.pixels.dimensions();
        let period = |index: i64, length: u32, mode| {
            let length = i64::from(length);
            match mode {
                33071 => index.clamp(0, length - 1) as u32,
                33648 => {
                    let index = index.rem_euclid(2 * length);
                    index.min(2 * length - 1 - index) as u32
                }
                _ => index.rem_euclid(length) as u32,
            }
        };
        let pixel = |x, y| {
            let [r, g, b, a] = self
                .pixels
                .get_pixel(
                    period(x, width, self.wrap[0]),
                    period(y, height, self.wrap[1]),
                )
                .0;
            std::array::from_fn(|i| {
                let v = [r, g, b, a][i];
                if i < 3 && srgb_color {
                    linear(v)
                } else {
                    f64::from(v) / 255.0
                }
            })
        };
        let x = u * f64::from(width);
        let y = v * f64::from(height);
        if !linear_filter {
            return pixel(x.floor() as i64, y.floor() as i64);
        }
        let (x, y) = (x - 0.5, y - 0.5);
        let [ix, iy] = [x.floor() as i64, y.floor() as i64];
        let [fx, fy] = [x - x.floor(), y - y.floor()];
        let [a, b, c, d] = [
            pixel(ix, iy),
            pixel(ix + 1, iy),
            pixel(ix, iy + 1),
            pixel(ix + 1, iy + 1),
        ];
        std::array::from_fn(|k| {
            (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy
        })
    }
}

#[derive(Clone, Copy)]
struct Projected {
    x: f64,
    y: f64,
    depth: f64,
    inv_w: f64,
}

impl Projected {
    fn edge(a: Self, b: Self, x: f64, y: f64) -> f64 {
        Edge::new(a, b).value(x, y)
    }
}

struct Edge {
    origin: [f64; 2],
    delta: [f64; 2],
    direction: f64,
    inclusive: bool,
}

impl Edge {
    fn new(a: Projected, b: Projected) -> Self {
        // Evaluate a shared edge with the same origin on both faces so the
        // floating-point results are exact opposites.
        let forward = (a.y, a.x) < (b.y, b.x);
        let (u, v) = if forward { (a, b) } else { (b, a) };
        Self {
            origin: [u.x, u.y],
            delta: [v.x - u.x, v.y - u.y],
            direction: if forward { 1.0 } else { -1.0 },
            inclusive: b.y < a.y || (b.y == a.y && b.x > a.x),
        }
    }

    fn value(&self, x: f64, y: f64) -> f64 {
        let [x0, y0] = self.origin;
        let [dx, dy] = self.delta;
        self.direction * (dx * (y - y0) - dy * (x - x0))
    }

    fn gradient(&self) -> [f64; 2] {
        let [dx, dy] = self.delta;
        [-dy * self.direction, dx * self.direction]
    }
}

fn mix<const N: usize>(a: [f64; N], b: [f64; N], t: f64) -> [f64; N] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn interpolate(a: Vertex, b: Vertex, t: f64) -> Vertex {
    Vertex {
        point: mix(a.point, b.point, t),
        normal: a.normal.zip(b.normal).map(|(a, b)| mix(a, b, t)),
        tangent: a.tangent.zip(b.tangent).map(|(a, b)| mix(a, b, t)),
        uv: std::array::from_fn(|i| mix(a.uv[i], b.uv[i], t)),
        tint: mix(a.tint, b.tint, t),
    }
}

fn clip(vertices: [Vertex; 3], camera: &Camera) -> ([Vertex; 4], usize) {
    let mut polygon = [vertices[0]; 4];
    let mut count = 0;
    let mut previous = vertices[2];
    let mut previous_depth = camera.depth(previous.point);
    for current in vertices {
        let depth = camera.depth(current.point);
        if (previous_depth >= NEAR) != (depth >= NEAR) {
            // Compute intersections from the same endpoint on adjacent faces.
            let (a, b, da, db) = if previous_depth < depth {
                (previous, current, previous_depth, depth)
            } else {
                (current, previous, depth, previous_depth)
            };
            polygon[count] = interpolate(a, b, (NEAR - da) / (db - da));
            count += 1;
        }
        if depth >= NEAR {
            polygon[count] = current;
            count += 1;
        }
        previous = current;
        previous_depth = depth;
    }
    (polygon, count)
}

fn weighted<const N: usize>(a: [f64; N], b: [f64; N], c: [f64; N], [x, y, z]: Point) -> [f64; N] {
    std::array::from_fn(|i| a[i] * x + b[i] * y + c[i] * z)
}

#[derive(Clone, Copy)]
struct NormalBasis {
    tangent: Option<[f64; 4]>,
    authored: bool,
}

#[derive(Clone, Copy)]
struct Surface {
    face: Point,
    base_basis: NormalBasis,
    coat_basis: NormalBasis,
    anisotropy_basis: Option<NormalBasis>,
    flip_normal: bool,
    volume_basis: Option<[Point; 3]>,
}

impl Surface {
    fn new(
        vertices: [Vertex; 3],
        material: &Material,
        volume_basis: Option<[Point; 3]>,
    ) -> Option<Self> {
        let [a, b, c] = vertices;
        let [v, w] = [sub(b.point, a.point), sub(c.point, a.point)];
        let face = unit(cross(v, w))?;
        let basis = |slot: usize| {
            let [[u0, v0], [u1, v1], [u2, v2]] = vertices.map(|p| p.uv[slot]);
            let (du1, dv1, du2, dv2) = (u1 - u0, v1 - v0, u2 - u0, v2 - v0);
            let determinant = du1 * dv2 - du2 * dv1;
            let tangent = if determinant.abs() > 1e-12 {
                unit(scale(
                    sub(scale(v, dv2), scale(w, dv1)),
                    determinant.signum(),
                ))
                .map(|[x, y, z]| [x, y, z, determinant.signum()])
            } else {
                None
            };
            NormalBasis {
                tangent,
                authored: material.uses_authored_tangent(slot),
            }
        };
        let base_basis = basis(NORMAL);
        let anisotropy_basis = material.anisotropy.filter(|a| a.strength > 0.0).map(|_| {
            let slot = material.anisotropy_basis_slot();
            let mut frame = if slot == NORMAL {
                base_basis
            } else {
                basis(slot)
            };
            frame.authored = material.anisotropy_uses_authored_tangent();
            frame
        });
        Some(Self {
            face,
            base_basis,
            coat_basis: basis(CLEARCOAT_NORMAL),
            anisotropy_basis,
            flip_normal: false,
            volume_basis,
        })
    }

    fn geometric_normal(self, [a, b, c]: [Vertex; 3], weights: Point) -> Point {
        match (a.normal, b.normal, c.normal) {
            (Some(a), Some(b), Some(c)) => unit(weighted(a, b, c, weights)).unwrap_or(self.face),
            _ => self.face,
        }
    }

    fn tangent_frame(
        [a, b, c]: [Vertex; 3],
        weights: Point,
        basis: NormalBasis,
        normal: Point,
    ) -> Option<[Point; 2]> {
        let [x, y, z, sign] = match (a.tangent, b.tangent, c.tangent) {
            (Some(a), Some(b), Some(c)) if basis.authored => weighted(a, b, c, weights),
            _ => basis.tangent?,
        };
        let tangent = [x, y, z];
        let tangent = unit(sub(tangent, scale(normal, dot(tangent, normal))))?;
        Some([tangent, scale(cross(normal, tangent), sign.signum())])
    }

    fn normal(
        self,
        vertices: [Vertex; 3],
        weights: Point,
        basis: NormalBasis,
        texel: Option<[f64; 4]>,
        strength: f64,
    ) -> Point {
        let mut normal = self.geometric_normal(vertices, weights);
        if let Some(map) = texel {
            if let Some([tangent, bitangent]) =
                Self::tangent_frame(vertices, weights, basis, normal)
            {
                let mapped = [
                    (2.0 * map[0] - 1.0) * strength,
                    (2.0 * map[1] - 1.0) * strength,
                    2.0 * map[2] - 1.0,
                ];
                normal = unit(add(
                    add(scale(tangent, mapped[0]), scale(bitangent, mapped[1])),
                    scale(normal, mapped[2]),
                ))
                .unwrap_or(normal);
            }
        }
        if self.flip_normal {
            scale(normal, -1.0)
        } else {
            normal
        }
    }
}

struct ScreenSample {
    weights: Point,
    derivatives: Option<[Point; 2]>,
}

struct SurfaceLighting {
    specular_f0: Point,
    specular_f90: f64,
    diffuse_f0: Point,
    diffuse_f90: f64,
    diffuse: Point,
    roughness: f64,
    ambient: Point,
}

struct ShadedPixel {
    rgba: [f64; 4],
    transmission: Point,
    exit_ray: Option<refraction::Ray>,
    blur: f64,
}

fn beer_lambert(color: Point, distance: f64, attenuation_distance: f64) -> Point {
    if distance == 0.0 || attenuation_distance.is_infinite() {
        return [1.0; 3];
    }
    color.map(|value| {
        if value == 0.0 {
            0.0
        } else {
            value.powf(distance / attenuation_distance)
        }
    })
}

struct CoatLighting {
    normal: Point,
    nv: f64,
    alpha_squared: f64,
    weight: f64,
}

fn microfacet(alpha_squared: f64, nl: f64, nv: f64, nh: f64) -> (f64, f64) {
    // GGX distribution and correlated Smith visibility in linear color.
    let distribution =
        alpha_squared / (std::f64::consts::PI * (nh * nh * (alpha_squared - 1.0) + 1.0).powi(2));
    let visibility = 0.5
        / (nl * (nv * nv * (1.0 - alpha_squared) + alpha_squared).sqrt()
            + nv * (nl * nl * (1.0 - alpha_squared) + alpha_squared).sqrt());
    (distribution, visibility)
}

struct AnisotropicLobe {
    tangent: Point,
    bitangent: Point,
    tangent_alpha: f64,
    bitangent_alpha: f64,
}

impl AnisotropicLobe {
    fn microfacet(
        &self,
        light: Point,
        view: Point,
        halfway: Point,
        [nl, nv, nh]: Point,
    ) -> Option<(f64, f64)> {
        let at = self.tangent_alpha;
        let ab = self.bitangent_alpha;
        let tangent_half = dot(self.tangent, halfway) / at;
        let bitangent_half = dot(self.bitangent, halfway) / ab;
        let slope = tangent_half.powi(2) + bitangent_half.powi(2) + nh.powi(2);
        let distribution = 1.0 / (std::f64::consts::PI * at * ab * slope.powi(2));
        let stretched_length = |direction, n: f64| {
            ((at * dot(self.tangent, direction)).powi(2)
                + (ab * dot(self.bitangent, direction)).powi(2)
                + n.powi(2))
            .sqrt()
        };
        let visibility =
            (0.5 / (nl * stretched_length(view, nv) + nv * stretched_length(light, nl))).min(1.0);
        distribution
            .is_finite()
            .then_some((distribution, visibility))
    }
}

fn pixel(
    scene: &Scene,
    vertices: [Vertex; 3],
    footprint: ScreenSample,
    material: &Material,
    textures: &[Option<&Texture>; MATERIAL_TEXTURES],
    surface: Surface,
) -> Result<Option<ShadedPixel>, ()> {
    let [a, b, c] = vertices;
    let weights = footprint.weights;
    let sample = |slot: usize, srgb| {
        textures[slot].map(|texture| {
            let [a, b, c] = [a.uv[slot], b.uv[slot], c.uv[slot]];
            let filter = match footprint.derivatives {
                Some(derivatives) if texture.min_linear != texture.mag_linear => {
                    let (width, height) = texture.pixels.dimensions();
                    let minification = derivatives.into_iter().any(|derivative| {
                        let [du, dv] = weighted(a, b, c, derivative);
                        (du * f64::from(width)).hypot(dv * f64::from(height)) > 1.0
                    });
                    if minification {
                        texture.min_linear
                    } else {
                        texture.mag_linear
                    }
                }
                _ => texture.mag_linear,
            };
            texture.sample(weighted(a, b, c, weights), srgb, filter)
        })
    };
    let texel = sample(BASE_COLOR, true).unwrap_or([1.0; 4]);
    let tint = weighted(a.tint, b.tint, c.tint, weights);
    let base: [f64; 4] = std::array::from_fn(|i| material.base[i] * texel[i] * tint[i]);
    let alpha = match material.alpha {
        Alpha::Mask(cutoff) if base[3] < cutoff => return Ok(None),
        Alpha::Blend if base[3] <= 0.0 => return Ok(None),
        Alpha::Blend => base[3].clamp(0.0, 1.0),
        _ => 1.0,
    };
    let mut transmitted = [0.0; 3];
    let mut exit_ray = None;
    let mut blur = 0.0;
    let rgb = if material.unlit {
        [base[0], base[1], base[2]]
    } else {
        let point = weighted(a.point, b.point, c.point, weights);
        let normal = surface.normal(
            vertices,
            weights,
            surface.base_basis,
            sample(NORMAL, false),
            material.normal_scale,
        );
        let occlusion = sample(OCCLUSION, false).map_or(1.0, |value| {
            1.0 + material.occlusion_strength * (value[0] - 1.0)
        });
        let emitted = sample(EMISSION, true).unwrap_or([1.0; 4]);
        let transmission = material.transmission.factor
            * sample(TRANSMISSION_FACTOR, false).map_or(1.0, |value| value[0]);
        let lighting = match material.reflectance {
            Reflectance::MetallicRoughness {
                metallic,
                roughness,
                dielectric_f0,
                specular_strength,
                specular_color,
            } => {
                let map = sample(REFLECTANCE, false).unwrap_or([1.0; 4]);
                let metallic = metallic * map[2];
                let dielectric_weight = 1.0 - metallic;
                let specular_strength = specular_strength
                    * sample(SPECULAR_STRENGTH, false).map_or(1.0, |texel| texel[3]);
                let specular_texel = sample(SPECULAR_COLOR, true).unwrap_or([1.0; 4]);
                let dielectric: Point = std::array::from_fn(|i| {
                    (dielectric_f0 * specular_color[i] * specular_texel[i]).min(1.0)
                        * specular_strength
                });
                let max_dielectric = dielectric.into_iter().fold(0.0, f64::max);
                let ambient_scale = 1.0 - 0.75 * metallic
                    + dielectric_weight * (0.04 - max_dielectric) / 0.96
                    - transmission * dielectric_weight * (1.0 - max_dielectric) / 0.96;
                SurfaceLighting {
                    specular_f0: std::array::from_fn(|i| {
                        dielectric[i] * dielectric_weight + base[i] * metallic
                    }),
                    specular_f90: specular_strength * dielectric_weight + metallic,
                    diffuse_f0: [max_dielectric; 3],
                    diffuse_f90: specular_strength,
                    diffuse: std::array::from_fn(|i| base[i] * dielectric_weight),
                    roughness: roughness * map[1],
                    ambient: std::array::from_fn(|i| base[i] * ambient_scale),
                }
            }
            Reflectance::SpecularGlossiness {
                specular,
                glossiness,
            } => {
                let map = sample(REFLECTANCE, true).unwrap_or([1.0; 4]);
                let f0 = std::array::from_fn(|i| specular[i] * map[i]);
                let diffuse_scale = 1.0 - f0.into_iter().fold(0.0, f64::max);
                let diffuse = std::array::from_fn(|i| base[i] * diffuse_scale);
                SurfaceLighting {
                    specular_f0: f0,
                    specular_f90: 1.0,
                    diffuse_f0: f0,
                    diffuse_f90: 1.0,
                    diffuse,
                    roughness: 1.0 - glossiness * map[3],
                    ambient: diffuse,
                }
            }
        };
        let view = if scene.camera.perspective {
            unit(sub(scene.camera.position, point)).unwrap_or(scale(scene.camera.forward, -1.0))
        } else {
            scale(scene.camera.forward, -1.0)
        };
        let view_cosine = dot(normal, view);
        let nv = view_cosine.max(0.000_1);
        let sheen = material
            .sheen
            .filter(|sheen| view_cosine > 0.0 && sheen.color != [0.0; 3])
            .and_then(|sheen| {
                let texel = sample(SHEEN_COLOR, true).unwrap_or([1.0; 4]);
                let color = std::array::from_fn(|i| sheen.color[i] * texel[i]);
                let roughness =
                    sheen.roughness * sample(SHEEN_ROUGHNESS, false).map_or(1.0, |texel| texel[3]);
                sheen::Layer::new(color, roughness, view_cosine)
            });
        let coat = if material.clearcoat.intensity > 0.0 {
            let intensity = material.clearcoat.intensity
                * sample(CLEARCOAT_INTENSITY, false).map_or(1.0, |map| map[0]);
            if intensity > 0.0 {
                let normal = surface.normal(
                    vertices,
                    weights,
                    surface.coat_basis,
                    sample(CLEARCOAT_NORMAL, false),
                    material.clearcoat.normal_scale,
                );
                let nv = dot(normal, view).abs().clamp(0.0, 1.0);
                let roughness = material.clearcoat.roughness
                    * sample(CLEARCOAT_ROUGHNESS, false).map_or(1.0, |map| map[1]);
                // The clear coat has IOR 1.5 independently of the base layer.
                let fresnel = 0.04 + 0.96 * (1.0 - nv).powi(5);
                Some(CoatLighting {
                    normal,
                    nv: nv.max(0.000_1),
                    alpha_squared: roughness.max(0.08).powi(4),
                    weight: intensity * fresnel,
                })
            } else {
                None
            }
        } else {
            None
        };
        let ambient_scale = sheen.as_ref().map_or(1.0, sheen::Layer::ambient_scale);
        if transmission > 0.0 && lighting.diffuse != [0.0; 3] {
            let fresnel = (1.0 - view_cosine.clamp(0.0, 1.0)).powi(5);
            let clearcoat_scale = 1.0 - coat.as_ref().map_or(0.0, |coat| coat.weight);
            let weight = transmission * ambient_scale * clearcoat_scale;
            transmitted = std::array::from_fn(|i| {
                let f0 = lighting.diffuse_f0[i];
                let reflected = f0 + (lighting.diffuse_f90 - f0) * fresnel;
                weight * lighting.diffuse[i] * (1.0 - reflected)
            });
            let ior = material.transmission.ior;
            let roughness_scale = if ior == 0.0 {
                1.0
            } else {
                (2.0 * (ior - 1.0)).min(1.0)
            };
            blur = lighting.roughness.powi(2) * roughness_scale;
            if let Some((volume, basis)) = material.transmission.volume.zip(surface.volume_basis) {
                let thickness = volume.thickness
                    * sample(VOLUME_THICKNESS, false).map_or(1.0, |value| value[1]);
                // A thickness map supplies a supporting plane behind the face.
                // Its separation scales by |Mᵀ n| for a unit world normal n.
                let model_normal = basis.map(|axis| dot(axis, surface.face));
                let separation = thickness * dot(model_normal, model_normal).sqrt();
                if separation > 0.0 {
                    let path = refraction::through_slab(
                        point,
                        scale(view, -1.0),
                        normal,
                        surface.face,
                        separation,
                        ior,
                    )?;
                    if let Some((ray, distance)) = path {
                        exit_ray = Some(ray);
                        let attenuation = beer_lambert(
                            volume.attenuation_color,
                            distance,
                            volume.attenuation_distance,
                        );
                        for i in 0..3 {
                            transmitted[i] *= attenuation[i];
                        }
                    } else {
                        // Internal bounces are outside the screen-space approximation.
                        transmitted = [0.0; 3];
                    }
                }
            }
        }
        let mut color = std::array::from_fn(|i| {
            material.emissive[i] * emitted[i]
                + lighting.ambient[i] * scene.ambient[i] * occlusion * ambient_scale
        });
        let mut coat_light = [0.0; 3];
        let alpha_roughness = lighting.roughness.max(0.08).powi(2);
        let alpha_squared = alpha_roughness.powi(2);
        let mut anisotropic_lobe = None;
        if let (Some(anisotropy), Some(basis)) = (material.anisotropy, surface.anisotropy_basis) {
            let [r, g, b, _] = sample(ANISOTROPY, false).unwrap_or([1.0, 0.5, 1.0, 1.0]);
            let strength = anisotropy.strength * b;
            if strength > 0.0 {
                // The vector field is defined in the geometric tangent frame, even with a normal map.
                let geometric = surface.geometric_normal(vertices, weights);
                let [tangent, bitangent] =
                    Surface::tangent_frame(vertices, weights, basis, geometric).ok_or(())?;
                let [x, y] = [2.0 * r - 1.0, 2.0 * g - 1.0];
                let [sin, cos] = anisotropy.rotation;
                let tangent = unit(add(
                    scale(tangent, cos * x - sin * y),
                    scale(bitangent, sin * x + cos * y),
                ))
                .ok_or(())?;
                anisotropic_lobe = Some(AnisotropicLobe {
                    tangent,
                    bitangent: cross(geometric, tangent),
                    tangent_alpha: alpha_roughness + (1.0 - alpha_roughness) * strength.powi(2),
                    bitangent_alpha: alpha_roughness,
                });
            }
        }
        for light in &scene.lights {
            let Some((direction, radiance)) = light.sample(point) else {
                continue;
            };
            let nl = dot(normal, direction).max(0.0);
            let coat_nl = coat
                .as_ref()
                .map_or(0.0, |coat| dot(coat.normal, direction).max(0.0));
            if nl == 0.0 && coat_nl == 0.0 {
                continue;
            }
            let Some(halfway) = unit(add(view, direction)) else {
                continue;
            };
            if nl > 0.0 {
                let nh = dot(normal, halfway).max(0.0);
                let vh = dot(view, halfway).clamp(0.0, 1.0);
                let fresnel = (1.0 - vh).powi(5);
                let (distribution, visibility) = match &anisotropic_lobe {
                    Some(lobe) => lobe
                        .microfacet(direction, view, halfway, [nl, nv, nh])
                        .ok_or(())?,
                    None => microfacet(alpha_squared, nl, nv, nh),
                };
                let (base_scale, sheen_light) = sheen
                    .as_ref()
                    .map_or((1.0, [0.0; 3]), |layer| layer.direct(nl, nh));
                for i in 0..3 {
                    let f0 = lighting.specular_f0[i];
                    let f = f0 + (lighting.specular_f90 - f0) * fresnel;
                    let diffuse_f0 = lighting.diffuse_f0[i];
                    let diffuse_f = diffuse_f0 + (lighting.diffuse_f90 - diffuse_f0) * fresnel;
                    let diffuse = (1.0 - diffuse_f) * lighting.diffuse[i] * (1.0 - transmission)
                        / std::f64::consts::PI;
                    let base = diffuse + f * distribution * visibility;
                    color[i] += (base * base_scale + sheen_light[i]) * radiance[i] * nl;
                }
            }
            if let Some(coat) = coat.as_ref().filter(|_| coat_nl > 0.0) {
                let nh = dot(coat.normal, halfway).max(0.0);
                let (distribution, visibility) =
                    microfacet(coat.alpha_squared, coat_nl, coat.nv, nh);
                let strength = distribution * visibility * coat_nl;
                for i in 0..3 {
                    coat_light[i] += strength * radiance[i];
                }
            }
        }
        if let Some(coat) = coat {
            for i in 0..3 {
                color[i] = color[i] * (1.0 - coat.weight) + coat_light[i] * coat.weight;
            }
        }
        color
    };
    Ok(Some(ShadedPixel {
        rgba: [rgb[0], rgb[1], rgb[2], alpha],
        transmission: transmitted,
        exit_ray,
        blur,
    }))
}

fn display_pixel([r, g, b, alpha]: [f64; 4]) -> Rgba<u8> {
    let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    if alpha == 0 {
        return Rgba([0; 4]);
    }
    Rgba([srgb(r), srgb(g), srgb(b), alpha])
}

struct Fragment {
    depth: f64,
    pixel: u32,
    order: u32,
    rgba: [f32; 4],
    optics: Option<NonZeroU32>,
}

struct OpticalFragment {
    transmission: [f32; 3],
    background: Option<BackgroundSample>,
}

struct BackgroundSample {
    center: [i32; 2],
    radius: i32,
    minimum_depth: f64,
}

struct Canvas {
    pixels: RgbaImage,
    depth: Vec<f64>,
    opaque: Vec<[f32; 3]>,
    far_opaque_depth: f64,
    transparent: Vec<Fragment>,
    optics: Vec<OpticalFragment>,
    scale: Point,
    remaining_samples: usize,
}

impl Canvas {
    fn project(&self, camera: &Camera, point: Point) -> Projected {
        let relative = sub(point, camera.position);
        let depth = dot(relative, camera.forward);
        let inv_w = if camera.perspective {
            1.0 / depth.max(NEAR)
        } else {
            1.0
        };
        let x = f64::from(self.pixels.width()) / 2.0
            + dot(relative, camera.right) * camera.focal * inv_w * self.scale[0];
        let y = f64::from(self.pixels.height()) / 2.0
            - dot(relative, camera.up) * camera.focal * inv_w * self.scale[1];
        Projected {
            x,
            y,
            depth: depth.max(NEAR),
            inv_w,
        }
    }

    fn triangle(
        &mut self,
        scene: &Scene,
        mut vertices: [Vertex; 3],
        material: &Material,
        textures: &[Option<&Texture>; MATERIAL_TEXTURES],
        mut surface: Surface,
    ) -> Result<bool, BoxError> {
        let camera = &scene.camera;
        let [width, height] = [self.pixels.width(), self.pixels.height()];
        let mut projected = vertices.map(|v| self.project(camera, v.point));
        let [p0, p1, p2] = projected;
        let area = Projected::edge(p0, p1, p2.x, p2.y);
        let volume_boundary = material
            .transmission
            .volume
            .is_some_and(|v| v.thickness > 0.0);
        if area.abs() < 1e-12 || area > 0.0 && (!material.double_sided || volume_boundary) {
            return Ok(true);
        }
        surface.flip_normal = area > 0.0;
        if area < 0.0 {
            projected.swap(1, 2);
            vertices.swap(1, 2);
        }
        let [p0, p1, p2] = projected;
        let edges = [Edge::new(p1, p2), Edge::new(p2, p0), Edge::new(p0, p1)];
        let edge_derivatives = textures
            .iter()
            .flatten()
            .any(|texture| texture.min_linear != texture.mag_linear)
            .then(|| -> [Point; 2] {
                std::array::from_fn(|axis| {
                    std::array::from_fn(|i| edges[i].gradient()[axis] * projected[i].inv_w)
                })
            });
        let bounds = |coords: [f64; 3], limit: u32| {
            let min = coords.into_iter().fold(f64::INFINITY, f64::min).floor();
            let max = coords.into_iter().fold(f64::NEG_INFINITY, f64::max).ceil();
            let clamp = |v: f64| v.clamp(0.0, f64::from(limit)) as u32;
            clamp(min)..clamp(max)
        };
        let x = bounds(projected.map(|p| p.x), width);
        let y = bounds(projected.map(|p| p.y), height);
        let candidate_count = x.len() * y.len();
        if candidate_count > self.remaining_samples {
            return Ok(false);
        }
        self.remaining_samples -= candidate_count;
        for iy in y {
            if iy % 32 == 0 {
                cancellation::checkpoint()?;
            }
            for ix in x.clone() {
                let px = f64::from(ix) + 0.5;
                let py = f64::from(iy) + 0.5;
                let edge: Point = std::array::from_fn(|i| edges[i].value(px, py));
                if edges
                    .iter()
                    .zip(edge)
                    .any(|(border, value)| value < 0.0 || (value == 0.0 && !border.inclusive))
                {
                    continue;
                }
                let [b0, b1, b2] = std::array::from_fn(|i| edge[i] * projected[i].inv_w);
                let reciprocal = 1.0 / (b0 + b1 + b2);
                let weights = scale([b0, b1, b2], reciprocal);
                let depth = dot([p0.depth, p1.depth, p2.depth], weights);
                let index = (iy * width + ix) as usize;
                if !depth.is_finite() || depth >= self.depth[index] {
                    continue;
                }
                let footprint = ScreenSample {
                    weights,
                    derivatives: edge_derivatives.map(|derivatives| {
                        derivatives.map(|derivative| {
                            let sum = derivative.iter().sum();
                            scale(sub(derivative, scale(weights, sum)), reciprocal)
                        })
                    }),
                };
                let shaded = match pixel(scene, vertices, footprint, material, textures, surface) {
                    Ok(Some(shaded)) => shaded,
                    Ok(None) => continue,
                    Err(()) => return Ok(false),
                };
                if material.requires_compositing() {
                    if self.transparent.len() >= MAX_BLEND_FRAGMENTS {
                        return Ok(false);
                    }
                    let optics = if shaded.transmission != [0.0; 3] {
                        let radius = (shaded.blur * f64::from(width.min(height)) * 0.025)
                            .round()
                            .min(12.0) as i32;
                        let background = if let Some(ray) = shaded.exit_ray {
                            match self.refracted_hit(camera, ray, depth) {
                                Ok(hit) => hit.map(|(center, minimum_depth)| BackgroundSample {
                                    center,
                                    radius,
                                    minimum_depth,
                                }),
                                Err(()) => return Ok(false),
                            }
                        } else {
                            (radius > 0).then_some(BackgroundSample {
                                center: [ix as i32, iy as i32],
                                radius,
                                minimum_depth: depth,
                            })
                        };
                        self.optics.push(OpticalFragment {
                            transmission: shaded.transmission.map(|v| v as f32),
                            background,
                        });
                        NonZeroU32::new(self.optics.len() as u32)
                    } else {
                        None
                    };
                    self.transparent.push(Fragment {
                        depth,
                        pixel: index as u32,
                        order: self.transparent.len() as u32,
                        rgba: shaded.rgba.map(|v| v as f32),
                        optics,
                    });
                } else {
                    self.depth[index] = depth;
                    self.pixels.put_pixel(ix, iy, display_pixel(shaded.rgba));
                    if let Some(linear) = self.opaque.get_mut(index) {
                        *linear = std::array::from_fn(|i| shaded.rgba[i] as f32);
                        self.far_opaque_depth = self.far_opaque_depth.max(depth);
                    }
                }
            }
        }
        Ok(true)
    }

    fn refracted_background(
        &self,
        sample: &BackgroundSample,
        depth: f64,
        fallback: [f64; 4],
    ) -> [f64; 4] {
        let [cx, cy] = sample.center;
        let radius = sample.radius;
        let fetch = |dx, dy| {
            let x = cx.saturating_add(dx) as u32;
            let y = cy.saturating_add(dy) as u32;
            if x >= self.pixels.width() || y >= self.pixels.height() {
                return fallback;
            }
            let index = (y * self.pixels.width() + x) as usize;
            let behind = self.depth[index];
            if behind > depth && behind.is_finite() && behind >= sample.minimum_depth {
                let [r, g, b] = self.opaque[index].map(f64::from);
                [r, g, b, 1.0]
            } else {
                fallback
            }
        };
        let center = fetch(0, 0);
        if radius == 0 {
            return center;
        }
        // A bounded, coarse blur of the samples behind the surface. Avoid
        // sampling the foreground through a neighboring screen-space tap.
        let taps = [
            fetch(radius, 0),
            fetch(-radius, 0),
            fetch(0, radius),
            fetch(0, -radius),
        ];
        std::array::from_fn(|i| {
            center[i] * 0.5 + taps.iter().map(|tap| tap[i] * 0.125).sum::<f64>()
        })
    }

    fn composite(mut self) -> Result<RgbaImage, BoxError> {
        cancellation::checkpoint()?;
        self.transparent.sort_unstable_by(|a, b| {
            a.pixel
                .cmp(&b.pixel)
                .then_with(|| b.depth.total_cmp(&a.depth))
                .then_with(|| a.order.cmp(&b.order))
        });
        let width = self.pixels.width();
        for (i, fragments) in self
            .transparent
            .chunk_by(|a, b| a.pixel == b.pixel)
            .enumerate()
        {
            if i % 64 == 0 {
                cancellation::checkpoint()?;
            }
            let index = fragments[0].pixel;
            let [r, g, b] = self.opaque[index as usize].map(f64::from);
            let mut alpha = f64::from(u8::from(self.depth[index as usize].is_finite()));
            let mut rgb = [r, g, b];
            for (layer, fragment) in fragments.iter().enumerate() {
                let [sr, sg, sb, coverage] = fragment.rgba.map(f64::from);
                let source = [sr, sg, sb];
                let Some(optics) = fragment.optics else {
                    rgb = std::array::from_fn(|i| source[i] * coverage + rgb[i] * (1.0 - coverage));
                    alpha = coverage + alpha * (1.0 - coverage);
                    continue;
                };
                let optics = &self.optics[optics.get() as usize - 1];
                let transmission = optics.transmission.map(f64::from);
                let fallback = [rgb[0], rgb[1], rgb[2], alpha];
                // The screen-space buffer contains opaque geometry. Keep any
                // already-composited transparent background on its current ray.
                let background = if layer == 0 {
                    optics.background.as_ref().map_or(fallback, |sample| {
                        self.refracted_background(sample, fragment.depth, fallback)
                    })
                } else {
                    fallback
                };
                rgb = std::array::from_fn(|i| {
                    source[i] * coverage
                        + rgb[i] * (1.0 - coverage)
                        + background[i] * transmission[i] * coverage
                });
                // A PNG has one alpha channel, so use the least-attenuated
                // component as the coverage available to an unknown backdrop.
                let passed = transmission.into_iter().fold(0.0, f64::max);
                alpha =
                    coverage * (1.0 - passed + passed * background[3]) + alpha * (1.0 - coverage);
                // Without a known background, retain even additive highlights
                // and emission in the premultiplied color of clear surfaces.
                if alpha < 1.0 {
                    alpha = alpha.max(rgb.into_iter().fold(0.0, f64::max).min(1.0));
                }
            }
            let sample = if alpha > 0.0 {
                [rgb[0] / alpha, rgb[1] / alpha, rgb[2] / alpha, alpha]
            } else {
                [0.0; 4]
            };
            self.pixels
                .put_pixel(index % width, index / width, display_pixel(sample));
        }
        Ok(self.pixels)
    }
}

pub(super) fn draw(scene: &Scene, model: &Model) -> Result<Option<RgbaImage>, BoxError> {
    let mut remaining_samples = MAX_SAMPLES;
    draw_with_budget(scene, model, &mut remaining_samples)
}

pub(super) fn draw_with_budget(
    scene: &Scene,
    model: &Model,
    remaining_samples: &mut usize,
) -> Result<Option<RgbaImage>, BoxError> {
    let [width, height] = scene.size;
    let reduction = (MAX_EDGE / width.max(height)).min(1.0);
    let [rw, rh] = [
        (width * reduction).ceil() as u32,
        (height * reduction).ceil() as u32,
    ];
    let has_transparent = model.materials.values().any(Material::requires_compositing);
    let mut canvas = Canvas {
        pixels: RgbaImage::new(rw, rh),
        depth: vec![f64::INFINITY; (rw * rh) as usize],
        opaque: if has_transparent {
            vec![[0.0; 3]; (rw * rh) as usize]
        } else {
            Vec::new()
        },
        far_opaque_depth: 0.0,
        transparent: Vec::new(),
        optics: Vec::new(),
        scale: [f64::from(rw) / width, f64::from(rh) / height, 1.0],
        remaining_samples: *remaining_samples,
    };
    for transparent in [false, true]
        .into_iter()
        .take(if has_transparent { 2 } else { 1 })
    {
        for (i, triangle) in model.triangles.iter().enumerate() {
            if i % 64 == 0 {
                cancellation::checkpoint()?;
            }
            let material = &model.materials[&triangle.material];
            if material.requires_compositing() != transparent {
                continue;
            }
            let Some(surface) = Surface::new(triangle.vertices, material, triangle.volume_basis)
            else {
                continue;
            };
            let textures = material
                .textures
                .map(|binding| binding.and_then(|binding| model.textures.get(&binding.index)));
            let (polygon, count) = clip(triangle.vertices, &scene.camera);
            for i in 1..count.saturating_sub(1) {
                if !canvas.triangle(
                    scene,
                    [polygon[0], polygon[i], polygon[i + 1]],
                    material,
                    &textures,
                    surface,
                )? {
                    return Ok(None);
                }
            }
        }
    }
    *remaining_samples = canvas.remaining_samples;
    Ok(Some(canvas.composite()?))
}
