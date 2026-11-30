use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use super::{escape, graph, Diagram};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Ui,
    Processor,
    Command,
    ReadModel,
    Event,
}

impl Role {
    fn read(word: &str) -> Result<Self> {
        match word {
            "ui" => Ok(Self::Ui),
            "pcr" | "processor" => Ok(Self::Processor),
            "cmd" | "command" => Ok(Self::Command),
            "rmo" | "readmodel" => Ok(Self::ReadModel),
            "evt" | "event" => Ok(Self::Event),
            _ => Err("Unsupported Event Modeling entity type"),
        }
    }

    fn lane(self) -> &'static str {
        match self {
            Self::Ui | Self::Processor => "UI / Automation",
            Self::Command | Self::ReadModel => "Command / Read Model",
            Self::Event => "Events",
        }
    }

    fn appearance(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Ui => ("ui", "#ecfeff", "#0e7490"),
            Self::Processor => ("processor", "#f3e8ff", "#7e22ce"),
            Self::Command => ("command", "#dbeafe", "#1d4ed8"),
            Self::ReadModel => ("read-model", "#dcfce7", "#15803d"),
            Self::Event => ("event", "#ffedd5", "#c2410c"),
        }
    }
}

enum Payload<'a> {
    Inline(&'a str),
    Reference(&'a str),
}

struct Frame<'a> {
    number: &'a str,
    entity: &'a str,
    role: Role,
    reset: bool,
    payload: Option<Payload<'a>>,
    dependencies: Vec<&'a str>,
}

fn frame_id(number: &str) -> bool {
    !number.is_empty() && number.len() <= 24 && number.bytes().all(|b| b.is_ascii_digit())
}

fn word(input: &str) -> (&str, &str) {
    let input = input.trim_start();
    let index = input.find(char::is_whitespace).unwrap_or(input.len());
    (&input[..index], input[index..].trim_start())
}

fn ident(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= 120
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        })
}

fn payload_type(input: &str) -> Result<&str> {
    let Some(tag) = input.strip_prefix('`') else {
        return Ok(input);
    };
    let (name, tail) = tag
        .split_once('`')
        .ok_or("Invalid Event Modeling data type")?;
    if !matches!(
        name,
        "json" | "jsobj" | "figma" | "salt" | "uri" | "md" | "html" | "text"
    ) {
        return Err("Unsupported Event Modeling data type");
    }
    Ok(tail.trim_start())
}

// The payload is presented as text. Braces inside string values do not
// terminate the block.
fn parse_braces(input: &str) -> Result<Option<(&str, &str)>> {
    let input = input
        .strip_prefix('{')
        .ok_or("Event Modeling data requires braces")?;
    let mut depth = 1usize;
    let mut quote = None;
    let mut escaped = false;
    for (index, c) in input.char_indices() {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if c == '\\' {
                escaped = true;
            } else if c == mark {
                quote = None;
            }
        } else {
            match c {
                '"' | '\'' | '`' => quote = Some(c),
                '{' => {
                    depth += 1;
                    if depth > 12 {
                        return Err("Event Modeling data nesting exceeds limit");
                    }
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(Some((
                            input[..index].trim(),
                            input[index + 1..].trim_start(),
                        )));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(None)
}

fn read_frame<'a>(command: &str, input: &'a str) -> Result<Frame<'a>> {
    let (number, tail) = word(input);
    let (role, tail) = word(tail);
    let (entity, mut tail) = word(tail);
    if !ident(entity) || !frame_id(number) {
        return Err("Invalid Event Modeling entity name or frame number");
    }
    let role = Role::read(role)?;
    let mut payload = None;
    let mut dependencies = Vec::new();
    while !tail.is_empty() {
        if let Some(after) = tail.strip_prefix("->>") {
            let (number, rest) = word(after);
            if !frame_id(number) || dependencies.len() >= 32 || dependencies.contains(&number) {
                return Err("Duplicate or oversized Event Modeling dependency list");
            }
            dependencies.push(number);
            tail = rest;
        } else if payload.is_some() {
            return Err("Duplicate or unrecognized Event Modeling data");
        } else if let Some(reference) = tail.strip_prefix("[[") {
            let (reference, rest) = reference
                .split_once("]]")
                .ok_or("Unclosed Event Modeling data reference")?;
            if !ident(reference) {
                return Err("Invalid Event Modeling data reference");
            }
            payload = Some(Payload::Reference(reference));
            tail = rest.trim_start();
        } else {
            let (data, rest) =
                parse_braces(payload_type(tail)?)?.ok_or("Unclosed inline Event Modeling data")?;
            payload = Some(Payload::Inline(data));
            tail = rest;
        }
    }
    Ok(Frame {
        number,
        entity,
        role,
        reset: matches!(command, "rf" | "resetframe"),
        payload,
        dependencies,
    })
}

struct Model<'a> {
    frames: Vec<Frame<'a>>,
    data: BTreeMap<&'a str, String>,
    title: &'a str,
}

