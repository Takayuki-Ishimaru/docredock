//! Static preview of a package-local Office 3D model, with its saved raster as a fallback.

mod animation_sampling;
mod gltf;
mod morph_attributes;
mod playback;
mod raster;
mod sheen;

use gltf::Transform;
use image::RgbaImage;

use super::{assets, child, drawing, Asset, AssetRequest, Frame, Xml, EMU_PER_PX};
use crate::model::BoxError;
pub(crate) use playback::with_model_playback;

pub(crate) const MODEL_NS: &str = "http://schemas.microsoft.com/office/drawing/2017/model3d";
pub(crate) const MAX_MODEL_BYTES: usize = 16 * 1024 * 1024;
const MC_NS: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
pub(crate) const ANIMATION_NS: &str =
    "http://schemas.microsoft.com/office/drawing/2018/animation/model3d";
const EMU_PER_METER: f64 = 36_000_000.0;
const MAX_LIGHTS: usize = 8;

type Point = [f64; 3];

fn add(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] + b[i])
}

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn scale(a: Point, value: f64) -> Point {
    a.map(|v| v * value)
}

fn dot(a: Point, b: Point) -> f64 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

fn cross([ax, ay, az]: Point, [bx, by, bz]: Point) -> Point {
    [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
}

fn unit(value: Point) -> Option<Point> {
    let length = dot(value, value).sqrt();
    (length.is_finite() && length > 0.0).then(|| scale(value, 1.0 / length))
}

#[derive(Clone, Copy)]
enum Alpha {
    Opaque,
    Mask(f64),
    Blend,
}

#[derive(Clone, Copy)]
enum Reflectance {
    MetallicRoughness {
        metallic: f64,
        roughness: f64,
        dielectric_f0: f64,
        specular_strength: f64,
        specular_color: Point,
    },
    SpecularGlossiness {
        specular: Point,
        glossiness: f64,
    },
}

const BASE_COLOR: usize = 0;
const REFLECTANCE: usize = 1;
const NORMAL: usize = 2;
const OCCLUSION: usize = 3;
const EMISSION: usize = 4;
const SPECULAR_STRENGTH: usize = 5;
const SPECULAR_COLOR: usize = 6;
const CLEARCOAT_INTENSITY: usize = 7;
const CLEARCOAT_ROUGHNESS: usize = 8;
const CLEARCOAT_NORMAL: usize = 9;
const ANISOTROPY: usize = 10;
const SHEEN_COLOR: usize = 11;
const SHEEN_ROUGHNESS: usize = 12;
const TRANSMISSION_FACTOR: usize = 13;
const VOLUME_THICKNESS: usize = 14;
const MATERIAL_TEXTURES: usize = 15;

#[derive(Clone, Copy)]
struct TextureUse {
    index: usize,
    coordinate: u32,
    offset: [f64; 2],
    scale: [f64; 2],
    rotation: [f64; 2],
}

impl TextureUse {
    fn position(self, [u, v]: [f64; 2]) -> [f64; 2] {
        let [x, y] = [u * self.scale[0], v * self.scale[1]];
        let [sin, cos] = self.rotation;
        [
            self.offset[0] + x * cos - y * sin,
            self.offset[1] + x * sin + y * cos,
        ]
    }
}

struct Material {
    base: [f64; 4],
    emissive: Point,
    reflectance: Reflectance,
    alpha: Alpha,
    textures: [Option<TextureUse>; MATERIAL_TEXTURES],
    normal_scale: f64,
    occlusion_strength: f64,
    clearcoat: Clearcoat,
    anisotropy: Option<Anisotropy>,
    sheen: Option<Sheen>,
    transmission: Transmission,
    unlit: bool,
    double_sided: bool,
}

impl Material {
    fn requires_compositing(&self) -> bool {
        let opaque_metal = matches!(self.reflectance, Reflectance::MetallicRoughness { metallic, .. } if metallic == 1.0)
            && self.textures[REFLECTANCE].is_none();
        matches!(self.alpha, Alpha::Blend) || self.transmission.factor > 0.0 && !opaque_metal
    }

    fn uses_authored_tangent(&self, slot: usize) -> bool {
        self.textures[slot].is_some_and(|binding| {
            binding.rotation == [0.0, 1.0]
                && binding.scale.into_iter().all(|v| v > 0.0)
                && self.textures[NORMAL].is_none_or(|base| base.coordinate == binding.coordinate)
        })
    }

    fn anisotropy_basis_slot(&self) -> usize {
        if self.textures[ANISOTROPY].is_some() {
            ANISOTROPY
        } else {
            NORMAL
        }
    }

    fn anisotropy_uses_authored_tangent(&self) -> bool {
        let slot = self.anisotropy_basis_slot();
        self.textures[slot].is_none() || self.uses_authored_tangent(slot)
    }
}

#[derive(Clone, Copy)]
struct Clearcoat {
    intensity: f64,
    roughness: f64,
    normal_scale: f64,
}

#[derive(Clone, Copy)]
struct Anisotropy {
    strength: f64,
    rotation: [f64; 2],
}

#[derive(Clone, Copy)]
struct Sheen {
    color: Point,
    roughness: f64,
}

#[derive(Clone, Copy)]
struct Transmission {
    factor: f64,
    ior: f64,
    volume: Option<Volume>,
}

#[derive(Clone, Copy)]
struct Volume {
    thickness: f64,
    attenuation_distance: f64,
    attenuation_color: Point,
}

#[derive(Clone, Copy)]
struct Vertex {
    point: Point,
    normal: Option<Point>,
    tangent: Option<[f64; 4]>,
    uv: [[f64; 2]; MATERIAL_TEXTURES],
    tint: [f64; 4],
}

struct Triangle {
    vertices: [Vertex; 3],
    material: Option<usize>,
    volume_basis: Option<[Point; 3]>,
}

struct Texture {
    pixels: RgbaImage,
    wrap: [u32; 2],
    min_linear: bool,
    mag_linear: bool,
}

#[derive(Clone, Copy)]
struct PosterFrame {
    clip: usize,
    progress: f64,
}

fn poster_frame(node: Xml<'_, '_>) -> Option<Option<PosterFrame>> {
    let mut frames = node.descendants().filter(|poster| {
        if !poster.has_tag_name((ANIMATION_NS, "posterFrame")) {
            return false;
        }
        if poster.parent_element() == Some(node) {
            return true;
        }
        poster
            .parent_element()
            .filter(|ext| super::is_element(*ext, super::DRAWING_NS, "ext"))
            .and_then(|ext| ext.parent_element())
            .is_some_and(|list| {
                list.has_tag_name((MODEL_NS, "extLst")) && list.parent_element() == Some(node)
            })
    });
    let Some(frame) = frames.next() else {
        return Some(None);
    };
    if frames.next().is_some() || frame.children().any(|child| child.is_element()) {
        return None;
    }
    let clip = frame.attribute("animId")?.parse::<u32>().ok()? as usize;
    let progress = match frame.attribute("frame") {
        Some(value) => match value.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok()? / 100.0,
            None => f64::from(value.parse::<u32>().ok()?) / 100_000.0,
        },
        None => 0.0,
    };
    (0.0..=1.0)
        .contains(&progress)
        .then_some(Some(PosterFrame { clip, progress }))
}

pub(super) fn reference<'a, 'i>(data: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    if data.attribute("uri") != Some(MODEL_NS) {
        return None;
    }
    only_element(data).filter(|node| node.has_tag_name((MODEL_NS, "model3d")))
}

fn only_element<'a, 'i>(node: Xml<'a, 'i>) -> Option<Xml<'a, 'i>> {
    let mut elements = node.children().filter(|node| node.is_element());
    let first = elements.next()?;
    elements.next().is_none().then_some(first)
}

fn field<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    child(node, &[MODEL_NS], name)
}

pub(super) fn compatible_slide_frame<'a, 'i>(
    node: Xml<'a, 'i>,
    namespace: Option<&str>,
) -> Option<Xml<'a, 'i>> {
    if !node.has_tag_name((MC_NS, "AlternateContent")) {
        return None;
    }
    for choice in node
        .children()
        .filter(|node| node.has_tag_name((MC_NS, "Choice")))
    {
        let mut requires = choice
            .attribute("Requires")?
            .split_ascii_whitespace()
            .peekable();
        if requires.peek().is_none()
            || !requires.all(|prefix| {
                matches!(
                    choice.lookup_namespace_uri(Some(prefix)),
                    Some(MODEL_NS | ANIMATION_NS)
                )
            })
        {
            continue;
        }
        let frame = only_element(choice)?;
        if frame.tag_name().namespace() == namespace && frame.tag_name().name() == "graphicFrame" {
            let data =
                drawing(frame, "graphic").and_then(|graphic| drawing(graphic, "graphicData"))?;
            reference(data)?;
            return Some(frame);
        }
    }
    None
}

