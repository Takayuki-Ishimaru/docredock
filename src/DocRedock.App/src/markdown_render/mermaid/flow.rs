// Native renderer for the supported subset of Mermaid flowcharts: boxes, diamonds and
// round nodes, solid/dashed labelled edges, chained edges, standalone nodes and
// subgraph lanes. Layout is a deterministic longest-path layering with DFS back-edge
// reversal so cycles terminate. All user text is escaped inert XML; anything outside
// the supported subset fails closed so the caller can keep the source verbatim.

use std::collections::HashMap;

use super::styles::{self, Palette, Style, Styles};

mod collapsed_groups;
mod connectors;
mod entities;
mod extended;
mod grid;
mod ornament;
mod usecase;

const MAX_SOURCE: usize = 200_000;
const MAX_LINES: usize = 2_000;
const MAX_NODES: usize = 150;
const MAX_EDGES: usize = 300;
const MAX_LANES: usize = 12;
const MAX_DIM: u32 = 4_096;
const MAX_PIXELS: u64 = 16_777_216;

const NODE_W: u32 = 140;
const NODE_H: u32 = 58;
const GAP_MAIN: u32 = 70;
const GAP_CROSS: u32 = 36;
const PAD: u32 = 54;
const LANE_PAD: u32 = 14;
const LANE_TITLE_H: u32 = 22;
const STEP_GAP: u32 = 44;

#[derive(Clone)]
pub(super) struct FlowOptions {
    curve: extended::Curve,
    rank_spacing: u32,
    node_spacing: u32,
    step_numbers: bool,
    grid: Option<GridOptions>,
}

#[derive(Clone)]
struct GridOptions {
    columns: usize,
    gaps: [f64; 3],
    padding: u32,
    title_gap: u32,
    defaults: PlacementHint,
    placements: HashMap<String, PlacementHint>,
}

#[derive(Clone, Copy, Default)]
struct PlacementHint {
    row: Option<i64>,
    column: Option<i64>,
    horizontal: Option<grid::Horizontal>,
    vertical: Option<grid::Vertical>,
}

impl Default for GridOptions {
    fn default() -> Self {
        Self {
            columns: 0,
            gaps: [50.0, 50.0, 20.0],
            padding: 20,
            title_gap: 8,
            defaults: PlacementHint::default(),
            placements: HashMap::new(),
        }
    }
}

impl GridOptions {
    fn placement(&self, id: Option<&str>, inline: PlacementHint) -> grid::Placement {
        let configured = id
            .and_then(|id| self.placements.get(id))
            .copied()
            .unwrap_or_default();
        grid::Placement {
            row: inline.row.or(configured.row),
            column: inline.column.or(configured.column),
            horizontal: inline
                .horizontal
                .or(configured.horizontal)
                .or(self.defaults.horizontal)
                .unwrap_or_default(),
            vertical: inline
                .vertical
                .or(configured.vertical)
                .or(self.defaults.vertical)
                .unwrap_or_default(),
        }
    }
}

impl Default for FlowOptions {
    fn default() -> Self {
        Self {
            curve: extended::Curve::Linear,
            rank_spacing: GAP_MAIN,
            node_spacing: GAP_CROSS,
            step_numbers: false,
            grid: None,
        }
    }
}

impl FlowOptions {
    pub(super) fn enable_grid(&mut self) {
        self.grid = Some(GridOptions::default());
    }

    pub(super) fn set_grid(&mut self, key: &str, value: &str) -> Result<(), &'static str> {
        let grid = self
            .grid
            .as_mut()
            .ok_or("Mermaid grid layout is disabled")?;
        let spacing = || {
            value
                .parse::<f64>()
                .ok()
                .filter(|value| (0.0..=1024.0).contains(value))
                .ok_or("Invalid Mermaid grid spacing")
        };
        match key {
            "columns" => {
                grid.columns = value
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n <= MAX_NODES + MAX_LANES)
                    .ok_or("Invalid Mermaid grid column count")?;
            }
            "columnGap" => grid.gaps[0] = spacing()?,
            "rowGap" => grid.gaps[1] = spacing()?,
            "cellGap" => grid.gaps[2] = spacing()?,
            "containerPadding" => grid.padding = spacing()?.round() as u32,
            "titleGap" => grid.title_gap = spacing()?.round() as u32,
            "horizontalAlign" | "verticalAlign" => {
                set_grid_placement(&mut grid.defaults, key, value, false)?
            }
            _ => return Err("Unsupported Mermaid grid setting"),
        }
        Ok(())
    }

    pub(super) fn set_grid_placement(&mut self, id: &str, value: &str) -> Result<(), &'static str> {
        let body = value
            .strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
            .ok_or("Invalid Mermaid grid placement map")?;
        if body.trim().is_empty() {
            return self.set_grid_placement_fields(id, []);
        }
        let token = format!("{id}@{value}");
        let (_, fields) =
            extended::metadata(&token)?.ok_or("Invalid Mermaid grid placement map")?;
        self.set_grid_placement_fields(
            id,
            fields
                .iter()
                .map(|(key, value, quoted)| (*key, value.as_str(), *quoted)),
        )
    }

    pub(super) fn set_grid_placement_fields<'a>(
        &mut self,
        id: &str,
        fields: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    ) -> Result<(), &'static str> {
        let grid = self
            .grid
            .as_mut()
            .ok_or("Mermaid grid layout is disabled")?;
        if !styles::identifier(id) || grid.placements.len() >= MAX_NODES + MAX_LANES {
            return Err("Invalid Mermaid grid placement ID or count");
        }
        let mut placement = PlacementHint::default();
        for (key, value, quoted) in fields {
            set_grid_placement(&mut placement, key, value, quoted)?;
        }
        if !id.starts_with("__") && grid.placements.insert(id.to_owned(), placement).is_some() {
            return Err("Duplicate Mermaid grid placement");
        }
        Ok(())
    }

    pub(super) fn set(&mut self, key: &str, value: &str) -> Result<(), &'static str> {
        let spacing = || {
            value
                .parse::<u32>()
                .ok()
                .filter(|&value| value <= 600)
                .ok_or("Invalid Mermaid flowchart spacing")
        };
        match key {
            "curve" => self.curve = extended::Curve::read(value)?,
            "rankSpacing" => self.rank_spacing = spacing()?,
            "nodeSpacing" => self.node_spacing = spacing()?,
            "stepNumbers" => {
                self.step_numbers = match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err("Invalid Mermaid flowchart step numbers"),
                }
            }
            "htmlLabels" if value == "false" => {}
            _ => return Err("Unsupported Mermaid flowchart configuration"),
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    TopBottom,
    LeftRight,
    RightLeft,
    BottomTop,
}

impl Dir {
    fn read(raw: &str) -> Result<Self, &'static str> {
        match raw {
            "TD" | "TB" => Ok(Self::TopBottom),
            "LR" => Ok(Self::LeftRight),
            "RL" => Ok(Self::RightLeft),
            "BT" => Ok(Self::BottomTop),
            _ => Err("unsupported diagram direction"),
        }
    }

    fn horizontal(self) -> bool {
        matches!(self, Self::LeftRight | Self::RightLeft)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flowchart,
    Swimlane,
    Agent,
    UseCase,
}

