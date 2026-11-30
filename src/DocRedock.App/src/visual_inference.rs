//! Connect source drawing objects using explicit connection metadata or bounded geometry.

use crate::{Block, Format};
use std::{collections::HashSet, fmt::Write};

mod drawingml;
mod pdf;
mod sequence;

pub(crate) use drawingml::{
    alternate_visible, drawingml, drawingml_when, object_hidden, selected_alternate_branch,
    worksheet_drawing,
};
pub(crate) use pdf::{pdf_diagram, pdf_table, PdfPath, PdfText};

const MAX_OBJECTS: usize = 500;
const MAX_LABEL_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VisualInferenceMode {
    NativeOnly,
    #[default]
    Safe,
    Balanced,
}

impl VisualInferenceMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "native-only" => Some(Self::NativeOnly),
            "safe" => Some(Self::Safe),
            "balanced" => Some(Self::Balanced),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeOnly => "native-only",
            Self::Safe => "safe",
            Self::Balanced => "balanced",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct Diagram {
    mermaid: String,
    diagnostic: Option<&'static str>,
    consumed_shape_ids: Vec<String>,
}

impl Diagram {
    pub fn mermaid(&self) -> &str {
        &self.mermaid
    }

    pub fn diagnostic(&self) -> Option<&'static str> {
        self.diagnostic
    }

    pub fn consumed_shape_ids(&self) -> &[String] {
        &self.consumed_shape_ids
    }

    pub(crate) fn write_markdown(&self, output: &mut String) -> bool {
        if !self.mermaid.is_empty() {
            output.push_str("```mermaid\n");
            output.push_str(&self.mermaid);
            output.push_str("```\n\n");
        }
        if let Some(diagnostic) = self.diagnostic {
            let explanation = match diagnostic {
                "VisualInferenceResourceLimit" => "The drawing exceeds the inference limit.",
                "VisualVectorUnresolved" => "Vector paths were retained in the source.",
                _ => "Some visual connections could not be resolved uniquely.",
            };
            let _ = writeln!(output, "> {diagnostic}. {explanation}\n");
        }
        true
    }

    fn diagnostic_only(code: &'static str) -> Block {
        Block::Diagram(Self {
            mermaid: String::new(),
            diagnostic: Some(code),
            consumed_shape_ids: Vec::new(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn difference(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    fn distance(self, other: Self) -> f64 {
        let difference = self.difference(other);
        difference.x.hypot(difference.y)
    }

    fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    fn lerp(self, other: Self, t: f64) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
    }
}

impl From<(f64, f64)> for Point {
    fn from((x, y): (f64, f64)) -> Self {
        Self::new(x, y)
    }
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: Point,
    max: Point,
}

impl Bounds {
    fn of(points: &[Point]) -> Option<Self> {
        let first = *points.first()?;
        let mut result = Self {
            min: first,
            max: first,
        };
        for &p in points {
            if !p.x.is_finite() || !p.y.is_finite() || p.x.abs().max(p.y.abs()) > 1.0e12 {
                return None;
            }
            result.min.x = result.min.x.min(p.x);
            result.max.x = result.max.x.max(p.x);
            result.min.y = result.min.y.min(p.y);
            result.max.y = result.max.y.max(p.y);
        }
        Some(result)
    }

    fn center(self) -> Point {
        self.min.lerp(self.max, 0.5)
    }

    fn width(self) -> f64 {
        self.max.x - self.min.x
    }

    fn height(self) -> f64 {
        self.max.y - self.min.y
    }

    fn minor_axis(self) -> f64 {
        self.width().min(self.height()).max(1.0e-6)
    }

    fn contains(self, p: Point) -> bool {
        self.min.x <= p.x && p.x <= self.max.x && self.min.y <= p.y && p.y <= self.max.y
    }

    fn distance(self, p: Point) -> f64 {
        let x = (self.min.x - p.x).max(p.x - self.max.x).max(0.0);
        let y = (self.min.y - p.y).max(p.y - self.max.y).max(0.0);
        x.hypot(y)
    }

    // Slab clipping applies equally to a finite segment or a ray with an explicit limit.
    fn overlap(self, start: Point, end: Point, mut near: f64, mut far: f64) -> Option<(f64, f64)> {
        let direction = end.difference(start);
        for (point, direction, min, max) in [
            (start.x, direction.x, self.min.x, self.max.x),
            (start.y, direction.y, self.min.y, self.max.y),
        ] {
            if direction == 0.0 {
                if point < min || point > max {
                    return None;
                }
                continue;
            }
            let a = (min - point) / direction;
            let b = (max - point) / direction;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return None;
            }
        }
        Some((near, far))
    }
}

#[derive(Debug)]
struct Node {
    id: Option<String>,
    bounds: Bounds,
    text: String,
    label_only: bool,
    rounded: bool,
}

impl Node {
    fn mermaid_id(&self, index: usize) -> String {
        if self.rounded {
            format!("v_n{index}")
        } else {
            format!("n{index}")
        }
    }

    fn write_mermaid(&self, output: &mut String, index: usize) {
        let id = self.mermaid_id(index);
        let text = mermaid_text(&self.text);
        if self.rounded {
            if text != "end"
                && text
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '_'))
            {
                let _ = writeln!(output, "    {id}([{text}])");
            } else {
                let _ = writeln!(output, "    {id}([\"{text}\"])");
            }
        } else {
            let _ = writeln!(output, "    {id}[\"{text}\"]");
        }
    }
}

