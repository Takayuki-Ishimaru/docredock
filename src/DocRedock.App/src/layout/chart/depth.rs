use std::{
    collections::BTreeMap,
    f64::consts::{FRAC_PI_2, TAU},
    fmt::Write,
    ops::RangeInclusive,
};

use super::{
    axis, category_slot, flag, has_paint, is_element, label, special, unique_child, Area,
    BlankDisplay, Chart, ChartGeometry, Grouping, Kind, Outline, Paint, Theme, Xml, CHART_NS,
};

#[derive(Clone, Copy)]
pub(super) struct View {
    pitch: f64,
    yaw: f64,
    height: f64,
    depth: f64,
    perspective: f64,
    right_angles: bool,
    gap_width: f64,
    gap_depth: f64,
    clustered: bool,
    bar_shape: BarShape,
}

const ROUND_BAR_SEGMENTS: usize = 20;
const MAX_BAR_FACES: usize = 32_768;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum BarShape {
    #[default]
    Box,
    Cylinder,
    Cone,
    ConeToMax,
    Pyramid,
    PyramidToMax,
}

impl BarShape {
    fn read(parent: Xml<'_, '_>) -> Option<Option<Self>> {
        let Some(shape) = unique_child(parent, "shape")? else {
            return Some(None);
        };
        let shape = match shape.attribute("val").unwrap_or("box") {
            "box" => Self::Box,
            "cylinder" => Self::Cylinder,
            "cone" => Self::Cone,
            "coneToMax" => Self::ConeToMax,
            "pyramid" => Self::Pyramid,
            "pyramidToMax" => Self::PyramidToMax,
            _ => return None,
        };
        Some(Some(shape))
    }

    fn rounded(self) -> bool {
        matches!(self, Self::Cylinder | Self::Cone | Self::ConeToMax)
    }

    fn face_budget(self) -> usize {
        if self.rounded() {
            ROUND_BAR_SEGMENTS + 2
        } else {
            6
        }
    }

    fn radii(self, untrimmed: [f64; 2], visible: [f64; 2], limits: [f64; 3]) -> [f64; 2] {
        let [from, to] = untrimmed;
        let [base, lower, upper] = limits;
        let (base, apex) = match self {
            Self::Box | Self::Cylinder => return [1.0, 1.0],
            Self::Cone | Self::Pyramid => (from, to),
            Self::ConeToMax | Self::PyramidToMax => (base, if to >= base { upper } else { lower }),
        };
        if (apex - base).abs() <= f64::EPSILON {
            return [1.0, 1.0];
        }
        visible.map(|position| (1.0 - (position - base) / (apex - base)).clamp(0.0, 1.0))
    }
}

pub(super) enum SeriesStyle {
    Other,
    Bar(Option<BarShape>),
    Pie(PieExplosion),
}

impl SeriesStyle {
    pub(super) fn read(
        node: Xml<'_, '_>,
        kind: Kind,
        values: &BTreeMap<usize, f64>,
    ) -> Option<Self> {
        Some(if kind.is_bar() {
            Self::Bar(BarShape::read(node)?)
        } else if matches!(kind, Kind::Pie) {
            Self::Pie(PieExplosion::read(node, values)?)
        } else {
            Self::Other
        })
    }

    fn bar_shape(&self, default: BarShape) -> BarShape {
        match self {
            Self::Bar(Some(shape)) => *shape,
            _ => default,
        }
    }
}

pub(super) struct PieExplosion {
    series: u32,
    points: BTreeMap<usize, u32>,
}

impl PieExplosion {
    fn read(node: Xml<'_, '_>, values: &BTreeMap<usize, f64>) -> Option<Self> {
        let amount = |node: Xml<'_, '_>| {
            let amount = node.attribute("val").unwrap_or("0").parse::<u32>().ok()?;
            (amount <= 400).then_some(amount)
        };
        let series = match unique_child(node, "explosion")? {
            Some(node) => amount(node)?,
            None => 0,
        };
        let mut points = BTreeMap::new();
        for point in node
            .children()
            .filter(|&point| is_element(point, CHART_NS, "dPt"))
        {
            let Some(explosion) = unique_child(point, "explosion")? else {
                continue;
            };
            let index = unique_child(point, "idx")??
                .attribute("val")?
                .parse()
                .ok()?;
            if values.contains_key(&index) && points.insert(index, amount(explosion)?).is_some() {
                return None;
            }
        }
        Some(Self { series, points })
    }

    fn for_point(&self, index: usize) -> u32 {
        self.points.get(&index).copied().unwrap_or(self.series)
    }
}

fn setting(
    parent: Xml<'_, '_>,
    key: &str,
    default: i32,
    range: RangeInclusive<i32>,
) -> Option<f64> {
    let value = match unique_child(parent, key)? {
        Some(node) => match node.attribute("val") {
            Some(raw) => {
                let raw = match key {
                    "hPercent" | "depthPercent" | "gapWidth" | "gapDepth" => {
                        raw.strip_suffix('%').unwrap_or(raw)
                    }
                    _ => raw,
                };
                raw.parse().ok()?
            }
            None => default,
        },
        None => default,
    };
    range.contains(&value).then_some(f64::from(value))
}

