use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use super::{
    escape, graph,
    styles::{Style, Styles},
    Diagram,
};

mod architecture;
mod c4;

const MAX_CELLS: usize = 128;
const MAX_EDGES: usize = 192;
const MAX_COLUMNS: usize = 32;
const ARROW_LEFT: u8 = 1;
const ARROW_RIGHT: u8 = 2;
const ARROW_UP: u8 = 4;
const ARROW_DOWN: u8 = 8;
const GAP: f64 = 32.0;
const PADDING: f64 = 68.0;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Default)]
enum Shape {
    #[default]
    Box,
    Rounded,
    Circle,
    Diamond,
    Hexagon,
    Subroutine,
    Cylinder,
    Slanted(bool),
    Server,
    Cloud,
    Disk,
    Internet,
    Junction,
    Person,
}

impl Shape {
    fn has_icon(self) -> bool {
        matches!(
            self,
            Self::Server | Self::Cloud | Self::Disk | Self::Internet | Self::Person
        )
    }
}

struct Block<'a> {
    id: Option<&'a str>,
    title: Cow<'a, str>,
    shape: Shape,
    arrows: u8,
    span: usize,
    inside: Option<Grid<'a>>,
    space: bool,
}

#[derive(Default)]
struct Grid<'a> {
    columns: Option<usize>,
    entries: Vec<Block<'a>>,
}

struct Link<'a> {
    from: &'a str,
    to: &'a str,
    title: Cow<'a, str>,
    left: bool,
    right: bool,
    dashed: bool,
    ports: Option<[Pin<'a>; 2]>,
}

#[derive(Clone, Copy)]
struct Pin<'a> {
    side: Side,
    boundary: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn read(key: &str) -> Result<Self> {
        match key {
            "L" => Ok(Self::Left),
            "R" => Ok(Self::Right),
            "T" => Ok(Self::Top),
            "B" => Ok(Self::Bottom),
            _ => Err("Unsupported Mermaid connector side"),
        }
    }

    fn port(self, bounds: Rect, point: Rect) -> ((f64, f64), (f64, f64)) {
        let (px, py) = point.center();
        match self {
            Self::Left => ((bounds.x, py), (-1.0, 0.0)),
            Self::Right => ((bounds.x + bounds.width, py), (1.0, 0.0)),
            Self::Top => ((px, bounds.y), (0.0, -1.0)),
            Self::Bottom => ((px, bounds.y + bounds.height), (0.0, 1.0)),
        }
    }
}

#[derive(Default)]
struct Model<'a> {
    ids: BTreeSet<&'a str>,
    links: Vec<Link<'a>>,
    count: usize,
    styles: Styles,
    link_offsets: BTreeMap<usize, (f64, f64)>,
}

impl<'a> Model<'a> {
    fn add(&mut self, block: &Block<'a>) -> Result<()> {
        self.count += 1;
        if self.count > MAX_CELLS {
            return Err("Too many Mermaid blocks");
        }
        if let Some(id) = block.id {
            if !self.ids.insert(id) {
                return Err("Duplicate Mermaid block ID");
            }
        }
        Ok(())
    }
}

fn take_id(source: &str) -> Result<(&str, &str)> {
    let source = source.trim_start();
    let end = source
        .char_indices()
        .find(|&(i, c)| {
            !(c.is_alphanumeric() || c == '_' || c == '-') || source[i..].starts_with("--")
        })
        .map_or(source.len(), |(i, _)| i);
    if end == 0 || source.starts_with('-') || source[..end].chars().count() > 120 {
        return Err("Invalid Mermaid block ID");
    }
    Ok(source.split_at(end))
}

fn take_span(source: &str) -> Result<(usize, &str)> {
    let Some(rest) = source.strip_prefix(':') else {
        return Ok((1, source));
    };
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let value = rest[..end]
        .parse::<usize>()
        .map_err(|_| "Invalid Mermaid block span")?;
    if !(1..=MAX_COLUMNS).contains(&value) {
        return Err("Mermaid block span exceeds grid bounds");
    }
    Ok((value, &rest[end..]))
}

