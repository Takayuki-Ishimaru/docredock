use std::{collections::BTreeMap, fmt::Write};

use super::{graph_layout, Diagram};

mod syntax;
use super::inline_label;

const MAX_NODES: usize = 96;
const MAX_EDGES: usize = 240;
const MAX_LABEL: usize = 300;
const PAD: f64 = 72.0;
const LINE_H: f64 = 17.0;

type GraphResult<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum NodeKind {
    #[default]
    Box,
    State,
    Start,
    Stop,
    Choice,
    Fork,
    Round,
    Circle,
    Hexagon,
    Note,
    Class,
    Entity,
}

#[derive(Clone, Copy, Default)]
enum End {
    #[default]
    None,
    Arrow,
    Triangle,
    Diamond(bool),
    Cardinal {
        optional: bool,
        many: bool,
    },
}

#[derive(Clone, Copy, Default)]
enum Direction {
    #[default]
    TopBottom,
    BottomTop,
    LeftRight,
    RightLeft,
}

impl Direction {
    fn read(value: &str) -> GraphResult<Self> {
        match value {
            "TB" | "TD" => Ok(Self::TopBottom),
            "BT" => Ok(Self::BottomTop),
            "LR" => Ok(Self::LeftRight),
            "RL" => Ok(Self::RightLeft),
            _ => Err("Unsupported Mermaid graph direction"),
        }
    }

    fn horizontal(self) -> bool {
        matches!(self, Self::LeftRight | Self::RightLeft)
    }

    fn reversed(self) -> bool {
        matches!(self, Self::RightLeft | Self::BottomTop)
    }
}

#[derive(Default)]
struct Node<'a> {
    title: &'a str,
    rich_title: Option<Vec<Vec<inline_label::Run>>>,
    kind: NodeKind,
    annotation: Option<&'a str>,
    members: Vec<&'a str>,
    methods: Vec<&'a str>,
    children: Option<Box<Graph<'a>>>,
    beside: Option<(usize, bool)>,
}

#[derive(Default)]
struct Edge<'a> {
    from: usize,
    to: usize,
    label: &'a str,
    multiplicity: [&'a str; 2],
    ends: [End; 2],
    dashed: bool,
}

struct Graph<'a> {
    kind: &'static str,
    direction: Direction,
    title: &'a str,
    nodes: Vec<Node<'a>>,
    ids: BTreeMap<&'a str, usize>,
    edges: Vec<Edge<'a>>,
}

impl<'a> Graph<'a> {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            direction: Direction::default(),
            title: "",
            nodes: Vec::new(),
            ids: BTreeMap::new(),
            edges: Vec::new(),
        }
    }

    fn add(&mut self, title: &'a str, kind: NodeKind) -> GraphResult<usize> {
        if self.nodes.len() == MAX_NODES {
            return Err("Too many nodes in Mermaid graph");
        }
        let index = self.nodes.len();
        self.nodes.push(Node {
            title: label(title)?,
            kind,
            ..Node::default()
        });
        Ok(index)
    }

    fn node(&mut self, id: &'a str, kind: NodeKind) -> GraphResult<usize> {
        if let Some(&index) = self.ids.get(id) {
            return Ok(index);
        }
        let index = self.add(id, kind)?;
        self.ids.insert(id, index);
        Ok(index)
    }

    fn connect(&mut self, edge: Edge<'a>) -> GraphResult<()> {
        if self.edges.len() == MAX_EDGES {
            return Err("Too many links in Mermaid graph");
        }
        label(edge.label)?;
        for value in edge.multiplicity {
            if value.chars().count() > 24 {
                return Err("Too much text at a Mermaid relationship endpoint");
            }
        }
        self.edges.push(edge);
        Ok(())
    }
}

fn label(value: &str) -> GraphResult<&str> {
    if value.chars().count() > MAX_LABEL {
        Err("Mermaid graph label exceeds the text limit")
    } else {
        Ok(value)
    }
}