impl View {
    pub(super) fn read(chart: Xml<'_, '_>, plot: Xml<'_, '_>, kind: Kind) -> Option<Self> {
        let view = unique_child(chart, "view3D")??;
        unique_child(view, "rAngAx")?;
        let x = setting(view, "rotX", 0, -90..=90)?;
        let y = setting(view, "rotY", 0, 0..=360)?;
        let height = setting(view, "hPercent", 100, 5..=500)?;
        let depth = setting(view, "depthPercent", 100, 20..=2000)?;
        let perspective = setting(view, "perspective", 0, 0..=240)?;
        let right_angles = flag(view, "rAngAx", false)? && !matches!(kind, Kind::Pie);
        let bar_shape = if kind.is_bar() {
            BarShape::read(plot)?.unwrap_or_default()
        } else {
            BarShape::Box
        };
        Some(Self {
            pitch: x.to_radians(),
            yaw: y.to_radians(),
            height: height / 100.0,
            depth: depth / 100.0,
            // The transitional chart schema stores half-degree units.
            perspective: if right_angles {
                0.0
            } else {
                (perspective / 2.0).to_radians()
            },
            right_angles,
            gap_width: setting(plot, "gapWidth", 150, 0..=500)? / 100.0,
            gap_depth: setting(plot, "gapDepth", 150, 0..=500)? / 100.0,
            clustered: super::value(plot, "grouping") == Some("clustered"),
            bar_shape,
        })
    }
}

type Point = [f64; 3];

#[derive(Clone, Copy)]
struct Projected {
    x: f64,
    y: f64,
    depth: f64,
}

struct Camera {
    view: View,
    extent: Point,
    distance: Option<f64>,
    scale: f64,
    origin: (f64, f64),
}

impl Camera {
    fn new(view: View, extent: Point, area: Area) -> Option<Self> {
        if area.width < 12.0 || area.height < 12.0 {
            return None;
        }
        let radius = extent[0].hypot(extent[1]).hypot(extent[2]) / 2.0;
        let mut camera = Self {
            view,
            extent,
            // Keep the entire plot volume in front of the perspective near plane.
            distance: (view.perspective > 0.0).then(|| radius / (view.perspective / 2.0).sin()),
            scale: 1.0,
            origin: (0.0, 0.0),
        };
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for x in [0.0, extent[0]] {
            for y in [0.0, extent[1]] {
                for z in [0.0, extent[2]] {
                    let point = camera.project([x, y, z]);
                    bounds[0] = bounds[0].min(point.x);
                    bounds[1] = bounds[1].min(point.y);
                    bounds[2] = bounds[2].max(point.x);
                    bounds[3] = bounds[3].max(point.y);
                }
            }
        }
        let width = bounds[2] - bounds[0];
        let height = bounds[3] - bounds[1];
        if !width.is_finite() || !height.is_finite() || width < 1.0e-8 || height < 1.0e-8 {
            return None;
        }
        camera.scale = ((area.width - 6.0) / width).min((area.height - 6.0) / height);
        camera.origin = (
            area.left + area.width / 2.0 - (bounds[0] + bounds[2]) * camera.scale / 2.0,
            area.top + area.height / 2.0 - (bounds[1] + bounds[3]) * camera.scale / 2.0,
        );
        Some(camera)
    }

    fn project(&self, [x, y, z]: Point) -> Projected {
        let (x, y, z) = (
            x - self.extent[0] / 2.0,
            y - self.extent[1] / 2.0,
            z - self.extent[2] / 2.0,
        );
        let (sy, cy) = self.view.yaw.sin_cos();
        let (sp, cp) = self.view.pitch.sin_cos();
        let (x, y, depth) = if self.view.right_angles {
            // Oblique projection preserves the front plane’s right angles.
            (x + z * sy, -y - z * sp, z - x * sy - y * sp)
        } else {
            let horizontal = x * cy + z * sy;
            let receding = -x * sy + z * cy;
            (horizontal, -y * cp - receding * sp, receding * cp - y * sp)
        };
        let scale = self.scale
            * self
                .distance
                .map_or(1.0, |distance| distance / (distance + depth));
        Projected {
            x: self.origin.0 + x * scale,
            y: self.origin.1 + y * scale,
            depth,
        }
    }
}

pub(super) struct Plan {
    camera: Camera,
}