#[derive(Debug)]
struct Connector {
    start: Point,
    end: Point,
    source: Option<String>,
    target: Option<String>,
    head: bool,
    tail: bool,
    label: String,
}

#[derive(Default)]
struct Drawing {
    nodes: Vec<Node>,
    connectors: Vec<Connector>,
    detached_heads: Vec<Bounds>,
    partial: bool,
}

struct Edge {
    source: usize,
    target: usize,
    directed: bool,
    reverse: bool,
    label: String,
}

fn endpoint(
    nodes: &[Node],
    position: Point,
    opposite: Point,
    radius: f64,
    minor: f64,
) -> Option<usize> {
    let length = position.distance(opposite);
    let direction = position.difference(opposite);
    let outward = Point::new(direction.x / length, direction.y / length);
    let ray_end = Point::new(
        position.x + outward.x * radius,
        position.y + outward.y * radius,
    );
    let mut ranked = Vec::new();
    for (index, node) in nodes.iter().enumerate().filter(|(_, n)| !n.label_only) {
        let bounds = node.bounds;
        let distance = bounds.distance(position);
        if distance > radius {
            continue;
        }
        let towards = bounds.center().difference(position);
        let angle = towards.dot(outward) / towards.x.hypot(towards.y).max(1.0e-6);
        let hit = bounds.overlap(position, ray_end, 0.0, 1.0).is_some();
        // Independently rotated ends can miss the outward ray while remaining close
        // to the same box. Keep the forward-half-plane and tighter distance check.
        let close_forward = angle >= 0.12 && distance <= minor * 0.45;
        let score = if bounds.contains(position) {
            2.0
        } else if hit || close_forward || angle >= 0.3 && distance <= radius * 0.86 {
            1.0 - distance / radius + if hit { 0.24 } else { angle * 0.14 }
        } else {
            continue;
        };
        ranked.push((index, score));
    }
    ranked.sort_by(|first, second| second.1.total_cmp(&first.1).then(first.0.cmp(&second.0)));
    let &(best, score) = ranked.first()?;
    if score <= 0.20 || ranked.get(1).is_some_and(|n| score - n.1 <= 0.13) {
        return None;
    }
    // When a large shape contains other process nodes, its border is meaningful but
    // the interior is not a port. A border touch still admits an enclosing frame.
    let bound = nodes[best].bounds;
    if bound.contains(position)
        && [
            position.x - bound.min.x,
            position.y - bound.min.y,
            bound.max.x - position.x,
            bound.max.y - position.y,
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min)
            > minor * 0.28
        && nodes
            .iter()
            .enumerate()
            .filter(|(index, n)| {
                *index != best && !n.label_only && bound.contains(n.bounds.center())
            })
            .take(2)
            .count()
            >= 2
    {
        return None;
    }
    Some(best)
}

fn alias(nodes: &[Node], id: &str) -> Option<usize> {
    let mut matches = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.id.as_deref() == Some(id));
    let first = matches.next()?.0;
    matches.next().is_none().then_some(first)
}

fn segment_distance(p: Point, start: Point, end: Point) -> (f64, f64) {
    let direction = end.difference(start);
    let parameter = p.difference(start).dot(direction) / direction.dot(direction);
    (
        p.distance(start.lerp(end, parameter.clamp(0.0, 1.0))),
        parameter,
    )
}