pub(super) fn render(source: &str, title: &str) -> GraphResult<Diagram> {
    let mut lines = source.lines();
    let kind = lines
        .next()
        .unwrap_or_default()
        .trim()
        .trim_end_matches(';');
    let mut graph = match kind {
        "stateDiagram" | "stateDiagram-v2" => syntax::states(lines)?,
        "classDiagram" => syntax::relations(lines, false)?,
        "erDiagram" => syntax::relations(lines, true)?,
        "mindmap" => {
            let body = source.split_once('\n').map_or("", |(_, body)| body);
            syntax::mindmap(inline_label::logical_lines(body)?.into_iter())?
        }
        "requirementDiagram" => syntax::requirements(lines)?,
        _ => return Err("Unsupported Mermaid graph type"),
    };
    if !title.is_empty() {
        graph.title = label(title)?;
    }
    draw(&graph, PAD)
}

#[derive(Clone, Copy, Default)]
struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Frame {
    fn point(self, other: Self, shape: NodeKind) -> (f64, f64) {
        let x = self.x + self.width / 2.0;
        let y = self.y + self.height / 2.0;
        let dx = other.x + other.width / 2.0 - x;
        let dy = other.y + other.height / 2.0 - y;
        let scale = match shape {
            NodeKind::Start => 10.0 / dx.hypot(dy),
            NodeKind::Stop => 13.0 / dx.hypot(dy),
            NodeKind::Circle => self.width / (2.0 * dx.hypot(dy)),
            NodeKind::Choice => 0.5 / (dx.abs() / self.width + dy.abs() / self.height),
            _ => (self.width / dx.abs()).min(self.height / dy.abs()) / 2.0,
        };
        (x + dx * scale, y + dy * scale)
    }
}

fn units(c: char) -> usize {
    if c.is_ascii() {
        1
    } else {
        2
    }
}

pub(super) fn wrap(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    for text in text.lines() {
        let mut rem = text.trim();
        while !rem.is_empty() {
            let mut width = 0;
            let mut last_blank = None;
            let cut = rem
                .char_indices()
                .find_map(|(i, c)| {
                    width += units(c);
                    if width > 34 {
                        return Some(last_blank.unwrap_or(i));
                    }
                    if c.is_whitespace() && i > 0 {
                        last_blank = Some(i);
                    }
                    None
                })
                .unwrap_or(rem.len());
            lines.push(rem[..cut].trim_end());
            rem = rem[cut..].trim_start();
        }
    }
    lines
}

struct Measured<'a> {
    title: Vec<&'a str>,
    title_lines: usize,
    annotation: Vec<&'a str>,
    members: Vec<&'a str>,
    methods: Vec<&'a str>,
    width: f64,
    height: f64,
    nested: Option<Diagram>,
}