impl Plan {
    pub(super) fn new(
        chart: &Chart,
        area: Area,
        geometry: Option<&ChartGeometry>,
        surface: Option<&(&special::SurfaceStyle, special::SurfacePlan)>,
    ) -> Option<Self> {
        let view = chart.depth_view?;
        if chart
            .series
            .iter()
            .any(|series| series.depth_style.is_none())
        {
            return None;
        }
        if chart.kind.is_bar()
            && chart
                .series
                .iter()
                .map(|series| {
                    let shape = series
                        .depth_style
                        .as_ref()
                        .map_or(view.bar_shape, |style| style.bar_shape(view.bar_shape));
                    series.values.len() * shape.face_budget()
                })
                .sum::<usize>()
                > MAX_BAR_FACES
        {
            return None;
        }
        if matches!(chart.kind, Kind::Surface) {
            let (style, surface) = surface?;
            if chart.count < 2
                || chart.series.len() < 2
                || (!style.wireframe
                    && (chart.count - 1)
                        * (chart.series.len() - 1)
                        * surface.projected_bands().len()
                        > 16_384)
                || !chart.series.windows(2).any(|rows| {
                    rows[0].values.keys().any(|&i| {
                        rows[0].values.contains_key(&(i + 1))
                            && rows[1].values.contains_key(&i)
                            && rows[1].values.contains_key(&(i + 1))
                    })
                })
            {
                return None;
            }
        }
        if matches!(chart.kind, Kind::Lines | Kind::Areas) {
            let geometry = geometry?;
            if chart
                .series
                .iter()
                .any(|series| series.smooth == Some(true))
                || geometry.points.iter().flatten().any(|point| {
                    point.to < geometry.min
                        || point.to > geometry.max
                        || (matches!(chart.kind, Kind::Areas)
                            && chart.grouping != Grouping::Standard
                            && (point.from < geometry.min || point.from > geometry.max))
                })
            {
                // The flat plot preserves smoothing and viewport clipping.
                return None;
            }
        }
        let extent = if matches!(chart.kind, Kind::Pie) {
            // A pie's disc lies in XZ, with the height applied to its extrusion.
            [1.0, 0.18 * view.height, view.depth]
        } else {
            [1.0, view.height, view.depth]
        };
        Some(Self {
            camera: Camera::new(view, extent, area)?,
        })
    }

    pub(super) fn projection(&self) -> &'static str {
        match (
            self.camera.view.right_angles,
            self.camera.distance.is_some(),
        ) {
            (true, _) => "oblique-3d",
            (_, true) => "perspective-3d",
            _ => "orthographic-3d",
        }
    }

    pub(super) fn draw(
        self,
        out: &mut String,
        chart: &Chart,
        geometry: Option<&ChartGeometry>,
        surface: Option<&(&special::SurfaceStyle, special::SurfacePlan)>,
        theme: &Theme,
    ) -> std::fmt::Result {
        let mut scene = Scene {
            plan: &self,
            items: Vec::new(),
        };
        if matches!(chart.kind, Kind::Pie) {
            scene.pie(chart, theme);
        } else if let Some(geometry) = geometry {
            write!(
                out,
                r#"<g data-axis-min="{}" data-axis-max="{}">"#,
                geometry.min, geometry.max
            )?;
            scene.grid(out, chart, geometry)?;
            match chart.kind {
                Kind::Columns | Kind::Bars => scene.bars(chart, geometry),
                Kind::Lines | Kind::Areas => scene.strokes(chart, geometry),
                Kind::Surface => {
                    if let Some((style, surface)) = surface {
                        scene.surface(chart, geometry, style, surface);
                    }
                }
                _ => {}
            }
            scene.draw(out, chart)?;
            out.push_str("</g>");
            return Ok(());
        }
        scene.draw(out, chart)
    }
}

struct Scene<'a> {
    plan: &'a Plan,
    items: Vec<Item>,
}

enum Graphic {
    Face {
        points: Vec<Projected>,
        kind: &'static str,
        light: f64,
    },
    Outline {
        points: Vec<Projected>,
        kind: &'static str,
        width: f64,
    },
    Line(Projected, Projected),
    Marker(Projected),
}

struct Item {
    z: f64,
    graphic: Graphic,
    paint: Paint,
    point: Option<(usize, usize, f64)>,
}

const AXIS_FLOOR: &str = "F6F8FB";
const AXIS_WALL: &str = "F0F3F8";
const GRID: &str = "C6CEDB";

fn shape_path(out: &mut String, points: &[Projected]) -> std::fmt::Result {
    for (index, point) in points.iter().enumerate() {
        let command = if index == 0 { 'M' } else { 'L' };
        write!(out, "{command} {:.3} {:.3} ", point.x, point.y)?;
    }
    out.push('Z');
    Ok(())
}

fn signed_area(points: &[Projected]) -> f64 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum()
}

fn projected_hull(mut points: Vec<Projected>) -> Vec<Projected> {
    fn half(points: impl Iterator<Item = Projected>) -> Vec<Projected> {
        let mut edge: Vec<Projected> = Vec::new();
        for point in points {
            while let [.., a, b] = edge.as_slice() {
                let area = (b.x - a.x) * (point.y - a.y) - (b.y - a.y) * (point.x - a.x);
                if area > 0.0 {
                    break;
                }
                edge.pop();
            }
            edge.push(point);
        }
        edge.pop();
        edge
    }
    points.sort_by(|a, b| {
        a.x.total_cmp(&b.x)
            .then(a.y.total_cmp(&b.y))
            .then(a.depth.total_cmp(&b.depth))
    });
    points.dedup_by(|a, b| a.x == b.x && a.y == b.y);
    let mut hull = half(points.iter().copied());
    hull.extend(half(points.into_iter().rev()));
    hull
}