fn parse(source: &str) -> Result<Model<'_>> {
    let mut lines = source.lines();
    if lines.next().map(str::trim) != Some("eventmodeling") {
        return Err("Invalid Event Modeling header");
    }
    let mut frames = Vec::new();
    let mut data = BTreeMap::new();
    let mut numbers = BTreeSet::new();
    let mut title = "";
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let (command, input) = word(line);
        match command {
            "title" if title.is_empty() && !input.is_empty() && input.chars().count() <= 200 => {
                title = input
            }
            "tf" | "rf" | "timeframe" | "resetframe" => {
                let frame = read_frame(command, input)?;
                if frames.len() >= 48 || !numbers.insert(frame.number) {
                    return Err("Duplicate or oversized Event Modeling timeline");
                }
                frames.push(frame);
            }
            "data" => {
                let (name, tail) = word(input);
                if !ident(name) || data.len() >= 48 || data.contains_key(name) {
                    return Err("Invalid Event Modeling data block name");
                }
                let mut input = payload_type(tail)?.to_owned();
                loop {
                    if input.len() > 2400 {
                        return Err("Event Modeling data block exceeds limit");
                    }
                    if let Some((body, tail)) = parse_braces(&input)? {
                        if !tail.is_empty() {
                            return Err("Trailing text after Event Modeling data block");
                        }
                        data.insert(name, body.to_owned());
                        break;
                    }
                    input.push('\n');
                    input.push_str(
                        lines
                            .next()
                            .ok_or("Unclosed Event Modeling data block")?
                            .trim(),
                    );
                }
            }
            _ => return Err("Unsupported Event Modeling statement"),
        }
    }
    if frames.is_empty() {
        return Err("Event Modeling diagram has no frames");
    }
    Ok(Model {
        frames,
        data,
        title,
    })
}

struct Card<'a> {
    frame: &'a Frame<'a>,
    lane: usize,
    lines: Vec<&'a str>,
}

fn prepare<'a>(
    model: &'a Model<'a>,
) -> Result<(Vec<Card<'a>>, Vec<String>, Vec<(usize, usize, bool)>)> {
    let mut lane_names = Vec::new();
    let mut cards: Vec<Card<'a>> = Vec::new();
    let frames_by_number: BTreeMap<_, _> = model
        .frames
        .iter()
        .enumerate()
        .map(|(i, f)| (f.number, i))
        .collect();
    let mut edges = BTreeSet::new();
    for (index, frame) in model.frames.iter().enumerate() {
        for dependency in &frame.dependencies {
            let source = *frames_by_number
                .get(dependency)
                .ok_or("Unknown Event Modeling dependency")?;
            if source >= index {
                return Err("Event Modeling dependency must name a preceding frame");
            }
            edges.insert((source, index, true));
        }
        let lane = frame.entity.split_once('.').map_or_else(
            || frame.role.lane().to_owned(),
            |(namespace, _)| format!("{namespace} · {}", frame.role.lane()),
        );
        let lane_index = if let Some(existing) = lane_names.iter().position(|name| name == &lane) {
            existing
        } else {
            lane_names.push(lane);
            lane_names.len() - 1
        };
        if !frame.reset && frame.dependencies.is_empty() {
            if let Some(source) = cards.iter().rposition(|card| card.lane != lane_index) {
                edges.insert((source, index, false));
            }
        }
        let data = match frame.payload {
            None => "",
            Some(Payload::Inline(data)) => data,
            Some(Payload::Reference(key)) => model
                .data
                .get(key)
                .ok_or("Unknown Event Modeling data block")?,
        };
        let lines = graph::wrap(data);
        if lines.len() > 14 || data.len() > 1600 || lane_names.len() > 24 || edges.len() > 128 {
            return Err("Event Modeling layout exceeds limits");
        }
        cards.push(Card {
            frame,
            lane: lane_index,
            lines,
        });
    }
    // The three default lanes keep their conventional top-to-bottom order.
    if !model.frames.iter().any(|frame| frame.entity.contains('.')) {
        let mut sorted_names = lane_names.clone();
        sorted_names.sort_by_key(|name| match name.as_str() {
            "UI / Automation" => 0,
            "Command / Read Model" => 1,
            _ => 2,
        });
        for card in &mut cards {
            card.lane = sorted_names
                .iter()
                .position(|name| *name == lane_names[card.lane])
                .unwrap();
        }
        lane_names = sorted_names;
    }
    Ok((cards, lane_names, edges.into_iter().collect()))
}