fn take_arrow_directions(source: &str) -> Result<(u8, &str)> {
    let list = source
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(')'))
        .ok_or("Missing Mermaid block arrow directions")?;
    let mut arrows = 0u8;
    for token in list.0.split(',') {
        let bits = match token.trim() {
            "left" => ARROW_LEFT,
            "right" => ARROW_RIGHT,
            "up" => ARROW_UP,
            "down" => ARROW_DOWN,
            "x" => ARROW_LEFT | ARROW_RIGHT,
            "y" => ARROW_UP | ARROW_DOWN,
            _ => return Err("Unknown Mermaid block arrow direction"),
        };
        if arrows & bits != 0 {
            return Err("Duplicate Mermaid block arrow direction");
        }
        arrows |= bits;
    }
    if arrows == 0 {
        return Err("Missing Mermaid block arrow direction");
    }
    Ok((arrows, list.1))
}

fn arrow_attr(arrows: u8) -> String {
    let mut parts = Vec::new();
    for (bit, name) in [
        (ARROW_LEFT, "left"),
        (ARROW_RIGHT, "right"),
        (ARROW_UP, "up"),
        (ARROW_DOWN, "down"),
    ] {
        if arrows & bit != 0 {
            parts.push(name);
        }
    }
    parts.join(" ")
}

fn label<'a>(source: &'a str, closing: &str) -> Result<(Cow<'a, str>, &'a str)> {
    let source = source.trim_start();
    if let Some(quoted) = source.strip_prefix('"') {
        let mut decoded = String::new();
        let mut chars = quoted.char_indices();
        while let Some((index, character)) = chars.next() {
            match character {
                '"' => {
                    let tail = quoted[index + 1..].trim_start();
                    let tail = tail
                        .strip_prefix(closing)
                        .ok_or("Unexpected syntax after Mermaid block label")?;
                    if decoded.chars().count() > 240 {
                        return Err("Mermaid block label exceeds size limit");
                    }
                    return Ok((Cow::Owned(decoded), tail));
                }
                '\\' => match chars.next() {
                    Some((_, value @ ('\\' | '"'))) => decoded.push(value),
                    _ => return Err("Invalid Mermaid block label escape"),
                },
                _ => decoded.push(character),
            }
        }
        return Err("Unterminated Mermaid block quotation");
    }
    let (text, tail) = source
        .split_once(closing)
        .ok_or("Unterminated Mermaid block label")?;
    let text = text.trim();
    if text.chars().count() > 240 {
        return Err("Mermaid block label exceeds size limit");
    }
    Ok((Cow::Borrowed(text), tail))
}

const SHAPES: &[(&str, &str, Shape)] = &[
    ("(((", ")))", Shape::Circle),
    ("((", "))", Shape::Circle),
    ("([", "])", Shape::Rounded),
    ("[[", "]]", Shape::Subroutine),
    ("[(", ")]", Shape::Cylinder),
    ("{{", "}}", Shape::Hexagon),
    ("[/", "/]", Shape::Slanted(false)),
    ("[\\", "\\]", Shape::Slanted(true)),
    ("[", "]", Shape::Box),
    ("(", ")", Shape::Rounded),
    ("{", "}", Shape::Diamond),
];

fn take_block(source: &str) -> Result<(Block<'_>, &str)> {
    let (id, mut tail) = take_id(source)?;
    let mut title = Cow::Borrowed(id);
    let mut shape = Shape::Box;
    let mut arrows = 0u8;
    if let Some(value) = tail.strip_prefix("<[") {
        let (text, rest) = label(value, "]>")?;
        let (bits, rest) = take_arrow_directions(rest.trim_start())?;
        title = text;
        arrows = bits;
        tail = rest;
    } else {
        for &(open, close, selected) in SHAPES {
            if let Some(value) = tail.strip_prefix(open) {
                let (text, rest) = label(value, close)?;
                title = text;
                shape = selected;
                tail = rest;
                break;
            }
        }
    }
    let (span, tail) = take_span(tail)?;
    if !tail.is_empty() && !tail.starts_with(char::is_whitespace) {
        return Err("Unsupported Mermaid block token");
    }
    let space = id == "space";
    if space && title != "space" {
        return Err("A Mermaid spacer cannot have a label");
    }
    Ok((
        Block {
            id: (!space).then_some(id),
            title,
            shape,
            arrows,
            span,
            inside: None,
            space,
        },
        tail.trim_start(),
    ))
}