impl<'a> Measured<'a> {
    fn new(node: &Node<'a>) -> GraphResult<Self> {
        let title = if node.rich_title.is_some() {
            Vec::new()
        } else {
            wrap(node.title)
        };
        let title_lines = node.rich_title.as_ref().map_or(title.len(), Vec::len);
        let annotation = node
            .annotation
            .into_iter()
            .flat_map(wrap)
            .collect::<Vec<_>>();
        let members = node
            .members
            .iter()
            .flat_map(|line| wrap(line))
            .collect::<Vec<_>>();
        let methods = node
            .methods
            .iter()
            .flat_map(|line| wrap(line))
            .collect::<Vec<_>>();
        let rich_width = node
            .rich_title
            .iter()
            .flatten()
            .map(|line| {
                line.iter()
                    .map(|run| inline_label::str_width(&run.text))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        let width = [&title, &annotation, &members, &methods]
            .into_iter()
            .flatten()
            .map(|line| line.chars().map(units).sum::<usize>())
            .max()
            .unwrap_or(0)
            .max(rich_width) as f64
            * 8.1
            + 24.0;
        let lines = title_lines + annotation.len() + members.len() + methods.len();
        let height = lines.max(1) as f64 * LINE_H + 22.0;
        let (mut width, mut height) = match node.kind {
            NodeKind::Start | NodeKind::Stop => (28.0, 28.0),
            NodeKind::Choice => (28.0, 28.0),
            NodeKind::Fork => (92.0, 8.0),
            NodeKind::Circle => {
                let size = width.max(height).max(62.0) + 12.0;
                (size, size)
            }
            NodeKind::Hexagon => (width.max(96.0) + 24.0, height),
            _ => (width.max(96.0), height),
        };
        let nested = node
            .children
            .as_deref()
            .map(|graph| draw(graph, 30.0))
            .transpose()?;
        if let Some(child) = &nested {
            width = width.max(f64::from(child.width) + 16.0);
            height += f64::from(child.height) + 8.0;
        }
        Ok(Self {
            title,
            title_lines,
            annotation,
            members,
            methods,
            width,
            height,
            nested,
        })
    }
}

#[derive(Default)]
struct Cluster {
    sides: [Vec<usize>; 2],
    side_size: [(f64, f64); 2],
    width: f64,
    height: f64,
}

impl Cluster {
    fn arrange(
        &self,
        anchor: usize,
        x: f64,
        y: f64,
        measured: &[Measured<'_>],
        frames: &mut [Frame],
    ) {
        let measure = &measured[anchor];
        let left = x + self.side_size[0].0;
        frames[anchor] = Frame {
            x: left,
            y: y + (self.height - measure.height) / 2.0,
            width: measure.width,
            height: measure.height,
        };
        for (side, nodes) in self.sides.iter().enumerate() {
            let mut top = y + (self.height - self.side_size[side].1) / 2.0;
            for &index in nodes {
                let m = &measured[index];
                let x = if side == 0 {
                    left - 24.0 - m.width
                } else {
                    left + measure.width + 24.0
                };
                frames[index] = Frame {
                    x,
                    y: top,
                    width: m.width,
                    height: m.height,
                };
                top += m.height + 12.0;
            }
        }
    }
}

fn draw(graph: &Graph<'_>, padding: f64) -> GraphResult<Diagram> {
    if graph.nodes.is_empty() {
        return Err("Mermaid graph contains no nodes");
    }
    let measured: Vec<_> = graph
        .nodes
        .iter()
        .map(Measured::new)
        .collect::<GraphResult<_>>()?;
    let is_main = |index: usize| graph.nodes[index].beside.is_none();
    let mut clusters: Vec<_> = (0..measured.len()).map(|_| Cluster::default()).collect();
    for (index, node) in graph.nodes.iter().enumerate() {
        if let Some((main, right)) = node.beside {
            clusters[main].sides[usize::from(right)].push(index);
        }
    }
    for (cluster, node) in clusters.iter_mut().zip(&measured) {
        for (nodes, size) in cluster.sides.iter().zip(&mut cluster.side_size) {
            for &index in nodes {
                size.0 = size.0.max(measured[index].width + 24.0);
                size.1 += measured[index].height + 12.0;
            }
            size.1 = (size.1 - 12.0).max(0.0);
        }
        cluster.width = node.width + cluster.side_size[0].0 + cluster.side_size[1].0;
        cluster.height = node
            .height
            .max(cluster.side_size[0].1)
            .max(cluster.side_size[1].1);
    }
    let mut ranks = graph_layout::ranks(
        graph.nodes.len(),
        graph
            .edges
            .iter()
            .filter(|edge| is_main(edge.from) && is_main(edge.to))
            .map(|edge| (edge.from, edge.to)),
    );
    for rank in &mut ranks {
        rank.retain(|&node| is_main(node));
    }
    ranks.retain(|rank| !rank.is_empty());
    if graph.direction.reversed() {
        ranks.reverse();
    }
    let horizontal = graph.direction.horizontal();
    let orientation = |node: usize| {
        let m = &clusters[node];
        if horizontal {
            (m.width, m.height)
        } else {
            (m.height, m.width)
        }
    };
    let cross_gap = 54.0;
    let rank_gap = 92.0;
    let cross_extent = |rank: &[usize]| {
        rank.iter()
            .map(|&node| orientation(node).1 + cross_gap)
            .sum::<f64>()
            - cross_gap
    };
    let cross_span = ranks
        .iter()
        .map(|rank| cross_extent(rank))
        .fold(0.0, f64::max);
    let title_lines = wrap(graph.title);
    let title_height = title_lines.len() as f64 * 24.0;
    let mut main = padding;
    let mut frames = vec![Frame::default(); graph.nodes.len()];
    for rank in &ranks {
        let largest = rank
            .iter()
            .map(|&node| orientation(node).0)
            .fold(0.0, f64::max);
        let mut cross = padding + (cross_span - cross_extent(rank)) / 2.0;
        for &node in rank {
            let (main_extent, cross_extent) = orientation(node);
            let along = main + (largest - main_extent) / 2.0;
            let (x, y) = if horizontal {
                (along, cross)
            } else {
                (cross, along)
            };
            clusters[node].arrange(node, x, y + title_height, &measured, &mut frames);
            cross += cross_extent + cross_gap;
        }
        main += largest + rank_gap;
    }
    let main_span = main - rank_gap + padding;
    let cross_span = cross_span + 2.0 * padding;
    let (view_width, view_height) = if horizontal {
        (main_span, cross_span)
    } else {
        (cross_span, main_span)
    };
    let (view_width, view_height) = (
        view_width.max(if padding == PAD { 340.0 } else { 140.0 }),
        view_height + title_height,
    );
    let scale = 1.0_f64.min(4000.0 / view_width).min(4000.0 / view_height);
    if scale < 0.2 {
        return Err("Mermaid graph exceeds readable drawing dimensions");
    }
    let width = (view_width * scale).ceil() as u32;
    let height = (view_height * scale).ceil() as u32;
    let kind = graph.kind;
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {view_width} {view_height}" data-mermaid-kind="{kind}" role="img"><g font-family="sans-serif" font-size="13">"#
    );
    if !graph.title.is_empty() {
        svg.push_str("<title>");
        super::escape(&mut svg, graph.title);
        svg.push_str("</title>");
        for (n, line) in title_lines.into_iter().enumerate() {
            text(
                &mut svg,
                view_width / 2.0,
                24.0 + n as f64 * 24.0,
                "middle",
                line,
            );
        }
    }
    for edge in &graph.edges {
        draw_edge(&mut svg, edge, &graph.nodes, &frames);
    }
    for ((node, m), frame) in graph.nodes.iter().zip(&measured).zip(frames) {
        draw_node(&mut svg, node, m, frame);
    }
    svg.push_str("</g></svg>");
    Ok(Diagram { svg, width, height })
}

fn text(svg: &mut String, x: f64, y: f64, anchor: &str, caption: &str) {
    write!(
        svg,
        r##"<text x="{x:.2}" y="{y:.2}" text-anchor="{anchor}" fill="#1e293b">"##
    )
    .unwrap();
    super::escape(svg, caption);
    svg.push_str("</text>");
}

fn draw_node(svg: &mut String, node: &Node<'_>, m: &Measured<'_>, f: Frame) {
    let Frame {
        x,
        y,
        width: w,
        height: h,
    } = f;
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    svg.push_str("<g data-mermaid-node=\"\"><title>");
    super::escape(svg, node.title);
    svg.push_str("</title>");
    match node.kind {
        NodeKind::Start | NodeKind::Stop => {
            write!(
                svg,
                r##"<circle cx="{cx}" cy="{cy}" r="10" fill="#334155"/>"##
            )
            .unwrap();
            if node.kind == NodeKind::Stop {
                write!(
                    svg,
                    r##"<circle cx="{cx}" cy="{cy}" r="13" fill="none" stroke="#334155"/>"##
                )
                .unwrap();
            }
        }
        NodeKind::Choice => {
            write!(svg, r##"<path d="M {cx} {y} L {} {cy} L {cx} {} L {x} {cy} Z" fill="#e2e8f0" stroke="#334155"/>"##, x + w, y + h).unwrap();
        }
        NodeKind::Fork => {
            write!(
                svg,
                r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="2" fill="#334155"/>"##
            )
            .unwrap();
        }
        _ => {
            match node.kind {
                NodeKind::Circle => {
                    write!(
                        svg,
                        r##"<circle cx="{cx}" cy="{cy}" r="{}" fill="#eff6ff" stroke="#64748b"/>"##,
                        w / 2.0
                    )
                    .unwrap();
                }
                NodeKind::Hexagon => {
                    write!(svg, r##"<path d="M {} {y} H {} L {} {cy} L {} {} H {} L {x} {cy} Z" fill="#eff6ff" stroke="#64748b"/>"##, x + 12.0, x + w - 12.0, x + w, x + w - 12.0, y + h, x + 12.0).unwrap();
                }
                _ => {
                    let rx = if matches!(node.kind, NodeKind::Round | NodeKind::State) {
                        10
                    } else {
                        3
                    };
                    let fill = if node.kind == NodeKind::Note {
                        "#fef3c7"
                    } else {
                        "#eff6ff"
                    };
                    write!(svg, r##"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rx}" fill="{fill}" stroke="#64748b"/>"##).unwrap();
                }
            }
            let mut cursor = if node.kind == NodeKind::Circle {
                cy - (m.title_lines as f64 - 1.0) * LINE_H / 2.0 + 4.0
            } else {
                y + 20.0
            };
            for line in m.annotation.iter().chain(&m.title) {
                text(svg, cx, cursor, "middle", line);
                cursor += LINE_H;
            }
            if let Some(lines) = &node.rich_title {
                for line in lines {
                    inline_label::svg_line(svg, line, cx, cursor, "middle", r##"fill="#1e293b""##);
                    cursor += LINE_H;
                }
            }
            for compartment in [&m.members, &m.methods] {
                if compartment.is_empty() {
                    continue;
                }
                if matches!(node.kind, NodeKind::Class | NodeKind::Entity) {
                    write!(
                        svg,
                        r##"<path d="M {x} {:.2} h {w}" fill="none" stroke="#94a3b8"/>"##,
                        cursor - 12.0
                    )
                    .unwrap();
                }
                for line in compartment {
                    text(svg, x + 10.0, cursor, "start", line);
                    cursor += LINE_H;
                }
            }
            if let Some(child) = &m.nested {
                let left = cx - f64::from(child.width) / 2.0;
                let top = y + h - f64::from(child.height) - 6.0;
                write!(svg, r#"<g transform="translate({left:.2} {top:.2})">"#).unwrap();
                svg.push_str(&child.svg);
                svg.push_str("</g>");
            }
        }
    }
    svg.push_str("</g>");
}

fn draw_edge(svg: &mut String, edge: &Edge<'_>, nodes: &[Node<'_>], frames: &[Frame]) {
    let from = frames[edge.from];
    let to = frames[edge.to];
    let dashed = if edge.dashed {
        r#" stroke-dasharray="5 4""#
    } else {
        ""
    };
    let (start, end, caption) = if edge.from == edge.to {
        let x = from.x + from.width;
        let y = from.y + from.height / 2.0;
        let a = (x, y - 6.0);
        let b = (x, y + 6.0);
        write!(
            svg,
            r##"<path d="M {x} {} C {} {} {} {} {x} {}" fill="none" stroke="#475569"{dashed}/>"##,
            a.1,
            x + 48.0,
            y - 45.0,
            x + 48.0,
            y + 45.0,
            b.1
        )
        .unwrap();
        (a, b, (x + 38.0, y - 9.0))
    } else {
        let a = from.point(to, nodes[edge.from].kind);
        let b = to.point(from, nodes[edge.to].kind);
        write!(
            svg,
            r##"<path d="M {:.2} {:.2} L {:.2} {:.2}" fill="none" stroke="#475569"{dashed}/>"##,
            a.0, a.1, b.0, b.1
        )
        .unwrap();
        (a, b, ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0 - 8.0))
    };
    let tips = if edge.from == edge.to {
        [
            (start.0 + 48.0, start.1 - 39.0),
            (end.0 + 48.0, end.1 + 39.0),
        ]
    } else {
        [end, start]
    };
    for (((tip, towards), end), multiplicity) in [start, end]
        .into_iter()
        .zip(tips)
        .zip(edge.ends)
        .zip(edge.multiplicity)
    {
        draw_end(svg, tip, towards, end, multiplicity);
    }
    for (n, line) in wrap(edge.label).into_iter().enumerate() {
        text(
            svg,
            caption.0,
            caption.1 + n as f64 * LINE_H,
            "middle",
            line,
        );
    }
}

fn draw_end(svg: &mut String, tip: (f64, f64), towards: (f64, f64), end: End, multiplicity: &str) {
    let (x, y) = tip;
    let (dx, dy) = (towards.0 - x, towards.1 - y);
    let len = dx.hypot(dy);
    if len == 0.0 {
        return;
    }
    let (dx, dy) = (dx / len, dy / len);
    let p = |along: f64, side: f64| {
        format!(
            "{:.2} {:.2}",
            x + along * dx - side * dy,
            y + along * dy + side * dx
        )
    };
    match end {
        End::None => {}
        End::Arrow => write!(
            svg,
            r##"<path d="M {} L {} L {}" fill="none" stroke="#475569"/>"##,
            p(10.0, 5.0),
            p(0.0, 0.0),
            p(10.0, -5.0)
        )
        .unwrap(),
        End::Triangle => write!(
            svg,
            r##"<path d="M {} L {} L {} Z" fill="white" stroke="#475569"/>"##,
            p(0.0, 0.0),
            p(13.0, 7.0),
            p(13.0, -7.0)
        )
        .unwrap(),
        End::Diamond(filled) => {
            let color = if filled { "#475569" } else { "white" };
            write!(
                svg,
                r##"<path d="M {} L {} L {} L {} Z" fill="{color}" stroke="#475569"/>"##,
                p(0.0, 0.0),
                p(8.0, 5.0),
                p(16.0, 0.0),
                p(8.0, -5.0)
            )
            .unwrap();
        }
        End::Cardinal { optional, many } => {
            if many {
                write!(
                    svg,
                    r##"<path d="M {} L {} L {}" fill="none" stroke="#475569"/>"##,
                    p(0.0, 7.0),
                    p(13.0, 0.0),
                    p(0.0, -7.0)
                )
                .unwrap();
            } else {
                write!(
                    svg,
                    r##"<path d="M {} L {}" stroke="#475569"/>"##,
                    p(6.0, -6.0),
                    p(6.0, 6.0)
                )
                .unwrap();
            }
            if optional {
                write!(
                    svg,
                    r##"<circle cx="{:.2}" cy="{:.2}" r="4" fill="white" stroke="#475569"/>"##,
                    x + 20.0 * dx,
                    y + 20.0 * dy
                )
                .unwrap();
            } else {
                write!(
                    svg,
                    r##"<path d="M {} L {}" stroke="#475569"/>"##,
                    p(18.0, -6.0),
                    p(18.0, 6.0)
                )
                .unwrap();
            }
        }
    }
    if !multiplicity.is_empty() {
        text(
            svg,
            x + 15.0 * dx - 10.0 * dy,
            y + 15.0 * dy + 10.0 * dx,
            "middle",
            multiplicity,
        );
    }
}
