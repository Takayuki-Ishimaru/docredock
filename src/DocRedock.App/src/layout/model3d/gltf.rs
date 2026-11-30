//! The self-contained triangle subset of glTF 2.0. A selected scene may
//! share meshes between nodes, but may not reference another package or URI.

mod animation;
mod mesh_attribute;
mod sparse;

use std::{cell::Cell, collections::BTreeMap};

use mesh_attribute::MeshAttribute;
use serde::Deserialize;

use super::{
    add, animation_sampling::MAX_MORPH_TARGETS, cross, dot, morph_attributes, scale, unit, Alpha,
    Anisotropy, Clearcoat, Material, Point, PosterFrame, Reflectance, Sheen, Texture, TextureUse,
    Transmission, Triangle, Vertex, Volume, BASE_COLOR, CLEARCOAT_NORMAL, MATERIAL_TEXTURES,
    MAX_MODEL_BYTES, NORMAL,
};

const MAX_TRIANGLES: usize = 100_000;
const MAX_VERTICES: usize = 300_000;
const MAX_NODES: usize = 4096;
// A shared mesh is decoded for each instance. Bound its morph validation
// even when the number of triangles and bound textures is small.
const MAX_ATTRIBUTES_PER_MORPH: usize = 16;
const UNLIT: &str = "KHR_materials_unlit";
const SPECULAR_GLOSSINESS: &str = "KHR_materials_pbrSpecularGlossiness";
const SPECULAR: &str = "KHR_materials_specular";
const EMISSIVE_STRENGTH: &str = "KHR_materials_emissive_strength";
const IOR: &str = "KHR_materials_ior";
const CLEARCOAT: &str = "KHR_materials_clearcoat";
const ANISOTROPY_EXTENSION: &str = "KHR_materials_anisotropy";
const SHEEN: &str = "KHR_materials_sheen";
const TRANSMISSION: &str = "KHR_materials_transmission";
const VOLUME: &str = "KHR_materials_volume";
const TEXTURE_TRANSFORM: &str = "KHR_texture_transform";
const MESH_QUANTIZATION: &str = "KHR_mesh_quantization";

#[derive(Clone, Copy)]
pub(super) struct Transform {
    pub basis: [Point; 3],
    pub translation: Point,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        basis: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        translation: [0.0; 3],
    };

    pub fn vector(self, p: Point) -> Point {
        std::array::from_fn(|i| (0..3).map(|j| self.basis[j][i] * p[j]).sum())
    }

    pub fn point(self, p: Point) -> Point {
        add(self.vector(p), self.translation)
    }

    pub fn then(self, child: Self) -> Self {
        Self {
            basis: child.basis.map(|axis| self.vector(axis)),
            translation: self.point(child.translation),
        }
    }

    pub fn determinant(self) -> f64 {
        let [a, b, c] = self.basis;
        dot(a, cross(b, c))
    }

    fn matrix(matrix: [f64; 16]) -> Option<Self> {
        let m = matrix;
        if [m[3], m[7], m[11], m[15]] != [0.0, 0.0, 0.0, 1.0] {
            return None;
        }
        let transform = Self {
            basis: [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]],
            translation: [m[12], m[13], m[14]],
        };
        transform.valid().then_some(transform)
    }

    pub fn normal(self, normal: Point) -> Option<Point> {
        let [a, b, c] = self.basis;
        let cofactors = [cross(b, c), cross(c, a), cross(a, b)];
        let inverse = Self {
            basis: cofactors,
            translation: [0.0; 3],
        };
        let direction = if self.determinant() < 0.0 { -1.0 } else { 1.0 };
        unit(scale(inverse.vector(normal), direction))
    }

    fn bounded(self) -> bool {
        self.basis
            .into_iter()
            .flatten()
            .chain(self.translation)
            .all(|v| v.is_finite() && v.abs() <= 1e12)
    }

    pub fn valid(self) -> bool {
        self.bounded() && self.determinant().abs() > 1e-18
    }

    pub fn trs(translation: Point, [x, y, z, w]: [f64; 4], dimensions: Point) -> Self {
        let basis = [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y + z * w),
                2.0 * (x * z - y * w),
            ],
            [
                2.0 * (x * y - z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z + x * w),
            ],
            [
                2.0 * (x * z + y * w),
                2.0 * (y * z - x * w),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ];
        Self {
            basis: std::array::from_fn(|i| scale(basis[i], dimensions[i])),
            translation,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    asset: Version,
    buffers: Vec<Buffer>,
    buffer_views: Vec<View>,
    accessors: Vec<Accessor>,
    meshes: Vec<Mesh>,
    nodes: Vec<Node>,
    scenes: Vec<Scene>,
    scene: Option<usize>,
    #[serde(default)]
    materials: Vec<MaterialDef>,
    #[serde(default)]
    images: Vec<Image>,
    #[serde(default)]
    textures: Vec<TextureDef>,
    #[serde(default)]
    samplers: Vec<Sampler>,
    #[serde(default)]
    animations: Vec<serde_json::Value>,
    #[serde(default)]
    skins: Vec<Skin>,
    #[serde(default)]
    extensions_required: Vec<String>,
    #[serde(default)]
    extensions_used: Vec<String>,
    #[serde(skip)]
    mesh_quantized: bool,
    #[serde(skip)]
    sparse_indices_checked: Cell<usize>,
}

