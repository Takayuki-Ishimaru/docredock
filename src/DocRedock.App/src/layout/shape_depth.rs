//! Project bounded DrawingML solids into the local coordinates of a saved shape.

use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::Write;

use super::{
    drawing, drawing_effects, is_element, length, px, Color, Frame, Matrix, Paint, Theme, Xml,
    DRAWING_NS, MAX_EMU,
};

type Point = [f64; 3];
const ELLIPSE_SIDES: usize = 32;
const ROUND_BEVEL_STEPS: usize = 6;

fn unique<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Option<Xml<'a, 'i>>> {
    let mut matches = node
        .children()
        .filter(|&child| is_element(child, DRAWING_NS, name));
    let first = matches.next();
    matches.next().is_none().then_some(first)
}

fn coordinate(node: Xml<'_, '_>, name: &str, default: i64, signed: bool) -> Option<f64> {
    let raw = match node.attribute(name) {
        Some(raw) => raw.parse().ok()?,
        None => default,
    };
    let low = if signed { -MAX_EMU } else { 0 };
    (low..=MAX_EMU).contains(&raw).then(|| px(raw))
}

#[derive(Clone, Copy, Default)]
struct Rotation {
    latitude: f64,
    longitude: f64,
    revolution: f64,
}

impl Rotation {
    fn degrees([latitude, longitude, revolution]: Point) -> Self {
        Self {
            latitude: latitude.to_radians(),
            longitude: longitude.to_radians(),
            revolution: revolution.to_radians(),
        }
    }

    fn read(node: Xml<'_, '_>) -> Option<Self> {
        let angle = |name| {
            let raw = node.attribute(name)?.parse::<i32>().ok()?;
            (-21_600_000..=21_600_000)
                .contains(&raw)
                .then(|| f64::from(raw) / 60_000.0)
        };
        Some(Self::degrees([angle("lat")?, angle("lon")?, angle("rev")?]))
    }

    fn apply(self, [x, y, z]: Point) -> Point {
        let (sine, cosine) = self.longitude.sin_cos();
        let (x, z) = (x * cosine - z * sine, x * sine + z * cosine);
        let (sine, cosine) = self.latitude.sin_cos();
        let (y, z) = (y * cosine + z * sine, z * cosine - y * sine);
        let (sine, cosine) = self.revolution.sin_cos();
        [x * cosine + y * sine, y * cosine - x * sine, z]
    }
}

struct Camera {
    rotation: Rotation,
    skew: [f64; 2],
    distance: Option<f64>,
    zoom: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            rotation: Rotation::default(),
            skew: [0.0; 2],
            distance: None,
            zoom: 1.0,
        }
    }
}

impl Camera {
    fn read(node: Xml<'_, '_>) -> Option<Self> {
        let preset = node.attribute("prst")?;
        let camera = match preset {
            "orthographicFront" | "legacyObliqueFront" => (0.0, 0.0, None),
            "isometricLeftDown" => (35.0, 45.0, None),
            "isometricLeftUp" => (-35.0, 45.0, None),
            "isometricRightDown" => (-35.0, -45.0, None),
            "isometricRightUp" => (35.0, -45.0, None),
            "legacyPerspectiveFront" => (0.0, 0.0, Some(250.0)),
            "perspectiveFront" => (0.0, 0.0, Some(384.51)),
            "perspectiveAbove" => (-20.0, 0.0, Some(384.51)),
            "perspectiveBelow" => (20.0, 0.0, Some(384.51)),
            "perspectiveLeft" => (0.0, 20.0, Some(384.51)),
            "perspectiveRight" => (0.0, -20.0, Some(384.51)),
            _ => {
                let modern = preset.strip_prefix("oblique");
                let direction = modern.or_else(|| preset.strip_prefix("legacyOblique"))?;
                let [dx, dy] = match direction {
                    "TopLeft" => [1.0, 1.0],
                    "Top" => [0.0, 1.0],
                    "TopRight" => [-1.0, 1.0],
                    "Left" => [1.0, 0.0],
                    "Right" => [-1.0, 0.0],
                    "BottomLeft" => [1.0, -1.0],
                    "Bottom" => [0.0, -1.0],
                    "BottomRight" => [-1.0, -1.0],
                    _ => return None,
                };
                let slope = if modern.is_some() { 0.3 } else { 0.5 };
                let length = f64::hypot(dx, dy);
                let mut result = Self::read_values(node, [0.0; 3], None)?;
                result.skew = [dx * slope / length, dy * slope / length];
                return Some(result);
            }
        };
        Self::read_values(node, [camera.0, camera.1, 0.0], camera.2)
    }