fn connector_endpoints(
    connector: &Connector,
    nodes: &[Node],
    mode: VisualInferenceMode,
    minor: f64,
) -> Option<(usize, usize)> {
    let both_native = connector.source.is_some() && connector.target.is_some();
    if !both_native && mode == VisualInferenceMode::NativeOnly {
        return None;
    }
    let radius = minor
        * match mode {
            VisualInferenceMode::NativeOnly | VisualInferenceMode::Safe => 1.32,
            VisualInferenceMode::Balanced => 1.65,
        };
    let a = match &connector.source {
        Some(id) => alias(nodes, id)?,
        None => endpoint(nodes, connector.start, connector.end, radius, minor)?,
    };
    let b = match &connector.target {
        Some(id) => alias(nodes, id)?,
        None => endpoint(nodes, connector.end, connector.start, radius, minor)?,
    };
    if a == b {
        return None;
    }
    if !both_native
        && nodes.iter().enumerate().any(|(index, n)| {
            if index == a || index == b || n.label_only {
                return false;
            }
            let (_, fraction) = segment_distance(n.bounds.center(), connector.start, connector.end);
            let resembles_node = n.bounds.minor_axis()
                >= nodes[a]
                    .bounds
                    .minor_axis()
                    .min(nodes[b].bounds.minor_axis())
                    * 0.63;
            resembles_node
                && (0.07..0.93).contains(&fraction)
                && n.bounds
                    .overlap(connector.start, connector.end, 0.07, 0.93)
                    .is_some()
        })
    {
        return None;
    }
    Some((a, b))
}

fn detached_end(connector: &Connector, shapes: &[Bounds], minor: f64) -> (bool, bool, bool) {
    let mut start = 0;
    let mut end = 0;
    // A head on a short shaft can span a larger fraction of its route.
    let end_fraction = (minor * 0.45 / connector.start.distance(connector.end)).clamp(0.06, 0.20);
    for &shape in shapes {
        let p = shape.center();
        let (distance, fraction) = segment_distance(p, connector.start, connector.end);
        if distance > minor * 0.42 || shape.width().max(shape.height()) > minor * 0.6 {
            continue;
        }
        if fraction <= end_fraction && shape.distance(connector.start) <= minor * 0.28 {
            start += 1;
        }
        if fraction >= 1.0 - end_fraction && shape.distance(connector.end) <= minor * 0.28 {
            end += 1;
        }
    }
    (start == 1, end == 1, start > 1 || end > 1)
}

fn label_for(
    nodes: &[Node],
    used: &HashSet<usize>,
    connector: &Connector,
    distance_limit: f64,
    format: Format,
) -> String {
    if !connector.label.is_empty() {
        return connector.label.clone();
    }
    if connector.start.distance(connector.end) <= 1.0e-6 {
        return String::new();
    }
    let mut ranked: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(index, n)| !used.contains(index) && n.label_only)
        .filter_map(|(_, n)| {
            let (mut distance, position) =
                segment_distance(n.bounds.center(), connector.start, connector.end);
            if format == Format::Docx {
                distance = n.bounds.distance(
                    connector
                        .start
                        .lerp(connector.end, position.clamp(0.0, 1.0)),
                );
            }
            ((0.16..0.84).contains(&position) && distance < distance_limit).then_some((distance, n))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0));
    let Some(&(distance, node)) = ranked.first() else {
        return String::new();
    };
    if ranked
        .get(1)
        .is_some_and(|n| n.0 - distance < distance_limit * 0.18)
    {
        return String::new();
    }
    node.text.clone()
}