impl Mode {
    fn kind(self) -> &'static str {
        match self {
            Self::Flowchart => "flowchart",
            Self::Swimlane => "swimlane",
            Self::Agent => "agentflow",
            Self::UseCase => "usecase",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Box,
    Ornament(ornament::Ornament),
    Diamond,
    Round,
    Stadium,
    Circle,
    DoubleCircle,
    Subroutine,
    Cylinder,
    Hexagon,
    Data,
    DataAlt,
    Trapezoid,
    TrapezoidAlt,
    Document,
    LinedDocument,
    Asymmetric,
    Triangle,
    Card,
    Ellipse,
    Actor,
    ActorHollow,
    ActorAwesome,
    ActorIcon,
    Note,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Solid,
    Dashed,
    Heavy,
    Invisible,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    None,
    Arrow,
    Circle,
    Cross,
    Triangle,
}

struct NodeDef {
    id: String,
    label: String,
    shape: Shape,
    group: Option<usize>,
    group_port: bool,
    explicit: bool,
    stereotype: Option<String>,
    business: bool,
    order: usize,
    placement: PlacementHint,
}

struct EdgeDef {
    from: usize,
    to: usize,
    link: Link,
    start: Head,
    end: Head,
    label: Option<String>,
    from_group: Option<usize>,
    to_group: Option<usize>,
    kind: &'static str,
    length: usize,
    style_index: usize,
    id: Option<String>,
    curve: Option<extended::Curve>,
}

struct LaneDef {
    id: Option<String>,
    title: String,
    members: Vec<usize>,
    parent: Option<usize>,
    package: bool,
    collapsed: Option<bool>,
    order: usize,
    placement: PlacementHint,
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

// XML 1.0 excludes most C0 controls; reject them instead of emitting invalid SVG.
fn xml_text_ok(s: &str) -> bool {
    s.chars().all(|c| {
        c == '\t'
            || c == '\n'
            || c == '\r'
            || (c as u32) >= 0x20 && (c as u32) < 0x7f
            || (c as u32) > 0x84 && !matches!(c, '\u{fffe}' | '\u{ffff}')
    })
}

fn is_id_start(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        entities::decode_label(&t[1..t.len() - 1]).into_owned()
    } else {
        entities::decode_label(t).into_owned()
    }
}

const SHAPE_FORMS: &[(&str, &str, Shape)] = &[
    ("(((", ")))", Shape::DoubleCircle),
    ("((", "))", Shape::Circle),
    ("([", "])", Shape::Stadium),
    (">", "]", Shape::Asymmetric),
    ("[[", "]]", Shape::Subroutine),
    ("[(", ")]", Shape::Cylinder),
    ("{{", "}}", Shape::Hexagon),
    ("[/", "/]", Shape::Data),
    ("[\\", "\\]", Shape::DataAlt),
    ("[/", "\\]", Shape::Trapezoid),
    ("[\\", "/]", Shape::TrapezoidAlt),
    ("{", "}", Shape::Diamond),
    ("(", ")", Shape::Round),
    ("[", "]", Shape::Box),
];

// Parse a bare ID or a node having one of the standard delimiters.
fn parse_node_token(tok: &str) -> Option<(&str, Option<Shape>, Option<String>)> {
    let t = tok.trim();
    let first = t.chars().next()?;
    if !is_id_start(first) {
        return None;
    }
    let id_end = t
        .char_indices()
        .find(|(_, c)| !is_id_char(*c))
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    let id = &t[..id_end];
    let rest = t[id_end..].trim();
    if rest.is_empty() {
        return Some((id, None, None));
    }
    let (shape, raw) = SHAPE_FORMS.iter().find_map(|&(open, close, shape)| {
        let raw = rest.strip_prefix(open)?.strip_suffix(close)?;
        Some((shape, raw))
    })?;
    if raw.contains(['[', ']', '{', '}']) && !raw.trim().starts_with('"') {
        return None;
    }
    let label = strip_quotes(raw);
    if !xml_text_ok(&label) {
        return None;
    }
    Some((id, Some(shape), Some(label)))
}

fn split_statements(line: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    extended::top_level(line)
        .filter_map(|(index, c)| (c == ';').then_some(index))
        .chain(std::iter::once(line.len()))
        .map(move |end| {
            let statement = line[start..end].trim();
            start = end + 1;
            statement
        })
}

#[derive(Clone, Copy)]
struct Connector {
    link: Link,
    start: Head,
    end: Head,
    kind: &'static str,
    length: usize,
}

impl Connector {
    fn new(link: Link, end: Head, kind: &'static str) -> Self {
        Self {
            link,
            start: Head::None,
            end,
            kind,
            length: 1,
        }
    }
}

struct Model {
    mode: Mode,
    dir: Dir,
    nodes: Vec<NodeDef>,
    ids: HashMap<String, usize>,
    edges: Vec<EdgeDef>,
    lanes: Vec<LaneDef>,
    groups: HashMap<String, usize>,
    lane: Option<usize>,
    styles: Styles,
    edge_ids: HashMap<String, usize>,
    curves: HashMap<String, extended::Curve>,
    access_title: String,
    access_description: String,
    grid_enabled: bool,
}

impl Model {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            dir: Dir::TopBottom,
            nodes: Vec::new(),
            ids: HashMap::new(),
            edges: Vec::new(),
            lanes: Vec::new(),
            groups: HashMap::new(),
            lane: None,
            styles: Styles::default(),
            edge_ids: HashMap::new(),
            curves: HashMap::new(),
            access_title: String::new(),
            access_description: String::new(),
            grid_enabled: false,
        }
    }

    fn node(
        &mut self,
        id: &str,
        shape: Option<Shape>,
        label: Option<String>,
        explicit: bool,
    ) -> Result<usize, &'static str> {
        if let Some(&index) = self.ids.get(id) {
            let node = &mut self.nodes[index];
            if let Some(shape) = shape {
                node.shape = shape;
            }
            if let Some(label) = label {
                node.label = label;
            }
            if node.group.is_none() {
                if let Some(group) = self.lane {
                    node.group = Some(group);
                    self.lanes[group].members.push(index);
                }
            }
            node.explicit |= explicit;
            return Ok(index);
        }
        if self.nodes.len() >= MAX_NODES {
            return Err("too many nodes");
        }
        let label = label.unwrap_or_else(|| id.to_owned());
        let shape = shape.unwrap_or(if self.mode == Mode::UseCase {
            Shape::Ellipse
        } else {
            Shape::Box
        });
        let index = self.nodes.len();
        self.nodes.push(NodeDef {
            id: id.to_owned(),
            label,
            shape,
            group: self.lane,
            group_port: false,
            explicit,
            stereotype: None,
            business: false,
            order: index + self.lanes.len(),
            placement: PlacementHint::default(),
        });
        self.ids.insert(id.to_owned(), index);
        if let Some(group) = self.lane {
            self.lanes[group].members.push(index);
        }
        Ok(index)
    }

    fn add_group(&mut self, id: Option<&str>, title: String) -> Result<(), &'static str> {
        if self.lanes.len() >= MAX_LANES {
            return Err("too many diagram groups");
        }
        if title.is_empty() || title.chars().count() > 120 || !xml_text_ok(&title) {
            return Err("Invalid Mermaid group title");
        }
        let mut depth = 0;
        let mut parent = self.lane;
        while let Some(index) = parent {
            depth += 1;
            parent = self.lanes[index].parent;
        }
        if depth >= 4 {
            return Err("Mermaid group nesting exceeds limit");
        }
        let index = self.lanes.len();
        if let Some(id) = id {
            if !styles::identifier(id) || self.groups.insert(id.to_owned(), index).is_some() {
                return Err("Duplicate or invalid Mermaid group ID");
            }
        }
        self.lanes.push(LaneDef {
            id: id.map(ToOwned::to_owned),
            title,
            members: Vec::new(),
            parent: self.lane,
            package: false,
            collapsed: None,
            order: self.nodes.len() + index,
            placement: PlacementHint::default(),
        });
        self.lane = Some(index);
        Ok(())
    }

    fn close_group(&mut self) -> Result<(), &'static str> {
        let lane = self
            .lane
            .ok_or("Mermaid group end without a matching start")?;
        self.lane = self.lanes[lane].parent;
        Ok(())
    }

    fn add_edge(
        &mut self,
        from: usize,
        to: usize,
        connector: Connector,
        label: Option<String>,
        id: Option<&str>,
    ) -> Result<(), &'static str> {
        if self.edges.len() >= MAX_EDGES {
            return Err("too many edges");
        }
        if connector.length > 32 {
            return Err("Mermaid edge length exceeds 32 ranks");
        }
        if let Some(id) = id {
            if self
                .edge_ids
                .insert(id.to_owned(), self.edges.len())
                .is_some()
            {
                return Err("Duplicate Mermaid edge ID");
            }
        }
        self.edges.push(EdgeDef {
            from,
            to,
            label,
            link: connector.link,
            start: connector.start,
            end: connector.end,
            kind: connector.kind,
            length: connector.length,
            style_index: self.edges.len(),
            from_group: None,
            to_group: None,
            id: id.map(ToOwned::to_owned),
            curve: None,
        });
        Ok(())
    }

    fn resolve(mut self) -> Result<Self, &'static str> {
        if self.lane.is_some() {
            return Err("unterminated Mermaid group");
        }
        if self
            .edge_ids
            .keys()
            .any(|id| self.ids.contains_key(id) || self.groups.contains_key(id))
        {
            return Err("Mermaid edge ID conflicts with a node or group");
        }
        for (name, curve) in &self.curves {
            let index = *self
                .edge_ids
                .get(name)
                .ok_or("Unknown Mermaid configured edge ID")?;
            self.edges[index].curve = Some(*curve);
        }
        self.styles.check(
            |id| {
                self.ids.contains_key(id)
                    || self.groups.contains_key(id)
                    || self.edge_ids.contains_key(id)
            },
            self.edges.len(),
        )?;
        if self
            .nodes
            .iter()
            .any(|node| node.explicit && self.groups.contains_key(&node.id))
        {
            return Err("Mermaid group ID is also used by a node");
        }
        collapsed_groups::collapse(&mut self)?;
        // Connections to containers are ranked through their visible members
        // and drawn against the container outline.
        let mut ports = HashMap::new();
        for (id, &group) in &self.groups {
            if let Some(&node) = self.ids.get(id) {
                self.nodes[node].group_port = true;
                ports.insert(node, group);
            }
        }

        let mut members: Vec<Vec<usize>> = self
            .lanes
            .iter()
            .map(|lane| {
                lane.members
                    .iter()
                    .copied()
                    .filter(|&index| !self.nodes[index].group_port)
                    .collect()
            })
            .collect();
        for index in (0..self.lanes.len()).rev() {
            if let Some(parent) = self.lanes[index].parent {
                let child = members[index].clone();
                members[parent].extend(child);
            }
            members[index].sort_unstable();
        }
        for edge in &mut self.edges {
            for (node, attachment, source) in [
                (&mut edge.from, &mut edge.from_group, true),
                (&mut edge.to, &mut edge.to_group, false),
            ] {
                if let Some(&group) = ports.get(node) {
                    if self.mode == Mode::UseCase {
                        return Err("Use case relationships cannot connect to boundaries");
                    }
                    *attachment = Some(group);
                    *node = if source {
                        members[group].last()
                    } else {
                        members[group].first()
                    }
                    .copied()
                    .ok_or("Mermaid edge references an empty group")?;
                }
            }
        }
        Ok(self)
    }
}