    fn read_values(
        node: Xml<'_, '_>,
        angles: Point,
        default_distance: Option<f64>,
    ) -> Option<Self> {
        let rotation = match unique(node, "rot")? {
            Some(node) => Rotation::read(node)?,
            None => Rotation::degrees(angles),
        };
        let distance = match (default_distance, node.attribute("fov")) {
            (Some(_), Some(raw)) => {
                let angle = f64::from(raw.parse::<u32>().ok()?) / 60_000.0;
                if !(0.5..=179.5).contains(&angle) {
                    return None;
                }
                Some(159.76 / (angle.to_radians() / 2.0).tan())
            }
            (distance, _) => distance,
        }
        .map(|mm| mm * (96.0 / 25.4));
        let zoom = match node.attribute("zoom") {
            Some(raw) => match raw.strip_suffix('%') {
                Some(percent) => percent.parse::<f64>().ok()? / 100.0,
                None => f64::from(raw.parse::<u32>().ok()?) / 100_000.0,
            },
            None => 1.0,
        };
        if !(0.01..=5.0).contains(&zoom) {
            return None;
        }
        Some(Self {
            rotation,
            skew: [0.0; 2],
            distance,
            zoom,
        })
    }

    fn project(&self, [x, y, z]: Point, [cx, cy]: [f64; 2]) -> Option<Point> {
        let [x, y, z] = self.rotation.apply([x - cx, y - cy, z]);
        let scale = match self.distance {
            Some(distance) if distance + z >= distance * 0.05 => distance / (distance + z),
            Some(_) => return None,
            None => 1.0,
        } * self.zoom;
        let point = [
            cx + (x + z * self.skew[0]) * scale,
            cy + (y + z * self.skew[1]) * scale,
            z,
        ];
        point
            .iter()
            .all(|&v| v.is_finite() && v.abs() < 2_000_000.0)
            .then_some(point)
    }
}

struct Light {
    direction: Point,
    ambient: f64,
    tint: Point,
}

impl Light {
    fn read(node: Option<Xml<'_, '_>>) -> Option<Self> {
        let neutral = [1.0; 3];
        let (direction, ambient, tint) = if let Some(node) = node {
            let (ambient, elevation, tint) = match node.attribute("rig")? {
                "flat" | "legacyFlat1" | "legacyFlat2" | "legacyFlat3" | "legacyFlat4" => {
                    (1.0, 1.5, neutral)
                }
                "legacyNormal1" | "legacyNormal2" | "legacyNormal3" | "legacyNormal4" => {
                    (0.68, 1.5, neutral)
                }
                "legacyHarsh1" | "legacyHarsh2" | "legacyHarsh3" | "legacyHarsh4" => {
                    (0.49, 1.15, neutral)
                }
                "threePt" => (0.69, 1.5, neutral),
                "twoPt" => (0.64, 1.6, neutral),
                "balanced" => (0.74, 1.55, neutral),
                "soft" => (0.78, 1.8, neutral),
                "harsh" => (0.53, 1.5, neutral),
                "contrasting" => (0.43, 0.95, neutral),
                "flood" => (0.83, 1.2, neutral),
                "morning" => (0.77, 1.0, [1.05, 1.02, 0.89]),
                "sunrise" => (0.61, 0.8, [1.16, 0.97, 0.76]),
                "sunset" => (0.58, 0.65, [1.16, 0.85, 0.68]),
                "chilly" => (0.74, 1.3, [0.83, 0.95, 1.12]),
                "freezing" => (0.70, 1.25, [0.75, 0.91, 1.18]),
                "glow" => (0.84, 2.0, [1.10, 1.05, 0.93]),
                "brightRoom" => (0.92, 1.7, [1.03, 1.02, 0.97]),
                _ => return None,
            };
            let [x, y] = match node.attribute("dir")? {
                "t" => [0.0, -1.0],
                "b" => [0.0, 1.0],
                "l" => [-1.0, 0.0],
                "r" => [1.0, 0.0],
                "tl" => [-1.0, -1.0],
                "tr" => [1.0, -1.0],
                "bl" => [-1.0, 1.0],
                "br" => [1.0, 1.0],
                _ => return None,
            };
            let direction = [x, y, -elevation];
            let direction = match unique(node, "rot")? {
                Some(node) => Rotation::read(node)?.apply(direction),
                None => direction,
            };
            (direction, ambient, tint)
        } else {
            ([-1.0, -1.0, -1.5], 0.69, neutral)
        };
        let norm = direction[0].hypot(direction[1]).hypot(direction[2]);
        Some(Self {
            direction: direction.map(|value| value / norm),
            ambient,
            tint,
        })
    }