fn project(drawing: Drawing, format: Format, mode: VisualInferenceMode) -> Option<Block> {
    if drawing.nodes.len() + drawing.connectors.len() + drawing.detached_heads.len() > MAX_OBJECTS {
        return Some(Diagram::diagnostic_only("VisualInferenceResourceLimit"));
    }
    if drawing.connectors.is_empty() {
        if format == Format::Xlsx && !drawing.nodes.is_empty() {
            let mut mermaid = String::from("flowchart LR\n");
            for (index, node) in drawing.nodes.iter().enumerate() {
                node.write_mermaid(&mut mermaid, index);
            }
            return Some(Block::Diagram(Diagram {
                mermaid,
                diagnostic: (drawing.partial || !drawing.detached_heads.is_empty())
                    .then_some("VisualVectorUnresolved"),
                consumed_shape_ids: Vec::new(),
            }));
        }
        return drawing
            .partial
            .then(|| Diagram::diagnostic_only("VisualVectorUnresolved"));
    }
    let mut unresolved = drawing.partial;
    let mut edges = Vec::new();
    let mut axes: Vec<_> = drawing
        .nodes
        .iter()
        .filter(|n| !n.label_only)
        .map(|n| n.bounds.minor_axis())
        .collect();
    axes.sort_by(f64::total_cmp);
    // Text runs without a surrounding shape cannot establish a geometric connection.
    let minor = axes.get(axes.len() / 2).copied().unwrap_or(1.0);
    let mut connections = Vec::new();
    let has_native_aliases =
        |connector: &&Connector| connector.source.is_some() && connector.target.is_some();
    let connectors = drawing.connectors.iter().filter(has_native_aliases).chain(
        drawing
            .connectors
            .iter()
            .filter(|connector| !has_native_aliases(connector)),
    );
    for connector in connectors {
        let explicitly_directed = connector.source.is_some() && connector.target.is_some();
        let has_geometry = connector.start.distance(connector.end) > 1.0e-6;
        if !has_geometry && !explicitly_directed {
            unresolved = true;
            continue;
        }
        let Some((source, target)) = connector_endpoints(connector, &drawing.nodes, mode, minor)
        else {
            unresolved = true;
            continue;
        };
        let mut head = connector.head;
        let mut tail = connector.tail;
        if has_geometry && !head && !tail && mode != VisualInferenceMode::NativeOnly {
            let (start_head, end_head, ambiguous) =
                detached_end(connector, &drawing.detached_heads, minor);
            if ambiguous
                || (start_head || end_head) && !matches!(format, Format::Pptx | Format::Pdf)
            {
                unresolved = true;
                continue;
            }
            head = start_head;
            tail = end_head;
        }
        let (source, target) = if head && !tail {
            (target, source)
        } else {
            (source, target)
        };
        let directed = head || tail || explicitly_directed;
        connections.push((
            connector,
            Edge {
                source,
                target,
                directed,
                reverse: head && tail,
                label: String::new(),
            },
        ));
    }
    let used: HashSet<_> = connections
        .iter()
        .flat_map(|(_, e)| [e.source, e.target])
        .collect();
    let label_radius = minor
        * match format {
            Format::Docx => 1.0,
            Format::Pptx => 0.66,
            Format::Xlsx => 0.45,
            Format::Pdf => 0.33,
        };
    let mut unique = HashSet::new();
    for (connector, mut edge) in connections {
        edge.label = if mode == VisualInferenceMode::NativeOnly {
            connector.label.clone()
        } else {
            label_for(&drawing.nodes, &used, connector, label_radius, format)
        };
        let (source, target) = if edge.directed && !edge.reverse || edge.source <= edge.target {
            (edge.source, edge.target)
        } else {
            (edge.target, edge.source)
        };
        if unique.insert((
            source,
            target,
            edge.directed,
            edge.reverse,
            edge.label.clone(),
        )) {
            edges.push(edge);
        } else {
            unresolved = true;
        }
    }
    edges.sort_by(|a, b| {
        (a.source, a.target, a.directed, a.reverse, &a.label)
            .cmp(&(b.source, b.target, b.directed, b.reverse, &b.label))
    });
    let mut mermaid = String::new();
    if !edges.is_empty() {
        let vertical = edges
            .iter()
            .filter(|e| {
                let difference = drawing.nodes[e.source]
                    .bounds
                    .center()
                    .difference(drawing.nodes[e.target].bounds.center());
                difference.y.abs() > difference.x.abs()
            })
            .count();
        mermaid.push_str(if vertical * 2 > edges.len() {
            "flowchart TD\n"
        } else {
            "flowchart LR\n"
        });
        for (index, node) in drawing.nodes.iter().enumerate() {
            if used.contains(&index) {
                node.write_mermaid(&mut mermaid, index);
            }
        }
        for edge in edges {
            let connector = if edge.directed { "-->" } else { "---" };
            let label = if edge.label.is_empty() {
                String::new()
            } else {
                format!("|{}|", mermaid_text(&edge.label))
            };
            let source = drawing.nodes[edge.source].mermaid_id(edge.source);
            let target = drawing.nodes[edge.target].mermaid_id(edge.target);
            let _ = writeln!(mermaid, "    {source} {connector}{label} {target}");
            if edge.reverse {
                let _ = writeln!(mermaid, "    {target} {connector}{label} {source}");
            }
        }
    }
    Some(Block::Diagram(Diagram {
        mermaid,
        diagnostic: unresolved.then_some("VisualConnectorUnresolved"),
        consumed_shape_ids: Vec::new(),
    }))
}

fn mermaid_text(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' {
            result.push(' ');
        } else if matches!(
            ch,
            '"' | '&' | '<' | '>' | '[' | ']' | '{' | '}' | '|' | '`' | '#' | '\\'
        ) || ch.is_control()
        {
            let _ = write!(result, "#{};", u32::from(ch));
        } else {
            result.push(ch);
        }
    }
    result
}