fn take_link_operator<'a>(
    text: &'a str,
) -> Result<Option<(bool, bool, bool, Cow<'a, str>, &'a str)>> {
    for (operator, left, right, dashed) in [
        ("<-->", true, true, false),
        ("-.->", false, true, true),
        ("-->", false, true, false),
        ("<--", true, false, false),
        ("---", false, false, false),
    ] {
        if let Some(rest) = text.strip_prefix(operator) {
            let (caption, tail) = if let Some(rest) = rest.trim_start().strip_prefix('|') {
                label(rest, "|")?
            } else {
                (Cow::Borrowed(""), rest)
            };
            return Ok(Some((left, right, dashed, caption, tail)));
        }
    }
    if let Some(text) = text.strip_prefix("--") {
        let (caption, tail) = label(text, "-->")?;
        return Ok(Some((false, true, false, caption, tail)));
    }
    Ok(None)
}

fn link_line<'a>(line: &'a str, model: &mut Model<'a>) -> Result<bool> {
    let (mut from, mut rest) = take_id(line)?;
    let mut linked = false;
    while let Some((left, right, dashed, title, tail)) = take_link_operator(rest.trim_start())? {
        let (to, tail) = take_id(tail)?;
        if model.links.len() == MAX_EDGES {
            return Err("Too many Mermaid block links");
        }
        model.links.push(Link {
            from,
            to,
            title,
            left,
            right,
            dashed,
            ports: None,
        });
        linked = true;
        from = to;
        rest = tail;
    }
    if linked && !rest.trim().is_empty() {
        return Err("Unexpected Mermaid block connection syntax");
    }
    Ok(linked)
}

fn grid<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    model: &mut Model<'a>,
    depth: usize,
) -> Result<Grid<'a>> {
    if depth > 5 {
        return Err("Mermaid composite block nesting exceeds limit");
    }
    let mut grid = Grid::default();
    let mut configured = false;
    let mut closed = depth == 0;
    while let Some(line) = lines.next() {
        let line = line.trim().trim_end_matches(';').trim_end();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if model.styles.parse(line)? {
            continue;
        }
        if line == "end" {
            if depth == 0 {
                return Err("Unexpected Mermaid block end");
            }
            closed = true;
            break;
        }
        if let Some(n) = line.strip_prefix("columns ") {
            if configured || !grid.entries.is_empty() {
                return Err("Mermaid columns must precede this grid's blocks");
            }
            configured = true;
            if n.trim() != "auto" {
                let n = n
                    .trim()
                    .parse()
                    .map_err(|_| "Invalid Mermaid column count")?;
                if !(1..=MAX_COLUMNS).contains(&n) {
                    return Err("Mermaid column count exceeds limit");
                }
                grid.columns = Some(n);
            }
            continue;
        }
        if line == "block" || line.starts_with("block:") {
            let declared = line.strip_prefix("block:").unwrap_or("");
            let mut block = if declared.is_empty() {
                Block {
                    id: None,
                    title: Cow::Borrowed(""),
                    shape: Shape::Box,
                    arrows: 0,
                    span: 1,
                    inside: None,
                    space: false,
                }
            } else {
                let (block, rest) = take_block(declared)?;
                if block.space || block.arrows != 0 || !rest.is_empty() {
                    return Err("Invalid Mermaid composite block name");
                }
                block
            };
            model.add(&block)?;
            block.inside = Some(self::grid(lines, model, depth + 1)?);
            grid.entries.push(block);
            continue;
        }
        if line.starts_with("click ") {
            return Err("Unsupported Mermaid block interaction");
        }
        if link_line(line, model)? {
            continue;
        }
        let mut remaining = line;
        while !remaining.is_empty() {
            let (block, rest) = take_block(remaining)?;
            model.add(&block)?;
            grid.entries.push(block);
            remaining = rest;
        }
    }
    if !closed || grid.entries.is_empty() {
        return Err("Empty or unterminated Mermaid block grid");
    }
    Ok(grid)
}