    fn illumination(&self, points: [Point; 3], rotation: Rotation) -> (f64, f64, f64) {
        let [a, b, c] = points.map(|point| rotation.apply(point));
        let [x, y, z] = std::array::from_fn(|i| c[i] - a[i]);
        let [u, v, w] = std::array::from_fn(|i| b[i] - a[i]);
        let normal = [y * w - z * v, z * u - x * w, x * v - y * u];
        let norm = normal[0].hypot(normal[1]).hypot(normal[2]);
        if norm <= 1e-7 {
            return (self.ambient, 0.0, 0.0);
        }
        let normal = normal.map(|v| v / norm);
        let dot = |direction: Point| (0..3).map(|i| normal[i] * direction[i]).sum::<f64>();
        let diffuse = dot(self.direction).clamp(0.0, 1.0);
        let [lx, ly, lz] = self.direction;
        let half = [lx, ly, lz - 1.0];
        let half_norm = half[0].hypot(half[1]).hypot(half[2]);
        let glossy = if half_norm > 1e-9 {
            dot(half.map(|v| v / half_norm)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (
            self.ambient + (1.0 - self.ambient) * diffuse,
            if diffuse > 0.0 && self.ambient < 1.0 {
                glossy
            } else {
                0.0
            },
            1.0 - normal[2].abs(),
        )
    }
}

struct Material {
    name: &'static str,
    gloss: f64,
    exponent: f64,
    metal: f64,
    edge: f64,
    opacity: f64,
    warm: bool,
}

impl Material {
    fn read(name: &str) -> Option<Self> {
        // The preset identifiers are standardized. Use their named optical
        // characteristics with the saved light rig rather than one diffuse paint.
        let (name, gloss, exponent, metal, edge, opacity) = match name {
            "legacyMatte" => ("legacyMatte", 0.0, 1.0, 0.0, 0.0, 1.0),
            "legacyPlastic" => ("legacyPlastic", 0.45, 22.0, 0.0, 0.0, 1.0),
            "legacyMetal" => ("legacyMetal", 0.66, 30.0, 0.85, 0.0, 1.0),
            "legacyWireframe" => ("legacyWireframe", 0.0, 1.0, 0.0, 0.0, 0.0),
            "matte" => ("matte", 0.08, 5.0, 0.0, 0.0, 1.0),
            "plastic" => ("plastic", 0.32, 28.0, 0.0, 0.0, 1.0),
            "metal" => ("metal", 0.78, 40.0, 1.0, 0.08, 1.0),
            "warmMatte" => ("warmMatte", 0.08, 5.0, 0.0, 0.0, 1.0),
            "translucentPowder" => ("translucentPowder", 0.22, 5.0, 0.0, 0.10, 0.60),
            "powder" => ("powder", 0.24, 4.0, 0.0, 0.11, 1.0),
            "dkEdge" => ("dkEdge", 0.16, 12.0, 0.0, -0.36, 1.0),
            "softEdge" => ("softEdge", 0.14, 9.0, 0.0, 0.26, 1.0),
            "clear" => ("clear", 0.68, 38.0, 0.0, 0.38, 0.28),
            "flat" | "none" => ("flat", 0.0, 1.0, 0.0, 0.0, 1.0),
            "softmetal" => ("softmetal", 0.47, 9.0, 0.64, 0.14, 1.0),
            _ => return None,
        };
        Some(Self {
            name,
            gloss,
            exponent,
            metal,
            edge,
            opacity,
            warm: name == "warmMatte",
        })
    }

    fn paint(
        &self,
        source: &Paint,
        (light, highlight, grazing): (f64, f64, f64),
        tint: Point,
    ) -> Paint {
        let Paint::Solid { rgb, alpha } = source else {
            return source.clone();
        };
        let Ok(raw) = u32::from_str_radix(rgb, 16) else {
            return source.clone();
        };
        if self.name == "flat" {
            return source.clone();
        }
        let specular = self.gloss * highlight.powf(self.exponent);
        let edge = self.edge * grazing.powi(2);
        let [r, g, b] = [16, 8, 0].map(|shift| {
            let channel = (16 - shift) / 8;
            let color = f64::from((raw >> shift) & 255) / 255.0;
            let warm = if self.warm {
                [0.045, 0.012, -0.034][channel]
            } else {
                0.0
            };
            let response = (color + warm) * light * (1.0 - 0.26 * self.metal)
                + specular * (1.0 - self.metal + color * self.metal);
            let response = if edge >= 0.0 {
                response + (1.0 - response) * edge
            } else {
                response * (1.0 + edge)
            };
            ((response * tint[channel]).clamp(0.0, 1.0) * 255.0).round() as u8
        });
        Paint::Solid {
            rgb: format!("{r:02X}{g:02X}{b:02X}"),
            alpha: alpha * (self.opacity + (1.0 - self.opacity) * grazing.powi(2) * 0.48),
        }
    }
}

fn read_color(node: Xml<'_, '_>, theme: &Theme, placeholder: Option<Color>) -> Option<Paint> {
    let mut colors = node.children().filter(Xml::is_element);
    let color = theme
        .color_with_placeholder(colors.next()?, placeholder)?
        .paint();
    colors.next().is_none().then_some(color)
}

enum Profile {
    Ellipse,
    Polygon(Vec<[f64; 2]>),
}

impl Profile {
    fn read(geometry: &str, custom: Option<Xml<'_, '_>>, frame: Frame) -> Option<Self> {
        let (w, h) = (frame.width, frame.height);
        let polygon = if let Some(custom) = custom {
            let mut paths = drawing(custom, "pathLst")?
                .children()
                .filter(Xml::is_element);
            let path = paths.next()?;
            if paths.next().is_some()
                || !is_element(path, DRAWING_NS, "path")
                || !matches!(path.attribute("fill"), None | Some("norm"))
                || !matches!(path.attribute("stroke"), None | Some("1" | "true"))
                || !matches!(path.attribute("extrusionOk"), None | Some("1" | "true"))
            {
                return None;
            }
            let (pw, ph) = (length(Some(path), "w")?, length(Some(path), "h")?);
            if pw <= 0.0 || ph <= 0.0 {
                return None;
            }
            let mut points = Vec::new();
            let mut commands = path.children().filter(Xml::is_element).peekable();
            while let Some(command) = commands.next() {
                if is_element(command, DRAWING_NS, "close") {
                    if commands.peek().is_some() || command.children().any(|n| n.is_element()) {
                        return None;
                    }
                    if points.first() == points.last() {
                        points.pop();
                    }
                    return Some(Self::Polygon(convex(points)?));
                }
                let expected = if points.is_empty() { "moveTo" } else { "lnTo" };
                if points.len() >= 96 || !is_element(command, DRAWING_NS, expected) {
                    return None;
                }
                let mut coordinates = command.children().filter(Xml::is_element);
                let point = coordinates.next()?;
                if coordinates.next().is_some() || !is_element(point, DRAWING_NS, "pt") {
                    return None;
                }
                let (x, y) = (length(Some(point), "x")?, length(Some(point), "y")?);
                if !(0.0..=pw).contains(&x) || !(0.0..=ph).contains(&y) {
                    return None;
                }
                points.push([w * x / pw, h * y / ph]);
            }
            return None;
        } else {
            match geometry {
                "ellipse" => return Some(Self::Ellipse),
                "rect" | "flowChartProcess" => vec![[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]],
                _ => return None,
            }
        };
        Some(Self::Polygon(polygon))
    }

    fn ring(&self, center: [f64; 2], inset: f64, z: f64) -> Option<Vec<Point>> {
        match self {
            Self::Ellipse => Some(
                (0..ELLIPSE_SIDES)
                    .map(|index| {
                        let (sin, cos) = (index as f64 * TAU / ELLIPSE_SIDES as f64).sin_cos();
                        [
                            center[0] + (center[0] - inset) * cos,
                            center[1] + (center[1] - inset) * sin,
                            z,
                        ]
                    })
                    .collect(),
            ),
            Self::Polygon(points) if inset == 0.0 => {
                Some(points.iter().map(|&[x, y]| [x, y, z]).collect())
            }
            Self::Polygon(points) => {
                let len = points.len();
                let inward = |a: [f64; 2], b: [f64; 2]| {
                    let (x, y) = (b[0] - a[0], b[1] - a[1]);
                    let d = x.hypot(y);
                    [-y / d, x / d]
                };
                let ring = (0..len)
                    .map(|i| {
                        let p = points[i];
                        let a = inward(points[(i + len - 1) % len], p);
                        let b = inward(p, points[(i + 1) % len]);
                        let denominator = 1.0 + a[0] * b[0] + a[1] * b[1];
                        if denominator <= 1e-8 {
                            return None;
                        }
                        Some(std::array::from_fn(|j| {
                            p[j] + inset * (a[j] + b[j]) / denominator
                        }))
                    })
                    .collect::<Option<Vec<[f64; 2]>>>()?;
                // Bevels must remain within every original support plane.
                for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
                    let n = inward(*a, *b);
                    if ring
                        .iter()
                        .any(|q| n[0] * (q[0] - a[0]) + n[1] * (q[1] - a[1]) < inset - 1e-7)
                    {
                        return None;
                    }
                }
                Some(convex(ring)?.into_iter().map(|[x, y]| [x, y, z]).collect())
            }
        }
    }
}

fn convex(mut points: Vec<[f64; 2]>) -> Option<Vec<[f64; 2]>> {
    let n = points.len();
    if n < 3 {
        return None;
    }
    let side = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    if side(points[0], points[1], points[2]) < 0.0 {
        points.reverse();
    }
    // A strictly convex polygon always has all its other vertices on the same
    // side of each oriented edge. This also excludes self-intersecting rings.
    (0..n)
        .all(|i| {
            let j = (i + 1) % n;
            (0..n)
                .filter(|&k| k != i && k != j)
                .all(|k| side(points[i], points[j], points[k]) > 1e-7)
        })
        .then_some(points)
}

#[derive(Clone, Copy)]
struct Bevel {
    width: f64,
    height: f64,
    round: bool,
}

impl Bevel {
    fn read(node: Xml<'_, '_>, half_edge: f64) -> Option<Self> {
        let width = coordinate(node, "w", 76200, false)?;
        let height = coordinate(node, "h", 76200, false)?;
        if !(width < half_edge && height <= half_edge * 2.0) {
            return None;
        }
        let round = match node.attribute("prst").unwrap_or("circle") {
            "angle" => false,
            "circle" => true,
            _ => return None,
        };
        Some(Self {
            width,
            height,
            round,
        })
    }