pub(super) fn render(
    out: &mut String,
    node: Xml<'_, '_>,
    frame: Frame,
    resolve: &mut super::WordAssetResolver<'_>,
) -> Result<bool, BoxError> {
    if frame.width <= 0.0 || frame.height <= 0.0 {
        return Ok(true);
    }
    // A linked mesh can still have an independent package-local preview.
    let embedded = assets::relationship(node, "embed")
        .filter(|_| assets::relationship(node, "link").is_none());
    if let Some(id) = embedded {
        if let (Some(scene), Some(poster)) = (Scene::read(node, frame), poster_frame(node)) {
            if let Some(Asset::Model3d(bytes)) = resolve(AssetRequest::Model3d(id))? {
                if let Some(source) = gltf::Source::open(&bytes) {
                    if let Some(model) = source.model(scene.transform, poster, None) {
                        if let Some(pixels) = raster::draw(&scene, &model)? {
                            if playback::enabled()
                                && bytes.len() <= 4 * 1024 * 1024
                                && playback::append(
                                    out,
                                    &source,
                                    &scene,
                                    frame,
                                    poster.map_or(0, |frame| frame.clip),
                                    &pixels,
                                    model,
                                )?
                            {
                                return Ok(true);
                            }
                            if !pixels.pixels().any(|pixel| pixel[3] > 0) {
                                return Ok(true);
                            }
                            if assets::write_rgba(out, &pixels, frame, "model3d")? {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
    }
    let Some(blip) = field(node, "raster").and_then(only_element) else {
        return Ok(false);
    };
    if !(blip.has_tag_name((MODEL_NS, "blip"))
        || super::is_element(blip, super::DRAWING_NS, "blip"))
        || blip.children().any(|node| node.is_element())
        || assets::relationship(blip, "link").is_some()
    {
        return Ok(false);
    }
    let Some(id) = assets::relationship(blip, "embed") else {
        return Ok(false);
    };
    let Some(Asset::Picture(bytes)) = resolve(AssetRequest::Picture {
        relationship: id,
        owner: None,
    })?
    else {
        return Ok(false);
    };
    let Some((mut pixels, _)) = assets::decode_raster(&bytes) else {
        return Ok(false);
    };
    for pixel in pixels.pixels_mut() {
        if pixel[3] == 0 {
            pixel.0 = [0; 4];
        }
    }
    if assets::write_rgba(out, &pixels, frame, "model3d-raster")? {
        out.push_str(r#"<desc data-docredock-status="unsupported">This 3D model uses its saved preview.</desc>"#);
        return Ok(true);
    }
    Ok(false)
}

fn number(node: Xml<'_, '_>, name: &str) -> Option<f64> {
    let value = node.attribute(name)?.parse::<i64>().ok()? as f64;
    (value.abs() <= 9.0e14).then_some(value)
}

fn coordinate(node: Xml<'_, '_>, names: [&str; 3]) -> Option<Point> {
    let [x, y, z] = names;
    Some(scale(
        [number(node, x)?, number(node, y)?, number(node, z)?],
        1.0 / EMU_PER_METER,
    ))
}

fn point(node: Xml<'_, '_>, name: &str) -> Option<Point> {
    coordinate(field(node, name)?, ["x", "y", "z"])
}

fn ratio(node: Xml<'_, '_>) -> Option<f64> {
    let value = number(node, "n")? / number(node, "d")?;
    (value.is_finite() && value.abs() <= 1e9).then_some(value)
}

fn positive(value: f64) -> Option<f64> {
    (value > 0.0).then_some(value)
}

fn angle(value: f64) -> f64 {
    (value / 60_000.0).to_radians()
}

fn transform(node: Xml<'_, '_>) -> Option<Transform> {
    let meters = match field(node, "meterPerModelUnit") {
        Some(node) => positive(ratio(node)?)?,
        None => 1.0,
    };
    let translation = |name| match field(node, name) {
        Some(node) => coordinate(node, ["dx", "dy", "dz"]),
        None => Some([0.0; 3]),
    };
    let pre = translation("preTrans")?;
    let post = translation("postTrans")?;
    let dimensions = match field(node, "scale") {
        Some(node) => [
            ratio(field(node, "sx")?)?,
            ratio(field(node, "sy")?)?,
            ratio(field(node, "sz")?)?,
        ],
        None => [1.0; 3],
    };
    let mut rot = Transform::IDENTITY;
    if let Some(node) = field(node, "rot") {
        for (axis, name) in ["ax", "ay", "az"].into_iter().enumerate() {
            if node.attribute(name).is_none() {
                continue;
            }
            let radians = angle(number(node, name)?) * 0.5;
            let mut quaternion = [0.0, 0.0, 0.0, radians.cos()];
            quaternion[axis] = radians.sin();
            rot = Transform::trs([0.0; 3], quaternion, [1.0; 3]).then(rot);
        }
    }
    let affine = Transform {
        basis: std::array::from_fn(|i| scale(rot.basis[i], dimensions[i] * meters)),
        translation: add(
            rot.vector(std::array::from_fn(|i| pre[i] * dimensions[i])),
            post,
        ),
    };
    affine.valid().then_some(affine)
}

#[derive(Clone)]
struct Camera {
    position: Point,
    forward: Point,
    right: Point,
    up: Point,
    focal: f64,
    perspective: bool,
}

impl Camera {
    fn read(node: Xml<'_, '_>, viewport: f64) -> Option<Self> {
        let position = point(node, "pos")?;
        let forward = unit(sub(point(node, "lookAt")?, position))?;
        let up = coordinate(field(node, "up")?, ["dx", "dy", "dz"])?;
        let right = unit(cross(forward, up))?;
        let up = cross(right, forward);
        let (focal, perspective) = match (field(node, "perspective"), field(node, "orthographic")) {
            (Some(node), None) => {
                let fov = angle(number(node, "fov")?);
                if !(0.0 < fov && fov < std::f64::consts::PI) {
                    return None;
                }
                (viewport / (2.0 * (fov / 2.0).tan()), true)
            }
            (None, Some(node)) => (viewport * positive(ratio(field(node, "sz")?)?)?, false),
            _ => return None,
        };
        (focal > 0.0 && focal <= 1e10).then_some(Self {
            position,
            forward,
            right,
            up,
            focal,
            perspective,
        })
    }

    fn depth(&self, point: Point) -> f64 {
        dot(sub(point, self.position), self.forward)
    }
}

#[derive(Clone)]
enum LightKind {
    Directional(Point),
    Point {
        position: Point,
        radius: f64,
    },
    Spot {
        position: Point,
        radius: f64,
        direction: Point,
        cutoff: f64,
    },
}

#[derive(Clone)]
struct Light {
    color: Point,
    kind: LightKind,
}

impl Light {
    fn sample(&self, point: Point) -> Option<(Point, Point)> {
        let at = |position: Point, radius: f64| {
            let offset = sub(position, point);
            let weight = 1.0 / (dot(offset, offset) + radius * radius).max(0.01);
            Some((unit(offset)?, weight))
        };
        match self.kind {
            LightKind::Directional(direction) => Some((direction, self.color)),
            LightKind::Point { position, radius } => {
                let (direction, weight) = at(position, radius)?;
                Some((direction, scale(self.color, weight)))
            }
            LightKind::Spot {
                position,
                radius,
                direction,
                cutoff,
            } => {
                let (toward_light, weight) = at(position, radius)?;
                let alignment = -dot(toward_light, direction);
                (alignment >= cutoff).then(|| (toward_light, scale(self.color, weight)))
            }
        }
    }
}

#[derive(Clone)]
struct Scene {
    size: [f64; 2],
    transform: Transform,
    camera: Camera,
    ambient: Point,
    lights: Vec<Light>,
}

fn simple_shape_property(node: Xml<'_, '_>) -> bool {
    if !super::DRAWING_NS.contains(&node.tag_name().namespace().unwrap_or_default()) {
        return false;
    }
    match node.tag_name().name() {
        "noFill" => true,
        "xfrm" => {
            matches!(node.attribute("rot"), None | Some("0"))
                && ["flipH", "flipV"]
                    .into_iter()
                    .all(|name| matches!(node.attribute(name), None | Some("0" | "false")))
                && node
                    .children()
                    .filter(|item| item.is_element())
                    .all(|item| {
                        super::is_element(item, super::DRAWING_NS, "ext")
                            || (super::is_element(item, super::DRAWING_NS, "off")
                                && item.attribute("x") == Some("0")
                                && item.attribute("y") == Some("0"))
                    })
        }
        "ln" => only_element(node)
            .is_some_and(|fill| super::is_element(fill, super::DRAWING_NS, "noFill")),
        "prstGeom" => node.attribute("prst") == Some("rect"),
        _ => false,
    }
}

impl Scene {
    fn read(node: Xml<'_, '_>, frame: Frame) -> Option<Self> {
        // Shape-level fills, outlines and effects change the visible raster. Preserve
        // the saved preview when a nonempty property cannot be represented here.
        let props = field(node, "spPr")?;
        if props
            .children()
            .filter(|node| node.is_element())
            .any(|node| !simple_shape_property(node))
        {
            return None;
        }
        let viewport = match (field(node, "objViewport"), field(node, "winViewport")) {
            (Some(node), None) => positive(number(node, "viewportSz")?)? / EMU_PER_PX,
            (None, Some(_)) => frame.height,
            _ => return None,
        };
        let camera = Camera::read(field(node, "camera")?, viewport)?;
        let transform = transform(field(node, "trans")?)?;
        let mut ambient = [0.0; 3];
        let mut lights = Vec::new();
        for node in node
            .children()
            .filter(|node| node.tag_name().namespace() == Some(MODEL_NS))
        {
            let kind = node.tag_name().name();
            if kind == "unkLight" {
                return None;
            }
            if !matches!(kind, "ambientLight" | "dirLight" | "ptLight" | "spotLight") {
                continue;
            }
            match node.attribute("enabled") {
                Some("0" | "false") => continue,
                None | Some("1" | "true") => (),
                _ => return None,
            }
            let intensity = if matches!(kind, "ambientLight" | "dirLight") {
                "illuminance"
            } else {
                "intensity"
            };
            let color = scale(
                read_light_color(field(node, "clr")?)?,
                ratio(field(node, intensity)?)?.clamp(0.0, 1e6),
            );
            if kind == "ambientLight" {
                ambient = add(ambient, color);
                continue;
            }
            if lights.len() == MAX_LIGHTS {
                return None;
            }
            let position = point(node, "pos")?;
            let radius = || {
                number(node, "rad")
                    .filter(|r| *r >= 0.0)
                    .map(|r| r / EMU_PER_METER)
            };
            let kind = match kind {
                "dirLight" => LightKind::Directional(unit(sub(position, point(node, "lookAt")?))?),
                "ptLight" => LightKind::Point {
                    position,
                    radius: radius()?,
                },
                _ => LightKind::Spot {
                    position,
                    radius: radius()?,
                    direction: unit(sub(point(node, "lookAt")?, position))?,
                    cutoff: (angle(number(node, "spotAng")?) / 2.0).cos(),
                },
            };
            lights.push(Light { color, kind });
        }
        Some(Self {
            size: [frame.width, frame.height],
            transform,
            camera,
            ambient,
            lights,
        })
    }
}

fn read_light_color(node: Xml<'_, '_>) -> Option<Point> {
    let color = only_element(node)?;
    if color.children().any(|node| node.is_element()) {
        return None;
    }
    if super::is_element(color, super::DRAWING_NS, "scrgbClr") {
        let channel = |attribute| {
            let value = color.attribute(attribute)?;
            let value = match value.strip_suffix('%') {
                Some(v) => v.parse::<f64>().ok()? / 100.0,
                None => value.parse::<i32>().ok()? as f64 / 100_000.0,
            };
            (0.0..=1.0).contains(&value).then_some(value)
        };
        return Some([channel("r")?, channel("g")?, channel("b")?]);
    }
    if super::is_element(color, super::DRAWING_NS, "srgbClr") {
        let hex = color.attribute("val")?;
        if hex.len() == 6 && hex.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            let value = u32::from_str_radix(hex, 16).ok()?;
            return Some([16, 8, 0].map(|shift| raster::linear(((value >> shift) & 255) as u8)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use image::{codecs::png::PngEncoder, ImageEncoder, Rgba};
    use serde_json::json;

    use super::*;
    use crate::layout::{render_slide_layout_with_assets, LayoutParts};

    const PARTS: LayoutParts<'static> = LayoutParts {
        slide_layout: None,
        slide_master: None,
        theme: None,
        theme_overrides: &[],
    };

    fn triangle_parts() -> (serde_json::Value, Vec<u8>) {
        let document = json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["KHR_materials_unlit"],
            "buffers": [{ "byteLength": 40 }],
            "bufferViews": [
                { "buffer": 0, "byteLength": 36 },
                { "buffer": 0, "byteOffset": 36, "byteLength": 3 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 3,
                    "min": [-0.8,-0.8,0], "max": [0.8,0.8,0] },
                { "bufferView": 1, "componentType": 5121, "type": "SCALAR", "count": 3 }
            ],
            "meshes": [
                { "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1, "material": 0 }] },
                { "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1, "material": 1 }] }
            ],
            "materials": [
                { "extensions": {"KHR_materials_unlit": {}},
                    "pbrMetallicRoughness": { "baseColorFactor": [1,0,0,1] } },
                { "extensions": {"KHR_materials_unlit": {}},
                    "pbrMetallicRoughness": { "baseColorFactor": [0,1,0,1] } }
            ],
            "nodes": [
                { "mesh": 1, "translation": [0.0, 0.0, 0.5] },
                { "mesh": 0 },
                { "mesh": 0, "translation": [0.0, 0.0, 3.0] }
            ],
            "scene": 0,
            "scenes": [{ "nodes": [0,1,2] }]
        });
        let binary: Vec<_> = [-0.8f32, -0.8, 0.0, 0.8, -0.8, 0.0, 0.0, 0.8, 0.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .chain([0, 1, 2, 0])
            .collect();
        (document, binary)
    }

    fn glb(document: serde_json::Value, mut binary: Vec<u8>) -> Vec<u8> {
        let mut document = serde_json::to_vec(&document).unwrap();
        while document.len() % 4 != 0 {
            document.push(b' ');
        }
        while binary.len() % 4 != 0 {
            binary.push(0);
        }
        let mut glb = Vec::from(b"glTF");
        glb.extend(2u32.to_le_bytes());
        glb.extend((28 + document.len() as u32 + binary.len() as u32).to_le_bytes());
        glb.extend((document.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(document);
        glb.extend((binary.len() as u32).to_le_bytes());
        glb.extend(b"BIN\0");
        glb.extend(binary);
        glb
    }

    fn triangle_glb() -> Vec<u8> {
        let (document, binary) = triangle_parts();
        glb(document, binary)
    }

    fn accessor(
        document: &mut serde_json::Value,
        binary: &mut Vec<u8>,
        bytes: impl IntoIterator<Item = u8>,
        component: u32,
        count: usize,
        kind: &str,
        normalized: bool,
    ) -> usize {
        let view = buffer_view(document, binary, bytes);
        let accessors = document["accessors"].as_array_mut().unwrap();
        let index = accessors.len();
        accessors.push(json!({
            "bufferView": view, "componentType": component, "count": count,
            "type": kind, "normalized": normalized
        }));
        index
    }

    fn sparse_overlay(
        document: &mut serde_json::Value,
        binary: &mut Vec<u8>,
        accessor: usize,
        count: usize,
        indices: (u32, &[u8]),
        values: impl IntoIterator<Item = u8>,
    ) {
        let (component_type, index_bytes) = indices;
        let indices = buffer_view(
            document,
            binary,
            [0; 4].into_iter().chain(index_bytes.iter().copied()),
        );
        let values = buffer_view(document, binary, [0; 4].into_iter().chain(values));
        document["accessors"][accessor]["sparse"] = json!({
            "count": count,
            "indices": {"bufferView": indices, "byteOffset": 4, "componentType": component_type},
            "values": {"bufferView": values, "byteOffset": 4},
        });
    }

    fn buffer_view(
        document: &mut serde_json::Value,
        binary: &mut Vec<u8>,
        bytes: impl IntoIterator<Item = u8>,
    ) -> usize {
        while binary.len() % 4 != 0 {
            binary.push(0);
        }
        let offset = binary.len();
        binary.extend(bytes);
        document["buffers"][0]["byteLength"] = json!(binary.len());
        let views = document["bufferViews"].as_array_mut().unwrap();
        let index = views.len();
        views.push(
            json!({ "buffer": 0, "byteOffset": offset, "byteLength": binary.len() - offset }),
        );
        index
    }

    fn embedded_texture(
        document: &mut serde_json::Value,
        binary: &mut Vec<u8>,
        rgba: &[u8],
    ) -> usize {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                rgba,
                rgba.len() as u32 / 4,
                1,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let view = buffer_view(document, binary, png);
        let images = document
            .as_object_mut()
            .unwrap()
            .entry("images")
            .or_insert(json!([]))
            .as_array_mut()
            .unwrap();
        let index = images.len();
        images.push(json!({ "bufferView": view, "mimeType": "image/png" }));
        document
            .as_object_mut()
            .unwrap()
            .entry("textures")
            .or_insert(json!([]))
            .as_array_mut()
            .unwrap()
            .push(json!({ "source": index, "sampler": 0 }));
        document["samplers"] = json!([{ "magFilter": 9728, "wrapS": 33071, "wrapT": 33071 }]);
        index
    }

    fn plain_scene() -> Scene {
        let xml = slide(false, false);
        let document = roxmltree::Document::parse(&xml).unwrap();
        let model = document
            .descendants()
            .find(|node| node.has_tag_name((MODEL_NS, "model3d")))
            .unwrap();
        Scene::read(
            model,
            Frame {
                width: 100.0,
                height: 100.0,
                matrix: super::super::Matrix::IDENTITY,
            },
        )
        .unwrap()
    }

    fn draw_glb(document: serde_json::Value, binary: Vec<u8>, scene: &Scene) -> RgbaImage {
        let model = gltf::load(&glb(document, binary), scene.transform, None).unwrap();
        raster::draw(scene, &model).unwrap().unwrap()
    }

    fn slide(hidden: bool, linked: bool) -> String {
        let hidden = u8::from(hidden);
        let link = if linked { r#"r:link="Remote""# } else { "" };
        format!(
            r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
              xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
              xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
              xmlns:mc="{MC_NS}" xmlns:m="{MODEL_NS}">
            <p:cSld><p:spTree><mc:AlternateContent><mc:Choice Requires="m">
              <p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="9" name="mesh" hidden="{hidden}"/></p:nvGraphicFramePr>
              <p:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="952500"/></p:xfrm>
              <a:graphic><a:graphicData uri="{MODEL_NS}"><m:model3d r:embed="GLB" {link}>
                <m:spPr/><m:camera><m:pos x="0" y="0" z="72000000"/><m:up dx="0" dy="36000000" dz="0"/>
                  <m:lookAt x="0" y="0" z="0"/><m:orthographic><m:sz n="1" d="2"/></m:orthographic></m:camera>
                <m:trans/><m:raster rName="Office3DRenderer" rVer="1"><m:blip r:embed="Saved"/></m:raster>
                <m:objViewport viewportSz="952500"/>
              </m:model3d></a:graphicData></a:graphic></p:graphicFrame></mc:Choice>
              <mc:Fallback><p:pic><p:nvPicPr><p:cNvPr id="10" name="DO-NOT-RENDER-FALLBACK"/></p:nvPicPr></p:pic></mc:Fallback>
            </mc:AlternateContent></p:spTree></p:cSld></p:sld>"#
        )
    }

    fn embedded_image(svg: &str, kind: &str) -> RgbaImage {
        let parsed = roxmltree::Document::parse(svg).unwrap();
        let encoded = parsed
            .descendants()
            .find(|node| node.attribute("data-docredock-kind") == Some(kind))
            .and_then(|node| node.attribute("href"))
            .and_then(|uri| uri.strip_prefix("data:image/png;base64,"))
            .expect("embedded image");
        image::load_from_memory(&STANDARD.decode(encoded).unwrap())
            .unwrap()
            .to_rgba8()
    }

    #[test]
    fn model3d_renders_indexed_depth_and_clips_behind_camera() {
        let mut calls = 0;
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| {
                calls += 1;
                match request {
                    AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(triangle_glb()))),
                    _ => panic!("unexpected asset request"),
                }
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        let pixels = embedded_image(&svg, "model3d");
        assert_eq!(pixels.get_pixel(50, 50).0, [0, 255, 0, 255]);
        assert_eq!(pixels.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert!(!svg.contains("DO-NOT-RENDER-FALLBACK"));
    }

    #[test]
    fn model3d_blends_per_pixel_with_opaque_depth_and_no_triangle_seam() {
        let (mut document, mut binary) = triangle_parts();
        let unlit = |rgba: [f64; 4], mode: &str| {
            json!({
                "extensions": {"KHR_materials_unlit":{}}, "alphaMode": mode,
                "pbrMetallicRoughness": { "baseColorFactor": rgba }
            })
        };
        document["materials"] = json!([
            unlit([1.0, 0.0, 0.0, 1.0], "OPAQUE"),
            unlit([0.0, 1.0, 0.0, 0.5], "BLEND"),
            unlit([0.0, 0.0, 1.0, 0.5], "BLEND"),
            unlit([1.0, 1.0, 1.0, 0.9], "BLEND")
        ]);
        document["meshes"] = json!((0..4)
            .map(|material| json!({
                "primitives": [{"attributes":{"POSITION":0}, "indices":1, "material":material}]
            }))
            .collect::<Vec<_>>());
        document["nodes"] = json!([
            {"mesh":1, "translation":[0.0,0.0,0.6]},
            {"mesh":0, "translation":[-0.35,0.0,0.25], "scale":[0.45,1.0,1.0]},
            {"mesh":2, "translation":[0.0,0.0,0.5]},
            {"mesh":3, "translation":[-0.35,0.0,0.0], "scale":[0.45,1.0,1.0]}
        ]);
        document["scenes"][0]["nodes"] = json!([0, 1, 2, 3]);
        let scene = plain_scene();
        let pixels = draw_glb(document.clone(), binary.clone(), &scene);
        assert_eq!(pixels.get_pixel(39, 59), &Rgba([137, 188, 137, 255]));
        assert_eq!(pixels.get_pixel(55, 59), &Rgba([0, 213, 156, 191]));
        document["scenes"][0]["nodes"] = json!([3, 2, 1, 0]);
        assert_eq!(draw_glb(document.clone(), binary.clone(), &scene), pixels);

        let positions = accessor(
            &mut document,
            &mut binary,
            [
                -0.8_f32, -0.8, 0.0, 0.8, -0.8, 0.0, 0.8, 0.8, 0.0, -0.8, 0.8, 0.0,
            ]
            .into_iter()
            .flat_map(f32::to_le_bytes),
            5126,
            4,
            "VEC3",
            false,
        );
        let indices = accessor(
            &mut document,
            &mut binary,
            [0, 1, 2, 0, 2, 3],
            5121,
            6,
            "SCALAR",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["POSITION"] = json!(positions);
        document["meshes"][1]["primitives"][0]["indices"] = json!(indices);
        document["scenes"][0]["nodes"] = json!([0]);
        let pixels = draw_glb(document, binary, &scene);
        for (x, y) in [(49, 50), (50, 49), (50, 50), (49, 49)] {
            assert_eq!(pixels.get_pixel(x, y), &Rgba([0, 255, 0, 128]));
        }
    }

    #[test]
    fn model3d_sorts_intersecting_transparent_faces_at_each_pixel() {
        let (mut document, mut binary) = triangle_parts();
        for (mesh, z) in [(0, 0.6_f32), (1, -0.6_f32)] {
            let positions = accessor(
                &mut document,
                &mut binary,
                [-0.8_f32, -0.8, -z, 0.8, -0.8, z, 0.0, 0.8, 0.0]
                    .into_iter()
                    .flat_map(f32::to_le_bytes),
                5126,
                3,
                "VEC3",
                false,
            );
            document["meshes"][mesh]["primitives"][0]["attributes"]["POSITION"] = json!(positions);
            document["materials"][mesh]["alphaMode"] = json!("BLEND");
            document["materials"][mesh]["pbrMetallicRoughness"]["baseColorFactor"][3] = json!(0.5);
        }
        document["nodes"] = json!([{"mesh":0}, {"mesh":1}]);
        document["scenes"][0]["nodes"] = json!([0, 1]);
        let pixels = draw_glb(document, binary, &plain_scene());
        assert_eq!(pixels.get_pixel(39, 59), &Rgba([156, 213, 0, 191]));
        assert_eq!(pixels.get_pixel(59, 59), &Rgba([213, 156, 0, 191]));
    }

    #[test]
    fn model3d_selects_min_and_mag_filters_using_texture_footprint() {
        let (mut document, mut binary) = triangle_parts();
        let texture = embedded_texture(
            &mut document,
            &mut binary,
            &[255, 0, 0, 255, 0, 255, 0, 255],
        );
        document["samplers"][0]["minFilter"] = json!(9729);
        document["samplers"][0]["magFilter"] = json!(9728);
        document["scenes"][0]["nodes"] = json!([0]);
        document["materials"][1]["pbrMetallicRoughness"] =
            json!({"baseColorTexture":{"index":texture}});
        let run = |u: [f32; 3]| {
            let mut document = document.clone();
            let mut binary = binary.clone();
            let coordinates = accessor(
                &mut document,
                &mut binary,
                u.into_iter()
                    .flat_map(|u| [u, 0.5_f32])
                    .flat_map(f32::to_le_bytes),
                5126,
                3,
                "VEC2",
                false,
            );
            document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
            draw_glb(document, binary, &plain_scene())
                .get_pixel(50, 50)
                .0
        };
        assert_eq!(run([0.49; 3]), [255, 0, 0, 255]);
        let reduced = run([-40.01, 39.99, -0.01]);
        assert!(reduced[0] > 100 && reduced[1] > 100);
        assert_eq!(reduced[2..], [0, 255]);
    }

    #[test]
    fn model3d_uses_office_poster_clip_and_deforms_skinned_mesh() {
        check_model3d_poster_and_playback(2.0, 32);
    }

    #[test]
    fn model3d_keeps_long_clip_duration_when_limiting_frame_count() {
        check_model3d_poster_and_playback(24.0, 64);
    }

    fn check_model3d_poster_and_playback(seconds: f32, expected_frames: usize) {
        let (mut document, mut binary) = triangle_parts();
        let joints = accessor(
            &mut document,
            &mut binary,
            [0, 1, 0, 0].repeat(3),
            5121,
            3,
            "VEC4",
            false,
        );
        let weights = accessor(
            &mut document,
            &mut binary,
            [128, 127, 0, 0].repeat(3),
            5121,
            3,
            "VEC4",
            true,
        );
        let inverses = accessor(
            &mut document,
            &mut binary,
            [0.4_f32, 0.6].into_iter().flat_map(|x| {
                [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -x, 0.0, 0.0, 1.0,
                ]
                .into_iter()
                .flat_map(f32::to_le_bytes)
            }),
            5126,
            2,
            "MAT4",
            false,
        );
        let times = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, seconds].into_iter().flat_map(f32::to_le_bytes),
            5126,
            2,
            "SCALAR",
            false,
        );
        let identity = accessor(
            &mut document,
            &mut binary,
            [0.0_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            2,
            "VEC3",
            false,
        );
        let motion = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 0.0, 2.0, 0.0, 0.0]
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            2,
            "VEC3",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["JOINTS_0"] = json!(joints);
        document["meshes"][1]["primitives"][0]["attributes"]["WEIGHTS_0"] = json!(weights);
        document["nodes"] = json!([
            {"mesh":1, "skin":0, "translation":[4.0,0.0,0.0]},
            {"children":[2,3], "translation":[0.4,0.0,0.0]},
            {},
            {"translation":[0.2,0.0,0.0]}
        ]);
        document["skins"] = json!([{"joints":[2,3], "inverseBindMatrices":inverses}]);
        document["scenes"][0]["nodes"] = json!([0, 1]);
        let clip = |output| {
            json!({
                "channels":[{"sampler":0, "target":{"node":2,"path":"translation"}}],
                "samplers":[{"input":times,"output":output,"interpolation":"LINEAR"}]
            })
        };
        document["animations"] = json!([clip(identity), clip(motion), {
            "samplers":[{"input":times,"output":motion}],
            "channels":[{"sampler":0,"target":{"path":"pointer","extensions":{
                "KHR_animation_pointer":{"pointer":"/nodes/2/translation"}
            }}}]
        }]);
        let bytes = glb(document, binary);
        let model_slide = |clip, progress| {
            let mut xml = slide(false, false).replace(
                "Requires=\"m\"",
                &format!(r#"xmlns:anim="{ANIMATION_NS}" Requires="m anim""#),
            );
            xml = xml.replace("<m:objViewport", &format!(
                r#"<m:extLst><a:ext uri="{{animation-poster}}"><anim:posterFrame animId="{clip}" frame="{progress}"/></a:ext></m:extLst><m:objViewport"#
            ));
            xml
        };
        let run = |clip, progress| {
            let xml = model_slide(clip, progress);
            render_slide_layout_with_assets(&xml, 952500, 952500, PARTS, |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(bytes.clone()))),
                AssetRequest::Picture { .. } => Ok(None),
                _ => panic!("unexpected asset request"),
            })
            .unwrap()
        };
        let rest = embedded_image(&run(0, "50000"), "model3d");
        let mid = embedded_image(&run(1, "50%"), "model3d");
        assert_eq!(rest.get_pixel(30, 65), &Rgba([0, 255, 0, 255]));
        assert_eq!(mid.get_pixel(30, 65), &Rgba([0; 4]));
        assert_eq!(rest.get_pixel(80, 65), &Rgba([0; 4]));
        assert_eq!(mid.get_pixel(80, 65), &Rgba([0, 255, 0, 255]));
        assert!(run(2, "50%").contains("no supported mesh or saved preview"));
        assert!(run(3, "50%").contains("no supported mesh or saved preview"));

        use std::io::Write;
        const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
        const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("animated-model.pptx");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&source).unwrap());
        for (name, content) in [
            (
                "ppt/presentation.xml",
                format!(
                    r#"<p:presentation xmlns:p="{P}" xmlns:r="{R}"><p:sldSz cx="952500" cy="952500"/><p:sldIdLst><p:sldId id="256" r:id="slide"/></p:sldIdLst></p:presentation>"#
                ),
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                format!(
                    r#"<Relationships xmlns="{PKG}"><Relationship Id="slide" Type="{R}/slide" Target="slides/slide1.xml"/></Relationships>"#
                ),
            ),
            (
                "ppt/slides/_rels/slide1.xml.rels",
                format!(
                    r#"<Relationships xmlns="{PKG}"><Relationship Id="GLB" Type="http://schemas.microsoft.com/office/2017/06/relationships/model3d" Target="../media/model.glb"/></Relationships>"#
                ),
            ),
            ("ppt/slides/slide1.xml", model_slide(1, "50%")),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer
            .start_file(
                "ppt/media/model.glb",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.write_all(&bytes).unwrap();
        writer.finish().unwrap();
        let export = |animate| {
            let (_, html, _, _) = crate::html::render_html_with_model_playback(
                &source,
                false,
                crate::html::Layout::Auto,
                &[],
                crate::ReadOptions::default(),
                animate,
            )
            .unwrap();
            let encoded = html
                .split_once("data:image/svg+xml;base64,")
                .unwrap()
                .1
                .split_once('"')
                .unwrap()
                .0;
            String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap()
        };
        let animated = export(true);
        let svg = roxmltree::Document::parse(&animated).unwrap();
        let frames: Vec<_> = svg
            .descendants()
            .filter(|node| node.attribute("data-docredock-kind") == Some("model3d-frame"))
            .collect();
        assert_eq!(frames.len(), expected_frames);
        let duration_ms = f64::from(seconds) * 1000.0;
        let duration = format!("{duration_ms:.6}ms");
        for (index, x, begin_ms) in [(0, 30, 0.0), (expected_frames / 2, 80, duration_ms / 2.0)] {
            let frame = frames[index];
            let keyframes = frame
                .parent_element()
                .unwrap()
                .first_element_child()
                .unwrap();
            let begin = format!("{begin_ms:.6}ms");
            assert_eq!(keyframes.attribute("begin"), Some(begin.as_str()));
            assert_eq!(keyframes.attribute("dur"), Some(duration.as_str()));
            assert_eq!(keyframes.attribute("repeatCount"), Some("indefinite"));
            let encoded = frame
                .attribute("href")
                .unwrap()
                .strip_prefix("data:image/png;base64,")
                .unwrap();
            let pixels = image::load_from_memory(&STANDARD.decode(encoded).unwrap())
                .unwrap()
                .to_rgba8();
            assert_eq!(pixels.get_pixel(x, 65), &Rgba([0, 255, 0, 255]));
            assert_eq!(pixels.get_pixel(110 - x, 65), &Rgba([0; 4]));
        }
        assert!(animated.contains("prefers-reduced-motion"));
        assert_eq!(embedded_image(&animated, "model3d"), mid);
        let poster = export(false);
        assert!(!poster.contains("model3d-playback"));
        assert_eq!(embedded_image(&poster, "model3d"), mid);
    }

    fn morph_triangle_parts() -> (serde_json::Value, Vec<u8>) {
        let (mut document, mut binary) = triangle_parts();
        let mut add_vec3 = |v: [f32; 3]| {
            accessor(
                &mut document,
                &mut binary,
                v.repeat(3).into_iter().flat_map(f32::to_le_bytes),
                5126,
                3,
                "VEC3",
                false,
            )
        };
        let x = add_vec3([1.0, 0.0, 0.0]);
        let y = add_vec3([0.0, 1.0, 0.0]);
        let normal = add_vec3([0.0, 0.0, 1.0]);
        document["accessors"][x]["min"] = json!([1, 0, 0]);
        document["accessors"][x]["max"] = json!([1, 0, 0]);
        document["accessors"][y]["min"] = json!([0, 1, 0]);
        document["accessors"][y]["max"] = json!([0, 1, 0]);
        document["meshes"][1]["weights"] = json!([0.5, 0.25]);
        let primitive = &mut document["meshes"][1]["primitives"][0];
        primitive["attributes"]["NORMAL"] = json!(normal);
        primitive["targets"] = json!([{"POSITION":x,"NORMAL":y}, {"POSITION":y}]);
        document["nodes"][0] = json!({"mesh":1,"scale":[2,1,1]});
        document["scenes"][0]["nodes"] = json!([0]);
        (document, binary)
    }

    #[test]
    fn model3d_morph_weights_use_mesh_defaults_then_node_overrides() {
        let (mut document, mut binary) = morph_triangle_parts();
        let tangent = accessor(
            &mut document,
            &mut binary,
            [1.0_f32, 0.0, 0.0, -1.0]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC4",
            false,
        );
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0, 0.0, 0.5, 1.0]
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        let normal_texture = embedded_texture(&mut document, &mut binary, &[128, 128, 255, 255]);
        document["materials"][1] = json!({"normalTexture":{"index":normal_texture}});
        let primitive = &mut document["meshes"][1]["primitives"][0];
        primitive["attributes"]["TANGENT"] = json!(tangent);
        primitive["attributes"]["TEXCOORD_0"] = json!(coordinates);
        primitive["targets"][0]["TANGENT"] = primitive["targets"][0]["NORMAL"].clone();
        let at_vertex = |doc| {
            let model = gltf::load(&glb(doc, binary.clone()), Transform::IDENTITY, None).unwrap();
            let vertex = &model.triangles[0].vertices[0];
            (
                vertex.point,
                vertex.normal.unwrap(),
                vertex.tangent.unwrap(),
            )
        };
        let (point, normal, tangent) = at_vertex(document.clone());
        assert!(
            (point[0] - (-0.6)).abs() < 1e-6 && (point[1] - (-0.55)).abs() < 1e-6,
            "{point:?}"
        );
        assert!((normal[1] / normal[2] - 0.5).abs() < 1e-6, "{normal:?}");
        assert!((tangent[1] / tangent[0] - 0.25).abs() < 1e-6, "{tangent:?}");
        assert_eq!(tangent[3], -1.0);
        document["nodes"][0]["weights"] = json!([-1.0, 2.0]);
        let (point, _, _) = at_vertex(document.clone());
        assert!(
            (point[0] - (-3.6)).abs() < 1e-6 && (point[1] - 1.2).abs() < 1e-6,
            "{point:?}"
        );
        document["nodes"][0]
            .as_object_mut()
            .unwrap()
            .remove("weights");
        document["meshes"][1]
            .as_object_mut()
            .unwrap()
            .remove("weights");
        let (point, _, _) = at_vertex(document);
        assert!(
            (point[0] - (-1.6)).abs() < 1e-6 && (point[1] - (-0.8)).abs() < 1e-6,
            "{point:?}"
        );
    }

    #[test]
    fn model3d_morphs_texture_coordinates_and_vertex_color() {
        let (mut document, mut binary) = morph_triangle_parts();
        let mut floats = |values: &[f32], kind| {
            accessor(
                &mut document,
                &mut binary,
                values.repeat(3).into_iter().flat_map(f32::to_le_bytes),
                5126,
                3,
                kind,
                false,
            )
        };
        let uv = floats(&[0.125, 0.25], "VEC2");
        let color = floats(&[0.25, 0.5, 0.75, 0.5], "VEC4");
        let uv_second = floats(&[-0.25, 0.5], "VEC2");
        let color_second = floats(&[-0.75, 1.5, 1.0, -0.5], "VEC4");
        let uv_sparse = accessor(&mut document, &mut binary, [0; 6], 5120, 3, "VEC2", true);
        document["accessors"][uv_sparse]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        sparse_overlay(
            &mut document,
            &mut binary,
            uv_sparse,
            1,
            (5121, &[0]),
            [128, 127],
        );
        let color_rgb = accessor(
            &mut document,
            &mut binary,
            [32767_i16, -32768, 0, 0]
                .repeat(3)
                .into_iter()
                .flat_map(i16::to_le_bytes),
            5122,
            3,
            "VEC3",
            true,
        );
        let color_view = document["accessors"][color_rgb]["bufferView"]
            .as_u64()
            .unwrap() as usize;
        document["bufferViews"][color_view]["byteStride"] = json!(8);
        let texture = embedded_texture(
            &mut document,
            &mut binary,
            &[255, 128, 32, 255, 32, 128, 255, 255],
        );
        document["materials"][1] = json!({
            "extensions":{"KHR_materials_unlit":{}},
            "pbrMetallicRoughness":{"baseColorTexture":{
                "index":texture,
                "extensions":{"KHR_texture_transform":{"texCoord":1,"offset":[0.25,0.5],"scale":[2,0.5]}}
            }}
        });
        let primitive = &mut document["meshes"][1]["primitives"][0];
        primitive["attributes"]["TEXCOORD_0"] = json!(uv);
        primitive["attributes"]["TEXCOORD_1"] = json!(uv);
        primitive["attributes"]["COLOR_0"] = json!(color);
        primitive["targets"] = json!([
            {"TEXCOORD_1":uv_sparse,"COLOR_0":color_rgb},
            {"TEXCOORD_1":uv_second,"COLOR_0":color_second}
        ]);
        let load = |doc| gltf::load(&glb(doc, binary.clone()), Transform::IDENTITY, None);
        let preview = |doc| {
            let bytes = glb(doc, binary.clone());
            let svg = render_slide_layout_with_assets(
                &slide(false, false),
                952500,
                952500,
                PARTS,
                |request| match request {
                    AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(bytes.clone()))),
                    _ => Ok(None),
                },
            )
            .unwrap();
            embedded_image(&svg, "model3d")
        };
        document["nodes"][0]["weights"] = json!([1, 0.5]);
        let model = load(document.clone()).unwrap();
        let [first, second, _] = model.triangles[0].vertices;
        assert_eq!(first.uv[BASE_COLOR], [-1.75, 1.25]);
        assert_eq!(second.uv[BASE_COLOR], [0.25, 0.75]);
        assert_eq!(first.tint, [0.875, 0.25, 1.0, 0.25]);
        let morphed = preview(document.clone());

        document["nodes"][0]["weights"] = json!([0, 0]);
        let model = load(document.clone()).unwrap();
        let first = model.triangles[0].vertices[0];
        assert_eq!(first.uv[BASE_COLOR], [0.5, 0.625]);
        assert_eq!(first.tint, [0.25, 0.5, 0.75, 0.5]);
        assert_ne!(morphed.as_raw(), preview(document.clone()).as_raw());

        let mut missing_base = document.clone();
        missing_base["meshes"][1]["primitives"][0]["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("TEXCOORD_1");
        assert!(load(missing_base).is_none());
        let mut signed_base = document.clone();
        signed_base["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_1"] = json!(uv_sparse);
        assert!(load(signed_base).is_none());
        let mut wrong_count = document.clone();
        wrong_count["accessors"][uv_sparse]["count"] = json!(2);
        assert!(load(wrong_count).is_none());
        let mut many_sets = document.clone();
        let primitive = &mut many_sets["meshes"][1]["primitives"][0];
        for index in 2..=16 {
            let key = format!("TEXCOORD_{index}");
            primitive["attributes"][&key] = json!(uv);
            primitive["targets"][0][&key] = json!(uv_second);
        }
        assert!(load(many_sets).is_none());
        let mut unaligned = document.clone();
        unaligned["bufferViews"][color_view]
            .as_object_mut()
            .unwrap()
            .remove("byteStride");
        assert!(load(unaligned).is_none());
        document["accessors"][color_rgb]["normalized"] = json!(false);
        assert!(load(document).is_none());
    }

    #[test]
    fn model3d_quantized_mesh_and_morphs_use_authored_transforms() {
        let (mut document, mut binary) = triangle_parts();
        let mut bytes = |values: &[u8], kind, normalized| {
            let id = accessor(
                &mut document,
                &mut binary,
                values.iter().copied(),
                5120,
                3,
                kind,
                normalized,
            );
            let view = document["accessors"][id]["bufferView"].as_u64().unwrap() as usize;
            document["bufferViews"][view]["byteStride"] = json!(4);
            id
        };
        let position = bytes(&[252, 252, 0, 0, 4, 252, 0, 0, 0, 4, 0, 0], "VEC3", false);
        let normal = bytes(&[0, 0, 127, 0].repeat(3), "VEC3", true);
        let tangent = bytes(&[127, 0, 0, 128].repeat(3), "VEC4", true);
        let uv = bytes(&[254, 4, 0, 0].repeat(3), "VEC2", false);
        let uv_delta = bytes(&[2, 254, 0, 0].repeat(3), "VEC2", false);
        let normal_delta = bytes(&[0, 127, 0, 0].repeat(3), "VEC3", true);
        let position_delta = accessor(&mut document, &mut binary, [0; 18], 5122, 3, "VEC3", false);
        document["accessors"][position_delta]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        sparse_overlay(
            &mut document,
            &mut binary,
            position_delta,
            1,
            (5121, &[0]),
            [-2_i16, 0, 0].into_iter().flat_map(i16::to_le_bytes),
        );
        document["accessors"][position]["min"] = json!([-4, -4, 0]);
        document["accessors"][position]["max"] = json!([4, 4, 0]);
        document["accessors"][position_delta]["min"] = json!([-2, 0, 0]);
        document["accessors"][position_delta]["max"] = json!([0, 0, 0]);
        let texture = embedded_texture(&mut document, &mut binary, &[128, 128, 255, 255]);
        document["materials"][1] = json!({
            "normalTexture":{"index":texture,"extensions":{
                "KHR_texture_transform":{"offset":[0.5,0.5],"scale":[0.25,0.125]}
            }}
        });
        document["extensionsUsed"] = json!([
            "KHR_materials_unlit",
            "KHR_texture_transform",
            "KHR_mesh_quantization"
        ]);
        document["extensionsRequired"] = json!(["KHR_mesh_quantization"]);
        document["nodes"][0] =
            json!({"mesh":1,"scale":[0.25,0.25,0.25],"translation":[0.5,0.25,0]});
        document["scenes"][0]["nodes"] = json!([0]);
        document["meshes"][1]["weights"] = json!([0.5]);
        let primitive = &mut document["meshes"][1]["primitives"][0];
        primitive["attributes"] =
            json!({"POSITION":position,"NORMAL":normal,"TANGENT":tangent,"TEXCOORD_0":uv});
        primitive["targets"] =
            json!([{"POSITION":position_delta,"NORMAL":normal_delta,"TEXCOORD_0":uv_delta}]);

        let load = |doc| gltf::load(&glb(doc, binary.clone()), Transform::IDENTITY, None);
        let model = load(document.clone()).unwrap();
        let [first, second, _] = model.triangles[0].vertices;
        assert_eq!(first.point, [-0.75, -0.75, 0.0]);
        assert_eq!(second.point, [1.5, -0.75, 0.0]);
        assert_eq!(first.uv[NORMAL], [0.25, 0.875]);
        let normal_vector = first.normal.unwrap();
        assert!((normal_vector[1] / normal_vector[2] - 0.5).abs() < 1e-12);
        assert_eq!(first.tangent, Some([1.0, 0.0, 0.0, -1.0]));

        let glb_bytes = glb(document.clone(), binary.clone());
        let preview = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(glb_bytes.clone()))),
                _ => Ok(None),
            },
        )
        .unwrap();
        assert_eq!(
            embedded_image(&preview, "model3d").get_pixel(50, 50).0[3],
            255
        );

        let mut undeclared = document.clone();
        undeclared["extensionsRequired"] = json!([]);
        assert!(load(undeclared).is_none());
        let mut not_used = document.clone();
        not_used["extensionsUsed"] = json!(["KHR_texture_transform"]);
        assert!(load(not_used).is_none());
        let mut unnormalized = document.clone();
        unnormalized["accessors"][normal]["normalized"] = json!(false);
        assert!(load(unnormalized).is_none());
        let mut unsigned_delta = document.clone();
        unsigned_delta["accessors"][position_delta]["componentType"] = json!(5123);
        assert!(load(unsigned_delta).is_none());
        let view = document["accessors"][position]["bufferView"]
            .as_u64()
            .unwrap() as usize;
        document["bufferViews"][view]
            .as_object_mut()
            .unwrap()
            .remove("byteStride");
        assert!(load(document).is_none());
    }

    #[test]
    fn model3d_morph_weight_channel_changes_the_office_poster() {
        let (mut document, mut binary) = morph_triangle_parts();
        let time = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 2.0].into_iter().flat_map(f32::to_le_bytes),
            5126,
            2,
            "SCALAR",
            false,
        );
        document["accessors"][time]["min"] = json!([0]);
        document["accessors"][time]["max"] = json!([2]);
        let weight = accessor(
            &mut document,
            &mut binary,
            [0, 0, 127, 128],
            5120,
            4,
            "SCALAR",
            true,
        );
        document["nodes"][0] = json!({"mesh":1, "weights":[-1,2]});
        document["animations"] = json!([{
            "samplers":[{"input":time,"output":weight}],
            "channels":[{"sampler":0,"target":{"node":0,"path":"weights"}}]
        }]);
        let bytes = glb(document.clone(), binary.clone());
        let model = gltf::load(
            &bytes,
            Transform::IDENTITY,
            Some(PosterFrame {
                clip: 0,
                progress: 0.5,
            }),
        )
        .unwrap();
        let point = model.triangles[0].vertices[0].point;
        assert!(
            (point[0] - (-0.3)).abs() < 1e-6 && (point[1] - (-1.3)).abs() < 1e-6,
            "{point:?}"
        );
        let render = |bytes: &[u8], frame| {
            let xml = slide(false, false).replace(
                "Requires=\"m\"",
                &format!(r#"xmlns:anim="{ANIMATION_NS}" Requires="m anim""#),
            ).replace(
                "<m:objViewport",
                &format!(r#"<m:extLst><a:ext uri="{{animation-poster}}"><anim:posterFrame animId="0" frame="{frame}"/></a:ext></m:extLst><m:objViewport"#),
            );
            let html =
                render_slide_layout_with_assets(
                    &xml,
                    952500,
                    952500,
                    PARTS,
                    |request| match request {
                        AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(bytes.to_vec()))),
                        _ => Ok(None),
                    },
                )
                .unwrap();
            embedded_image(&html, "model3d")
        };
        let rest = render(&bytes, "0%");
        let half = render(&bytes, "50%");
        assert_ne!(rest.as_raw(), half.as_raw());
        let mut sparse = document.clone();
        let mut sparse_binary = binary.clone();
        sparse["accessors"][weight]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        sparse_overlay(
            &mut sparse,
            &mut sparse_binary,
            weight,
            3,
            (5121, &[1, 2, 3]),
            [0, 127, 128],
        );
        let sparse = glb(sparse, sparse_binary);
        assert_eq!(render(&sparse, "0%").as_raw(), rest.as_raw());
        assert_eq!(render(&sparse, "50%").as_raw(), half.as_raw());
        document["accessors"][weight]["normalized"] = json!(false);
        assert!(gltf::load(
            &glb(document, binary),
            Transform::IDENTITY,
            Some(PosterFrame {
                clip: 0,
                progress: 0.5
            })
        )
        .is_none());
    }

    #[test]
    fn model3d_rejects_inconsistent_morph_targets() {
        let (document, binary) = morph_triangle_parts();
        let load = |doc| gltf::load(&glb(doc, binary.clone()), Transform::IDENTITY, None);
        let mut inconsistent = document.clone();
        let mut second = inconsistent["meshes"][1]["primitives"][0].clone();
        second["targets"].as_array_mut().unwrap().pop();
        inconsistent["meshes"][1]["primitives"]
            .as_array_mut()
            .unwrap()
            .push(second);
        assert!(load(inconsistent).is_none());
        let mut missing_base = document.clone();
        missing_base["meshes"][1]["primitives"][0]["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("NORMAL");
        assert!(load(missing_base).is_none());
        let mut wrong_count = document.clone();
        wrong_count["nodes"][0]["weights"] = json!([1.0]);
        assert!(load(wrong_count).is_none());
        let mut wrong_type = document;
        wrong_type["meshes"][1]["primitives"][0]["targets"][0]["POSITION"] = json!(1);
        assert!(load(wrong_type).is_none());
    }

    #[test]
    fn model3d_sparse_morph_data_overrides_dense_and_zero_based_accessors() {
        let (mut document, mut binary) = morph_triangle_parts();
        let target = document["meshes"][1]["primitives"][0]["targets"][0]["POSITION"]
            .as_u64()
            .unwrap() as usize;
        document["accessors"][target]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        document["accessors"][target]["min"] = json!([0, 0, 0]);
        document["accessors"][target]["max"] = json!([3, 0, 0]);
        sparse_overlay(
            &mut document,
            &mut binary,
            target,
            1,
            (5123, &[1, 0]),
            [3.0_f32, 0.0, 0.0].into_iter().flat_map(f32::to_le_bytes),
        );
        sparse_overlay(
            &mut document,
            &mut binary,
            0,
            1,
            (5125, &[2, 0, 0, 0]),
            [0.25_f32, 0.8, 0.0].into_iter().flat_map(f32::to_le_bytes),
        );
        document["accessors"][1]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        sparse_overlay(&mut document, &mut binary, 1, 2, (5121, &[1, 2]), [1, 2]);
        let bytes = glb(document, binary);
        let model = gltf::load(&bytes, Transform::IDENTITY, None).unwrap();
        let [first, second, third] = &model.triangles[0].vertices;
        assert!((first.point[0] - (-1.6)).abs() < 1e-6);
        assert!((second.point[0] - 4.6).abs() < 1e-6);
        assert!((third.point[0] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn model3d_refuses_malformed_sparse_accessor_views() {
        let (mut document, mut binary) = morph_triangle_parts();
        let target = document["meshes"][1]["primitives"][0]["targets"][0]["POSITION"]
            .as_u64()
            .unwrap() as usize;
        document["accessors"][target]
            .as_object_mut()
            .unwrap()
            .remove("bufferView");
        sparse_overlay(
            &mut document,
            &mut binary,
            target,
            1,
            (5123, &[0, 0]),
            [3.0_f32, 0.0, 0.0].into_iter().flat_map(f32::to_le_bytes),
        );
        let values = document["accessors"][target]["sparse"]["values"]["bufferView"]
            .as_u64()
            .unwrap() as usize;
        let indices = document["accessors"][target]["sparse"]["indices"]["bufferView"]
            .as_u64()
            .unwrap() as usize;
        for variant in 0..12 {
            let mut broken = document.clone();
            match variant {
                0 => broken["accessors"][target]["sparse"]["indices"]["byteOffset"] = json!(3),
                1 => broken["bufferViews"][values]["byteLength"] = json!(15),
                2 => broken["bufferViews"][indices]["target"] = json!(34962),
                3 => broken["bufferViews"][values]["byteStride"] = json!(12),
                4 => broken["accessors"][target]["byteOffset"] = json!(0),
                5 => broken["accessors"][target]["sparse"]["count"] = json!(4),
                6 => broken["accessors"][target]["sparse"]["values"]["byteOffset"] = json!(1),
                7 => broken["accessors"][target]["bufferView"] = serde_json::Value::Null,
                8 => broken["accessors"][target]["byteOffset"] = serde_json::Value::Null,
                9 => broken["bufferViews"][indices]["target"] = serde_json::Value::Null,
                10 => broken["bufferViews"][values]["byteStride"] = serde_json::Value::Null,
                _ => broken["accessors"][target]["sparse"] = serde_json::Value::Null,
            }
            assert!(
                gltf::load(&glb(broken, binary.clone()), Transform::IDENTITY, None).is_none(),
                "variant {variant}"
            );
        }
    }

    #[test]
    fn model3d_uses_linear_material_maps_and_office_specular_glossiness() {
        let (mut document, mut binary) = triangle_parts();
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0, 0.0, 0.5, 1.0]
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        let empty_coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_1"] =
            json!(empty_coordinates);
        document["scenes"][0]["nodes"] = json!([0]);
        let pbr = embedded_texture(
            &mut document,
            &mut binary,
            &[53, 200, 245, 255, 53, 64, 128, 255],
        );
        let normal = embedded_texture(&mut document, &mut binary, &[255, 128, 180, 255]);
        let occlusion = embedded_texture(&mut document, &mut binary, &[0, 255, 255, 255]);
        let emission = embedded_texture(&mut document, &mut binary, &[128, 0, 0, 0]);
        let spec = embedded_texture(&mut document, &mut binary, &[128, 128, 128, 128]);
        let prototype = document.clone();
        let pixel = |material, scene: &Scene| {
            let mut document = prototype.clone();
            document["materials"][1] = material;
            draw_glb(document, binary.clone(), scene)
                .get_pixel(50, 50)
                .0
        };
        let mut scene = plain_scene();
        scene.ambient = [0.6; 3];
        scene.lights.push(Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [0.25; 3],
        });
        let map = pixel(
            json!({ "pbrMetallicRoughness": {
                "baseColorFactor":[0.35,0.7,0.9,1.0],
                "metallicRoughnessTexture": {"index":pbr,
                    "extensions":{"KHR_texture_transform":{"texCoord":1,"offset":[0.75,0.0]}}}
            }}),
            &scene,
        );
        let factors = pixel(
            json!({ "pbrMetallicRoughness": {
                "baseColorFactor":[0.35,0.7,0.9,1.0], "metallicFactor":128.0/255.0, "roughnessFactor":64.0/255.0
            }}),
            &scene,
        );
        assert_eq!(map, factors);

        scene.lights[0].kind = LightKind::Directional([1.0, 0.0, 0.0]);
        scene.ambient = [0.0; 3];
        let perturbed = pixel(json!({ "normalTexture": {"index":normal} }), &scene);
        let flat = pixel(
            json!({ "normalTexture": {"index":normal,"scale":0.0} }),
            &scene,
        );
        assert!(perturbed[0] >= 10);
        assert_eq!(flat, [0, 0, 0, 255]);

        scene.lights.clear();
        scene.ambient = [1.0; 3];
        let emissive_only = pixel(
            json!({
                "occlusionTexture":{"index":occlusion}, "emissiveTexture":{"index":emission},
                "emissiveFactor":[1.0,1.0,1.0],
                "extensions":{"KHR_materials_emissive_strength":{"emissiveStrength":2.0}}
            }),
            &scene,
        );
        assert_eq!(emissive_only, [176, 0, 0, 255]);
        let specular_glossiness = pixel(
            json!({
                "pbrMetallicRoughness":{"baseColorFactor":[1.0,0.0,0.0,1.0]},
                "extensions":{"KHR_materials_pbrSpecularGlossiness":{
                    "diffuseFactor":[0.0,0.0,1.0,1.0],
                    "specularGlossinessTexture":{"index":spec},
                    "specularFactor":[0.5,0.5,0.5]
                }}
            }),
            &scene,
        );
        assert_eq!(specular_glossiness[0..2], [0, 0]);
        assert!(specular_glossiness[2] > 230);
    }

    #[test]
    fn model3d_index_of_refraction_changes_dielectric_reflection() {
        let (mut document, binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["materials"][1] = json!({ "pbrMetallicRoughness": {
            "baseColorFactor":[0,0,0,1], "metallicFactor":0, "roughnessFactor":1
        }});
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        scene.lights = vec![Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [0.25; 3],
        }];
        let pixel = |document| {
            draw_glb(document, binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        let baseline = pixel(document.clone());
        document["extensionsUsed"] = json!(["KHR_materials_unlit", "KHR_materials_ior"]);
        document["extensionsRequired"] = json!(["KHR_materials_ior"]);
        for (ior, expected) in [(1.0, 0), (2.42, 11), (0.0, 39)] {
            document["materials"][1]["extensions"] = json!({"KHR_materials_ior": {"ior": ior}});
            let sample = pixel(document.clone());
            assert_eq!(sample, [expected, expected, expected, 255]);
        }
        for ior in [json!({}), json!({"ior":1.5})] {
            document["materials"][1]["extensions"] = json!({"KHR_materials_ior": ior});
            assert_eq!(pixel(document.clone()), baseline);
        }

        let mut mixed = document.clone();
        mixed["materials"][1]["pbrMetallicRoughness"] = json!({
            "baseColorFactor":[0.8,0.4,0.2,1], "metallicFactor":0.5, "roughnessFactor":1
        });
        mixed["materials"][1]
            .as_object_mut()
            .unwrap()
            .remove("extensions");
        let baseline = pixel(mixed.clone());
        for ior in [1.5, 1.500001] {
            mixed["materials"][1]["extensions"] = json!({"KHR_materials_ior": {"ior": ior}});
            assert_eq!(pixel(mixed.clone()), baseline);
        }

        for extensions in [
            json!({"KHR_materials_ior":{"ior":0.5}}),
            json!({"KHR_materials_ior":{"ior":"1.5"}}),
            json!({"KHR_materials_ior":null}),
            json!({"KHR_materials_ior":{"ior":1.4},"KHR_materials_unlit":{}}),
            json!({"KHR_materials_ior":{"ior":1.4},"KHR_materials_pbrSpecularGlossiness":{}}),
        ] {
            document["materials"][1]["extensions"] = extensions;
            assert!(gltf::load(
                &glb(document.clone(), binary.clone()),
                scene.transform,
                None
            )
            .is_none());
        }
    }

    #[test]
    fn model3d_specular_extension_matches_tinted_and_textured_dielectric_highlights() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!(["KHR_materials_unlit", "KHR_materials_specular"]);
        document["extensionsRequired"] = json!(["KHR_materials_specular"]);
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
        let strength_map = embedded_texture(&mut document, &mut binary, &[9, 37, 255, 128]);
        let color_map = embedded_texture(&mut document, &mut binary, &[128, 64, 255, 0]);
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        scene.lights = vec![Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [0.6; 3],
        }];
        let render = |extension: serde_json::Value, metallic: f64, base: Point, scene: &Scene| {
            let mut document = document.clone();
            document["materials"][1] = json!({
                "pbrMetallicRoughness":{
                    "baseColorFactor":[base[0],base[1],base[2],1],
                    "metallicFactor":metallic, "roughnessFactor":1
                },
                "extensions":{"KHR_materials_specular":extension}
            });
            draw_glb(document, binary.clone(), scene)
                .get_pixel(50, 50)
                .0
        };
        let pixel = |extension, metallic, base| render(extension, metallic, base, &scene);
        let black = [0.0; 3];
        assert_eq!(
            pixel(json!({"specularFactor":0}), 0.0, black),
            [0, 0, 0, 255]
        );
        let tinted = pixel(json!({"specularColorFactor":[6.0,0.0,0.0]}), 0.0, black);
        assert!(tinted[0] > 20);
        assert_eq!(tinted[1..], [0, 0, 255]);

        let textured = pixel(
            json!({
                "specularFactor":0.5,
                "specularTexture":{"index":strength_map},
                "specularColorFactor":[2.0,3.0,4.0],
                "specularColorTexture":{"index":color_map}
            }),
            0.0,
            black,
        );
        let factored = pixel(
            json!({
                "specularFactor":0.5 * 128.0 / 255.0,
                "specularColorFactor":[2.0 * raster::linear(128), 3.0 * raster::linear(64),4.0]
            }),
            0.0,
            black,
        );
        assert_eq!(textured, factored);
        assert!(textured[2] > textured[0] && textured[0] > textured[1]);
        let base = [0.8, 0.4, 0.2];
        assert_eq!(
            pixel(json!({"specularFactor":0}), 1.0, base),
            pixel(json!({}), 1.0, base),
        );
        let diffuse = pixel(json!({"specularColorFactor":[10.0,0.0,0.0]}), 0.0, [0.8; 3]);
        assert_eq!(diffuse[1], diffuse[2]);
        assert!(diffuse[0] > diffuse[1]);
        let unattenuated = pixel(json!({"specularFactor":0.0}), 0.0, [0.8; 3]);
        assert!(diffuse[1] < unattenuated[1]);

        // A zero F0 tint still reflects at oblique angles, while zero strength removes the lobe.
        let mut angled = plain_scene();
        angled.ambient = [0.0; 3];
        angled.lights = vec![Light {
            kind: LightKind::Directional([0.96_f64.sqrt(), 0.0, 0.2]),
            color: [300.0; 3],
        }];
        let zero_f0 = json!({"specularColorFactor":[0.0,0.0,0.0]});
        assert_eq!(pixel(zero_f0.clone(), 0.0, black), [0, 0, 0, 255]);
        assert!(render(zero_f0, 0.0, black, &angled)[0] > 0);
        assert_eq!(
            render(json!({"specularFactor":0}), 0.0, black, &angled),
            [0, 0, 0, 255]
        );
    }

    #[test]
    fn model3d_specular_extension_rejects_invalid_materials() {
        let (mut document, binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        for extensions in [
            json!({"KHR_materials_specular":{"specularFactor":1.1}}),
            json!({"KHR_materials_specular":{"specularFactor":null}}),
            json!({"KHR_materials_specular":{"specularColorFactor":[1,-1,1]}}),
            json!({"KHR_materials_specular":{"specularTexture":{"index":0}}}),
            json!({"KHR_materials_specular":{"specularTexture":null}}),
            json!({"KHR_materials_specular":{"specularColorTexture":null}}),
            json!({"KHR_materials_specular":{},"KHR_materials_unlit":{}}),
            json!({"KHR_materials_specular":{},"KHR_materials_pbrSpecularGlossiness":{}}),
        ] {
            document["materials"][1]["extensions"] = extensions;
            assert!(gltf::load(
                &glb(document.clone(), binary.clone()),
                Transform::IDENTITY,
                None
            )
            .is_none());
        }
    }

    #[test]
    fn model3d_clearcoat_layers_emission_and_samples_linear_red_and_green() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!([
            "KHR_materials_clearcoat",
            "KHR_materials_ior",
            "KHR_materials_unlit"
        ]);
        document["extensionsRequired"] = json!(["KHR_materials_clearcoat"]);
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.5_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
        let mask = embedded_texture(&mut document, &mut binary, &[128, 13, 255, 0]);
        let roughness = embedded_texture(&mut document, &mut binary, &[21, 170, 255, 0]);
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        let pixel = |coat, scene: &Scene| {
            let mut document = document.clone();
            document["materials"][1] = json!({
                "pbrMetallicRoughness": {
                    "baseColorFactor":[0,0,0,1], "metallicFactor":0, "roughnessFactor":1
                },
                "emissiveFactor":[0.2,0,0],
                "extensions": {
                    "KHR_materials_clearcoat": coat,
                    "KHR_materials_ior": {"ior":1}
                }
            });
            draw_glb(document, binary.clone(), scene)
                .get_pixel(50, 50)
                .0
        };
        assert_eq!(pixel(json!({}), &scene), [124, 0, 0, 255]);
        assert_eq!(
            pixel(json!({"clearcoatFactor":1}), &scene),
            [121, 0, 0, 255]
        );
        scene.lights.push(Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [0.0, 0.5, 1.0],
        });
        let textured = pixel(
            json!({
                "clearcoatFactor":0.9,
                "clearcoatTexture":{"index":mask},
                "clearcoatRoughnessFactor":0.8,
                "clearcoatRoughnessTexture":{"index":roughness}
            }),
            &scene,
        );
        let factored = pixel(
            json!({
                "clearcoatFactor":0.9 * 128.0 / 255.0,
                "clearcoatRoughnessFactor":0.8 * 170.0 / 255.0
            }),
            &scene,
        );
        assert_eq!(textured, factored);
        assert!(textured[0] < 124 && textured[1] > 0 && textured[2] > textured[1]);
        assert_eq!(
            pixel(json!({"clearcoatTexture":{"index":mask}}), &scene),
            [124, 0, 0, 255]
        );
    }

    #[test]
    fn model3d_clearcoat_respects_an_independent_normal_and_requires_a_tangent_basis() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!(["KHR_materials_clearcoat", "KHR_materials_specular"]);
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0, 0.0, 0.5, 1.0]
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        let normal = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC3",
            false,
        );
        let tangent = accessor(
            &mut document,
            &mut binary,
            [1.0_f32, 0.0, 0.0, 1.0]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC4",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"] = json!({
            "POSITION":0, "TEXCOORD_0":coordinates, "NORMAL":normal, "TANGENT":tangent,
        });
        let map = embedded_texture(&mut document, &mut binary, &[217, 128, 217, 255]);
        document["materials"][1] = json!({
            "pbrMetallicRoughness":{"baseColorFactor":[0,0,0,1],"metallicFactor":0},
            "extensions": {
                "KHR_materials_specular":{"specularFactor":0},
                "KHR_materials_clearcoat":{
                    "clearcoatFactor":1, "clearcoatRoughnessFactor":0.5,
                    "clearcoatNormalTexture":{"index":map}
                }
            }
        });
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        scene.lights.push(Light {
            kind: LightKind::Directional([1.0, 0.0, 0.0]),
            color: [0.25; 3],
        });
        let pixel = |document| {
            draw_glb(document, binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        let tilted = pixel(document.clone());
        assert!(tilted[0] > 5 && tilted[0] == tilted[1] && tilted[1] == tilted[2]);

        let mut base_only = document.clone();
        base_only["materials"][1]["normalTexture"] = json!({"index":map});
        base_only["materials"][1]["extensions"]["KHR_materials_clearcoat"]
            ["clearcoatNormalTexture"]["scale"] = json!(0);
        assert_eq!(pixel(base_only), [0, 0, 0, 255]);

        document["meshes"][1]["primitives"][0]["attributes"]
            .as_object_mut()
            .unwrap()
            .remove("TANGENT");
        assert!(gltf::load(
            &glb(document.clone(), binary.clone()),
            scene.transform,
            None
        )
        .is_none());
        document["materials"][1]["normalTexture"] = json!({"index":map});
        // A base normal texture lets both layers derive the basis.
        assert_eq!(pixel(document), tilted);
    }

    #[test]
    fn model3d_clearcoat_invalid_materials_use_the_saved_preview() {
        let (mut document, binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        for extensions in [
            json!({"KHR_materials_clearcoat":{"clearcoatFactor":1.1}}),
            json!({"KHR_materials_clearcoat":{"clearcoatFactor":null}}),
            json!({"KHR_materials_clearcoat":{"clearcoatRoughnessFactor":-0.1}}),
            json!({"KHR_materials_clearcoat":{"clearcoatTexture":null}}),
            json!({"KHR_materials_clearcoat":{"clearcoatRoughnessTexture":{"index":999}}}),
            json!({"KHR_materials_clearcoat":{},"KHR_materials_unlit":{}}),
            json!({"KHR_materials_clearcoat":{},"KHR_materials_pbrSpecularGlossiness":{}}),
        ] {
            document["materials"][1]["extensions"] = extensions;
            assert!(gltf::load(
                &glb(document.clone(), binary.clone()),
                Transform::IDENTITY,
                None
            )
            .is_none());
        }
        let model = glb(document, binary);
        let mut saved = Vec::new();
        PngEncoder::new(&mut saved)
            .write_image(&[30, 91, 127, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(model.clone()))),
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(saved.clone()))),
                _ => panic!("unexpected asset request"),
            },
        )
        .unwrap();
        assert_eq!(
            embedded_image(&svg, "model3d-raster").get_pixel(0, 0).0,
            [30, 91, 127, 255]
        );
    }

    #[test]
    fn model3d_anisotropy_rotates_direct_highlights_and_samples_linear_texture() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!([
            "KHR_materials_unlit",
            "KHR_materials_anisotropy",
            "KHR_materials_clearcoat"
        ]);
        let normal = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC3",
            false,
        );
        let tangent = accessor(
            &mut document,
            &mut binary,
            [1.0_f32, 0.0, 0.0, 1.0]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC4",
            false,
        );
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.0_f32, 0.0, 1.0, 0.0, 0.5, 1.0]
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"] = json!({
            "POSITION":0, "TEXCOORD_0":coordinates, "NORMAL":normal, "TANGENT":tangent
        });
        let map = embedded_texture(&mut document, &mut binary, &[128, 255, 128, 0]);
        let normal_map = embedded_texture(&mut document, &mut binary, &[128, 128, 255, 255]);
        document["materials"][1] = json!({
            "pbrMetallicRoughness":{
                "baseColorFactor":[0.3,0.3,0.3,1], "metallicFactor":1, "roughnessFactor":0.4
            }
        });
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        scene.lights = vec![Light {
            kind: LightKind::Directional([0.6, 0.0, 0.8]),
            color: [1.0; 3],
        }];
        let pixel = |anisotropy: serde_json::Value, coat, derive_basis| {
            let mut document = document.clone();
            if !anisotropy.is_null() {
                document["extensionsRequired"] = json!(["KHR_materials_anisotropy"]);
                document["materials"][1]["extensions"]["KHR_materials_anisotropy"] = anisotropy;
            }
            if coat {
                document["materials"][1]["extensions"]["KHR_materials_clearcoat"] =
                    json!({"clearcoatFactor":1, "clearcoatRoughnessFactor":0.65});
            }
            if derive_basis {
                let attributes = document["meshes"][1]["primitives"][0]["attributes"]
                    .as_object_mut()
                    .unwrap();
                attributes.remove("NORMAL");
                attributes.remove("TANGENT");
                document["materials"][1]["normalTexture"] = json!({"index":normal_map, "scale":0});
            }
            draw_glb(document, binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        let along_x = json!({"anisotropyStrength":0.9});
        let along_y = json!({
            "anisotropyStrength":0.9, "anisotropyRotation":std::f64::consts::FRAC_PI_2
        });
        let stretched = pixel(along_x.clone(), false, false);
        let narrow = pixel(along_y.clone(), false, false);
        assert!(stretched[0] > narrow[0] + 20);
        assert_eq!(stretched, pixel(along_x.clone(), false, true));
        assert_eq!(
            pixel(json!({}), false, false),
            pixel(json!(null), false, false)
        );

        let textured = json!({
            "anisotropyStrength":0.9,
            "anisotropyRotation":0.3,
            "anisotropyTexture":{"index":map}
        });
        let factored = json!({
            "anisotropyStrength":0.9 * 128.0 / 255.0,
            "anisotropyRotation":0.3 + 1.0_f64.atan2(2.0 * (128.0 / 255.0) - 1.0)
        });
        assert_eq!(pixel(textured, false, false), pixel(factored, false, false));
        assert!(pixel(along_x, true, false)[0] > pixel(along_y, true, false)[0]);
    }

    #[test]
    fn model3d_anisotropy_checks_material_and_preserves_fallback_for_undefined_basis() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!(["KHR_materials_unlit", "KHR_materials_anisotropy"]);
        document["materials"][1] = json!({});
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.5_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
        let normal = embedded_texture(&mut document, &mut binary, &[128, 128, 255, 255]);
        document["materials"][1]["normalTexture"] = json!({"index":normal});
        let scene = plain_scene();
        for extensions in [
            json!({"KHR_materials_anisotropy":{"anisotropyStrength":1.1}}),
            json!({"KHR_materials_anisotropy":{"anisotropyRotation":null}}),
            json!({"KHR_materials_anisotropy":{"anisotropyTexture":null}}),
            json!({"KHR_materials_anisotropy":{"anisotropyTexture":{"index":999}}}),
            json!({"KHR_materials_anisotropy":{},"KHR_materials_unlit":{}}),
            json!({"KHR_materials_anisotropy":{},"KHR_materials_pbrSpecularGlossiness":{}}),
        ] {
            document["materials"][1]["extensions"] = extensions;
            assert!(gltf::load(
                &glb(document.clone(), binary.clone()),
                scene.transform,
                None
            )
            .is_none());
        }
        document["materials"][1]["extensions"] =
            json!({"KHR_materials_anisotropy":{"anisotropyStrength":0.8}});
        let mut standalone = document.clone();
        standalone["materials"][1]
            .as_object_mut()
            .unwrap()
            .remove("normalTexture");
        assert!(gltf::load(&glb(standalone, binary.clone()), scene.transform, None).is_none());

        // The declared normal map has constant UVs, so it cannot supply the required tangent.
        let model = glb(document, binary);
        let decoded = gltf::load(&model, scene.transform, None).unwrap();
        assert!(raster::draw(&scene, &decoded).unwrap().is_none());
        let mut saved = Vec::new();
        PngEncoder::new(&mut saved)
            .write_image(&[70, 90, 110, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(model.clone()))),
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(saved.clone()))),
                _ => panic!("unexpected asset request"),
            },
        )
        .unwrap();
        assert_eq!(
            embedded_image(&svg, "model3d-raster").get_pixel(0, 0).0,
            [70, 90, 110, 255]
        );
    }

    #[test]
    fn model3d_sheen_uses_srgb_color_linear_roughness_and_sits_under_clearcoat() {
        let (mut document, mut binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        document["extensionsUsed"] = json!([
            "KHR_materials_sheen",
            "KHR_materials_clearcoat",
            "KHR_materials_specular",
            "KHR_materials_unlit"
        ]);
        document["extensionsRequired"] = json!(["KHR_materials_sheen"]);
        let normal = accessor(
            &mut document,
            &mut binary,
            [0.96_f32.sqrt(), 0.0, 0.2]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC3",
            false,
        );
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.5_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"] = json!({
            "POSITION":0, "NORMAL":normal, "TEXCOORD_0":coordinates
        });
        let color_map = embedded_texture(&mut document, &mut binary, &[128, 255, 0, 0]);
        let roughness_map = embedded_texture(&mut document, &mut binary, &[254, 32, 255, 128]);
        document["materials"][1] = json!({
            "pbrMetallicRoughness":{"baseColorFactor":[0,0,0,0.5],"metallicFactor":0},
            "alphaMode":"BLEND",
            "emissiveFactor":[0,0.1,0],
            "extensions":{"KHR_materials_specular":{"specularFactor":0}}
        });
        let mut scene = plain_scene();
        scene.ambient = [0.0; 3];
        scene.lights = vec![Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [1.0, 0.0, 0.0],
        }];
        let pixel = |sheen: serde_json::Value, coat: bool, scene: &Scene| {
            let mut document = document.clone();
            if !sheen.is_null() {
                document["materials"][1]["extensions"]["KHR_materials_sheen"] = sheen;
            }
            if coat {
                document["materials"][1]["extensions"]["KHR_materials_clearcoat"] =
                    json!({"clearcoatFactor":1});
            }
            draw_glb(document, binary.clone(), scene)
                .get_pixel(50, 50)
                .0
        };
        let bare = pixel(json!(null), false, &scene);
        assert_eq!(bare, [0, 89, 0, 128]);
        assert_eq!(pixel(json!({}), false, &scene), bare);

        let textured = json!({
            "sheenColorFactor":[1,0,0], "sheenColorTexture":{"index":color_map},
            "sheenRoughnessFactor":0.8, "sheenRoughnessTexture":{"index":roughness_map}
        });
        let reflected = pixel(textured.clone(), false, &scene);
        assert!(reflected[0] > 20, "{reflected:?}");
        assert_eq!(&reflected[1..], &bare[1..]);
        assert_eq!(
            reflected,
            pixel(
                json!({
                    "sheenColorFactor":[raster::linear(128),0,0],
                    "sheenRoughnessFactor":0.8 * 128.0 / 255.0
                }),
                false,
                &scene,
            )
        );
        assert_ne!(
            reflected,
            pixel(
                json!({
                    "sheenColorFactor":[128.0 / 255.0,0,0],
                    "sheenRoughnessFactor":0.8 * 128.0 / 255.0
                }),
                false,
                &scene,
            )
        );
        assert_ne!(
            reflected,
            pixel(
                json!({"sheenColorFactor":[raster::linear(128),0,0],"sheenRoughnessFactor":0.8}),
                false,
                &scene,
            )
        );
        let coated = pixel(textured.clone(), true, &scene);
        assert!(coated[0] < reflected[0] && coated[0] > pixel(json!(null), true, &scene)[0]);
        assert_eq!(coated[3], bare[3]);
        scene.lights.clear();
        assert_eq!(pixel(textured, false, &scene), bare);

        // Green from the base must be attenuated under red sheen. Isolate
        // ambient and direct lighting to catch an omitted scale in either path.
        document["materials"][1]["pbrMetallicRoughness"]["baseColorFactor"] =
            json!([0, 0.6, 0, 0.5]);
        document["materials"][1]["emissiveFactor"] = json!([0, 0, 0]);
        let mut fabric = document.clone();
        fabric["materials"][1]["extensions"]["KHR_materials_sheen"] =
            json!({"sheenColorFactor":[1,0,0],"sheenRoughnessFactor":0.4});
        let check_underlying_green = |scene: &Scene| {
            let base = draw_glb(document.clone(), binary.clone(), scene)
                .get_pixel(50, 50)
                .0;
            let shaded = draw_glb(fabric.clone(), binary.clone(), scene)
                .get_pixel(50, 50)
                .0;
            assert!(
                shaded[1] > 0 && shaded[1] < base[1],
                "{shaded:?} vs {base:?}"
            );
            assert_eq!([shaded[0], shaded[2], shaded[3]], [0, 0, base[3]]);
        };
        scene.ambient = [0.0, 1.0, 0.0];
        check_underlying_green(&scene);
        scene.ambient = [0.0; 3];
        scene.lights.push(Light {
            kind: LightKind::Directional([0.0, 0.0, 1.0]),
            color: [0.0, 1.0, 0.0],
        });
        check_underlying_green(&scene);
    }

    #[test]
    fn model3d_sheen_invalid_materials_use_the_saved_preview() {
        let (mut document, binary) = triangle_parts();
        document["scenes"][0]["nodes"] = json!([0]);
        for extensions in [
            json!({"KHR_materials_sheen":{"sheenColorFactor":[0.8,1.1,0]}}),
            json!({"KHR_materials_sheen":{"sheenRoughnessFactor":-0.1}}),
            json!({"KHR_materials_sheen":{"sheenRoughnessFactor":null}}),
            json!({"KHR_materials_sheen":{"sheenColorTexture":null}}),
            json!({"KHR_materials_sheen":{"sheenColorTexture":{"index":999}}}),
            json!({"KHR_materials_sheen":{},"KHR_materials_unlit":{}}),
            json!({"KHR_materials_sheen":{},"KHR_materials_pbrSpecularGlossiness":{}}),
        ] {
            document["materials"][1]["extensions"] = extensions;
            assert!(gltf::load(
                &glb(document.clone(), binary.clone()),
                Transform::IDENTITY,
                None
            )
            .is_none());
        }
        let model = glb(document, binary);
        let mut saved = Vec::new();
        PngEncoder::new(&mut saved)
            .write_image(&[71, 24, 181, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(model.clone()))),
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(saved.clone()))),
                _ => panic!("unexpected asset request"),
            },
        )
        .unwrap();
        assert_eq!(
            embedded_image(&svg, "model3d-raster").get_pixel(0, 0).0,
            [71, 24, 181, 255]
        );
    }

    fn glass_parts() -> (serde_json::Value, Vec<u8>) {
        let (mut document, mut binary) = triangle_parts();
        document["extensionsUsed"] = json!([
            "KHR_materials_unlit",
            "KHR_materials_specular",
            "KHR_materials_transmission",
            "KHR_materials_volume"
        ]);
        document["extensionsRequired"] =
            json!(["KHR_materials_transmission", "KHR_materials_volume"]);
        document["scenes"][0]["nodes"] = json!([0, 1]);
        document["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = json!([1, 1, 1, 1]);
        document["materials"][1] = json!({
            "pbrMetallicRoughness":{"baseColorFactor":[0.5,1,1,0.25],"metallicFactor":0,"roughnessFactor":0},
            "extensions":{
                "KHR_materials_transmission":{"transmissionFactor":1},
                "KHR_materials_volume":{},
                "KHR_materials_specular":{"specularFactor":0}
            }
        });
        let coordinates = accessor(
            &mut document,
            &mut binary,
            [0.5_f32; 6].into_iter().flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC2",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(coordinates);
        (document, binary)
    }

    #[test]
    fn model3d_transmission_uses_linear_red_and_preserves_coverage_emission_and_depth() {
        let (mut document, mut binary) = glass_parts();
        let texture = embedded_texture(&mut document, &mut binary, &[128, 32, 255, 0]);
        document["materials"][1]["pbrMetallicRoughness"]["baseColorFactor"][2] = json!(0);
        document["materials"][1]["emissiveFactor"] = json!([0, 0, 0.2]);
        document["materials"][1]["extensions"]["KHR_materials_transmission"]
            ["transmissionTexture"] = json!({"index":texture});
        let scene = plain_scene();
        let sample = |document: &serde_json::Value| {
            draw_glb(document.clone(), binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        let result = sample(&document);
        assert_eq!(result, [137, 188, 124, 255]);
        document["scenes"][0]["nodes"] = json!([1, 0]);
        assert_eq!(sample(&document), result);
        document["materials"][1]["alphaMode"] = json!("MASK");
        assert_eq!(sample(&document), [255; 4]);
        document["materials"][1]["alphaMode"] = json!("BLEND");
        assert_eq!(sample(&document), [233, 241, 231, 255]);
        document["materials"][1]["alphaMode"] = json!("OPAQUE");
        document["materials"][1]["pbrMetallicRoughness"]["metallicFactor"] = json!(1);
        assert_eq!(sample(&document), [0, 0, 124, 255]);
        document["materials"][1]["pbrMetallicRoughness"]["metallicFactor"] = json!(0);
        document["nodes"][1]["translation"] = json!([0.0, 0.0, 0.75]);
        assert_eq!(sample(&document), [255; 4]);
        document["nodes"][1]["translation"] = json!([0.0, 0.0, 0.0]);
        document["materials"][1]["extensions"]["KHR_materials_transmission"] = json!({});
        assert_eq!(sample(&document), [0, 0, 124, 255]);

        // Retain emissive radiance against the transparent PNG background
        // even when the material transmits all incident scene light.
        document["scenes"][0]["nodes"] = json!([0]);
        document["materials"][1]["pbrMetallicRoughness"]["baseColorFactor"] = json!([1, 1, 1, 1]);
        document["materials"][1]["extensions"]["KHR_materials_transmission"] =
            json!({"transmissionFactor":1});
        assert_eq!(sample(&document), [0, 0, 255, 51]);
    }

    #[test]
    fn model3d_volume_uses_linear_green_and_world_thickness_for_attenuation() {
        let (mut document, mut binary) = glass_parts();
        let texture = embedded_texture(&mut document, &mut binary, &[0, 128, 255, 0]);
        document["materials"][1]["extensions"]["KHR_materials_volume"] = json!({
            "thicknessFactor":2,
            "thicknessTexture":{"index":texture},
            "attenuationColor":[0.25,0.5,1],
            "attenuationDistance":2.0 * 128.0 / 255.0
        });
        let scene = plain_scene();
        let sample = |document: &serde_json::Value| {
            draw_glb(document.clone(), binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        assert_eq!(sample(&document), [99, 188, 255, 255]);
        document["nodes"][0]["scale"] = json!([1.0, 1.0, 2.0]);
        assert_eq!(sample(&document), [49, 137, 255, 255]);
        document["materials"][1]["extensions"]["KHR_materials_volume"]["thicknessFactor"] =
            json!(0);
        assert_eq!(sample(&document), [188, 255, 255, 255]);
        document["materials"][1]["extensions"]["KHR_materials_volume"] =
            json!({"thicknessFactor":1, "attenuationColor":[0, 0, 0]});
        assert_eq!(sample(&document), [188, 255, 255, 255]);
    }

    #[test]
    fn model3d_volume_refracts_the_opaque_scene_behind_a_slanted_normal() {
        let (mut document, mut binary) = glass_parts();
        let normal = accessor(
            &mut document,
            &mut binary,
            [0.70710677_f32, 0.0, 0.70710677]
                .repeat(3)
                .into_iter()
                .flat_map(f32::to_le_bytes),
            5126,
            3,
            "VEC3",
            false,
        );
        document["meshes"][1]["primitives"][0]["attributes"]["NORMAL"] = json!(normal);
        document["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = json!([0, 1, 0, 1]);
        document["materials"][1]["pbrMetallicRoughness"]["baseColorFactor"] = json!([1, 1, 1, 1]);
        // Cover the left of the pane with an opaque red object. The center is
        // green before thickness bends the viewing ray into that object.
        let mut red = document["materials"][0].clone();
        red["pbrMetallicRoughness"]["baseColorFactor"] = json!([1, 0, 0, 1]);
        document["materials"].as_array_mut().unwrap().push(red);
        let mesh = document["meshes"][0].clone();
        document["meshes"].as_array_mut().unwrap().push(mesh);
        document["meshes"][2]["primitives"][0]["material"] = json!(2);
        document["nodes"][2] =
            json!({"mesh":2, "translation":[-0.22, 0, 0.1], "scale":[0.4, 1, 1]});
        document["scenes"][0]["nodes"] = json!([0, 1, 2]);
        let scene = plain_scene();
        let sample = |document: &serde_json::Value| {
            draw_glb(document.clone(), binary.clone(), &scene)
                .get_pixel(50, 50)
                .0
        };
        assert_eq!(sample(&document), [0, 255, 0, 255]);
        document["materials"][1]["extensions"]["KHR_materials_volume"]["thicknessFactor"] =
            json!(0.35);
        assert_eq!(sample(&document), [255, 0, 0, 255]);
        document["nodes"][2]["translation"][2] = json!(0.75);
        assert_eq!(sample(&document), [0, 255, 0, 255]);
    }

    #[test]
    fn model3d_refuses_invalid_transmission_and_volume_materials() {
        let (mut document, binary) = glass_parts();
        for (extension, value) in [
            (
                "KHR_materials_transmission",
                json!({"transmissionFactor":1.1}),
            ),
            (
                "KHR_materials_transmission",
                json!({"transmissionTexture":null}),
            ),
            (
                "KHR_materials_transmission",
                json!({"transmissionTexture":{"index":999}}),
            ),
            ("KHR_materials_volume", json!({"thicknessFactor":-1})),
            ("KHR_materials_volume", json!({"thicknessTexture":null})),
            ("KHR_materials_volume", json!({"attenuationDistance":0})),
            (
                "KHR_materials_volume",
                json!({"attenuationColor":[1,1.5,1]}),
            ),
        ] {
            let mut invalid = document.clone();
            invalid["materials"][1]["extensions"][extension] = value;
            assert!(gltf::load(&glb(invalid, binary.clone()), Transform::IDENTITY, None).is_none());
        }
        document["materials"][1]["extensions"] = json!({"KHR_materials_volume": {}});
        assert!(gltf::load(
            &glb(document.clone(), binary.clone()),
            Transform::IDENTITY,
            None
        )
        .is_none());
        document["materials"][1]["extensions"] =
            json!({"KHR_materials_transmission": {}, "KHR_materials_unlit": {}});
        let model = glb(document, binary);
        assert!(gltf::load(&model, Transform::IDENTITY, None).is_none());
        let mut saved = Vec::new();
        PngEncoder::new(&mut saved)
            .write_image(&[61, 79, 97, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(model.clone()))),
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(saved.clone()))),
                _ => panic!("unexpected asset request"),
            },
        )
        .unwrap();
        assert_eq!(
            embedded_image(&svg, "model3d-raster").get_pixel(0, 0).0,
            [61, 79, 97, 255]
        );
    }

    #[test]
    fn model3d_samples_embedded_texture_and_reveals_lower_depth_at_alpha_mask() {
        let (mut document, mut binary) = triangle_parts();
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[12, 58, 144, 255, 0, 250, 0, 0],
                2,
                1,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        binary.extend(
            [0.0f32, 0.5, 1.0, 0.5, 0.5, 0.5]
                .into_iter()
                .flat_map(f32::to_le_bytes),
        );
        let offset = binary.len();
        binary.extend(&png);
        document["buffers"][0]["byteLength"] = json!(binary.len());
        document["bufferViews"].as_array_mut().unwrap().extend([
            json!({ "buffer": 0, "byteOffset": 40, "byteLength": 24 }),
            json!({ "buffer": 0, "byteOffset": offset, "byteLength": png.len() }),
        ]);
        document["accessors"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "bufferView": 2, "componentType": 5126, "type": "VEC2", "count": 3 }));
        document["images"] = json!([{ "bufferView": 3, "mimeType": "image/png" }]);
        document["samplers"] = json!([{ "magFilter": 9728, "wrapS": 33071, "wrapT": 33071 }]);
        document["textures"] = json!([{ "source": 0, "sampler": 0 }]);
        document["meshes"][1]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(2);
        document["materials"][1]["alphaMode"] = json!("MASK");
        document["materials"][1]["pbrMetallicRoughness"] =
            json!({ "baseColorTexture": { "index": 0 } });
        let xml = slide(false, false);
        let layout = roxmltree::Document::parse(&xml).unwrap();
        let node = layout
            .descendants()
            .find(|node| node.has_tag_name((MODEL_NS, "model3d")))
            .unwrap();
        let scene = Scene::read(
            node,
            Frame {
                width: 100.0,
                height: 100.0,
                matrix: super::super::Matrix::IDENTITY,
            },
        )
        .unwrap();
        let mesh = gltf::load(
            &glb(document.clone(), binary.clone()),
            scene.transform,
            None,
        )
        .unwrap();
        let pixels = raster::draw(&scene, &mesh).unwrap().unwrap();
        assert_eq!(pixels.get_pixel(40, 60), &Rgba([12, 58, 144, 255]));
        assert_eq!(pixels.get_pixel(60, 60), &Rgba([255, 0, 0, 255]));
        document["images"][0]["uri"] = json!("https://example.invalid/remote.png");
        assert!(gltf::load(&glb(document, binary), scene.transform, None).is_none());
    }

    #[test]
    fn model3d_uses_safe_saved_raster_for_bad_glb_and_preserves_hidden_models() {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[190, 60, 10, 255, 255, 1, 2, 0],
                2,
                1,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        let mut glb = triangle_glb();
        glb.truncate(glb.len() - 4);
        let svg = render_slide_layout_with_assets(
            &slide(false, false),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Model3d("GLB") => Ok(Some(Asset::Model3d(glb.clone()))),
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(png.clone()))),
                _ => panic!("unexpected asset request"),
            },
        )
        .unwrap();
        let pixels = embedded_image(&svg, "model3d-raster");
        assert_eq!(pixels.get_pixel(0, 0), &Rgba([190, 60, 10, 255]));
        assert_eq!(pixels.get_pixel(1, 0), &Rgba([0, 0, 0, 0]));
        assert!(svg.contains("data-docredock-status=\"unsupported\""));

        let svg = render_slide_layout_with_assets(
            &slide(false, true),
            952500,
            952500,
            PARTS,
            |request| match request {
                AssetRequest::Picture {
                    relationship: "Saved",
                    owner: None,
                } => Ok(Some(Asset::Picture(png.clone()))),
                _ => panic!("must resolve only the saved raster for a linked model"),
            },
        )
        .unwrap();
        assert_eq!(embedded_image(&svg, "model3d-raster"), pixels);

        let svg =
            render_slide_layout_with_assets(&slide(true, true), 952500, 952500, PARTS, |_| {
                panic!("must not resolve any asset for a hidden model")
            })
            .unwrap();
        assert!(!svg.contains("data:image") && !svg.contains("DO-NOT-RENDER-FALLBACK"));
    }
}