fn text(out: &mut String, x: f64, y: f64, size: u8, label: &str) {
    write!(out, r#"<text x="{x:.1}" y="{y:.1}" font-size="{size}">"#).unwrap();
    escape(out, label);
    out.push_str("</text>");
}

pub(super) fn render(source: &str) -> Result<Diagram> {
    let model = parse(source)?;
    let (cards, lanes, edges) = prepare(&model)?;
    let row_height = lanes
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let lines = cards
                .iter()
                .filter(|card| card.lane == i)
                .map(|card| card.lines.len())
                .max()
                .unwrap_or(0);
            (lines * 15 + 88) as f64
        })
        .collect::<Vec<_>>();
    let (left, top, stride, card_width) = (214.0, 45.0, 204.0, 174.0);
    let mut lane_y = Vec::new();
    let mut height = top;
    for &row in &row_height {
        lane_y.push(height);
        height += row;
    }
    height += 32.0;
    let width = left + stride * cards.len() as f64 + 12.0;
    let scale = 1.0_f64.min(4000.0 / width).min(4000.0 / height);
    if scale < 0.28 {
        return Err("Event Modeling canvas exceeds readable size");
    }
    let (svg_width, svg_height) = (
        (width * scale).ceil() as u32,
        (height * scale).ceil() as u32,
    );
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="{svg_width}" height="{svg_height}" role="img" data-mermaid-kind="eventmodeling"><g fill="#172036" font-family="sans-serif">"##
    );
    if !model.title.is_empty() {
        text(&mut svg, 24.0, 27.0, 17, model.title);
    }
    for (index, lane) in lanes.iter().enumerate() {
        write!(
            svg,
            r##"<rect x="12" y="{}" width="{}" height="{}" fill="#f8fafc" stroke="#cbd5e1"/>"##,
            lane_y[index],
            width - 24.0,
            row_height[index]
        )
        .unwrap();
        for (line, caption) in graph::wrap(lane).into_iter().enumerate() {
            text(
                &mut svg,
                24.0,
                lane_y[index] + 27.0 + line as f64 * 15.0,
                13,
                caption,
            );
        }
    }
    let x = |index: usize| left + stride * index as f64;
    let y = |index: usize| lane_y[cards[index].lane] + 43.0;
    for (a, b, explicit) in edges {
        let direction = if a < b { 1.0 } else { -1.0 };
        let from = x(a) + if direction > 0.0 { card_width } else { 0.0 };
        let to = x(b) + if direction > 0.0 { 0.0 } else { card_width };
        let halfway = (from + to) / 2.0;
        let route = if explicit {
            (y(a).min(y(b)) - 27.0).max(29.0)
        } else {
            y(a)
        };
        let path = format!(
            "M{from:.1} {:.1}h{:.1} V{route:.1} H{halfway:.1} V{:.1} H{to:.1}",
            y(a),
            direction * 10.0,
            y(b)
        );
        let [start, end] = [cards[a].frame.number, cards[b].frame.number];
        let dash = if explicit {
            r#" stroke-dasharray="5 3""#
        } else {
            ""
        };
        write!(svg, r##"<g data-from="{start}" data-to="{end}" data-explicit="{explicit}"><path d="{path}" fill="none" stroke="#475569"{dash}/><path d="M{to:.1} {:.1}l{:.1} -4v8Z" fill="#475569"/></g>"##, y(b), direction * -8.0).unwrap();
    }
    for (index, card) in cards.iter().enumerate() {
        let frame = card.frame;
        let (role, fill, stroke) = frame.role.appearance();
        let x = x(index);
        let y = y(index) - 27.0;
        let card_height = 54 + card.lines.len() * 15;
        write!(svg, r#"<g data-frame="{}" data-role="{role}" data-reset="{}"><rect x="{x}" y="{y}" width="{card_width}" height="{card_height}" rx="5" fill="{fill}" stroke="{stroke}"/>"#, frame.number, frame.reset).unwrap();
        text(
            &mut svg,
            x + 8.0,
            y + 16.0,
            10,
            &format!("{} · {role}", frame.number),
        );
        for (line, caption) in graph::wrap(frame.entity).into_iter().enumerate() {
            text(
                &mut svg,
                x + 8.0,
                y + 32.0 + 15.0 * line as f64,
                13,
                caption,
            );
        }
        for (line, value) in card.lines.iter().enumerate() {
            text(&mut svg, x + 8.0, y + 54.0 + 15.0 * line as f64, 11, value);
        }
        svg.push_str("</g>");
    }
    svg.push_str("</g></svg>");
    Ok(Diagram {
        svg,
        width: svg_width,
        height: svg_height,
    })
}