    fn profile(self) -> impl Iterator<Item = (f64, f64)> {
        let steps = if self.round { ROUND_BEVEL_STEPS } else { 1 };
        (1..=steps).map(move |index| {
            let t = index as f64 / steps as f64;
            let (inset, rise) = if self.round {
                let (sine, cosine) = (FRAC_PI_2 * t).sin_cos();
                (1.0 - cosine, sine)
            } else {
                (t, t)
            };
            (self.width * inset, self.height * rise)
        })
    }
}

struct Face<'a> {
    points: Vec<Point>,
    kind: &'static str,
    paint: &'a Paint,
}

struct Surface {
    points: Vec<Point>,
    kind: &'static str,
    paint: Paint,
    depth: f64,
    faces_viewer: bool,
}

pub(super) struct Scene {
    surfaces: Vec<Surface>,
    text: Option<Matrix>,
    material: &'static str,
    contour: Option<(Paint, f64)>,
}

impl Scene {
    pub(super) fn read(
        geometry: &str,
        custom: Option<Xml<'_, '_>>,
        frame: Frame,
        props: Option<Xml<'_, '_>>,
        inherited: Option<Xml<'_, '_>>,
        fill: &Paint,
        theme: &Theme,
        placeholder: Option<Color>,
        body: Option<Xml<'_, '_>>,
    ) -> Option<Self> {
        if !matches!(fill, Paint::Solid { alpha, .. } if *alpha == 1.0)
            || frame.width.min(frame.height) <= 1e-4
        {
            return None;
        }
        let source = |name| {
            let local = match props {
                Some(node) => unique(node, name)?,
                None => None,
            };
            let base = match inherited {
                Some(node) => unique(node, name)?,
                None => None,
            };
            Some(if props.and_then(drawing_effects).is_some() {
                local
            } else {
                local.or(base)
            })
        };
        let scene = source("scene3d")?;
        let properties = source("sp3d")?;
        if scene.is_none() && properties.is_none() {
            return None;
        }
        let profile = Profile::read(geometry, custom, frame)?;
        if let Some(node) = scene {
            if unique(node, "backdrop")?.is_some() || unique(node, "extLst")?.is_some() {
                return None;
            }
        }
        let camera = match scene {
            Some(scene) => Camera::read(unique(scene, "camera")??)?,
            None => Camera::default(),
        };
        let mut depth = 0.0;
        let mut z = 0.0;
        let mut front = None;
        let mut back = None;
        let mut material = Material::read("warmMatte")?;
        let mut extrusion = fill.clone();
        let mut contour = None;
        if let Some(shape) = properties {
            depth = coordinate(shape, "extrusionH", 0, false)?;
            z = -coordinate(shape, "z", 0, true)?;
            if unique(shape, "extLst")?.is_some() {
                return None;
            }
            let contour_width = coordinate(shape, "contourW", 0, false)?;
            if contour_width > 0.0 {
                let color = match unique(shape, "contourClr")? {
                    Some(node) => read_color(node, theme, placeholder)?,
                    None => fill.clone(),
                };
                contour = Some((color, contour_width));
            }
            let edge = frame.width.min(frame.height) / 2.0;
            if let Some(bevel) = unique(shape, "bevelT")? {
                front = Some(Bevel::read(bevel, edge)?);
            }
            if let Some(bevel) = unique(shape, "bevelB")? {
                back = Some(Bevel::read(bevel, edge)?);
            }
            material = Material::read(shape.attribute("prstMaterial").unwrap_or("warmMatte"))?;
            if let Some(color) = unique(shape, "extrusionClr")? {
                extrusion = read_color(color, theme, placeholder)?;
                if !matches!(extrusion, Paint::Solid { alpha, .. } if alpha == 1.0) {
                    return None;
                }
            }
        }
        let rig = match scene {
            Some(scene) => unique(scene, "lightRig")?,
            None => None,
        };
        let light = Light::read(rig)?;
        let [w, h] = [frame.width, frame.height];
        let center = [w / 2.0, h / 2.0];
        let points = |inset, z| profile.ring(center, inset, z);
        let mut faces = Vec::new();
        let mut near = points(0.0, z)?;
        let mut far = points(0.0, z + depth)?;
        if depth > 0.0 {
            band(&mut faces, &near, &far, "extrusion", &extrusion);
        }
        let mut face_z = z;
        for (inset, rise) in front.into_iter().flat_map(Bevel::profile) {
            face_z = z - rise;
            let next = points(inset, face_z)?;
            band(&mut faces, &next, &near, "bevel-front", fill);
            near = next;
        }
        for (inset, rise) in back.into_iter().flat_map(Bevel::profile) {
            let next = points(inset, z + depth + rise)?;
            band(&mut faces, &far, &next, "bevel-back", fill);
            far = next;
        }
        faces.push(Face {
            points: near,
            kind: "front",
            paint: fill,
        });
        if depth > 0.0 || front.is_some() || back.is_some() {
            far.reverse();
            faces.push(Face {
                points: far,
                kind: "back",
                paint: fill,
            });
        }
        let mut surfaces = Vec::new();
        for face in faces {
            let points = face
                .points
                .iter()
                .map(|&point| camera.project(point, center))
                .collect::<Option<Vec<_>>>()?;
            let signed = winding(&points);
            if signed > 1e-7 || (material.opacity < 1.0 && signed < -1e-7) {
                let depth = points.iter().map(|point| point[2]).sum::<f64>() / points.len() as f64;
                let illumination = light.illumination(
                    [face.points[0], face.points[1], face.points[2]],
                    camera.rotation,
                );
                surfaces.push(Surface {
                    points,
                    kind: face.kind,
                    paint: material.paint(face.paint, illumination, light.tint),
                    depth,
                    faces_viewer: signed > 0.0,
                });
            }
        }
        if surfaces.is_empty() {
            return None;
        }
        surfaces.sort_by(|a, b| b.depth.total_cmp(&a.depth));
        let mut text = None;
        if let Some(body) = body {
            let body_properties = body
                .children()
                .find(|&node| is_element(node, DRAWING_NS, "bodyPr"));
            if body_properties.is_some_and(|props| {
                props.children().any(|node| {
                    ["scene3d", "sp3d", "flatTx"]
                        .iter()
                        .any(|name| is_element(node, DRAWING_NS, name))
                })
            }) {
                return None;
            }
            let has_text = body
                .descendants()
                .any(|node| is_element(node, DRAWING_NS, "t") && node.text().is_some());
            if has_text
                && surfaces
                    .iter()
                    .any(|surface| surface.kind == "front" && surface.faces_viewer)
            {
                let [a, b, c, d] = [
                    [0.0, 0.0, face_z],
                    [w, 0.0, face_z],
                    [0.0, h, face_z],
                    [w, h, face_z],
                ]
                .map(|point| camera.project(point, center));
                let (a, b, c, d) = (a?, b?, c?, d?);
                if (0..2).any(|i| (d[i] + a[i] - b[i] - c[i]).abs() > 1e-6) {
                    return None;
                }
                text = Some(
                    Matrix {
                        a: (b[0] - a[0]) / w,
                        b: (b[1] - a[1]) / w,
                        c: (c[0] - a[0]) / h,
                        d: (c[1] - a[1]) / h,
                        x: a[0],
                        y: a[1],
                    }
                    .checked()
                    .ok()?,
                );
            }
        }
        Some(Self {
            surfaces,
            text,
            material: material.name,
            contour,
        })
    }