#[derive(Clone, Copy)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Rect {
    fn translated(self, x: f64, y: f64) -> Self {
        Self {
            x: self.x + x,
            y: self.y + y,
            ..self
        }
    }

    fn center(self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    fn border(self, other: Self) -> (f64, f64) {
        let (x, y) = self.center();
        let (target_x, target_y) = other.center();
        let (dx, dy) = (target_x - x, target_y - y);
        if dx == 0.0 && dy == 0.0 {
            return (x, self.y);
        }
        let scale = (self.width / dx.abs()).min(self.height / dy.abs()) / 2.0;
        (x + dx * scale, y + dy * scale)
    }
}

struct Cell<'g, 'a> {
    block: &'g Block<'a>,
    nested: Option<Layout<'g, 'a>>,
    label: Vec<&'g str>,
    frame: Rect,
}

struct Layout<'g, 'a> {
    width: f64,
    height: f64,
    cells: Vec<Cell<'g, 'a>>,
}

fn offsets(tracks: &[f64]) -> Vec<f64> {
    let mut offset = 0.0;
    tracks
        .iter()
        .map(|&length| {
            let start = offset;
            offset += length + GAP;
            start
        })
        .collect()
}

fn measure<'g, 'a>(grid: &'g Grid<'a>) -> Result<Layout<'g, 'a>> {
    let columns = grid
        .columns
        .unwrap_or_else(|| grid.entries.iter().map(|block| block.span).sum());
    if !(1..=MAX_COLUMNS).contains(&columns) {
        return Err("Mermaid grid has too many columns; specify a smaller column count");
    }
    let mut widths = vec![104.0_f64; columns];
    let mut heights = vec![42.0_f64];
    let mut placements = Vec::new();
    let (mut row, mut column) = (0, 0);
    for block in &grid.entries {
        if block.span > columns {
            return Err("Mermaid block width exceeds its containing grid");
        }
        if column + block.span > columns {
            row += 1;
            column = 0;
            heights.push(42.0);
        }
        let nested = block.inside.as_ref().map(measure).transpose()?;
        let label = graph::wrap(&block.title);
        let measured_label = label
            .iter()
            .map(|word| {
                word.chars()
                    .map(|c| if c.is_ascii() { 1 } else { 2 })
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0) as f64;
        let mut width = (measured_label * 8.1 + 24.0).max(104.0);
        let mut height = (label.len().max(1) as f64 * 17.0 + 24.0).max(42.0);
        match block.shape {
            Shape::Circle => {
                let size = width.hypot(height);
                width = size;
                height = size;
            }
            Shape::Diamond => {
                width *= 1.6;
                height *= 1.6;
            }
            Shape::Hexagon | Shape::Slanted(_) => width += 24.0,
            Shape::Cylinder => height += 18.0,
            _ => {}
        }
        if block.shape.has_icon() {
            width += 36.0;
        }
        if block.arrows & (ARROW_LEFT | ARROW_RIGHT) != 0 {
            width += 48.0;
        }
        if block.arrows & (ARROW_UP | ARROW_DOWN) != 0 {
            height += 48.0;
        }
        if let Some(inner) = &nested {
            width = width.max(inner.width + 28.0);
            height = height + inner.height + 14.0;
        }
        let tracks = &mut widths[column..column + block.span];
        let gaps = GAP * (block.span - 1) as f64;
        let needed = width - tracks.iter().sum::<f64>() - gaps;
        if needed > 0.0 {
            for item in tracks {
                *item += needed / block.span as f64;
            }
        }
        heights[row] = heights[row].max(height);
        placements.push((block, nested, label, row, column));
        column += block.span;
    }
    let xs = offsets(&widths);
    let ys = offsets(&heights);
    let cells = placements
        .into_iter()
        .map(|(block, nested, label, row, column)| {
            let width = widths[column..column + block.span].iter().sum::<f64>()
                + GAP * (block.span - 1) as f64;
            let frame = Rect {
                x: xs[column],
                y: ys[row],
                width,
                height: heights[row],
            };
            Cell {
                block,
                nested,
                label,
                frame,
            }
        })
        .collect();
    let width = widths.iter().sum::<f64>() + (widths.len() - 1) as f64 * GAP;
    let height = heights.iter().sum::<f64>() + (heights.len() - 1) as f64 * GAP;
    Ok(Layout {
        width,
        height,
        cells,
    })
}

fn svg_text(out: &mut String, x: f64, y: f64, label: &str, style: &Style) {
    let text = style.text("#1e293b");
    write!(
        out,
        r#"<text x="{x:.2}" y="{y:.2}" text-anchor="middle" {text}>"#
    )
    .unwrap();
    escape(out, label);
    out.push_str("</text>");
}

fn shape(out: &mut String, frame: Rect, shape: Shape, arrows: u8, style: &Style) {
    let paint = style.paint("#eff6ff", "#64748b", "1", "");
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = frame;
    let (cx, cy) = frame.center();
    if arrows != 0 {
        let tip = (w.min(h) * 0.22).clamp(10.0, 22.0);
        let inset = |bit| if arrows & bit != 0 { tip } else { 0.0 };
        let (left, right) = (x + inset(ARROW_LEFT), x + w - inset(ARROW_RIGHT));
        let (top, bottom) = (y + inset(ARROW_UP), y + h - inset(ARROW_DOWN));
        let mut d = format!("M {left:.2} {top:.2}");
        for (direction, (tx, ty), (nx, ny)) in [
            (ARROW_UP, (cx, y), (right, top)),
            (ARROW_RIGHT, (x + w, cy), (right, bottom)),
            (ARROW_DOWN, (cx, y + h), (left, bottom)),
            (ARROW_LEFT, (x, cy), (left, top)),
        ] {
            if arrows & direction != 0 {
                write!(d, " L {tx:.2} {ty:.2}").unwrap();
            }
            write!(d, " L {nx:.2} {ny:.2}").unwrap();
        }
        let attr = arrow_attr(arrows);
        write!(
            out,
            r#"<path d="{d} Z" {paint} data-block-arrow="{attr}"/>"#
        )
        .unwrap();
        return;
    }
    match shape {
        Shape::Box | Shape::Rounded | Shape::Subroutine => {
            let rx = if matches!(shape, Shape::Rounded) {
                12
            } else {
                3
            };
            write!(
                out,
                r#"<rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" rx="{rx}" {paint}/>"#
            )
            .unwrap();
            if matches!(shape, Shape::Subroutine) {
                write!(
                    out,
                    r##"<path d="M {} {y} v {h} M {} {y} v {h}" stroke="#64748b"/>"##,
                    x + 10.0,
                    x + w - 10.0
                )
                .unwrap();
            }
        }
        Shape::Circle => {
            let radius = w.min(h) / 2.0;
            write!(
                out,
                r#"<circle cx="{cx:.2}" cy="{cy:.2}" r="{radius:.2}" {paint}/>"#
            )
            .unwrap();
        }
        Shape::Diamond => {
            write!(
                out,
                r#"<path d="M {cx} {y} L {} {cy} L {cx} {} L {x} {cy} Z" {paint}/>"#,
                x + w,
                y + h
            )
            .unwrap();
        }
        Shape::Hexagon => {
            write!(
                out,
                r#"<path d="M {} {y} H {} L {} {cy} L {} {} H {} L {x} {cy} Z" {paint}/>"#,
                x + 12.0,
                x + w - 12.0,
                x + w,
                x + w - 12.0,
                y + h,
                x + 12.0
            )
            .unwrap();
        }
        Shape::Slanted(reverse) => {
            let (top, bottom) = if reverse { (0.0, 12.0) } else { (12.0, 0.0) };
            write!(
                out,
                r#"<path d="M {} {y} h {} L {} {} h -{} Z" {paint}/>"#,
                x + top,
                w - 12.0,
                x + bottom + w - 12.0,
                y + h,
                w - 12.0
            )
            .unwrap();
        }
        Shape::Cylinder => {
            let radius = w / 2.0;
            let top = y + 9.0;
            write!(out, r#"<path d="M {x} {top} v {} a {radius} 9 0 0 0 {w} 0 V {top} Z" {paint}/><ellipse cx="{cx}" cy="{top}" rx="{radius}" ry="9" {paint}/>"#, h - 18.0).unwrap();
        }
        Shape::Junction => {
            write!(
                out,
                r##"<circle cx="{cx}" cy="{cy}" r="4" fill="#475569"/>"##
            )
            .unwrap();
        }
        Shape::Server | Shape::Cloud | Shape::Disk | Shape::Internet | Shape::Person => {
            write!(out, r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="7" {paint}/><g transform="translate({} {cy})">"#, x + 22.0).unwrap();
            let icon = match shape {
                Shape::Server => {
                    r##"<path d="M -12 -10 H 12 V -2 H -12 Z M -12 2 H 12 V 10 H -12 Z" fill="#dbeafe" stroke="#334155"/><path d="M 7 -6 h 2 M 7 6 h 2" stroke="#334155"/>"##
                }
                Shape::Cloud => {
                    r##"<path d="M -8 9 A 6 6 0 1 1 -8 -3 A 8 8 0 0 1 7 -5 A 7 7 0 0 1 8 9 Z" fill="#dbeafe" stroke="#334155"/>"##
                }
                Shape::Disk => {
                    r##"<rect x="-12" y="-8" width="24" height="16" rx="3" fill="#dbeafe" stroke="#334155"/><circle cx="7" cy="3" r="1.5" fill="#334155"/>"##
                }
                Shape::Internet => {
                    r##"<circle r="11" fill="#dbeafe" stroke="#334155"/><ellipse rx="5" ry="11" fill="none" stroke="#334155"/><path d="M -11 0 H 11" stroke="#334155"/>"##
                }
                _ => {
                    r##"<circle cy="-6" r="5" fill="#dbeafe" stroke="#334155"/><path d="M -10 10 A 10 9 0 0 1 10 10 Z" fill="#dbeafe" stroke="#334155"/>"##
                }
            };
            out.push_str(icon);
            out.push_str("</g>");
        }
    }
}

fn block_id(out: &mut String, id: Option<&str>) {
    if let Some(id) = id {
        out.push_str(r#" data-block-id=""#);
        escape(out, id);
        out.push('"');
    }
}

fn place<'a>(
    layout: &Layout<'_, 'a>,
    x: f64,
    y: f64,
    background: &mut String,
    foreground: &mut String,
    positions: &mut BTreeMap<&'a str, Rect>,
    styles: &Styles,
) {
    for cell in &layout.cells {
        if cell.block.space {
            continue;
        }
        let frame = cell.frame.translated(x, y);
        let Rect {
            x,
            y,
            width,
            height,
        } = frame;
        let (cx, cy) = frame.center();
        let style = cell
            .block
            .id
            .map_or_else(Style::default, |id| styles.target(id));
        let opacity = style.value("opacity", "1");
        if let Some(id) = cell.block.id {
            let anchor = if matches!(cell.block.shape, Shape::Junction) {
                Rect {
                    x: cx - 4.0,
                    y: cy - 4.0,
                    width: 8.0,
                    height: 8.0,
                }
            } else if matches!(cell.block.shape, Shape::Circle) && cell.nested.is_none() {
                let size = frame.width.min(frame.height);
                Rect {
                    x: cx - size / 2.0,
                    y: cy - size / 2.0,
                    width: size,
                    height: size,
                }
            } else {
                frame
            };
            positions.insert(id, anchor);
        }
        if let Some(nested) = &cell.nested {
            let paint = style.paint("#f8fafc", "#94a3b8", "1", "5 4");
            write!(background, r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" rx="7" opacity="{opacity}" {paint}"#).unwrap();
            block_id(background, cell.block.id);
            background.push_str("/>");
            let left = cx - nested.width / 2.0;
            let top = y + height - nested.height - 14.0;
            write!(foreground, r#"<g opacity="{opacity}">"#).unwrap();
            for (line, text) in cell.label.iter().enumerate() {
                svg_text(foreground, cx, y + 20.0 + 17.0 * line as f64, text, &style);
            }
            foreground.push_str("</g>");
            place(nested, left, top, background, foreground, positions, styles);
        } else {
            foreground.push_str("<g");
            block_id(foreground, cell.block.id);
            write!(foreground, r#" opacity="{opacity}"><title>"#).unwrap();
            escape(foreground, &cell.block.title);
            foreground.push_str("</title>");
            shape(
                foreground,
                frame,
                cell.block.shape,
                cell.block.arrows,
                &style,
            );
            let first = cy + 4.0 - cell.label.len().saturating_sub(1) as f64 * 8.5;
            for (line, text) in cell.label.iter().enumerate() {
                let tx = cx
                    + if cell.block.shape.has_icon() {
                        18.0
                    } else {
                        0.0
                    };
                svg_text(foreground, tx, first + 17.0 * line as f64, text, &style);
            }
            foreground.push_str("</g>");
        }
    }
}

fn arrow(out: &mut String, tip: (f64, f64), other: (f64, f64), style: &Style) {
    let (x, y) = tip;
    let (dx, dy) = (other.0 - x, other.1 - y);
    let length = dx.hypot(dy);
    let stroke = style.value("stroke", "#475569");
    if length == 0.0 || stroke == "none" {
        return;
    }
    let (dx, dy) = (dx / length, dy / length);
    write!(
        out,
        r#"<path d="M {:.2} {:.2} L {x:.2} {y:.2} L {:.2} {:.2}" fill="none" stroke="{stroke}" stroke-opacity="{}"/>"#,
        x + 10.0 * dx - 4.0 * dy,
        y + 10.0 * dy + 4.0 * dx,
        x + 10.0 * dx + 4.0 * dy,
        y + 10.0 * dy - 4.0 * dx,
        style.value("stroke-opacity", "1"),
    )
    .unwrap();
}

fn draw_link(
    out: &mut String,
    link: &Link<'_>,
    from: Rect,
    to: Rect,
    style: &Style,
    offset: (f64, f64),
) {
    let paint = style.paint("none", "#475569", "1", if link.dashed { "5 4" } else { "" });
    let (start, end, label_at) = if link.from == link.to {
        let x = from.x + from.width;
        let y = from.y + from.height / 2.0;
        let first = (x, y - 8.0);
        let last = (x, y + 8.0);
        write!(
            out,
            r#"<path d="M {x} {} C {} {} {} {} {x} {}" {paint}/>"#,
            first.1,
            x + 46.0,
            y - 48.0,
            x + 46.0,
            y + 48.0,
            last.1
        )
        .unwrap();
        (first, last, (x + 32.0, y - 10.0))
    } else {
        let (start, end) = (from.border(to), to.border(from));
        write!(
            out,
            r#"<path d="M {:.2} {:.2} L {:.2} {:.2}" {paint}/>"#,
            start.0, start.1, end.0, end.1
        )
        .unwrap();
        (
            start,
            end,
            ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0 - 6.0),
        )
    };
    let from_loop = if link.from == link.to {
        (start.0 + 46.0, start.1 - 40.0)
    } else {
        end
    };
    let to_loop = if link.from == link.to {
        (end.0 + 46.0, end.1 + 40.0)
    } else {
        start
    };
    if link.left {
        arrow(out, start, from_loop, style);
    }
    if link.right {
        arrow(out, end, to_loop, style);
    }
    for (index, line) in graph::wrap(&link.title).into_iter().enumerate() {
        svg_text(
            out,
            label_at.0 + offset.0,
            label_at.1 + offset.1 + index as f64 * 16.0,
            line,
            style,
        );
    }
}

fn draw_port_link(
    out: &mut String,
    link: &Link<'_>,
    pins: [Pin<'_>; 2],
    points: [Rect; 2],
    positions: &BTreeMap<&str, Rect>,
    style: &Style,
    offset: (f64, f64),
) -> Result<()> {
    let locate = |pin: Pin<'_>, point: Rect| {
        let bounds = if let Some(id) = pin.boundary {
            *positions.get(id).ok_or("Missing Mermaid edge boundary")?
        } else {
            point
        };
        Ok::<_, &'static str>(pin.side.port(bounds, point))
    };
    let ((x, y), (dx, dy)) = locate(pins[0], points[0])?;
    let ((xx, yy), (ex, ey)) = locate(pins[1], points[1])?;
    let extension = ((x - xx).hypot(y - yy) * 0.28).clamp(16.0, 56.0);
    let a = (x + dx * extension, y + dy * extension);
    let b = (xx + ex * extension, yy + ey * extension);
    let paint = style.paint("none", "#475569", "1", if link.dashed { "5 4" } else { "" });
    write!(
        out,
        r#"<path d="M {x:.2} {y:.2} C {:.2} {:.2} {:.2} {:.2} {xx:.2} {yy:.2}" {paint}/>"#,
        a.0, a.1, b.0, b.1
    )
    .unwrap();
    if link.left {
        arrow(out, (x, y), a, style);
    }
    if link.right {
        arrow(out, (xx, yy), b, style);
    }
    for (index, line) in graph::wrap(&link.title).into_iter().enumerate() {
        let label_x = (x + 3.0 * a.0 + 3.0 * b.0 + xx) / 8.0;
        let label_y = (y + 3.0 * a.1 + 3.0 * b.1 + yy) / 8.0 - 6.0;
        svg_text(
            out,
            label_x + offset.0,
            label_y + offset.1 + index as f64 * 16.0,
            line,
            style,
        );
    }
    Ok(())
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let mut lines = source.lines();
    let header = lines.next().unwrap_or("").trim().trim_end_matches(';');
    if !matches!(header, "block" | "block-beta") {
        return Err("Invalid Mermaid block header");
    }
    let mut model = Model::default();
    let grid = grid(&mut lines, &mut model, 0)?;
    draw(&grid, &model, "block")
}

pub(super) fn render_architecture(source: &str) -> Result<Diagram> {
    architecture::render(source)
}

pub(super) fn render_c4(source: &str) -> Result<Diagram> {
    c4::render(source)
}

fn draw(grid: &Grid<'_>, model: &Model<'_>, kind: &str) -> Result<Diagram> {
    model
        .styles
        .check(|id| model.ids.contains(id), model.links.len())?;
    if model.ids.is_empty() && grid.entries.iter().all(|item| item.space) {
        return Err("Mermaid grid has no visible blocks");
    }
    let layout = measure(grid)?;
    let w = layout.width + PADDING * 2.0;
    let h = layout.height + PADDING * 2.0;
    let scale = 1.0_f64.min(4000.0 / w).min(4000.0 / h);
    if scale < 0.2 {
        return Err("Mermaid grid exceeds readable size");
    }
    let width = (w * scale).ceil() as u32;
    let height = (h * scale).ceil() as u32;
    let mut background = String::new();
    let mut foreground = String::new();
    let mut positions = BTreeMap::new();
    place(
        &layout,
        PADDING,
        PADDING,
        &mut background,
        &mut foreground,
        &mut positions,
        &model.styles,
    );
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {w} {h}" data-mermaid-kind="{kind}" role="img"><g font-family="sans-serif" font-size="13">"#
    );
    svg.push_str(&background);
    for (index, link) in model.links.iter().enumerate() {
        let from = positions
            .get(link.from)
            .ok_or("Unknown Mermaid block link source")?;
        let to = positions
            .get(link.to)
            .ok_or("Unknown Mermaid block link target")?;
        svg.push_str(r#"<g data-from=""#);
        escape(&mut svg, link.from);
        svg.push_str(r#"" data-to=""#);
        escape(&mut svg, link.to);
        let style = model.styles.edge(index);
        let opacity = style.value("opacity", "1");
        write!(svg, r#"" opacity="{opacity}">"#).unwrap();
        let offset = model.link_offsets.get(&index).copied().unwrap_or_default();
        if let Some(pins) = link.ports {
            draw_port_link(
                &mut svg,
                link,
                pins,
                [*from, *to],
                &positions,
                &style,
                offset,
            )?;
        } else {
            draw_link(&mut svg, link, *from, *to, &style, offset);
        }
        svg.push_str("</g>");
    }
    svg.push_str(&foreground);
    svg.push_str("</g></svg>");
    Ok(Diagram { svg, width, height })
}