impl Scene<'_> {
    fn face(
        &mut self,
        points: &[Point],
        paint: &Paint,
        kind: &'static str,
        light: f64,
        point: Option<(usize, usize, f64)>,
        two_sided: bool,
    ) {
        if !has_paint(paint) {
            return;
        }
        let points: Vec<_> = points
            .iter()
            .map(|&point| self.plan.camera.project(point))
            .collect();
        let area = signed_area(&points);
        if area > 1.0e-7 || two_sided && area < -1.0e-7 {
            let z = points.iter().map(|point| point.depth).sum::<f64>() / points.len() as f64;
            self.items.push(Item {
                z,
                graphic: Graphic::Face {
                    points,
                    kind,
                    light,
                },
                paint: paint.clone(),
                point,
            });
        }
    }

    fn outline(
        &mut self,
        points: Vec<Projected>,
        kind: &'static str,
        outline: &Outline,
        point: Option<(usize, usize, f64)>,
    ) {
        if points.len() < 2 {
            return;
        }
        let z = points.iter().map(|p| p.depth).fold(f64::INFINITY, f64::min) - 1e-8;
        self.items.push(Item {
            z,
            graphic: Graphic::Outline {
                points,
                kind,
                width: outline.width,
            },
            paint: outline.paint.clone(),
            point,
        });
    }

    fn line(&mut self, a: Point, b: Point, paint: &Paint) {
        let a = self.plan.camera.project(a);
        let b = self.plan.camera.project(b);
        self.items.push(Item {
            z: (a.depth + b.depth) / 2.0,
            graphic: Graphic::Line(a, b),
            paint: paint.clone(),
            point: None,
        });
    }

    fn marker(&mut self, point: Point, paint: &Paint, meta: (usize, usize, f64)) {
        let point = self.plan.camera.project(point);
        self.items.push(Item {
            z: point.depth - 1.0e-8,
            graphic: Graphic::Marker(point),
            paint: paint.clone(),
            point: Some(meta),
        });
    }

    fn grid(&self, out: &mut String, chart: &Chart, geometry: &ChartGeometry) -> std::fmt::Result {
        let camera = &self.plan.camera;
        let [width, height, depth] = camera.extent;
        let project = |p| camera.project(p);
        let near = if project([0.0, 0.0, 0.0]).depth <= project([0.0, 0.0, depth]).depth {
            0.0
        } else {
            depth
        };
        let far = depth - near;
        for (world, fill) in [
            (
                [
                    [0.0, 0.0, 0.0],
                    [width, 0.0, 0.0],
                    [width, 0.0, depth],
                    [0.0, 0.0, depth],
                ],
                AXIS_FLOOR,
            ),
            (
                [
                    [0.0, 0.0, far],
                    [width, 0.0, far],
                    [width, height, far],
                    [0.0, height, far],
                ],
                AXIS_WALL,
            ),
        ] {
            out.push_str(r#"<path data-chart-depth-grid="" d=""#);
            shape_path(out, &world.map(project))?;
            write!(
                out,
                r##"" fill="#{fill}" stroke="#{GRID}" stroke-width="0.75"/>"##
            )?;
        }
        let horizontal = matches!(chart.kind, Kind::Bars);
        for (fraction, caption) in geometry.ticks(chart) {
            let [a, b] = if horizontal {
                [
                    [fraction * width, 0.0, far],
                    [fraction * width, height, far],
                ]
            } else {
                [
                    [0.0, fraction * height, far],
                    [width, fraction * height, far],
                ]
            };
            let (a, b) = (project(a), project(b));
            axis(out, a.x, a.y, b.x, b.y, GRID)?;
            if chart.axes.visible {
                let tick = project(if horizontal {
                    [fraction * width, 0.0, near]
                } else {
                    [0.0, fraction * height, near]
                });
                if horizontal {
                    label(out, tick.x, tick.y + 11.0, "middle", 8.0, &caption)?;
                } else {
                    label(out, tick.x - 4.0, tick.y + 2.0, "end", 8.0, &caption)?;
                }
            }
        }
        if chart.axes.categories_visible {
            for index in (0..chart.count).step_by(chart.count.div_ceil(9)) {
                let cat = (category_slot(chart, index) as f64 + 0.5) / chart.count as f64;
                let tick = project(if horizontal {
                    [0.0, (1.0 - cat) * height, near]
                } else {
                    [cat * width, 0.0, near]
                });
                let name: String = chart.category(index).chars().take(18).collect();
                if horizontal {
                    label(out, tick.x - 4.0, tick.y + 2.0, "end", 8.0, &name)?;
                } else {
                    label(out, tick.x, tick.y + 11.0, "middle", 8.0, &name)?;
                }
            }
        }
        if chart.axes.series_visible
            && chart.series.len() > 1
            && !self.plan.camera.view.clustered
            && (matches!(chart.kind, Kind::Surface) || chart.grouping == Grouping::Standard)
        {
            for (index, series) in chart.series.iter().enumerate() {
                let z = self.series_depth(chart, index).0;
                let tick = project([width, 0.0, z]);
                let name: String = series.name.chars().take(12).collect();
                label(out, tick.x + 4.0, tick.y + 7.0, "start", 8.0, &name)?;
            }
        }
        Ok(())
    }

    fn series_depth(&self, chart: &Chart, index: usize) -> (f64, f64) {
        let view = self.plan.camera.view;
        let depth = self.plan.camera.extent[2];
        let separate = matches!(chart.kind, Kind::Surface)
            || !view.clustered && chart.grouping == Grouping::Standard;
        let count = if separate { chart.series.len() } else { 1 };
        let index = match (separate, chart.axes.series_reversed) {
            (true, true) => chart.series.len() - 1 - index,
            (true, false) => index,
            _ => 0,
        };
        let cell = depth / count as f64;
        (cell * (index as f64 + 0.5), cell / (1.0 + view.gap_depth))
    }

    fn bars(&mut self, chart: &Chart, geometry: &ChartGeometry) {
        let extent = self.plan.camera.extent;
        let view = self.plan.camera.view;
        let across = if view.clustered {
            chart.series.len()
        } else {
            1
        };
        let interval = 1.0 / chart.count as f64;
        let cluster = interval / (1.0 + view.gap_width);
        let width = cluster / across as f64;
        let stacked = chart.grouping != Grouping::Standard;
        let horizontal = matches!(chart.kind, Kind::Bars);
        let normalized = |value| geometry.normalize(chart.axes.value_reversed, value);
        let baseline = normalized(if stacked { 0.0 } else { geometry.cross });
        let limits =
            geometry
                .points
                .iter()
                .flatten()
                .fold([baseline; 3], |[base, low, high], point| {
                    let position = normalized(point.to);
                    [base, low.min(position), high.max(position)]
                });
        for (index, points) in geometry.points.iter().enumerate() {
            let series = &chart.series[index];
            let (z, thickness) = self.series_depth(chart, index);
            let shape = series
                .depth_style
                .as_ref()
                .map_or(view.bar_shape, |style| style.bar_shape(view.bar_shape));
            for &point in points {
                let Some(value) = point.raw else { continue };
                let start = if stacked {
                    normalized(point.from)
                } else {
                    baseline
                };
                let end = normalized(point.to);
                let a = start.min(end).clamp(0.0, 1.0);
                let b = start.max(end).clamp(0.0, 1.0);
                if a == b {
                    continue;
                }
                let center = interval * (category_slot(chart, point.index) as f64 + 0.5);
                let c = center - cluster / 2.0
                    + if view.clustered {
                        index as f64 * width
                    } else {
                        0.0
                    };
                let paint = series
                    .point_colors
                    .get(&point.index)
                    .unwrap_or(&series.color);
                let outline = series.point_outline(point.index);
                if !has_paint(paint) && outline.is_none() {
                    continue;
                }
                let metadata = Some((index, point.index, value));
                let place = |across, value, depth| {
                    if horizontal {
                        [value, (1.0 - across) * extent[1], depth]
                    } else {
                        [across, value * extent[1], depth]
                    }
                };
                if shape == BarShape::Box {
                    let (near, far) = if horizontal {
                        (c + width, c)
                    } else {
                        (c, c + width)
                    };
                    self.prism(
                        place(near, a, z - thickness / 2.0),
                        place(far, b, z + thickness / 2.0),
                        paint,
                        outline,
                        metadata,
                    );
                    continue;
                }
                let ends = [a, b];
                let radii = shape.radii([start, end], ends, limits);
                let ring_point = |[u, v]: [f64; 2], plane: usize| {
                    let scale = radii[plane];
                    place(
                        c + width * (0.5 + u * scale / 2.0),
                        ends[plane],
                        z + v * thickness * scale / 2.0,
                    )
                };
                self.shaped_bar(shape, ring_point, paint, outline, metadata);
            }
        }
    }

    fn shaped_bar(
        &mut self,
        shape: BarShape,
        place: impl Fn([f64; 2], usize) -> Point,
        paint: &Paint,
        outline: Option<&Outline>,
        metadata: Option<(usize, usize, f64)>,
    ) {
        let rounded = shape.rounded();
        let sides = if rounded { ROUND_BAR_SEGMENTS } else { 4 };
        let corners = [[-1.0, -1.0], [-1.0, 1.0], [1.0, 1.0], [1.0, -1.0]];
        let corner = |i: usize| {
            if rounded {
                let angle = i as f64 / sides as f64 * TAU;
                let (sine, cosine) = angle.sin_cos();
                [cosine, -sine]
            } else {
                corners[i]
            }
        };
        let low: Vec<_> = (0..sides).map(|i| place(corner(i), 0)).collect();
        let high: Vec<_> = (0..sides).map(|i| place(corner(i), 1)).collect();
        if let Some(outline) = outline {
            let points = low
                .iter()
                .chain(&high)
                .map(|&point| self.plan.camera.project(point))
                .collect();
            self.outline(projected_hull(points), "bar", outline, metadata);
        }
        let (cap, side) = match shape {
            BarShape::Cylinder => ("cylinder-cap", "cylinder-side"),
            BarShape::Cone => ("cone-cap", "cone-side"),
            BarShape::ConeToMax => ("cone-to-max-cap", "cone-to-max-side"),
            BarShape::Pyramid => ("pyramid-cap", "pyramid-side"),
            BarShape::PyramidToMax => ("pyramid-to-max-cap", "pyramid-to-max-side"),
            BarShape::Box => return,
        };
        let yaw = self.plan.camera.view.yaw;
        for i in 0..sides {
            let next = (i + 1) % sides;
            let light =
                0.8 + 0.17 * ((i as f64 + 0.5) / sides as f64 * TAU - yaw - FRAC_PI_2).cos();
            self.face(
                &[low[i], low[next], high[next], high[i]],
                paint,
                side,
                light,
                metadata,
                false,
            );
        }
        self.face(&high, paint, cap, 0.9, metadata, false);
        let reversed: Vec<_> = low.into_iter().rev().collect();
        self.face(&reversed, paint, cap, 0.72, metadata, false);
    }

    fn prism(
        &mut self,
        [x0, y0, z0]: Point,
        [x1, y1, z1]: Point,
        paint: &Paint,
        outline: Option<&Outline>,
        point: Option<(usize, usize, f64)>,
    ) {
        let corners = [
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ];
        if let Some(outline) = outline {
            let points = corners
                .into_iter()
                .map(|point| self.plan.camera.project(point))
                .collect();
            self.outline(projected_hull(points), "bar", outline, point);
        }
        for (indices, kind, light) in [
            ([0, 3, 2, 1], "front", 1.0),
            ([4, 5, 6, 7], "back", 0.93),
            ([0, 4, 7, 3], "side", 0.76),
            ([1, 2, 6, 5], "side", 0.76),
            ([3, 7, 6, 2], "top", 0.89),
            ([0, 1, 5, 4], "bottom", 0.72),
        ] {
            self.face(
                &indices.map(|index| corners[index]),
                paint,
                kind,
                light,
                point,
                false,
            );
        }
    }

    fn strokes(&mut self, chart: &Chart, geometry: &ChartGeometry) {
        let height = self.plan.camera.extent[1];
        let area = matches!(chart.kind, Kind::Areas);
        for (index, points) in geometry.points.iter().enumerate() {
            let series = &chart.series[index];
            let (z, thickness) = self.series_depth(chart, index);
            let depth = if area { z - thickness / 2.0 } else { z };
            let location = |point: super::PlotPoint, value| {
                [
                    (category_slot(chart, point.index) as f64 + 0.5) / chart.count as f64,
                    geometry.normalize(chart.axes.value_reversed, value) * height,
                    depth,
                ]
            };
            for pair in points.windows(2) {
                let [left, right] = [pair[0], pair[1]];
                if right.index != left.index + 1 && chart.blanks != BlankDisplay::Span {
                    continue;
                }
                let a = location(left, left.to);
                let b = location(right, right.to);
                if area {
                    let bottom = |point: super::PlotPoint| {
                        location(
                            point,
                            if chart.grouping == Grouping::Standard {
                                geometry.cross
                            } else {
                                point.from
                            },
                        )
                    };
                    let (c, d) = (bottom(right), bottom(left));
                    self.area_strip(a, b, c, d, thickness, &series.color);
                }
                self.line(a, b, &series.color);
            }
            if !series.hide_markers {
                for &point in points {
                    if let Some(value) = point.raw {
                        let paint = series
                            .point_colors
                            .get(&point.index)
                            .unwrap_or(&series.color);
                        self.marker(
                            location(point, point.to),
                            paint,
                            (index, point.index, value),
                        );
                    }
                }
            }
        }
    }

    fn area_strip(
        &mut self,
        a: Point,
        b: Point,
        c: Point,
        d: Point,
        thickness: f64,
        paint: &Paint,
    ) {
        let (gap_a, gap_b) = (a[1] - d[1], b[1] - c[1]);
        // Split a sign-changing strip so its projected faces never self-intersect.
        let crossing = (gap_a * gap_b < 0.0).then(|| {
            let t = gap_a / (gap_a - gap_b);
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2]]
        });
        let split;
        let strips = if let Some(p) = crossing {
            split = [[a, p, p, d], [p, b, c, p]];
            &split[..]
        } else {
            &[[a, b, c, d]]
        };
        for &front in strips {
            let back = front.map(|[x, y, z]| [x, y, z + thickness]);
            self.face(&front, paint, "area-front", 1.0, None, true);
            self.face(&back, paint, "area-back", 0.94, None, true);
            for edge in 0..4 {
                let next = (edge + 1) % 4;
                self.face(
                    &[front[edge], front[next], back[next], back[edge]],
                    paint,
                    "area-edge",
                    0.78,
                    None,
                    true,
                );
            }
        }
    }
}