fn statements(source: &str) -> Result<Vec<String>, &'static str> {
    if source.len() > MAX_SOURCE {
        return Err("source too large");
    }
    let mut result = Vec::new();
    for line in super::inline_label::logical_lines(source)? {
        for statement in split_statements(line) {
            if !statement.is_empty() {
                if result.len() == MAX_LINES {
                    return Err("too many statements");
                }
                result.push(statement.to_owned());
            }
        }
    }
    Ok(result)
}

fn group_header(body: &str) -> Result<(Option<&str>, String), &'static str> {
    if let Some(start) = body.find('[') {
        let id = body[..start].trim();
        let label = body[start + 1..]
            .strip_suffix(']')
            .ok_or("Unclosed Mermaid group label")?;
        return Ok((Some(id), strip_quotes(label)));
    }
    Ok((styles::identifier(body).then_some(body), strip_quotes(body)))
}

fn set_grid_placement(
    placement: &mut PlacementHint,
    key: &str,
    value: &str,
    quoted: bool,
) -> Result<(), &'static str> {
    let coordinate = || {
        const SAFE: f64 = 9_007_199_254_740_991.0;
        value
            .parse::<f64>()
            .ok()
            .filter(|&n| !quoted && n.fract() == 0.0 && (-SAFE..=SAFE).contains(&n))
            .map(|n| Some(n as i64))
            .ok_or("Invalid Mermaid grid coordinate")
    };
    match key {
        "row" => placement.row = coordinate()?,
        "column" => placement.column = coordinate()?,
        "horizontalAlign" => {
            placement.horizontal = Some(match value {
                "left" => grid::Horizontal::Left,
                "center" => grid::Horizontal::Center,
                "right" => grid::Horizontal::Right,
                _ => return Err("Invalid Mermaid grid horizontal alignment"),
            });
        }
        "verticalAlign" => {
            placement.vertical = Some(match value {
                "top" => grid::Vertical::Top,
                "center" => grid::Vertical::Center,
                "bottom" => grid::Vertical::Bottom,
                _ => return Err("Invalid Mermaid grid vertical alignment"),
            });
        }
        _ => return Err("Unsupported Mermaid grid placement"),
    }
    Ok(())
}

fn parse(source: &str, grid_enabled: bool) -> Result<Model, &'static str> {
    let statements = statements(source)?;
    let (header, rest) = statements.split_first().ok_or("empty diagram")?;
    let mut words = header.split_ascii_whitespace();
    let mode = match words.next() {
        Some("flowchart" | "graph") => Mode::Flowchart,
        Some("swimlane-beta" | "swimlane") => Mode::Swimlane,
        Some("agentflow" | "agentflow-beta") => Mode::Agent,
        Some("usecase-beta" | "usecase") => return usecase::parse(&statements),
        _ => return Err("Unsupported Mermaid graph header"),
    };
    let mut model = Model::new(mode);
    model.grid_enabled = grid_enabled;
    if let Some(direction) = words.next() {
        model.dir = Dir::read(direction)?;
    }
    if words.next().is_some() {
        return Err("trailing tokens after direction");
    }
    let mut rest = rest.iter();
    while let Some(statement) = rest.next() {
        if statement == "end" {
            model.close_group()?;
            continue;
        }
        let group_keyword = if mode == Mode::Agent {
            "flow "
        } else {
            "subgraph "
        };
        if let Some(body) = statement.strip_prefix(group_keyword) {
            let body = body.trim();
            let fields = if grid_enabled {
                extended::metadata(body)?
            } else {
                None
            };
            let base = fields.as_ref().map_or(body, |(base, _)| *base);
            let (id, label) = group_header(base)?;
            model.add_group(id, label)?;
            if let Some((_, fields)) = fields {
                let lane = model.lanes.last_mut().expect("added group");
                for (key, value, quoted) in fields {
                    set_grid_placement(&mut lane.placement, key, &value, quoted)?;
                }
            }
            continue;
        }
        if let Some(direction) = statement.strip_prefix("direction ") {
            if model.lane.is_some() {
                // Lane-scoped direction is supported when it agrees with the diagram axis.
                if Dir::read(direction.trim())? != model.dir && !grid_enabled {
                    return Err("Unsupported direction override inside a Mermaid group");
                }
            } else {
                model.dir = Dir::read(direction.trim())?;
            }
            continue;
        }
        if model.styles.parse(statement)? {
            continue;
        }
        if let Some(label) = statement.strip_prefix("accTitle:") {
            let label = label.trim();
            if !model.access_title.is_empty() || label.is_empty() || label.chars().count() > 240 {
                return Err("Invalid Mermaid accessible title");
            }
            model.access_title = label.to_owned();
            continue;
        }
        if let Some(label) = statement.strip_prefix("accDescr:") {
            let label = label.trim();
            if !model.access_description.is_empty()
                || label.is_empty()
                || label.chars().count() > 640
            {
                return Err("Invalid Mermaid accessible description");
            }
            model.access_description = label.to_owned();
            continue;
        }
        if statement == "accDescr {" && model.access_description.is_empty() {
            let mut description = String::new();
            loop {
                let line = rest
                    .next()
                    .ok_or("Unclosed Mermaid accessible description")?;
                if line == "}" {
                    break;
                }
                if description.len() + line.len() > 2400 {
                    return Err("Mermaid accessible description exceeds limit");
                }
                if !description.is_empty() {
                    description.push(' ');
                }
                description.push_str(line);
            }
            if description.is_empty() {
                return Err("Empty Mermaid accessible description");
            }
            model.access_description = description;
            continue;
        }
        if statement.starts_with("click ") || statement.starts_with("link ") {
            return Err("unsupported mermaid directive");
        }
        parse_body(&mut model, statement)?;
    }
    model.resolve()
}

fn class_suffix(input: &str) -> (&str, Option<&str>) {
    if let Some((token, suffix)) = input
        .rsplit_once(":::")
        .filter(|(_, suffix)| styles::identifier(suffix.trim()))
    {
        return (token.trim_end(), Some(suffix.trim()));
    }
    (input, None)
}

fn named_shape(alias: &str) -> Result<Shape, &'static str> {
    match alias {
        "task" | "roundedRect" | "rounded" | "event" => Ok(Shape::Round),
        "tool" | "subroutine" | "subprocess" | "subproc" | "fr-rect" | "framed-rectangle" => {
            Ok(Shape::Subroutine)
        }
        "input" | "lean-right" | "lean-r" | "in-out" => Ok(Shape::Data),
        "lean-left" | "lean-l" | "out-in" => Ok(Shape::DataAlt),
        "decision" | "diamond" | "diam" | "question" => Ok(Shape::Diamond),
        "refdoc" | "lin-doc" | "lined-document" => Ok(Shape::LinedDocument),
        "doc" | "document" => Ok(Shape::Document),
        "action" | "hexagon" | "hex" | "prepare" => Ok(Shape::Hexagon),
        "rect" | "rectangle" | "proc" | "process" => Ok(Shape::Box),
        "circle" | "circ" => Ok(Shape::Circle),
        "double-circle" | "dbl-circ" => Ok(Shape::DoubleCircle),
        "stadium" | "pill" | "terminal" => Ok(Shape::Stadium),
        "cyl" | "cylinder" | "database" | "db" => Ok(Shape::Cylinder),
        "asymmetric" | "asym" => Ok(Shape::Asymmetric),
        "triangle" | "tri" | "extract" => Ok(Shape::Triangle),
        "card" | "notch-rect" | "notched-rectangle" => Ok(Shape::Card),
        "trapezoid" | "trap-b" | "trapezoid-bottom" | "priority" => Ok(Shape::Trapezoid),
        "trap-t" | "trapezoid-top" | "inv-trapezoid" | "manual" => Ok(Shape::TrapezoidAlt),
        _ => ornament::Ornament::parse(alias)
            .map(Shape::Ornament)
            .ok_or("Unsupported Mermaid node shape"),
    }
}