    pub(super) fn render(&self, out: &mut String, line: &str) -> std::fmt::Result {
        write!(
            out,
            r#"<g data-drawingml-depth="" data-drawingml-material="{}">"#,
            self.material
        )?;
        for face in &self.surfaces {
            write!(out, r#"<path data-drawingml-face="{}" d=""#, face.kind)?;
            for (index, &[x, y, _]) in face.points.iter().enumerate() {
                let command = if index == 0 { 'M' } else { 'L' };
                write!(out, "{command} {x:.3} {y:.3} ")?;
            }
            let (paint, stroke) = if self.material == "legacyWireframe" {
                let stroke = match &face.paint {
                    Paint::Solid { rgb, .. } => Paint::solid(rgb),
                    other => other.clone(),
                };
                (
                    Paint::None.attributes("fill"),
                    format!(r#"{} stroke-width="1""#, stroke.attributes("stroke")),
                )
            } else if face.kind == "front" && face.faces_viewer {
                (face.paint.attributes("fill"), line.to_owned())
            } else {
                (face.paint.attributes("fill"), r#"stroke="none""#.to_owned())
            };
            if let Some((contour, width)) = self
                .contour
                .as_ref()
                .filter(|_| face.faces_viewer && matches!(face.kind, "front" | "back"))
            {
                write!(
                    out,
                    r#"Z" {paint} {} stroke-width="{width:.3}"/>"#,
                    contour.attributes("stroke")
                )?;
            } else {
                write!(out, r#"Z" {paint} {stroke}/>"#)?;
            }
        }
        out.push_str("</g>");
        Ok(())
    }

    pub(super) fn text_matrix(&self) -> Option<Matrix> {
        self.text
    }
}

fn band<'a>(
    faces: &mut Vec<Face<'a>>,
    near: &[Point],
    far: &[Point],
    kind: &'static str,
    paint: &'a Paint,
) {
    for index in 0..near.len() {
        let next = (index + 1) % near.len();
        faces.push(Face {
            points: vec![near[next], near[index], far[index], far[next]],
            kind,
            paint,
        });
    }
}

fn winding(points: &[Point]) -> f64 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a[0] * b[1] - a[1] * b[0])
        .sum()
}