impl Scene<'_> {
    fn surface(
        &mut self,
        chart: &Chart,
        geometry: &ChartGeometry,
        style: &special::SurfaceStyle,
        plan: &special::SurfacePlan,
    ) {
        let height = self.plan.camera.extent[1];
        let sample = |scene: &Self, row: usize, column: usize| {
            let value = *chart.series[row].values.get(&column)?;
            Some([
                category_slot(chart, column) as f64 / (chart.count - 1) as f64,
                geometry.normalize(chart.axes.value_reversed, value) * height,
                scene.series_depth(chart, row).0,
            ])
        };
        if style.wireframe {
            let paint = Paint::solid("536175");
            for (row, series) in chart.series.iter().enumerate() {
                for &column in series.values.keys() {
                    let Some(from) = sample(self, row, column) else {
                        continue;
                    };
                    for (r, c) in [(row, column + 1), (row + 1, column)] {
                        if let Some(to) = (r < chart.series.len())
                            .then(|| sample(self, r, c))
                            .flatten()
                        {
                            if let Some([from, to]) = clip_line(from, to, height) {
                                self.line(from, to, &paint);
                            }
                        }
                    }
                }
            }
            return;
        }
        let bands: Vec<_> = plan
            .projected_bands()
            .map(|(min, max, paint)| {
                let a = geometry.normalize(chart.axes.value_reversed, min) * height;
                let b = geometry.normalize(chart.axes.value_reversed, max) * height;
                (a.min(b), a.max(b), paint)
            })
            .collect();
        for row in 0..chart.series.len() - 1 {
            for &column in chart.series[row]
                .values
                .keys()
                .filter(|&column| column + 1 < chart.count)
            {
                let [Some(a), Some(b), Some(c), Some(d)] = [
                    sample(self, row, column),
                    sample(self, row, column + 1),
                    sample(self, row + 1, column + 1),
                    sample(self, row + 1, column),
                ] else {
                    continue;
                };
                for triangle in [[a, b, c], [a, c, d]] {
                    for (index, &(lo, hi, paint)) in bands.iter().enumerate() {
                        if index + 1 < bands.len() {
                            let boundary = if chart.axes.value_reversed { lo } else { hi };
                            if triangle.iter().all(|p| p[1] == boundary) {
                                continue;
                            }
                        }
                        if triangle.iter().all(|point| point[1] < lo)
                            || triangle.iter().all(|point| point[1] > hi)
                        {
                            continue;
                        }
                        let below = clip_face(&triangle, lo, true);
                        let face = clip_face(&below, hi, false);
                        if face.len() >= 3 {
                            self.face(&face, paint, "surface", 1.0, None, true);
                        }
                    }
                }
            }
        }
    }

    fn pie(&mut self, chart: &Chart, theme: &Theme) {
        let [_, height, width] = self.plan.camera.extent;
        let series = &chart.series[0];
        let Some(SeriesStyle::Pie(explosion)) = &series.depth_style else {
            return;
        };
        let total: f64 = series.values.values().map(|v| v.abs()).sum();
        if total == 0.0 {
            return;
        }
        let slices: Vec<_> = series
            .values
            .iter()
            .filter_map(|(&index, &value)| {
                let fraction = value.abs() / total;
                (fraction > 0.0).then(|| {
                    (
                        index,
                        value,
                        fraction,
                        f64::from(explosion.for_point(index)) / 100.0,
                        series.radial_fill(index, theme),
                    )
                })
            })
            .collect();
        let largest_explosion = slices.iter().map(|slice| slice.3).fold(0.0, f64::max);
        let radius = 0.5 / (1.0 + largest_explosion);
        let mut start = f64::from(chart.first_slice_degrees).to_radians();
        for (order, &(index, value, fraction, separation, ref paint)) in slices.iter().enumerate() {
            let end = start + TAU * fraction;
            let outline = series.point_outline(index);
            if !has_paint(paint) && outline.is_none() {
                start = end;
                continue;
            }
            let steps = (96.0 * fraction).ceil().max(1.0) as usize;
            let (sine, cosine) = ((start + end) / 2.0).sin_cos();
            let center_x = 0.5 + separation * radius * sine;
            let center_z = width * (0.5 + separation * radius * cosine);
            let center = |y| [center_x, y, center_z];
            let expand = |a: f64, y| {
                [
                    center_x + a.sin() * radius,
                    y,
                    center_z + width * a.cos() * radius,
                ]
            };
            let arc: Vec<_> = (0..=steps)
                .map(|i| start + (end - start) * i as f64 / steps as f64)
                .collect();
            let point = Some((0, index, value));
            let mut top = vec![center(height)];
            top.extend(arc.iter().map(|&a| expand(a, height)));
            self.face(&top, paint, "pie-top", 1.0, point, false);
            let bottom: Vec<_> = top.iter().rev().map(|&[x, _, z]| [x, 0.0, z]).collect();
            self.face(&bottom, paint, "pie-bottom", 0.83, point, false);
            if let Some(outline) = outline {
                let project = |ring: &[Point]| {
                    ring.iter()
                        .map(|&point| self.plan.camera.project(point))
                        .collect::<Vec<_>>()
                };
                let top = project(if slices.len() == 1 { &top[1..] } else { &top });
                let outline_points = if signed_area(&top) >= 0.0 {
                    top
                } else {
                    project(if slices.len() == 1 {
                        &bottom[..bottom.len() - 1]
                    } else {
                        &bottom
                    })
                };
                self.outline(outline_points, "pie", outline, point);
            }
            for pair in arc.windows(2) {
                let [a, b] = [pair[0], pair[1]];
                self.face(
                    &[
                        expand(b, 0.0),
                        expand(b, height),
                        expand(a, height),
                        expand(a, 0.0),
                    ],
                    paint,
                    "pie-edge",
                    0.74 + 0.08 * ((a + b) / 2.0 - self.plan.camera.view.yaw - FRAC_PI_2).cos(),
                    point,
                    false,
                );
            }
            if slices.len() > 1 {
                let previous = (order + slices.len() - 1) % slices.len();
                if separation > 0.0 || slices[previous].3 > 0.0 || !has_paint(&slices[previous].4) {
                    self.face(
                        &[
                            expand(start, 0.0),
                            expand(start, height),
                            center(height),
                            center(0.0),
                        ],
                        paint,
                        "pie-cut",
                        0.79,
                        point,
                        false,
                    );
                }
                let next = (order + 1) % slices.len();
                if separation > 0.0 || slices[next].3 > 0.0 || !has_paint(&slices[next].4) {
                    self.face(
                        &[
                            center(0.0),
                            center(height),
                            expand(end, height),
                            expand(end, 0.0),
                        ],
                        paint,
                        "pie-cut",
                        0.76,
                        point,
                        false,
                    );
                }
            }
            start = end;
        }
    }

    fn draw(mut self, out: &mut String, chart: &Chart) -> std::fmt::Result {
        self.items.sort_by(|a, b| b.z.total_cmp(&a.z));
        out.push_str(r#"<g data-chart-depth-series="">"#);
        for item in self.items {
            match item.graphic {
                Graphic::Face {
                    points,
                    kind,
                    light,
                } => {
                    write!(out, r#"<path data-chart-depth-face="{kind}" d=""#)?;
                    shape_path(out, &points)?;
                    write!(out, r#"" {}"#, item.paint.shaded(light).attributes("fill"))?;
                    // The face coordinates are literal world-space projections, not rescaled values.
                    series_meta(out, chart, item.point)?;
                    out.push_str("</path>");
                }
                Graphic::Outline {
                    points,
                    kind,
                    width,
                } => {
                    write!(out, r#"<path data-chart-depth-outline="{kind}" d=""#)?;
                    shape_path(out, &points)?;
                    write!(
                        out,
                        r#"" fill="none" {} stroke-width="{width:.3}" stroke-linejoin="round""#,
                        item.paint.attributes("stroke")
                    )?;
                    series_meta(out, chart, item.point)?;
                    out.push_str("</path>");
                }
                Graphic::Line(a, b) => write!(
                    out,
                    r#"<path data-chart-depth-line="" d="M {:.3} {:.3} L {:.3} {:.3}" {} stroke-width="1.5" fill="none"/>"#,
                    a.x,
                    a.y,
                    b.x,
                    b.y,
                    item.paint.attributes("stroke")
                )?,
                Graphic::Marker(point) => {
                    write!(
                        out,
                        r#"<circle cx="{:.3}" cy="{:.3}" r="2" {}"#,
                        point.x,
                        point.y,
                        item.paint.attributes("fill")
                    )?;
                    series_meta(out, chart, item.point)?;
                    out.push_str("</circle>");
                }
            }
        }
        out.push_str("</g>");
        Ok(())
    }
}

fn series_meta(
    out: &mut String,
    chart: &Chart,
    meta: Option<(usize, usize, f64)>,
) -> std::fmt::Result {
    if let Some((series, index, value)) = meta {
        write!(
            out,
            r#" data-series="{series}" data-point="{index}" data-value="{value}">"#
        )?;
        chart.data_title(out, &chart.series[series], index, value)?;
    } else {
        out.push('>');
    }
    Ok(())
}

fn intersect(a: Point, b: Point, y: f64) -> Point {
    let t = ((y - a[1]) / (b[1] - a[1])).clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, y, a[2] + (b[2] - a[2]) * t]
}

fn clip_line(a: Point, b: Point, height: f64) -> Option<[Point; 2]> {
    if a[1].max(b[1]) < 0.0 || a[1].min(b[1]) > height {
        return None;
    }
    Some([a, b].map(|p| {
        if !(0.0..=height).contains(&p[1]) {
            intersect(a, b, p[1].clamp(0.0, height))
        } else {
            p
        }
    }))
}

fn clip_face(input: &[Point], plane: f64, above: bool) -> Vec<Point> {
    let mut result = Vec::with_capacity(input.len() + 1);
    let inside = |p: Point| if above { p[1] >= plane } else { p[1] <= plane };
    let Some(&last) = input.last() else {
        return result;
    };
    let mut a = last;
    for &b in input {
        if inside(a) != inside(b) {
            result.push(intersect(a, b, plane));
        }
        if inside(b) {
            result.push(b);
        }
        a = b;
    }
    result
}