fn read_node(model: &mut Model, input: &str, explicit: bool) -> Result<usize, &'static str> {
    if model.mode == Mode::UseCase {
        return usecase::read_node(model, input, explicit);
    }
    let (token, class) = class_suffix(input.trim());
    let fields = extended::metadata(token)?;
    let base = fields.as_ref().map_or(token, |(base, _)| *base);
    let (id, mut shape, mut label) = parse_node_token(base).ok_or("unsupported node syntax")?;
    if !styles::identifier(id) {
        return Err("Invalid Mermaid node ID");
    }
    if let Some(class) = class {
        model.styles.assign(id, class)?;
    }
    let mut placement = model
        .ids
        .get(id)
        .map_or_else(PlacementHint::default, |&index| {
            model.nodes[index].placement
        });
    let grid_declaration = model.grid_enabled && fields.is_some();
    if let Some((_, fields)) = fields {
        for (key, value, quoted) in fields {
            match key {
                "shape" => shape = Some(named_shape(&value)?),
                "label"
                    if !value.is_empty() && value.chars().count() <= 512 && xml_text_ok(&value) =>
                {
                    label = Some(entities::decode_label(&value).into_owned());
                }
                _ if model.grid_enabled => set_grid_placement(&mut placement, key, &value, quoted)?,
                _ => return Err("Unsupported Mermaid node metadata"),
            }
        }
    }
    let declared = explicit || shape.is_some() || label.is_some() || grid_declaration;
    let index = model.node(id, shape, label, declared)?;
    model.nodes[index].placement = placement;
    Ok(index)
}

fn read_set(model: &mut Model, input: &str) -> Result<Vec<usize>, &'static str> {
    let mut nodes = Vec::new();
    let mut start = 0;
    for end in extended::top_level(input)
        .filter_map(|(index, c)| (c == '&').then_some(index))
        .chain(std::iter::once(input.len()))
    {
        if model.mode == Mode::UseCase && end != input.len() {
            return Err("Mermaid use case associations have individual endpoints");
        }
        let node = read_node(model, &input[start..end], false)?;
        if nodes.contains(&node) {
            return Err("Duplicate node in Mermaid link group");
        }
        nodes.push(node);
        start = end + 1;
    }
    Ok(nodes)
}

// Scan operators only outside quoted strings and node decorations.
fn parse_body(model: &mut Model, statement: &str) -> Result<(), &'static str> {
    let mut ops = Vec::new();
    let mut index = 0;
    for (at, c) in extended::top_level(statement) {
        if at < index {
            continue;
        }
        if matches!(c, '-' | '=' | '<' | 'o' | 'x' | '.' | '~') {
            if let Some((end, connector, label)) = connectors::read(statement, at, model.mode) {
                let (prefix, id) = extended::edge_id(statement, at)?;
                ops.push((prefix, end, connector, label, id));
                index = end;
            }
        }
    }
    if ops.is_empty() {
        let (token, class) = class_suffix(statement);
        let fields = if model.mode == Mode::UseCase {
            None
        } else {
            extended::metadata(token)?
        };
        if let Some((id, fields)) = fields {
            if let [(key, value, _)] = fields.as_slice() {
                if *key == "view" && model.mode == Mode::Flowchart {
                    let group = model
                        .groups
                        .get(id)
                        .copied()
                        .ok_or("Unknown Mermaid subgraph view target")?;
                    let collapsed = match value.as_str() {
                        "collapsed" => true,
                        "expanded" => false,
                        _ => return Err("Invalid Mermaid subgraph view"),
                    };
                    if model.lanes[group].collapsed.replace(collapsed).is_some() {
                        return Err("Duplicate Mermaid subgraph view");
                    }
                    if let Some(class) = class {
                        model.styles.assign(id, class)?;
                    }
                    return Ok(());
                }
                if *key == "curve" && styles::identifier(id) {
                    let curve = extended::Curve::read(value)?;
                    model.curves.insert(id.to_owned(), curve);
                    if let Some(class) = class {
                        model.styles.assign(id, class)?;
                    }
                    return Ok(());
                }
            }
            if let Some(&index) = model.groups.get(id).filter(|_| model.grid_enabled) {
                for (key, value, quoted) in fields {
                    set_grid_placement(&mut model.lanes[index].placement, key, &value, quoted)?;
                }
                if let Some(class) = class {
                    model.styles.assign(id, class)?;
                }
                return Ok(());
            }
        }
        read_node(model, statement, true)?;
        return Ok(());
    }
    let mut from = read_set(model, &statement[..ops[0].0])?;
    for (index, (_, end, connector, label, id)) in ops.iter().enumerate() {
        let next = ops.get(index + 1).map_or(statement.len(), |op| op.0);
        let to = read_set(model, &statement[*end..next])?;
        if id.is_some() && (from.len() != 1 || to.len() != 1) {
            return Err("A Mermaid edge ID requires one node at each end");
        }
        for &from in &from {
            for &to in &to {
                model.add_edge(from, to, *connector, label.clone(), *id)?;
            }
        }
        from = to;
    }
    Ok(())
}

#[derive(Clone)]
struct NodePos {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

fn node_center(n: &NodePos) -> Pt {
    Pt {
        x: n.x as f64 + n.w as f64 / 2.0,
        y: n.y as f64 + n.h as f64 / 2.0,
    }
}

// Intersection of the segment from the node center towards `t` with the node
// outline, so edges attach to borders instead of centers.
fn border_point(np: &NodePos, shape: Shape, t: &Pt) -> Pt {
    let c = node_center(np);
    let dx = t.x - c.x;
    let dy = t.y - c.y;
    if dx == 0.0 && dy == 0.0 {
        return c;
    }
    let hw = np.w as f64 / 2.0;
    let hh = np.h as f64 / 2.0;
    if let Shape::Ornament(ornament) = shape {
        if let Some(scale) = ornament.border_scale(dx, dy, hw, hh) {
            return Pt {
                x: c.x + dx * scale,
                y: c.y + dy * scale,
            };
        }
    }
    match shape {
        Shape::Diamond => {
            let s = 1.0 / ((dx.abs() / hw) + (dy.abs() / hh));
            Pt {
                x: c.x + dx * s,
                y: c.y + dy * s,
            }
        }
        Shape::Circle | Shape::DoubleCircle | Shape::Ellipse => {
            let rx = if shape == Shape::Ellipse { hw } else { hh };
            let scale = 1.0 / (dx / rx).hypot(dy / hh);
            Pt {
                x: c.x + dx * scale,
                y: c.y + dy * scale,
            }
        }
        _ => {
            let s = (hw / dx.abs()).min(hh / dy.abs()).min(1.0);
            Pt {
                x: c.x + dx * s,
                y: c.y + dy * s,
            }
        }
    }
}

struct Layout {
    nodes: Vec<NodePos>,
    groups: Vec<NodePos>,
    width: u32,
    height: u32,
}

fn node_positions(model: &Model, labels: &DiagramLabels) -> Vec<NodePos> {
    model
        .nodes
        .iter()
        .zip(&labels.nodes)
        .map(|(node, label)| {
            let h = label
                .as_ref()
                .map_or(NODE_H, |label| NODE_H.max(label.height));
            let w = if matches!(node.shape, Shape::Circle | Shape::DoubleCircle) {
                NODE_W.max(h)
            } else {
                NODE_W
            };
            NodePos { x: 0, y: 0, w, h }
        })
        .collect()
}

fn grid_layout(
    model: &Model,
    labels: &DiagramLabels,
    options: &GridOptions,
) -> Result<Layout, &'static str> {
    enum Item {
        Node(usize),
        Group(usize),
    }
    let mut nodes = node_positions(model, labels);
    let mut groups = vec![
        NodePos {
            x: 0,
            y: 0,
            w: 0,
            h: 0
        };
        model.lanes.len()
    ];
    let mut extent = [0; 2];
    // Children have measured sizes before their group is placed in its parent.
    for parent in (0..model.lanes.len())
        .rev()
        .map(Some)
        .chain(std::iter::once(None))
    {
        let mut children = model
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| !node.group_port && node.group == parent)
            .map(|(index, _)| Item::Node(index))
            .chain(
                model
                    .lanes
                    .iter()
                    .enumerate()
                    .filter(|(_, lane)| lane.parent == parent)
                    .map(|(index, _)| Item::Group(index)),
            )
            .collect::<Vec<_>>();
        children.sort_by_key(|child| match *child {
            Item::Node(i) => model.nodes[i].order,
            Item::Group(i) => model.lanes[i].order,
        });
        let items = children
            .iter()
            .map(|child| {
                let (placement, pos) = match *child {
                    Item::Node(i) => (
                        options.placement(Some(&model.nodes[i].id), model.nodes[i].placement),
                        &nodes[i],
                    ),
                    Item::Group(i) => (
                        options.placement(model.lanes[i].id.as_deref(), model.lanes[i].placement),
                        &groups[i],
                    ),
                };
                (placement, [f64::from(pos.w), f64::from(pos.h)])
            })
            .collect::<Vec<_>>();
        let [title_width, title_height] = parent.map_or([0, 0], |i| {
            let plain_width = 12 * model.lanes[i].title.chars().count() as u32;
            labels.groups[i]
                .as_ref()
                .map_or([NODE_W.max(plain_width + 12), LANE_TITLE_H], |label| {
                    [label.width + 12, LANE_TITLE_H.max(label.height)]
                })
        });
        let pad = parent.map_or(PAD, |_| options.padding);
        let y_offset = pad + parent.map_or(0, |_| title_height + options.title_gap);
        let mut bounds = [pad + title_width, y_offset];
        for (child, [x, y]) in
            children
                .into_iter()
                .zip(grid::measure(&items, options.columns, options.gaps)?)
        {
            let position = match child {
                Item::Node(i) => &mut nodes[i],
                Item::Group(i) => &mut groups[i],
            };
            position.x = pad + x.round() as u32;
            position.y = y_offset + y.round() as u32;
            bounds[0] = bounds[0].max(position.x + position.w);
            bounds[1] = bounds[1].max(position.y + position.h);
        }
        extent = [bounds[0] + pad, bounds[1] + pad];
        if let Some(index) = parent {
            groups[index].w = extent[0];
            groups[index].h = extent[1];
        }
    }
    // Group parents always precede children in declaration order.
    for (index, lane) in model.lanes.iter().enumerate() {
        if let Some(parent) = lane.parent {
            let (x, y) = (groups[parent].x, groups[parent].y);
            groups[index].x += x;
            groups[index].y += y;
        }
    }
    for (node, position) in model.nodes.iter().zip(&mut nodes) {
        if let Some(group) = node.group {
            position.x += groups[group].x;
            position.y += groups[group].y;
        }
    }
    Ok(Layout {
        nodes,
        groups,
        width: extent[0],
        height: extent[1],
    })
}