#[derive(Deserialize)]
struct Version {
    version: String,
    #[serde(rename = "minVersion")]
    min_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buffer {
    byte_length: usize,
    uri: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    buffer: usize,
    byte_length: usize,
    #[serde(default)]
    byte_offset: usize,
    #[serde(default, deserialize_with = "present_member")]
    byte_stride: Option<usize>,
    #[serde(default, deserialize_with = "present_member")]
    target: Option<u32>,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accessor {
    #[serde(default, deserialize_with = "present_member")]
    buffer_view: Option<usize>,
    #[serde(default, deserialize_with = "present_member")]
    byte_offset: Option<usize>,
    component_type: u32,
    count: usize,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    normalized: bool,
    #[serde(default, deserialize_with = "present_member")]
    sparse: Option<SparseDef>,
}

fn present_member<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct SparseDef {
    count: usize,
    indices: SparseIndices,
    values: SparseValues,
    extensions: Option<serde_json::Value>,
    #[serde(skip)]
    indices_valid: Cell<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SparseIndices {
    buffer_view: usize,
    #[serde(default)]
    byte_offset: usize,
    component_type: u32,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SparseValues {
    buffer_view: usize,
    #[serde(default)]
    byte_offset: usize,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Scene {
    nodes: Vec<usize>,
}

#[derive(Deserialize)]
struct Node {
    mesh: Option<usize>,
    skin: Option<usize>,
    weights: Option<Vec<f64>>,
    #[serde(default)]
    children: Vec<usize>,
    matrix: Option<[f64; 16]>,
    translation: Option<Point>,
    rotation: Option<[f64; 4]>,
    scale: Option<Point>,
}

impl Node {
    fn transform(&self, pose: &animation::Pose) -> Option<Transform> {
        let transform = if let Some(m) = self.matrix {
            if self.translation.is_some() || self.rotation.is_some() || self.scale.is_some() {
                return None;
            }
            Transform::matrix(m)?
        } else {
            let rotation = pose
                .rotation
                .or(self.rotation)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let length = rotation.into_iter().map(|x| x * x).sum::<f64>().sqrt();
            if (length - 1.0).abs() > 1e-3 || !length.is_finite() {
                return None;
            }
            Transform::trs(
                pose.translation.or(self.translation).unwrap_or([0.0; 3]),
                rotation.map(|v| v / length),
                pose.scale.or(self.scale).unwrap_or([1.0; 3]),
            )
        };
        transform.bounded().then_some(transform)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Skin {
    joints: Vec<usize>,
    inverse_bind_matrices: Option<usize>,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Mesh {
    primitives: Vec<Primitive>,
    weights: Option<Vec<f64>>,
}

impl Mesh {
    fn target_count(&self) -> Option<usize> {
        let count = self.primitives.first()?.target_count()?;
        if self.primitives.len() > 256
            || self
                .primitives
                .iter()
                .any(|p| p.target_count() != Some(count))
            || !valid_morph_weights(self.weights.as_deref(), count)
        {
            return None;
        }
        Some(count)
    }
}

fn valid_morph_weights(weights: Option<&[f64]>, count: usize) -> bool {
    weights.is_none_or(|weights| {
        count != 0 && weights.len() == count && weights.iter().all(|weight| weight.is_finite())
    })
}

#[derive(Deserialize)]
struct Primitive {
    attributes: BTreeMap<String, usize>,
    indices: Option<usize>,
    material: Option<usize>,
    mode: Option<u32>,
    targets: Option<Vec<BTreeMap<String, usize>>>,
    extensions: Option<serde_json::Value>,
}

impl Primitive {
    fn target_count(&self) -> Option<usize> {
        match &self.targets {
            Some(targets) if (1..=MAX_MORPH_TARGETS).contains(&targets.len()) => {
                Some(targets.len())
            }
            Some(_) => None,
            None => Some(0),
        }
    }
}

struct MorphTarget<'a> {
    weight: f64,
    delta: [Option<Range<'a>>; 3],
    coordinates: BTreeMap<u32, Range<'a>>,
    color: Option<(Range<'a>, bool)>,
}

fn attribute_set(attribute: &str, prefix: &str) -> Option<u32> {
    let suffix = attribute.strip_prefix(prefix)?;
    if suffix.len() > 1 && suffix.starts_with('0')
        || !suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    suffix.parse().ok()
}

fn morph_targets<'a>(
    doc: &Document,
    data: &'a [u8],
    primitive: &Primitive,
    weights: &[f64],
    vertices: usize,
) -> Option<Vec<MorphTarget<'a>>> {
    let maps = primitive.targets.as_deref().unwrap_or(&[]);
    maps.iter()
        .zip(weights)
        .map(|(map, &weight)| {
            if !(1..=MAX_ATTRIBUTES_PER_MORPH).contains(&map.len()) {
                return None;
            }
            let mut target = MorphTarget {
                weight,
                delta: [None, None, None],
                coordinates: BTreeMap::new(),
                color: None,
            };
            for (attribute, &index) in map {
                let base = *primitive.attributes.get(attribute)?;
                let coordinate = attribute_set(attribute, "TEXCOORD_");
                let color = attribute_set(attribute, "COLOR_");
                if coordinate.is_some() || color.is_some() {
                    let kinds: &[&str] = if coordinate.is_some() {
                        &["VEC2"]
                    } else {
                        &["VEC3", "VEC4"]
                    };
                    let semantic = if coordinate.is_some() {
                        MeshAttribute::TexCoord
                    } else {
                        MeshAttribute::Color
                    };
                    let base = doc.range(data, base, kinds, RangeUse::Vertex(semantic))?;
                    let delta = doc.range(data, index, kinds, RangeUse::MorphDelta(semantic))?;
                    if base.count != vertices || delta.count != vertices {
                        return None;
                    }
                    if let Some(coordinate) = coordinate {
                        target.coordinates.insert(coordinate, delta);
                    } else if color == Some(0) {
                        target.color = Some((delta, doc.accessors[index].kind == "VEC4"));
                    }
                    continue;
                }
                let (slot, semantic) = match attribute.as_str() {
                    "POSITION" => (0, MeshAttribute::Position),
                    "NORMAL" => (1, MeshAttribute::Normal),
                    "TANGENT" => (2, MeshAttribute::Tangent),
                    _ => return None,
                };
                let base_kind = if slot == 2 { "VEC4" } else { "VEC3" };
                let base = doc.range(data, base, &[base_kind], RangeUse::Vertex(semantic))?;
                let range = doc.range(data, index, &["VEC3"], RangeUse::MorphDelta(semantic))?;
                if range.count != vertices || base.count != vertices {
                    return None;
                }
                target.delta[slot] = Some(range);
            }
            Some(target)
        })
        .collect()
}

fn morph_vector(
    base: &Range<'_>,
    vertex: usize,
    slot: usize,
    targets: &[MorphTarget<'_>],
) -> Point {
    let mut value = base.vector(vertex);
    for target in targets.iter().filter(|target| target.weight != 0.0) {
        if let Some(delta) = &target.delta[slot] {
            value = add(value, scale(delta.vector(vertex), target.weight));
        }
    }
    value
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MaterialDef {
    #[serde(default)]
    pbr_metallic_roughness: Pbr,
    emissive_factor: Option<Point>,
    alpha_mode: Option<String>,
    alpha_cutoff: Option<f64>,
    normal_texture: Option<ImageUse>,
    occlusion_texture: Option<ImageUse>,
    emissive_texture: Option<ImageUse>,
    #[serde(default)]
    double_sided: bool,
    #[serde(default)]
    extensions: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Pbr {
    base_color_factor: Option<[f64; 4]>,
    roughness_factor: Option<f64>,
    metallic_factor: Option<f64>,
    base_color_texture: Option<ImageUse>,
    metallic_roughness_texture: Option<ImageUse>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpecularGlossiness {
    diffuse_factor: Option<[f64; 4]>,
    diffuse_texture: Option<ImageUse>,
    specular_factor: Option<Point>,
    glossiness_factor: Option<f64>,
    specular_glossiness_texture: Option<ImageUse>,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Specular {
    specular_factor: f64,
    specular_color_factor: Point,
    specular_texture: Option<ImageUse>,
    specular_color_texture: Option<ImageUse>,
}

impl Default for Specular {
    fn default() -> Self {
        Self {
            specular_factor: 1.0,
            specular_color_factor: [1.0; 3],
            specular_texture: None,
            specular_color_texture: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClearcoatDef {
    clearcoat_factor: f64,
    clearcoat_roughness_factor: f64,
    clearcoat_texture: Option<ImageUse>,
    clearcoat_roughness_texture: Option<ImageUse>,
    clearcoat_normal_texture: Option<ImageUse>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AnisotropyDef {
    anisotropy_strength: f64,
    anisotropy_rotation: f64,
    anisotropy_texture: Option<ImageUse>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SheenDef {
    sheen_color_factor: Point,
    sheen_roughness_factor: f64,
    sheen_color_texture: Option<ImageUse>,
    sheen_roughness_texture: Option<ImageUse>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TransmissionDef {
    transmission_factor: f64,
    transmission_texture: Option<ImageUse>,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct VolumeDef {
    thickness_factor: f64,
    thickness_texture: Option<ImageUse>,
    attenuation_distance: f64,
    attenuation_color: Point,
}

impl Default for VolumeDef {
    fn default() -> Self {
        Self {
            thickness_factor: 0.0,
            thickness_texture: None,
            attenuation_distance: f64::INFINITY,
            attenuation_color: [1.0; 3],
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageUse {
    index: usize,
    #[serde(default)]
    tex_coord: u32,
    scale: Option<f64>,
    strength: Option<f64>,
    #[serde(default)]
    extensions: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TextureTransform {
    offset: Option<[f64; 2]>,
    scale: Option<[f64; 2]>,
    rotation: Option<f64>,
    tex_coord: Option<u32>,
}

impl ImageUse {
    fn binding(&self) -> Option<TextureUse> {
        if self.extensions.keys().any(|name| name != TEXTURE_TRANSFORM) {
            return None;
        }
        let mut binding = TextureUse {
            index: self.index,
            coordinate: self.tex_coord,
            offset: [0.0; 2],
            scale: [1.0; 2],
            rotation: [0.0, 1.0],
        };
        if let Some(value) = self.extensions.get(TEXTURE_TRANSFORM) {
            let transform: TextureTransform = serde_json::from_value(value.clone()).ok()?;
            binding.offset = transform.offset.unwrap_or(binding.offset);
            binding.scale = transform.scale.unwrap_or(binding.scale);
            binding.coordinate = transform.tex_coord.unwrap_or(binding.coordinate);
            let rotation = transform.rotation.unwrap_or(0.0);
            if binding
                .offset
                .into_iter()
                .chain(binding.scale)
                .chain([rotation])
                .any(|v| !v.is_finite() || v.abs() > 1e6)
            {
                return None;
            }
            let (sin, cos) = rotation.sin_cos();
            binding.rotation = [sin, cos];
        }
        (binding.coordinate < 8).then_some(binding)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Image {
    buffer_view: Option<usize>,
    mime_type: Option<String>,
    uri: Option<String>,
}

#[derive(Deserialize)]
struct TextureDef {
    source: usize,
    sampler: Option<usize>,
    extensions: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Sampler {
    wrap_s: Option<u32>,
    wrap_t: Option<u32>,
    mag_filter: Option<u32>,
    min_filter: Option<u32>,
}

struct Range<'a> {
    base: Option<&'a [u8]>,
    overrides: Option<sparse::Sparse<'a>>,
    stride: usize,
    count: usize,
    component_type: u32,
    normalized: bool,
}

impl Range<'_> {
    fn element(&self, index: usize) -> Option<&[u8]> {
        self.overrides
            .as_ref()
            .and_then(|sparse| sparse.get(index))
            .or_else(|| self.base.map(|bytes| &bytes[index * self.stride..]))
    }

    fn f64(&self, index: usize, channel: usize) -> f64 {
        self.element(index)
            .map_or(0.0, |bytes| self.component(bytes, channel))
    }

    fn component(&self, bytes: &[u8], channel: usize) -> f64 {
        match self.component_type {
            5120 => self.signed(f64::from(i8::from_le_bytes([bytes[channel]])), 127.0),
            5121 => f64::from(bytes[channel]) / if self.normalized { 255.0 } else { 1.0 },
            5122 => self.signed(
                f64::from(i16::from_le_bytes(
                    bytes[channel * 2..][..2].try_into().expect("checked range"),
                )),
                32767.0,
            ),
            5123 => {
                f64::from(u16::from_le_bytes(
                    bytes[channel * 2..][..2].try_into().expect("checked range"),
                )) / if self.normalized { 65535.0 } else { 1.0 }
            }
            _ => f64::from(f32::from_le_bytes(
                bytes[channel * 4..][..4].try_into().expect("checked range"),
            )),
        }
    }

    fn signed(&self, component: f64, divisor: f64) -> f64 {
        if self.normalized {
            (component / divisor).max(-1.0)
        } else {
            component
        }
    }

    fn vector<const N: usize>(&self, index: usize) -> [f64; N] {
        self.element(index).map_or([0.0; N], |element| {
            std::array::from_fn(|channel| self.component(element, channel))
        })
    }

    fn vectors<const N: usize>(&self) -> Vec<[f64; N]> {
        (0..self.count).map(|i| self.vector(i)).collect()
    }

    fn rgba(&self, index: usize, has_alpha: bool, default_alpha: f64) -> [f64; 4] {
        if has_alpha {
            self.vector(index)
        } else {
            let [r, g, b] = self.vector(index);
            [r, g, b, default_alpha]
        }
    }

    fn normalized_attribute(&self) -> bool {
        self.component_type == 5126 || self.normalized
    }

    fn index(&self, i: usize) -> usize {
        let Some(bytes) = self.element(i) else {
            return 0;
        };
        match self.component_type {
            5121 => usize::from(bytes[0]),
            5123 => usize::from(u16::from_le_bytes(
                bytes[..2].try_into().expect("checked range"),
            )),
            _ => u32::from_le_bytes(bytes[..4].try_into().expect("checked range")) as usize,
        }
    }
}

#[derive(Clone, Copy)]
enum RangeUse {
    Index,
    Attribute,
    Vertex(MeshAttribute),
    MorphDelta(MeshAttribute),
}

impl Document {
    fn bytes<'b>(&self, data: &'b [u8], index: usize) -> Option<&'b [u8]> {
        let view = self.buffer_views.get(index)?;
        if view.buffer != 0 || view.extensions.is_some() || view.byte_length == 0 {
            return None;
        }
        let end = view.byte_offset.checked_add(view.byte_length)?;
        data.get(view.byte_offset..end)
    }

    fn sparse_bytes<'b>(
        &self,
        data: &'b [u8],
        view_index: usize,
        offset: usize,
        alignment: usize,
        length: usize,
    ) -> Option<&'b [u8]> {
        let view = self.buffer_views.get(view_index)?;
        if view.byte_stride.is_some()
            || view.target.is_some()
            || view.byte_offset % alignment != 0
            || offset % alignment != 0
        {
            return None;
        }
        self.bytes(data, view_index)?
            .get(offset..offset.checked_add(length)?)
    }

    fn range<'b>(
        &self,
        data: &'b [u8],
        index: usize,
        kinds: &[&str],
        usage: RangeUse,
    ) -> Option<Range<'b>> {
        let accessor = self.accessors.get(index)?;
        if accessor.count == 0
            || accessor.count > MAX_VERTICES
            || !kinds.contains(&accessor.kind.as_str())
        {
            return None;
        }
        let (size, channels) = (
            match accessor.component_type {
                5120 | 5121 => 1,
                5122 | 5123 => 2,
                5125 | 5126 => 4,
                _ => return None,
            },
            match accessor.kind.as_str() {
                "SCALAR" => 1,
                "VEC2" => 2,
                "VEC3" => 3,
                "VEC4" => 4,
                "MAT4" => 16,
                _ => return None,
            },
        );
        let item = channels * size;
        let valid_components = match usage {
            RangeUse::Index => {
                !accessor.normalized && matches!(accessor.component_type, 5121 | 5123 | 5125)
            }
            RangeUse::Attribute => match accessor.component_type {
                5126 => !accessor.normalized,
                5121 | 5123 => true,
                5120 | 5122 => accessor.normalized && accessor.kind == "SCALAR",
                _ => false,
            },
            RangeUse::Vertex(semantic) | RangeUse::MorphDelta(semantic) => mesh_attribute::valid(
                semantic,
                matches!(usage, RangeUse::MorphDelta(_)),
                self.mesh_quantized,
                accessor.component_type,
                accessor.normalized,
            ),
        };
        if !valid_components {
            return None;
        }
        let aligned_vertex = matches!(usage, RangeUse::MorphDelta(_))
            || matches!(usage, RangeUse::Vertex(_)) && self.mesh_quantized;
        let (base, stride) = match accessor.buffer_view {
            Some(view_index) => {
                let view = self.buffer_views.get(view_index)?;
                let offset = accessor.byte_offset.unwrap_or(0);
                let stride = view.byte_stride.unwrap_or(item);
                if offset % size != 0
                    || view.byte_offset % size != 0
                    || stride < item
                    || stride > 252
                    || stride % size != 0
                    || matches!(usage, RangeUse::Index) && view.byte_stride.is_some()
                    || aligned_vertex && (offset % 4 != 0 || stride % 4 != 0)
                {
                    return None;
                }
                let length = (accessor.count - 1)
                    .checked_mul(stride)?
                    .checked_add(item)?;
                let bytes = self
                    .bytes(data, view_index)?
                    .get(offset..offset.checked_add(length)?)?;
                (Some(bytes), stride)
            }
            None if accessor.sparse.is_some() && accessor.byte_offset.is_none() => (None, item),
            None => return None,
        };
        let overrides = if let Some(def) = &accessor.sparse {
            if def.count == 0
                || def.count > accessor.count
                || def.extensions.is_some()
                || def.indices.extensions.is_some()
                || def.values.extensions.is_some()
            {
                return None;
            }
            let index_size = sparse::index_width(def.indices.component_type)?;
            let indices = self.sparse_bytes(
                data,
                def.indices.buffer_view,
                def.indices.byte_offset,
                index_size,
                index_size.checked_mul(def.count)?,
            )?;
            let values = self.sparse_bytes(
                data,
                def.values.buffer_view,
                def.values.byte_offset,
                size,
                item.checked_mul(def.count)?,
            )?;
            let ranges = if def.indices_valid.get() {
                // Every load keeps the parsed document paired with its binary chunk.
                sparse::Sparse::from_ordered_indices(
                    indices,
                    def.indices.component_type,
                    values,
                    item,
                    def.count,
                    accessor.count,
                )?
            } else {
                let checked = self.sparse_indices_checked.get().checked_add(def.count)?;
                if checked > MAX_MODEL_BYTES {
                    return None;
                }
                self.sparse_indices_checked.set(checked);
                let ranges = sparse::Sparse::new(
                    indices,
                    def.indices.component_type,
                    values,
                    item,
                    def.count,
                    accessor.count,
                )?;
                def.indices_valid.set(true);
                ranges
            };
            Some(ranges)
        } else {
            None
        };
        Some(Range {
            base,
            overrides,
            stride,
            count: accessor.count,
            component_type: accessor.component_type,
            normalized: accessor.normalized,
        })
    }

    fn float_range<'b>(&self, data: &'b [u8], index: usize, kind: &str) -> Option<Range<'b>> {
        self.range(data, index, &[kind], RangeUse::Attribute)
            .filter(|range| range.component_type == 5126)
    }

    fn material(&self, index: Option<usize>) -> Option<Material> {
        let default = MaterialDef::default();
        let material = match index {
            Some(i) => self.materials.get(i)?,
            None => &default,
        };
        if material.extensions.keys().any(|key| {
            !matches!(
                key.as_str(),
                UNLIT
                    | SPECULAR_GLOSSINESS
                    | SPECULAR
                    | EMISSIVE_STRENGTH
                    | IOR
                    | CLEARCOAT
                    | ANISOTROPY_EXTENSION
                    | SHEEN
                    | TRANSMISSION
                    | VOLUME
            )
        }) {
            return None;
        }
        let pbr = &material.pbr_metallic_roughness;
        let unlit = material.extensions.contains_key(UNLIT);
        let specular_workflow = match material.extensions.get(SPECULAR_GLOSSINESS) {
            Some(value) if !unlit => {
                Some(serde_json::from_value::<SpecularGlossiness>(value.clone()).ok()?)
            }
            Some(_) => return None,
            None => None,
        };
        let ior = match material.extensions.get(IOR) {
            Some(value) if !unlit && specular_workflow.is_none() => {
                match value.as_object()?.get("ior") {
                    Some(value) => value.as_f64()?,
                    None => 1.5,
                }
            }
            Some(_) => return None,
            None => 1.5,
        };
        let dielectric_f0 = match ior {
            0.0 => 1.0, // Legacy specular-glossiness conversion treats IOR as infinite.
            1.5 => 0.04,
            ior if ior.is_finite() && ior >= 1.0 => ((ior - 1.0) / (ior + 1.0)).powi(2),
            _ => return None,
        };
        let in_range = |v: f64| (0.0..=1.0).contains(&v);
        let clearcoat = match material.extensions.get(CLEARCOAT) {
            Some(value) if !unlit && specular_workflow.is_none() && value.is_object() => {
                if [
                    "clearcoatTexture",
                    "clearcoatRoughnessTexture",
                    "clearcoatNormalTexture",
                ]
                .into_iter()
                .any(|key| value.get(key).is_some_and(|texture| !texture.is_object()))
                {
                    return None;
                }
                if value
                    .get("clearcoatNormalTexture")
                    .and_then(|normal| normal.get("scale"))
                    .is_some_and(|scale| !scale.is_number())
                {
                    return None;
                }
                serde_json::from_value::<ClearcoatDef>(value.clone()).ok()?
            }
            Some(_) => return None,
            None => ClearcoatDef::default(),
        };
        let clearcoat_normal_scale = clearcoat
            .clearcoat_normal_texture
            .as_ref()
            .and_then(|normal| normal.scale)
            .unwrap_or(1.0);
        if !in_range(clearcoat.clearcoat_factor)
            || !in_range(clearcoat.clearcoat_roughness_factor)
            || !clearcoat_normal_scale.is_finite()
            || clearcoat_normal_scale.abs() > 1024.0
        {
            return None;
        }
        let anisotropy = match material.extensions.get(ANISOTROPY_EXTENSION) {
            Some(value) if !unlit && specular_workflow.is_none() && value.is_object() => {
                if value
                    .get("anisotropyTexture")
                    .is_some_and(|texture| !texture.is_object())
                {
                    return None;
                }
                let extension = serde_json::from_value::<AnisotropyDef>(value.clone()).ok()?;
                if !in_range(extension.anisotropy_strength)
                    || !extension.anisotropy_rotation.is_finite()
                {
                    return None;
                }
                Some(extension)
            }
            Some(_) => return None,
            None => None,
        };
        let specular = match material.extensions.get(SPECULAR) {
            Some(value) if !unlit && specular_workflow.is_none() && value.is_object() => {
                if ["specularTexture", "specularColorTexture"]
                    .iter()
                    .any(|&key| value.get(key).is_some_and(|texture| !texture.is_object()))
                {
                    return None;
                }
                serde_json::from_value::<Specular>(value.clone()).ok()?
            }
            Some(_) => return None,
            None => Specular::default(),
        };
        let sheen = match material.extensions.get(SHEEN) {
            Some(value) if !unlit && specular_workflow.is_none() && value.is_object() => {
                if ["sheenColorTexture", "sheenRoughnessTexture"]
                    .into_iter()
                    .any(|key| value.get(key).is_some_and(|texture| !texture.is_object()))
                {
                    return None;
                }
                let extension = serde_json::from_value::<SheenDef>(value.clone()).ok()?;
                if !extension
                    .sheen_color_factor
                    .into_iter()
                    .chain([extension.sheen_roughness_factor])
                    .all(in_range)
                {
                    return None;
                }
                Some(extension)
            }
            Some(_) => return None,
            None => None,
        };
        let transmission = match material.extensions.get(TRANSMISSION) {
            Some(value) if !unlit && specular_workflow.is_none() && value.is_object() => {
                if value
                    .get("transmissionTexture")
                    .is_some_and(|texture| !texture.is_object())
                {
                    return None;
                }
                let extension = serde_json::from_value::<TransmissionDef>(value.clone()).ok()?;
                if !in_range(extension.transmission_factor) {
                    return None;
                }
                extension
            }
            Some(_) => return None,
            None => TransmissionDef::default(),
        };
        let volume = match material.extensions.get(VOLUME) {
            Some(value) if material.extensions.contains_key(TRANSMISSION) && value.is_object() => {
                if value
                    .get("thicknessTexture")
                    .is_some_and(|texture| !texture.is_object())
                {
                    return None;
                }
                let extension = serde_json::from_value::<VolumeDef>(value.clone()).ok()?;
                if !extension.thickness_factor.is_finite()
                    || extension.thickness_factor < 0.0
                    || extension.attenuation_distance <= 0.0
                    || value.get("attenuationDistance").is_some()
                        && !extension.attenuation_distance.is_finite()
                    || !extension.attenuation_color.into_iter().all(in_range)
                {
                    return None;
                }
                Some(extension)
            }
            Some(_) => return None,
            None => None,
        };
        if !in_range(specular.specular_factor)
            || !specular
                .specular_color_factor
                .into_iter()
                .all(|v| v.is_finite() && v >= 0.0)
        {
            return None;
        }
        let (base, reflectance, albedo, reflectance_map) = match &specular_workflow {
            Some(extension) => {
                let specular = extension.specular_factor.unwrap_or([1.0; 3]);
                let glossiness = extension.glossiness_factor.unwrap_or(1.0);
                if !specular.into_iter().chain([glossiness]).all(in_range) {
                    return None;
                }
                (
                    extension.diffuse_factor.unwrap_or([1.0; 4]),
                    Reflectance::SpecularGlossiness {
                        specular,
                        glossiness,
                    },
                    extension.diffuse_texture.as_ref(),
                    extension.specular_glossiness_texture.as_ref(),
                )
            }
            None => {
                let metallic = pbr.metallic_factor.unwrap_or(1.0);
                let roughness = pbr.roughness_factor.unwrap_or(1.0);
                if !in_range(metallic) || !in_range(roughness) {
                    return None;
                }
                (
                    pbr.base_color_factor.unwrap_or([1.0; 4]),
                    Reflectance::MetallicRoughness {
                        metallic,
                        roughness,
                        dielectric_f0,
                        specular_strength: specular.specular_factor,
                        specular_color: specular.specular_color_factor,
                    },
                    pbr.base_color_texture.as_ref(),
                    pbr.metallic_roughness_texture.as_ref(),
                )
            }
        };
        let alpha = match material.alpha_mode.as_deref() {
            None | Some("OPAQUE") => Alpha::Opaque,
            Some("MASK") => {
                let cutoff = material.alpha_cutoff.unwrap_or(0.5);
                if !cutoff.is_finite() || cutoff < 0.0 {
                    return None;
                }
                Alpha::Mask(cutoff)
            }
            Some("BLEND") => Alpha::Blend,
            _ => return None,
        };
        let emission = material.emissive_factor.unwrap_or([0.0; 3]);
        if !base.into_iter().chain(emission).all(in_range) {
            return None;
        }
        let strength = match material.extensions.get(EMISSIVE_STRENGTH) {
            Some(value) => match value.as_object()?.get("emissiveStrength") {
                Some(value) => value.as_f64().filter(|v| (0.0..=1e6).contains(v))?,
                None => 1.0,
            },
            None => 1.0,
        };
        let normal_scale = material
            .normal_texture
            .as_ref()
            .and_then(|i| i.scale)
            .unwrap_or(1.0);
        let occlusion_strength = material
            .occlusion_texture
            .as_ref()
            .and_then(|i| i.strength)
            .unwrap_or(1.0);
        if !normal_scale.is_finite() || normal_scale.abs() > 1024.0 || !in_range(occlusion_strength)
        {
            return None;
        }
        let inputs = if unlit {
            let mut inputs = [None; MATERIAL_TEXTURES];
            inputs[BASE_COLOR] = albedo;
            inputs
        } else {
            [
                albedo,
                reflectance_map,
                material.normal_texture.as_ref(),
                material.occlusion_texture.as_ref(),
                material.emissive_texture.as_ref(),
                specular.specular_texture.as_ref(),
                specular.specular_color_texture.as_ref(),
                clearcoat.clearcoat_texture.as_ref(),
                clearcoat.clearcoat_roughness_texture.as_ref(),
                clearcoat.clearcoat_normal_texture.as_ref(),
                anisotropy
                    .as_ref()
                    .and_then(|a| a.anisotropy_texture.as_ref()),
                sheen.as_ref().and_then(|s| s.sheen_color_texture.as_ref()),
                sheen
                    .as_ref()
                    .and_then(|s| s.sheen_roughness_texture.as_ref()),
                transmission.transmission_texture.as_ref(),
                volume.as_ref().and_then(|v| v.thickness_texture.as_ref()),
            ]
        };
        let mut textures = [None; MATERIAL_TEXTURES];
        for (slot, input) in textures.iter_mut().zip(inputs) {
            if let Some(input) = input {
                *slot = Some(input.binding()?);
            }
        }
        Some(Material {
            base,
            emissive: scale(emission, strength),
            reflectance,
            alpha,
            textures,
            normal_scale,
            occlusion_strength,
            clearcoat: Clearcoat {
                intensity: clearcoat.clearcoat_factor,
                roughness: clearcoat.clearcoat_roughness_factor,
                normal_scale: clearcoat_normal_scale,
            },
            anisotropy: anisotropy.map(|extension| {
                let (sin, cos) = extension.anisotropy_rotation.sin_cos();
                Anisotropy {
                    strength: extension.anisotropy_strength,
                    rotation: [sin, cos],
                }
            }),
            sheen: sheen.map(|extension| Sheen {
                color: extension.sheen_color_factor,
                roughness: extension.sheen_roughness_factor,
            }),
            transmission: Transmission {
                factor: transmission.transmission_factor,
                ior,
                volume: volume.map(|extension| Volume {
                    thickness: extension.thickness_factor,
                    attenuation_distance: extension.attenuation_distance,
                    attenuation_color: extension.attenuation_color,
                }),
            },
            unlit,
            double_sided: material.double_sided,
        })
    }

    fn texture(&self, data: &[u8], index: usize) -> Option<Texture> {
        let texture = self.textures.get(index)?;
        let image = self.images.get(texture.source)?;
        if texture.extensions.is_some() || image.uri.is_some() {
            return None;
        }
        let view = image.buffer_view?;
        if self.buffer_views.get(view)?.byte_stride.is_some() {
            return None;
        }
        let bytes = self.bytes(data, view)?;
        let (pixels, format) = super::super::assets::decode_raster(bytes)?;
        if !matches!(
            (image.mime_type.as_deref(), format),
            (Some("image/png"), image::ImageFormat::Png)
                | (Some("image/jpeg"), image::ImageFormat::Jpeg)
        ) || u64::from(pixels.width()) * u64::from(pixels.height()) > 4_194_304
        {
            return None;
        }
        let default = Sampler::default();
        let sampler = match texture.sampler {
            Some(i) => self.samplers.get(i)?,
            None => &default,
        };
        let min = sampler.min_filter.unwrap_or(9729);
        let mag = sampler.mag_filter.unwrap_or(9729);
        if !matches!(mag, 9728 | 9729) || !matches!(min, 9728 | 9729 | 9984..=9987) {
            return None;
        }
        let wrap = |v: Option<u32>| match v.unwrap_or(10497) {
            v @ (10497 | 33071 | 33648) => Some(v),
            _ => None,
        };
        Some(Texture {
            pixels,
            wrap: [wrap(sampler.wrap_s)?, wrap(sampler.wrap_t)?],
            // The software preview samples the base level. Mipmapped modes
            // still supply the within-level nearest or linear filter.
            min_linear: matches!(min, 9729 | 9985 | 9987),
            mag_linear: mag == 9729,
        })
    }
}

pub(super) struct Model {
    pub triangles: Vec<Triangle>,
    pub materials: BTreeMap<Option<usize>, Material>,
    pub textures: BTreeMap<usize, Texture>,
}

fn integer(data: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

#[cfg(test)]
pub(super) fn load(
    bytes: &[u8],
    transform: Transform,
    poster: Option<PosterFrame>,
) -> Option<Model> {
    Source::open(bytes)?.model(transform, poster, None)
}

pub(super) struct Source<'a> {
    document: Document,
    data: &'a [u8],
}

impl<'a> Source<'a> {
    pub(super) fn open(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() > MAX_MODEL_BYTES
            || bytes.get(..4)? != b"glTF"
            || integer(bytes, 4)? != 2
            || integer(bytes, 8)? != bytes.len()
        {
            return None;
        }
        let json_size = integer(bytes, 12)?;
        if json_size > 2 * 1024 * 1024 || json_size % 4 != 0 || bytes.get(16..20)? != b"JSON" {
            return None;
        }
        let bin_header = 20 + json_size;
        let mut document: Document = serde_json::from_slice(bytes.get(20..bin_header)?).ok()?;
        let bin_size = integer(bytes, bin_header)?;
        if bin_size % 4 != 0
            || bytes.get(bin_header + 4..bin_header + 8)? != b"BIN\0"
            || (bin_header + 8).checked_add(bin_size)? != bytes.len()
        {
            return None;
        }
        let buffer = document.buffers.first()?;
        if document.asset.version != "2.0"
            || document
                .asset
                .min_version
                .as_deref()
                .is_some_and(|v| v != "2.0")
            || document.buffers.len() != 1
            || buffer.uri.is_some()
            || buffer.byte_length > bin_size
            || bin_size - buffer.byte_length > 3
            || document.nodes.len() > MAX_NODES
            || document.extensions_required.iter().any(|e| {
                !matches!(
                    e.as_str(),
                    UNLIT
                        | SPECULAR_GLOSSINESS
                        | SPECULAR
                        | EMISSIVE_STRENGTH
                        | IOR
                        | CLEARCOAT
                        | ANISOTROPY_EXTENSION
                        | SHEEN
                        | TRANSMISSION
                        | VOLUME
                        | TEXTURE_TRANSFORM
                        | MESH_QUANTIZATION
                )
            })
        {
            return None;
        }
        document.mesh_quantized = document
            .extensions_required
            .iter()
            .any(|e| e == MESH_QUANTIZATION);
        if document.mesh_quantized
            && !document
                .extensions_used
                .iter()
                .any(|e| e == MESH_QUANTIZATION)
        {
            return None;
        }
        let data = bytes.get(bin_header + 8..bin_header + 8 + buffer.byte_length)?;
        Some(Self { document, data })
    }

    pub(super) fn duration(&self, clip: usize) -> Option<f64> {
        animation::clip_duration(&self.document, self.data, clip)
    }

    pub(super) fn model(
        &self,
        transform: Transform,
        poster: Option<PosterFrame>,
        previous: Option<Model>,
    ) -> Option<Model> {
        let document = &self.document;
        let data = self.data;
        let scene = document.scenes.get(document.scene.unwrap_or(0))?;
        let poses = animation::sample(document, data, poster)?;
        let mut world = vec![None; document.nodes.len()];
        let mut order = Vec::new();
        let mut scene_graph = SceneGraph {
            document,
            poses: &poses,
            world: &mut world,
            order: &mut order,
        };
        for &node in &scene.nodes {
            scene_graph.visit(node, transform, 0)?;
        }
        let mut model = previous.unwrap_or_else(|| Model {
            triangles: Vec::new(),
            materials: BTreeMap::new(),
            textures: BTreeMap::new(),
        });
        model.triangles.clear();
        let texture_pixels = model
            .textures
            .values()
            .map(|texture| u64::from(texture.pixels.width()) * u64::from(texture.pixels.height()))
            .sum();
        let mut walk = Traversal {
            document,
            data,
            world: &world,
            poses: &poses,
            mirrored: transform.determinant() < 0.0,
            model,
            texture_pixels,
        };
        for node in order {
            walk.node(node)?;
        }
        (!walk.model.triangles.is_empty()).then_some(walk.model)
    }
}

struct SceneGraph<'a> {
    document: &'a Document,
    poses: &'a [animation::Pose],
    world: &'a mut [Option<Transform>],
    order: &'a mut Vec<usize>,
}

impl SceneGraph<'_> {
    fn visit(&mut self, index: usize, parent: Transform, depth: usize) -> Option<()> {
        if depth >= 64 || self.world.get(index)?.is_some() {
            return None;
        }
        let node = self.document.nodes.get(index)?;
        let transform = parent.then(node.transform(self.poses.get(index)?)?);
        if !transform.bounded() {
            return None;
        }
        self.world[index] = Some(transform);
        self.order.push(index);
        for &child in &node.children {
            self.visit(child, transform, depth + 1)?;
        }
        Some(())
    }
}

struct Traversal<'a> {
    document: &'a Document,
    data: &'a [u8],
    world: &'a [Option<Transform>],
    poses: &'a [animation::Pose],
    mirrored: bool,
    model: Model,
    texture_pixels: u64,
}

impl Traversal<'_> {
    fn node(&mut self, index: usize) -> Option<()> {
        let node = self.document.nodes.get(index)?;
        if let Some(mesh) = node.mesh {
            let transform = self.world[index]?;
            let mesh = self.document.meshes.get(mesh)?;
            let count = mesh.target_count()?;
            let animated = self.poses.get(index)?.weights.as_deref();
            if !valid_morph_weights(node.weights.as_deref(), count)
                || !valid_morph_weights(animated, count)
            {
                return None;
            }
            let zero = [0.0; MAX_MORPH_TARGETS];
            let weights = animated
                .or(node.weights.as_deref())
                .or(mesh.weights.as_deref())
                .unwrap_or(&zero[..count]);
            let palette = match node.skin {
                Some(skin) => Some(self.skin(skin)?),
                None => None,
            };
            for primitive in &mesh.primitives {
                self.primitive(primitive, transform, palette.as_deref(), weights)?;
            }
        } else if node.skin.is_some() || node.weights.is_some() {
            return None;
        }
        Some(())
    }

    fn skin(&self, index: usize) -> Option<Vec<Transform>> {
        let skin = self.document.skins.get(index)?;
        if skin.joints.is_empty() || skin.joints.len() > MAX_NODES || skin.extensions.is_some() {
            return None;
        }
        let matrices = match skin.inverse_bind_matrices {
            Some(index) => {
                let range = self.document.float_range(self.data, index, "MAT4")?;
                if range.count < skin.joints.len() {
                    return None;
                }
                Some(range)
            }
            None => None,
        };
        let mut seen = std::collections::BTreeSet::new();
        skin.joints
            .iter()
            .enumerate()
            .map(|(i, &joint)| {
                if !seen.insert(joint) {
                    return None;
                }
                let world = (*self.world.get(joint)?)?;
                let inverse = match &matrices {
                    Some(matrices) => Transform::matrix(matrices.vector(i))?,
                    None => Transform::IDENTITY,
                };
                if !inverse.valid() {
                    return None;
                }
                let combined = world.then(inverse);
                combined.bounded().then_some(combined)
            })
            .collect()
    }

    fn primitive(
        &mut self,
        primitive: &Primitive,
        transform: Transform,
        palette: Option<&[Transform]>,
        weights: &[f64],
    ) -> Option<()> {
        let doc = self.document;
        let data = self.data;
        let mode = primitive.mode.unwrap_or(4);
        if primitive.extensions.is_some() || !matches!(mode, 4..=6) {
            return None;
        }
        let position = doc.range(
            data,
            *primitive.attributes.get("POSITION")?,
            &["VEC3"],
            RangeUse::Vertex(MeshAttribute::Position),
        )?;
        let morphs = morph_targets(doc, data, primitive, weights, position.count)?;
        let optional = |key: &str, kinds: &[&str], usage| match primitive.attributes.get(key) {
            Some(&i) => {
                let range = doc.range(data, i, kinds, usage)?;
                (range.count == position.count).then_some(Some(range))
            }
            None => Some(None),
        };
        let normal = optional("NORMAL", &["VEC3"], RangeUse::Vertex(MeshAttribute::Normal))?;
        let color = optional(
            "COLOR_0",
            &["VEC3", "VEC4"],
            RangeUse::Vertex(MeshAttribute::Color),
        )?;
        let skin = if let Some(palette) = palette {
            if primitive.attributes.keys().any(|key| {
                (key.starts_with("JOINTS_") && key != "JOINTS_0")
                    || (key.starts_with("WEIGHTS_") && key != "WEIGHTS_0")
            }) {
                return None;
            }
            let joints = optional("JOINTS_0", &["VEC4"], RangeUse::Attribute)??;
            let weights = optional("WEIGHTS_0", &["VEC4"], RangeUse::Attribute)??;
            if !matches!(joints.component_type, 5121 | 5123)
                || joints.normalized
                || !weights.normalized_attribute()
            {
                return None;
            }
            Some(Influences {
                palette,
                joints,
                weights,
            })
        } else {
            None
        };
        let color_has_alpha = primitive
            .attributes
            .get("COLOR_0")
            .is_some_and(|&id| doc.accessors[id].kind == "VEC4");
        let indices = match primitive.indices {
            Some(i) => Some(doc.range(data, i, &["SCALAR"], RangeUse::Index)?),
            None => None,
        };
        let count = indices.as_ref().map_or(position.count, |r| r.count);
        if count < 3 || mode == 4 && count % 3 != 0 {
            return None;
        }
        let triangle_count = if mode == 4 { count / 3 } else { count - 2 };
        if triangle_count > MAX_TRIANGLES.saturating_sub(self.model.triangles.len()) {
            return None;
        }
        let material = match self.model.materials.entry(primitive.material) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(doc.material(primitive.material)?)
            }
        };
        let volume_basis = material
            .transmission
            .volume
            .filter(|volume| volume.thickness > 0.0 && material.transmission.factor > 0.0)
            .map(|_| transform.basis);
        if volume_basis.is_some() && skin.is_some() {
            // A per-triangle node basis cannot represent the changing world thickness of a skin.
            return None;
        }
        let mut coordinates: [Option<Range<'_>>; MATERIAL_TEXTURES] = Default::default();
        let mut coordinate_deltas: [Vec<(f64, &Range<'_>)>; MATERIAL_TEXTURES] = Default::default();
        for ((slot, deltas), binding) in coordinates
            .iter_mut()
            .zip(&mut coordinate_deltas)
            .zip(material.textures)
        {
            let Some(binding) = binding else { continue };
            let range = optional(
                &format!("TEXCOORD_{}", binding.coordinate),
                &["VEC2"],
                RangeUse::Vertex(MeshAttribute::TexCoord),
            )??;
            *slot = Some(range);
            deltas.extend(morphs.iter().filter_map(|target| {
                let range = target.coordinates.get(&binding.coordinate)?;
                Some((target.weight, range))
            }));
            if let std::collections::btree_map::Entry::Vacant(entry) =
                self.model.textures.entry(binding.index)
            {
                let texture = doc.texture(data, binding.index)?;
                self.texture_pixels +=
                    u64::from(texture.pixels.width()) * u64::from(texture.pixels.height());
                if self.texture_pixels > 8_388_608 {
                    return None;
                }
                entry.insert(texture);
            }
        }
        let needs_defined_basis = material.textures[NORMAL].is_none()
            && (material.textures[CLEARCOAT_NORMAL].is_some() || material.anisotropy.is_some());
        let uses_authored_basis = (morphs.is_empty() || normal.is_some())
            && (material.uses_authored_tangent(NORMAL)
                || material.uses_authored_tangent(CLEARCOAT_NORMAL)
                || material.anisotropy.is_some() && material.anisotropy_uses_authored_tangent());
        let tangent = if uses_authored_basis || needs_defined_basis {
            optional(
                "TANGENT",
                &["VEC4"],
                RangeUse::Vertex(MeshAttribute::Tangent),
            )?
        } else {
            None
        };
        // Without a base normal map, these extensions require authored tangents and normals.
        if needs_defined_basis && (normal.is_none() || tangent.is_none()) {
            return None;
        }
        let mirrored = if skin.is_some() {
            self.mirrored
        } else {
            transform.determinant() < 0.0
        };
        let read = |index| {
            let i = indices.as_ref().map_or(index, |range| range.index(index));
            if i >= position.count {
                return None;
            }
            // Mesh node transforms do not enter glTF skinning. The palette is
            // already in world space and incorporates the scene and bind matrices.
            let transform = match &skin {
                Some(skin) => skin.deform(i)?,
                None => transform,
            };
            let point = transform.point(morph_vector(&position, i, 0, &morphs));
            let normal = match &normal {
                Some(value) => {
                    let original = morph_vector(value, i, 1, &morphs);
                    unit(original)?;
                    transform.normal(original)
                }
                None => None,
            };
            let tangent = if let Some(range) = &tangent {
                let original = morph_vector(range, i, 2, &morphs);
                unit(original)?;
                let sign = range.f64(i, 3);
                if sign != -1.0 && sign != 1.0 {
                    return None;
                }
                unit(transform.vector(original)).map(|[x, y, z]| {
                    [
                        x,
                        y,
                        z,
                        if transform.determinant() < 0.0 {
                            -sign
                        } else {
                            sign
                        },
                    ]
                })
            } else {
                None
            };
            let mut uv = [[0.0; 2]; MATERIAL_TEXTURES];
            for (slot, position) in uv.iter_mut().enumerate() {
                if let Some((range, binding)) =
                    coordinates[slot].as_ref().zip(material.textures[slot])
                {
                    *position = binding.position(morph_attributes::blend(
                        range.vector(i),
                        coordinate_deltas[slot]
                            .iter()
                            .map(|&(weight, delta)| (weight, delta.vector(i))),
                    )?);
                }
            }
            let tint = match &color {
                Some(range) => morph_attributes::vertex_color(
                    range.rgba(i, color_has_alpha, 1.0),
                    morphs.iter().filter_map(|target| {
                        let (delta, has_alpha) = target.color.as_ref()?;
                        Some((target.weight, delta.rgba(i, *has_alpha, 0.0)))
                    }),
                )?,
                None => [1.0; 4],
            };
            if point
                .into_iter()
                .chain(uv.into_iter().flatten())
                .any(|v| !v.is_finite() || v.abs() > 1e12)
            {
                return None;
            }
            Some(Vertex {
                point,
                normal,
                tangent,
                uv,
                tint,
            })
        };
        for i in 0..triangle_count {
            let mut order = match mode {
                4 => [3 * i, 3 * i + 1, 3 * i + 2],
                5 if i % 2 == 1 => [i + 1, i, i + 2],
                5 => [i, i + 1, i + 2],
                _ => [0, i + 1, i + 2],
            };
            if mirrored {
                order.swap(0, 1);
            }
            self.model.triangles.push(Triangle {
                vertices: [read(order[0])?, read(order[1])?, read(order[2])?],
                material: primitive.material,
                volume_basis,
            });
        }
        Some(())
    }
}

struct Influences<'a> {
    palette: &'a [Transform],
    joints: Range<'a>,
    weights: Range<'a>,
}

impl Influences<'_> {
    fn deform(&self, index: usize) -> Option<Transform> {
        let mut result = Transform {
            basis: [[0.0; 3]; 3],
            translation: [0.0; 3],
        };
        let mut sum = 0.0;
        let joints = self.joints.vector::<4>(index);
        let weights = self.weights.vector::<4>(index);
        for (joint, weight) in joints.into_iter().zip(weights) {
            let joint = self.palette.get(joint as usize)?;
            if !(0.0..=1.0).contains(&weight) {
                return None;
            }
            sum += weight;
            result.translation = add(result.translation, scale(joint.translation, weight));
            for (axis, vector) in result.basis.iter_mut().zip(joint.basis) {
                *axis = add(*axis, scale(vector, weight));
            }
        }
        if sum <= 0.0 || (sum - 1.0).abs() > 0.02 {
            return None;
        }
        result.translation = scale(result.translation, 1.0 / sum);
        result.basis = result.basis.map(|axis| scale(axis, 1.0 / sum));
        result.bounded().then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sparse_validation_budget_counts_shared_accessor_once() {
        let accessor = json!({
            "count": 2, "componentType": 5121, "type": "SCALAR",
            "sparse": { "count": 1,
                "indices": {"bufferView": 0, "componentType": 5121},
                "values": {"bufferView": 1}
            }
        });
        let document: Document = serde_json::from_value(json!({
            "asset": {"version":"2.0"}, "buffers": [{"byteLength":2}],
            "bufferViews": [
                {"buffer":0,"byteLength":1},
                {"buffer":0,"byteOffset":1,"byteLength":1}
            ],
            "accessors": [accessor.clone(), accessor], "meshes":[], "nodes":[], "scenes":[]
        }))
        .unwrap();
        let data = [1, 4];
        document.sparse_indices_checked.set(MAX_MODEL_BYTES - 1);
        for _ in 0..3 {
            let range = document
                .range(&data, 0, &["SCALAR"], RangeUse::Index)
                .unwrap();
            assert_eq!(range.index(0), 0);
            assert_eq!(range.index(1), 4);
            assert_eq!(document.sparse_indices_checked.get(), MAX_MODEL_BYTES);
        }
        assert!(document
            .range(&data, 1, &["SCALAR"], RangeUse::Index)
            .is_none());
    }
}