fn layout(model: &Model, labels: &DiagramLabels, options: &FlowOptions) -> Layout {
    let n = model.nodes.len();
    let by_rank = super::graph_layout::ranks_with_lengths(
        n,
        model.edges.iter().filter_map(|edge| {
            if matches!(edge.kind, "note" | "reference" | "failure") {
                None
            } else if edge.start != Head::None && edge.end == Head::None {
                Some((edge.to, edge.from, edge.length))
            } else {
                Some((edge.from, edge.to, edge.length))
            }
        }),
    );
    let max_rank = by_rank.len().saturating_sub(1) as u32;
    let ungrouped = model.lanes.len();
    let mut lane_of = vec![ungrouped; n];
    for (li, l) in model.lanes.iter().enumerate() {
        for &m in &l.members {
            lane_of[m] = li;
        }
    }
    let horizontal = model.dir.horizontal();
    let reversed = matches!(model.dir, Dir::RightLeft | Dir::BottomTop);
    let mut positions = node_positions(model, labels);
    let width = positions.iter().map(|pos| pos.w).max().unwrap_or(NODE_W);
    let height = positions.iter().map(|pos| pos.h).max().unwrap_or(NODE_H);
    let (main_size, cross_size) = if horizontal {
        (width, height)
    } else {
        (height, width)
    };
    let gap = labels.edges.iter().flatten().fold(
        options
            .rank_spacing
            .max(if options.step_numbers { STEP_GAP } else { 0 }),
        |gap, label| {
            gap.max(if horizontal {
                label.width
            } else {
                label.height
            })
        },
    );
    let node_spacing = options
        .node_spacing
        .max(if options.step_numbers { STEP_GAP } else { 0 });
    let title_height = labels
        .groups
        .iter()
        .flatten()
        .fold(LANE_TITLE_H, |height, label| height.max(label.height));
    let edge_pad = labels
        .edges
        .iter()
        .flatten()
        .fold(PAD, |pad, label| pad.max(22 + label.height / 2));
    let pad = edge_pad + title_height - LANE_TITLE_H;
    let mut lane_slots = vec![0; ungrouped + 1];
    for list in &by_rank {
        let mut counts = vec![0; lane_slots.len()];
        for &node in list {
            if !model.nodes[node].group_port {
                counts[lane_of[node]] += 1;
            }
        }
        for (max, count) in lane_slots.iter_mut().zip(counts) {
            *max = (*max).max(count);
        }
    }
    for (index, (lane, slots)) in model.lanes.iter().zip(&mut lane_slots).enumerate() {
        if *slots == 0
            && lane.members.iter().all(|&n| model.nodes[n].group_port)
            && !model.lanes.iter().any(|child| child.parent == Some(index))
        {
            *slots = 1;
        }
    }
    // Reserve a band per subgraph in every rank so its frame cannot overlap
    // the nodes of neighboring subgraphs. Ungrouped nodes use the final band.
    let mut cross_span = 0;
    let lane_origins: Vec<_> = lane_slots
        .into_iter()
        .map(|slots| {
            let origin = cross_span;
            if slots > 0 {
                cross_span += slots * (cross_size + node_spacing) + LANE_PAD + title_height;
            }
            origin
        })
        .collect();
    for (r, list) in by_rank.iter().enumerate() {
        let rank = if reversed {
            max_rank - r as u32
        } else {
            r as u32
        };
        let main = pad + rank * (main_size + gap);
        let mut next_cross = lane_origins.clone();
        for &node in list {
            if model.nodes[node].group_port {
                continue;
            }
            let start = &mut next_cross[lane_of[node]];
            let cross = pad + *start;
            *start += cross_size + node_spacing;
            let (x, y) = if horizontal {
                (main, cross)
            } else {
                (cross, main)
            };
            let position = &mut positions[node];
            position.x = x + (width - position.w) / 2;
            position.y = y + (height - position.h) / 2;
        }
    }
    let main_span = 2 * pad + (max_rank + 1) * (main_size + gap) - gap;
    // Leave enough room for an outer lane title and one stroke at the extremes.
    let cross_span = 2 * pad + cross_span.saturating_sub(node_spacing + LANE_PAD + title_height);
    let (w, h) = if horizontal {
        (main_span, cross_span)
    } else {
        (cross_span, main_span)
    };
    let mut groups = vec![None; model.lanes.len()];
    for (index, lane) in model.lanes.iter().enumerate() {
        for &member in &lane.members {
            if !model.nodes[member].group_port {
                expand_bounds(&mut groups[index], &positions[member]);
            }
        }
    }
    for (index, lane) in model.lanes.iter().enumerate().rev() {
        let mut current = groups[index].take().unwrap_or_else(|| {
            let cross = pad + lane_origins[index];
            let (x, y) = if horizontal {
                (pad, cross)
            } else {
                (cross, pad)
            };
            NodePos {
                x,
                y,
                w: NODE_W,
                h: NODE_H,
            }
        });
        let left = current.x.saturating_sub(LANE_PAD);
        let top = current.y.saturating_sub(LANE_PAD + title_height);
        current.w = (current.x + current.w + LANE_PAD)
            .min(w)
            .saturating_sub(left);
        current.h = (current.y + current.h + LANE_PAD)
            .min(h)
            .saturating_sub(top);
        current.x = left;
        current.y = top;
        if lane.parent.is_none() && model.mode == Mode::Swimlane {
            if horizontal {
                current.x = PAD / 2;
                current.w = w.saturating_sub(PAD);
            } else {
                current.y = 12;
                current.h = h.saturating_sub(24);
            }
        }
        if let Some(parent) = lane.parent {
            expand_bounds(&mut groups[parent], &current);
        }
        groups[index] = Some(current);
    }
    Layout {
        nodes: positions,
        groups: groups.into_iter().flatten().collect(),
        width: w,
        height: h,
    }
}

fn expand_bounds(bounds: &mut Option<NodePos>, point: &NodePos) {
    if let Some(bounds) = bounds {
        let x = bounds.x.min(point.x);
        let y = bounds.y.min(point.y);
        bounds.w = (bounds.x + bounds.w).max(point.x + point.w) - x;
        bounds.h = (bounds.y + bounds.h).max(point.y + point.h) - y;
        bounds.x = x;
        bounds.y = y;
    } else {
        *bounds = Some(point.clone());
    }
}

fn fmt(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let r = (v * 10.0).round() / 10.0;
    if r == r.trunc() {
        format!("{}", r as i64)
    } else {
        format!("{:.1}", r)
    }
}

fn text_lines(label: &str, max_chars: usize) -> Vec<String> {
    let words: Vec<&str> = label.split_whitespace().collect();
    if words.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut cur = String::new();
    for w in words {
        let mut w = w;
        while w.chars().count() > max_chars {
            let cut = w
                .char_indices()
                .nth(max_chars)
                .map(|(i, _)| i)
                .unwrap_or(w.len());
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            lines.push(w[..cut].to_string());
            w = &w[cut..];
        }
        if cur.is_empty() {
            cur = w.to_string();
        } else if cur.chars().count() + 1 + w.chars().count() <= max_chars {
            cur.push(' ');
            cur.push_str(w);
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = w.to_string();
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines.truncate(4);
    lines
}

fn shape_svg(np: &NodePos, shape: Shape, style: &Style, palette: &Palette) -> String {
    let (x, y, w, h) = (np.x as f64, np.y as f64, np.w as f64, np.h as f64);
    let fill = if shape == Shape::Note {
        "#fef3c7"
    } else {
        &palette.node
    };
    let common = style.paint(
        fill,
        &palette.border,
        if palette.neo { "1.9" } else { "1.4" },
        "",
    );
    let stroke = style.value("stroke", &palette.border);
    match shape {
        Shape::Ornament(shape) => shape.svg([x, y, w, h], &common, stroke),
        Shape::DoubleCircle => {
            let (cx, cy, r) = (x + w / 2.0, y + h / 2.0, h / 2.0);
            format!(
                r#"<circle cx="{cx}" cy="{cy}" r="{r}" {common}/><circle cx="{cx}" cy="{cy}" r="{}" fill="none" stroke="{stroke}"/>"#,
                r - 5.0
            )
        }
        Shape::Circle | Shape::Ellipse => format!(
            r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" {common} />"#,
            x + w / 2.0,
            y + h / 2.0,
            if shape == Shape::Circle {
                h / 2.0
            } else {
                w / 2.0
            },
            h / 2.0
        ),
        Shape::Subroutine => format!(
            r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" {common} /><path d="M {} {y} v {h} M {} {y} v {h}" stroke="{stroke}"/>"#,
            x + 12.0,
            x + w - 12.0
        ),
        Shape::Cylinder => {
            let top = y + 9.0;
            let radius = w / 2.0;
            format!(
                r#"<path d="M {x} {top} v {} a {radius} 9 0 0 0 {w} 0 V {top} Z" {common} /><ellipse cx="{}" cy="{top}" rx="{radius}" ry="9" {common} />"#,
                h - 18.0,
                x + radius
            )
        }
        Shape::Hexagon | Shape::Data | Shape::DataAlt | Shape::Trapezoid | Shape::TrapezoidAlt => {
            let model: &[(f64, f64)] = match shape {
                Shape::Hexagon => &[
                    (0.17, 0.0),
                    (0.83, 0.0),
                    (1.0, 0.5),
                    (0.83, 1.0),
                    (0.17, 1.0),
                    (0.0, 0.5),
                ],
                Shape::Data => &[(0.12, 0.0), (1.0, 0.0), (0.88, 1.0), (0.0, 1.0)],
                Shape::DataAlt => &[(0.0, 0.0), (0.88, 0.0), (1.0, 1.0), (0.12, 1.0)],
                Shape::Trapezoid => &[(0.12, 0.0), (0.88, 0.0), (1.0, 1.0), (0.0, 1.0)],
                _ => &[(0.0, 0.0), (1.0, 0.0), (0.88, 1.0), (0.12, 1.0)],
            };
            let points = model
                .iter()
                .map(|&(u, v)| format!("{},{}", fmt(x + w * u), fmt(y + h * v)))
                .collect::<Vec<_>>()
                .join(" ");
            format!(r#"<polygon points="{points}" {common} />"#)
        }
        Shape::Box | Shape::Note => format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" ry=\"{}\" {} />",
            fmt(x),
            fmt(y),
            fmt(w),
            fmt(h),
            style.value("rx", if palette.neo { "9" } else { "4" }),
            style.value("ry", style.value("rx", if palette.neo { "9" } else { "4" })),
            common
        ),
        Shape::Round | Shape::Stadium => format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" {} />",
            fmt(x),
            fmt(y),
            fmt(w),
            fmt(h),
            fmt(if shape == Shape::Stadium {
                h / 2.0
            } else {
                12.0
            }),
            common
        ),
        Shape::Diamond => {
            let pts = format!(
                "{},{} {},{} {},{} {},{}",
                fmt(x + w / 2.0),
                fmt(y),
                fmt(x + w),
                fmt(y + h / 2.0),
                fmt(x + w / 2.0),
                fmt(y + h),
                fmt(x),
                fmt(y + h / 2.0)
            );
            format!("<polygon points=\"{}\" {} />", pts, common)
        }
        Shape::Document | Shape::LinedDocument => {
            let bottom = y + h - 6.0;
            let mut document = format!(
                r#"<path d="M{x} {y}h{w}V{bottom}q{} -12 {} 0t{} 0Z" {common}/>"#,
                -w / 4.0,
                -w / 2.0,
                -w / 2.0
            );
            if shape == Shape::LinedDocument {
                document.push_str(&format!(
                    r#"<path d="M {} {y} v {}" stroke="{stroke}"/>"#,
                    x + 9.0,
                    h - 8.0
                ));
            }
            document
        }
        Shape::Asymmetric => {
            let inset = x + 13.0;
            format!(
                r#"<path d="M{inset} {y} H{} V{} H{inset} L{x} {} Z" {common}/>"#,
                x + w,
                y + h,
                y + h / 2.0
            )
        }
        Shape::Triangle => {
            format!(
                r#"<path d="M{} {y} L{} {} H{x} Z" {common}/>"#,
                x + w / 2.0,
                x + w,
                y + h
            )
        }
        Shape::Card => {
            format!(
                r#"<path d="M{} {y} H{} V{} H{x} V{} Z" {common}/>"#,
                x + 13.0,
                x + w,
                y + h,
                y + 13.0
            )
        }
        Shape::Actor | Shape::ActorHollow | Shape::ActorAwesome | Shape::ActorIcon => {
            let cx = x + w / 2.0;
            let top = y + 2.0;
            let fill = style.value(
                "fill",
                if shape == Shape::ActorAwesome {
                    stroke
                } else {
                    "white"
                },
            );
            if shape == Shape::ActorIcon {
                return format!(
                    r#"<rect x="{}" y="{top}" width="24" height="27" rx="4" {common}/><path d="M{} {}q0 -4 4 -4t4 4q0 3 -4 5v3m-2 4h4" fill="none" stroke="{stroke}" stroke-width="1.6"/>"#,
                    cx - 12.0,
                    cx - 4.0,
                    top + 9.0
                );
            }
            let (head, torso) = (top + 7.0, top + 19.0);
            let width = if shape == Shape::ActorHollow {
                "4"
            } else {
                style.value("stroke-width", "1.5")
            };
            let limbs = format!(
                "M{cx} {}V{}m-{} -10h{}m-{} 10l-8 8m8 -8l8 8",
                head + 7.0,
                torso + 7.0,
                10,
                20,
                10
            );
            let mut icon = format!(
                r#"<circle cx="{cx}" cy="{head}" r="6" fill="{fill}" stroke="{stroke}" stroke-width="1.5"/><path d="{limbs}" fill="none" stroke="{stroke}" stroke-width="{width}" stroke-linecap="round"/>"#
            );
            if shape == Shape::ActorHollow {
                icon.push_str(&format!(r#"<path d="{limbs}" fill="none" stroke="{fill}" stroke-width="1.5" stroke-linecap="round"/>"#));
            }
            icon
        }
    }
}

fn group_svg(
    svg: &mut String,
    lane: &LaneDef,
    position: &NodePos,
    model: &Model,
    palette: &Palette,
    rich: Option<&RichLabel>,
) {
    use std::fmt::Write;
    let style = lane
        .id
        .as_ref()
        .map_or_else(Style::default, |id| model.styles.target(id));
    let top_lane = model.mode == Mode::Swimlane && lane.parent.is_none();
    let role = if top_lane { "lane" } else { "group" };
    let style_name = lane.id.as_deref().unwrap_or(&lane.title);
    let opacity = style.value("opacity", "1");
    write!(
        svg,
        r#"<g data-{role}="{}" opacity="{opacity}">"#,
        esc(style_name)
    )
    .unwrap();
    let default_fill = match model.mode {
        Mode::Swimlane if top_lane => &palette.group,
        Mode::UseCase => &palette.group,
        Mode::Agent => &palette.group,
        _ => "none",
    };
    let dash = if model.mode == Mode::Flowchart {
        "2 3"
    } else {
        ""
    };
    let paint = style.paint(default_fill, &palette.border, "1", dash);
    let NodePos { x, y, w, h } = *position;
    let radius = style.value("rx", if top_lane { "0" } else { "6" });
    write!(
        svg,
        r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{radius}" {paint}/>"#
    )
    .unwrap();
    if lane.package {
        let right = x + (lane.title.chars().count() as u32 * 8 + 27).min(w.saturating_sub(6));
        write!(svg, r#"<path d="M{x} {y}H{right}l-9 22H{x}Z" {paint}/>"#).unwrap();
    }
    let text_style = style.text(&palette.text);
    if let Some(rich) = rich {
        rich.write(
            svg,
            f64::from(x) + 6.0,
            f64::from(y) + 8.0 + rich.size,
            "start",
            &text_style,
        );
    } else {
        write!(
            svg,
            r#"<text x="{}" y="{}" {text_style}>{}</text>"#,
            x + 6,
            y + 15,
            esc(&lane.title)
        )
        .unwrap();
    }
    svg.push_str("</g>");
}

fn arrow(svg: &mut String, head: Head, point: &Pt, other: &Pt, stroke: &str, opacity: &str) {
    use std::fmt::Write;
    if head == Head::None || stroke == "none" {
        return;
    }
    let angle = (point.y - other.y).atan2(point.x - other.x);
    let (x, y) = (point.x, point.y);
    let transform = format!(
        "translate({} {}) rotate({})",
        fmt(x),
        fmt(y),
        fmt(angle.to_degrees())
    );
    match head {
        Head::Arrow => write!(svg, r#"<path d="M0 0 L-9 -4 L-9 4 Z" transform="{transform}" fill="{stroke}" opacity="{opacity}"/>"#).unwrap(),
        Head::Triangle => write!(svg, r#"<path d="M0 0 L-12 -7 L-12 7 Z" transform="{transform}" fill="white" stroke="{stroke}" opacity="{opacity}"/>"#).unwrap(),
        Head::Circle => {
            let cx = x - 4.0 * angle.cos();
            let cy = y - 4.0 * angle.sin();
            write!(svg, r#"<circle cx="{}" cy="{}" r="4" fill="white" stroke="{stroke}" opacity="{opacity}"/>"#, fmt(cx), fmt(cy)).unwrap();
        }
        Head::Cross => write!(svg, r#"<path d="M-7 -4L1 4M-7 4L1 -4" transform="{transform}" fill="none" stroke="{stroke}" stroke-width="1.8" opacity="{opacity}"/>"#).unwrap(),
        Head::None => {}
    }
}

fn edge_svg(
    svg: &mut String,
    e: &EdgeDef,
    model: &Model,
    layout: &Layout,
    palette: &Palette,
    rich: Option<&RichLabel>,
    step_badges: Option<&mut Vec<StepBadge>>,
) {
    use std::fmt::Write;
    let from = &model.nodes[e.from];
    let to = &model.nodes[e.to];
    let from_name = e
        .from_group
        .and_then(|i| model.lanes[i].id.as_deref())
        .unwrap_or(&from.id);
    let to_name = e
        .to_group
        .and_then(|i| model.lanes[i].id.as_deref())
        .unwrap_or(&to.id);
    let from_frame = e
        .from_group
        .map_or(&layout.nodes[e.from], |i| &layout.groups[i]);
    let to_frame = e
        .to_group
        .map_or(&layout.nodes[e.to], |i| &layout.groups[i]);
    let a = node_center(from_frame);
    let b = node_center(to_frame);
    let from_shape = if e.from_group.is_some() {
        Shape::Box
    } else {
        from.shape
    };
    let to_shape = if e.to_group.is_some() {
        Shape::Box
    } else {
        to.shape
    };
    if e.link == Link::Invisible {
        return;
    }
    let curve = e.curve.unwrap_or(palette.flow.curve);
    let (p0, p1, path, tangents, middle) = if from_name == to_name {
        let first = border_point(
            from_frame,
            from_shape,
            &Pt {
                x: a.x - 14.0,
                y: a.y - f64::from(from_frame.h) / 2.0,
            },
        );
        let last = border_point(
            to_frame,
            to_shape,
            &Pt {
                x: a.x + 14.0,
                y: a.y - f64::from(to_frame.h) / 2.0,
            },
        );
        let control = [
            Pt {
                x: a.x - 46.0,
                y: first.y - 30.0,
            },
            Pt {
                x: a.x + 46.0,
                y: first.y - 30.0,
            },
        ];
        let path = format!(
            "M{},{} C{},{} {},{} {},{}",
            fmt(first.x),
            fmt(first.y),
            fmt(control[0].x),
            fmt(control[0].y),
            fmt(control[1].x),
            fmt(control[1].y),
            fmt(last.x),
            fmt(last.y)
        );
        (
            first,
            last,
            path,
            control,
            Pt {
                x: a.x,
                y: first.y - 22.0,
            },
        )
    } else {
        let first = border_point(from_frame, from_shape, &b);
        let last = border_point(to_frame, to_shape, &a);
        let trace = curve.trace(first, last);
        (first, last, trace.path, trace.tangents, trace.middle)
    };
    let style = edge_style(model, e);
    let stroke = if e.kind == "failure" {
        "#b91c1c"
    } else {
        &palette.line
    };
    let width = if e.link == Link::Heavy { "3.2" } else { "1.4" };
    let dash = if e.link == Link::Dashed { "6 4" } else { "" };
    let paint = style.paint("none", stroke, width, dash);
    let stroke = style.value("stroke", stroke);
    let opacity = style.value("opacity", "1");
    let stroke_opacity = style.value("stroke-opacity", "1");
    write!(
        svg,
        r#"<g data-from="{}" data-to="{}" data-link-kind="{}" data-curve="{}" opacity="{opacity}""#,
        esc(from_name),
        esc(to_name),
        e.kind,
        curve.name()
    )
    .unwrap();
    if let Some(id) = &e.id {
        write!(svg, r#" data-edge-id="{}""#, esc(id)).unwrap();
    }
    write!(svg, r#"><path d="{path}" {paint}/>"#).unwrap();
    arrow(svg, e.start, &p0, &tangents[0], stroke, stroke_opacity);
    arrow(svg, e.end, &p1, &tangents[1], stroke, stroke_opacity);
    let Pt { x: mx, y: my } = middle;
    let label_fill = if palette.background == "none" {
        "#ffffff"
    } else {
        &palette.background
    };
    let label_box = e.label.as_deref().map(|label| {
        let (wlab, hlab) = rich.map_or(
            (8.0 * label.chars().count().min(40) as f64 + 8.0, 16.0),
            |rich| (f64::from(rich.width), f64::from(rich.height)),
        );
        let (mut left, mut top) = (mx - wlab / 2.0, my - hlab / 2.0);
        if rich.is_some() {
            left = left.clamp(0.0, (f64::from(layout.width) - wlab).max(0.0));
            top = top.clamp(0.0, (f64::from(layout.height) - hlab).max(0.0));
        }
        (label, left, top, wlab, hlab)
    });
    if let Some(badges) = step_badges {
        badges.push(StepBadge {
            center: middle,
            label: label_box.map(|(_, x, y, w, h)| [x, y, w, h]),
        });
    }
    if let Some((label, left, top, wlab, hlab)) = label_box {
        let text = style.text(&palette.text);
        write!(svg, r#"<rect x="{}" y="{}" width="{}" height="{}" rx="3" fill="{label_fill}" stroke="none"/>"#,
            fmt(left), fmt(top), fmt(wlab), fmt(hlab)).unwrap();
        if let Some(rich) = rich {
            rich.write(
                svg,
                left + wlab / 2.0,
                top + 7.0 + rich.size,
                "middle",
                &text,
            );
        } else {
            write!(
                svg,
                r#"<text x="{}" y="{}" text-anchor="middle" {text}>{}</text>"#,
                fmt(mx),
                fmt(my + 4.0),
                esc(label)
            )
            .unwrap();
        }
    }
    svg.push_str("</g>");
}

struct StepBadge {
    center: Pt,
    label: Option<[f64; 4]>,
}

fn step_badges_svg(
    svg: &mut String,
    requests: &[StepBadge],
    layout: &Layout,
    model: &Model,
) -> u32 {
    use std::fmt::Write;

    let mut badges: Vec<(Pt, f64)> = Vec::with_capacity(requests.len());
    let mut view_height = layout.height;
    let mut overflow = 0;
    for (index, request) in requests.iter().enumerate() {
        let step = index as u32 + 1;
        let radius = 10.0 + 2.5 * f64::from(step.ilog10());
        let margin = radius + 1.0;
        let (max_x, max_y) = (
            f64::from(layout.width) - margin,
            f64::from(layout.height) - margin,
        );
        let Pt {
            x: mut bx,
            y: mut by,
        } = request.center;
        if let Some([left, top, width, height]) = request.label {
            let gap = radius + 3.0;
            let (above, below) = (top - gap, top + height + gap);
            if above >= margin {
                by = above;
            } else if below <= max_y {
                by = below;
            } else if left - gap >= margin {
                bx = left - gap;
            } else {
                bx = left + width + gap;
            }
        }
        let clamp = |x: f64, y: f64| Pt {
            x: x.clamp(margin, max_x.max(margin)),
            y: y.clamp(margin, max_y.max(margin)),
        };
        let fits = |p: &Pt| {
            let overlaps = |x: f64, y: f64, width: f64, height: f64| {
                p.x + margin > x
                    && p.x - margin < x + width
                    && p.y + margin > y
                    && p.y - margin < y + height
            };
            let overlaps_label = requests
                .iter()
                .filter_map(|badge| badge.label)
                .any(|[x, y, w, h]| overlaps(x, y, w, h));
            !overlaps_label
                && badges.iter().all(|(prior, size)| {
                    (prior.x - p.x).hypot(prior.y - p.y) >= radius + size + 2.0
                })
                && layout.nodes.iter().zip(&model.nodes).all(|(node, model)| {
                    model.group_port
                        || !overlaps(
                            f64::from(node.x),
                            f64::from(node.y),
                            f64::from(node.w),
                            f64::from(node.h),
                        )
                })
        };
        let ideal = clamp(bx, by);
        let offsets = (1..=12).flat_map(|distance| {
            let delta = f64::from(distance) * (radius * 2.0 + 3.0);
            [
                clamp(bx, by - delta),
                clamp(bx, by + delta),
                clamp(bx - delta, by),
                clamp(bx + delta, by),
            ]
        });
        let center = std::iter::once(ideal)
            .chain(offsets)
            .find(fits)
            .unwrap_or_else(|| {
                // Keep every number visible when a very dense diagram runs out of room.
                const SLOT: u32 = 36;
                let slots_per_row = (layout.width / SLOT).max(1);
                let index = overflow;
                overflow += 1;
                Pt {
                    x: f64::from(SLOT / 2 + (index % slots_per_row) * SLOT),
                    y: f64::from(layout.height + SLOT / 2 + (index / slots_per_row) * SLOT),
                }
            });
        badges.push((center, radius));
        view_height = view_height.max((center.y + radius + 1.0).ceil() as u32);
        write!(
            svg,
            r##"<g class="step-number" data-step="{step}"><circle cx="{}" cy="{}" r="{radius}" fill="#f8fafc" stroke="#334155" stroke-width="1.2"/><text x="{}" y="{}" text-anchor="middle" font-size="11" font-weight="bold" fill="#0f172a">{step}</text></g>"##,
            fmt(center.x),
            fmt(center.y),
            fmt(center.x),
            fmt(center.y + 4.0)
        )
        .unwrap();
    }
    view_height
}

fn edge_style(model: &Model, edge: &EdgeDef) -> Style {
    let mut style = model.styles.edge(edge.style_index);
    if let Some(id) = &edge.id {
        style.merge(&model.styles.target(id));
    }
    style
}

struct RichLabel {
    lines: Vec<Vec<super::inline_label::Run>>,
    size: f64,
    width: u32,
    height: u32,
}

struct DiagramLabels {
    nodes: Vec<Option<RichLabel>>,
    groups: Vec<Option<RichLabel>>,
    edges: Vec<Option<RichLabel>>,
}

fn label_size(style: &Style) -> f64 {
    style.value("font-size", "12").parse().unwrap_or(12.0)
}

fn label_columns(shape: Shape, size: f64) -> usize {
    let columns = match shape {
        Shape::Circle | Shape::DoubleCircle => 7,
        Shape::Diamond => 12,
        _ => 18,
    };
    ((f64::from(columns) * 12.0 / size).floor() as usize).clamp(2, 120)
}

impl RichLabel {
    fn parse(
        label: &str,
        mode: Mode,
        shape: Shape,
        size: f64,
    ) -> Result<Option<Self>, &'static str> {
        if mode != Mode::Flowchart {
            return Ok(None);
        }
        let columns = label_columns(shape, size);
        let lines = if let Some(source) = label
            .strip_prefix('`')
            .and_then(|label| label.strip_suffix('`'))
        {
            super::inline_label::parse(source, columns)?
        } else if let Some(lines) = super::inline_label::plain_breaks(label, columns)? {
            lines
        } else {
            return Ok(None);
        };
        if lines.iter().flatten().any(|run| !xml_text_ok(&run.text)) {
            return Err("Invalid character in Mermaid Markdown label");
        }
        let width = (lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|run| super::inline_label::str_width(&run.text))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0) as f64
            * size
            * 0.64
            + 12.0)
            .ceil() as u32;
        let height = (lines.len() as f64 * (size + 2.0) + 16.0).ceil() as u32;
        Ok(Some(Self {
            lines,
            size,
            width,
            height,
        }))
    }

    fn write(&self, svg: &mut String, x: f64, y: f64, anchor: &str, style: &str) {
        for (index, line) in self.lines.iter().enumerate() {
            super::inline_label::svg_line(
                svg,
                line,
                x,
                y + index as f64 * (self.size + 2.0),
                anchor,
                style,
            );
        }
    }
}

fn node_svg(
    svg: &mut String,
    node: &NodeDef,
    frame: &NodePos,
    model: &Model,
    palette: &Palette,
    rich: Option<&RichLabel>,
) {
    use std::fmt::Write;
    let style = model.styles.target(&node.id);
    let opacity = style.value("opacity", "1");
    write!(
        svg,
        r#"<g data-node="{}" opacity="{opacity}"><title>{}</title>"#,
        esc(&node.id),
        esc(&node.label)
    )
    .unwrap();
    svg.push_str(&shape_svg(frame, node.shape, &style, palette));
    let center = node_center(frame);
    let actor = matches!(
        node.shape,
        Shape::Actor | Shape::ActorHollow | Shape::ActorAwesome | Shape::ActorIcon
    );
    if node.business {
        let x = center.x + 11.0;
        let y = center.y;
        let stroke = style.value("stroke", &palette.border);
        write!(
            svg,
            r#"<path d="M{} {}l12 -8" fill="none" stroke="{stroke}"/>"#,
            fmt(x),
            fmt(y)
        )
        .unwrap();
    }
    let size = label_size(&style);
    let lh = (size + 2.0).min(22.0);
    let text = style.text(if node.shape == Shape::Note {
        "#0f172a"
    } else {
        &palette.text
    });
    if let Some(rich) = rich {
        let line_height = size + 2.0;
        let y0 = center.y - (rich.lines.len() as f64 - 1.0) * line_height / 2.0 + size / 3.0;
        rich.write(svg, center.x, y0, "middle", &text);
        svg.push_str("</g>");
        return;
    }
    let mut lines = text_lines(&node.label, label_columns(node.shape, size));
    if let Some(stereotype) = &node.stereotype {
        lines.insert(0, format!("«{stereotype}»"));
    }
    let y0 = if actor {
        f64::from(frame.y) + 51.0
    } else {
        center.y - (lines.len() as f64 - 1.0) * lh / 2.0 + size / 3.0
    };
    for (index, line) in lines.iter().enumerate() {
        write!(
            svg,
            r#"<text x="{}" y="{}" text-anchor="middle" {text}>{}</text>"#,
            fmt(center.x),
            fmt(y0 + index as f64 * lh),
            esc(line)
        )
        .unwrap();
    }
    svg.push_str("</g>");
}

pub(super) fn render(source: &str, palette: &Palette) -> Result<super::Diagram, &'static str> {
    use std::fmt::Write;
    let model = parse(source, palette.flow.grid.is_some())?;
    if model.nodes.is_empty() && model.lanes.is_empty() {
        return Err("diagram has no nodes");
    }
    let labels = DiagramLabels {
        nodes: model
            .nodes
            .iter()
            .map(|node| {
                RichLabel::parse(
                    &node.label,
                    model.mode,
                    node.shape,
                    label_size(&model.styles.target(&node.id)),
                )
            })
            .collect::<Result<Vec<_>, _>>()?,
        groups: model
            .lanes
            .iter()
            .map(|lane| {
                let style = lane
                    .id
                    .as_deref()
                    .map_or_else(Style::default, |id| model.styles.target(id));
                RichLabel::parse(&lane.title, model.mode, Shape::Box, label_size(&style))
            })
            .collect::<Result<Vec<_>, _>>()?,
        edges: model
            .edges
            .iter()
            .map(|edge| {
                RichLabel::parse(
                    edge.label.as_deref().unwrap_or_default(),
                    model.mode,
                    Shape::Box,
                    label_size(&edge_style(&model, edge)),
                )
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let layout = match &palette.flow.grid {
        Some(options) if matches!(model.mode, Mode::Flowchart | Mode::Agent) => {
            grid_layout(&model, &labels, options)?
        }
        Some(_) => return Err("Mermaid grid layout is unsupported for this diagram type"),
        None => layout(&model, &labels, &palette.flow),
    };
    let kind = model.mode.kind();
    let mut svg = String::new();
    if !model.access_title.is_empty() {
        write!(svg, "<title>{}</title>", esc(&model.access_title)).unwrap();
    }
    if !model.access_description.is_empty() {
        write!(svg, "<desc>{}</desc>", esc(&model.access_description)).unwrap();
    }
    svg.push_str(r#"<g font-family="sans-serif" font-size="12">"#);
    let background = svg.len();
    for ((lane, position), rich) in model.lanes.iter().zip(&layout.groups).zip(&labels.groups) {
        group_svg(&mut svg, lane, position, &model, palette, rich.as_ref());
    }
    let mut step_badges = palette.flow.step_numbers.then(Vec::new);
    for (edge, rich) in model.edges.iter().zip(&labels.edges) {
        edge_svg(
            &mut svg,
            edge,
            &model,
            &layout,
            palette,
            rich.as_ref(),
            step_badges.as_mut(),
        );
    }
    let view_height = step_badges.as_deref().map_or(layout.height, |requests| {
        step_badges_svg(&mut svg, requests, &layout, &model)
    });
    for ((node, position), rich) in model.nodes.iter().zip(&layout.nodes).zip(&labels.nodes) {
        if !node.group_port {
            node_svg(&mut svg, node, position, &model, palette, rich.as_ref());
        }
    }
    svg.push_str("</g></svg>");
    let view_width = layout.width;
    if palette.background != "none" {
        svg.insert_str(
            background,
            &format!(
                r#"<rect width="{view_width}" height="{view_height}" fill="{}"/>"#,
                palette.background
            ),
        );
    }
    let px = u64::from(view_width) * u64::from(view_height);
    let scale = 1.0_f64
        .min(f64::from(MAX_DIM) / f64::from(view_width))
        .min(f64::from(MAX_DIM) / f64::from(view_height))
        .min((MAX_PIXELS as f64 / px as f64).sqrt());
    let width = ((f64::from(view_width) * scale) as u32).max(2);
    let height = ((f64::from(view_height) * scale) as u32).max(2);
    svg.insert_str(0, &format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {view_width} {view_height}" role="img" data-mermaid-kind="{kind}">"#));
    Ok(super::Diagram { svg, width, height })
}
