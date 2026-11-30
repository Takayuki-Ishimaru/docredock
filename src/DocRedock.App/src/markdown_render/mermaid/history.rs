//! Native inert SVG renderer for the Mermaid gitGraph subset.

use std::collections::BTreeMap;
use std::fmt::Write;

const MAX_EDGES: usize = 512;
const MAX_LANES: usize = 32;
const STEP: u32 = 96;
const LANE_GAP: u32 = 64;
const MARGIN: u32 = 48;
const RADIUS: u32 = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Normal,
    Reverse,
    Highlight,
    Merge,
    CherryPick,
}

impl Kind {
    fn fill(self) -> &'static str {
        match self {
            Kind::Normal => "#2563eb",
            Kind::Reverse => "#dc2626",
            Kind::Highlight => "#f59e0b",
            Kind::Merge => "#16a34a",
            Kind::CherryPick => "#7c3aed",
        }
    }
    fn attribute(self) -> &'static str {
        match self {
            Kind::Normal => "commit",
            Kind::Reverse => "reverse",
            Kind::Highlight => "highlight",
            Kind::Merge => "merge",
            Kind::CherryPick => "cherry-pick",
        }
    }
}

struct Commit {
    id: String,
    lane: usize,
    index: u32,
    kind: Kind,
    tag: Option<String>,
    parent: Option<usize>,
    link: Option<usize>,
}
struct Lane {
    name: String,
    tip: Option<usize>,
}

enum Command<'a> {
    Commit(Option<&'a str>, Option<&'a str>, Option<Kind>),
    Branch(&'a str, Option<u32>),
    Checkout(&'a str),
    Merge(&'a str, Option<&'a str>, Option<&'a str>, Option<Kind>),
    CherryPick(Option<&'a str>, Option<&'a str>),
}

fn unquote(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
    {
        Some(&value[1..value.len() - 1])
    } else {
        Some(value)
    }
}

fn split_head(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let index = line.find(|c: char| c.is_whitespace() || c == ':')?;
    Some((&line[..index], line[index..].trim()))
}

fn parse_type(value: &str) -> Option<Kind> {
    match value.trim().to_ascii_uppercase().as_str() {
        "NORMAL" => Some(Kind::Normal),
        "REVERSE" => Some(Kind::Reverse),
        "HIGHLIGHT" => Some(Kind::Highlight),
        _ => None,
    }
}

fn split_token(s: &str) -> (&str, &str) {
    let s = s
        .trim_start()
        .strip_prefix(':')
        .unwrap_or(s.trim_start())
        .trim_start();
    if s.starts_with('"') || s.starts_with('\'') {
        let quote = s.as_bytes()[0] as char;
        if let Some(end) = s[1..].find(quote) {
            return s.split_at(end + 2);
        }
    }
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

fn parse_command<'a>(line: &'a str) -> Result<Command<'a>, &'static str> {
    let (verb, rest) = split_head(line).ok_or("Empty gitGraph command")?;
    match verb {
        "commit" => {
            let mut id = None;
            let mut tag = None;
            let mut kind = None;
            parse_kv(rest, &mut |key, value| {
                match key {
                    "id" => id = Some(value),
                    "tag" => tag = Some(value),
                    "type" => kind = Some(parse_type(value).ok_or("Unsupported commit type")?),
                    _ => return Err("Unsupported commit option"),
                }
                Ok(())
            })?;
            Ok(Command::Commit(id, tag, kind))
        }
        "branch" => {
            let mut order = None;
            let (head, tail) = split_token(rest);
            parse_kv(tail, &mut |key, value| {
                match key {
                    "order" => {
                        order = Some(
                            value
                                .trim()
                                .parse::<u32>()
                                .map_err(|_| "Invalid branch order")?,
                        )
                    }
                    _ => return Err("Unsupported branch option"),
                }
                Ok(())
            })?;
            let name = unquote(head)
                .filter(|value| !value.is_empty())
                .ok_or("Branch requires a name")?;
            Ok(Command::Branch(name, order))
        }
        "checkout" | "switch" => {
            let (head, tail) = split_token(rest);
            if !tail.trim().is_empty() {
                return Err("Unsupported checkout option");
            }
            let name = unquote(head)
                .filter(|v| !v.is_empty())
                .ok_or("Checkout requires a branch")?;
            Ok(Command::Checkout(name))
        }
        "merge" => {
            let mut id = None;
            let mut tag = None;
            let mut kind = None;
            let (head, tail) = split_token(rest);
            parse_kv(tail, &mut |key, value| {
                match key {
                    "id" => id = Some(value),
                    "tag" => tag = Some(value),
                    "type" => kind = Some(parse_type(value).ok_or("Unsupported merge type")?),
                    _ => return Err("Unsupported merge option"),
                }
                Ok(())
            })?;
            let name = unquote(head)
                .filter(|v| !v.is_empty())
                .ok_or("Merge requires a branch")?;
            Ok(Command::Merge(name, id, tag, kind))
        }
        "cherry-pick" => {
            let mut id = None;
            let mut tag = None;
            parse_kv(rest, &mut |key, value| {
                match key {
                    "id" => id = Some(value),
                    "tag" => tag = Some(value),
                    _ => return Err("Unsupported cherry-pick option"),
                }
                Ok(())
            })?;
            Ok(Command::CherryPick(id, tag))
        }
        _ => Err("Unsupported gitGraph command"),
    }
}

fn parse_kv<'a, F>(rest: &'a str, sink: &mut F) -> Result<(), &'static str>
where
    F: FnMut(&str, &'a str) -> Result<(), &'static str>,
{
    let rest = rest.trim().strip_prefix(':').unwrap_or(rest).trim();
    let mut cursor = rest;
    let mut seen = Vec::new();
    while !cursor.is_empty() {
        let index = cursor.find(':').ok_or("Malformed gitGraph option")?;
        let key = cursor[..index].trim().to_ascii_lowercase();
        if seen.contains(&key) {
            return Err("Duplicate gitGraph option");
        }
        let value = cursor[index + 1..].trim_start();
        let value = if value.starts_with('"') || value.starts_with('\'') {
            let quote = value.as_bytes()[0] as char;
            let end = value[1..]
                .find(quote)
                .ok_or("Unterminated gitGraph string")?;
            let (head, tail) = value.split_at(end + 2);
            cursor = tail.trim_start();
            head
        } else {
            let split = value.find(char::is_whitespace).unwrap_or(value.len());
            let (head, tail) = value.split_at(split);
            cursor = tail.trim_start();
            head
        };
        // Single validation point: strip surrounding quotes so quoted and
        // unquoted values share one identity; escaping happens once at render.
        let value = unquote(value).unwrap_or(value);
        if value.is_empty() || value.chars().count() > 200 {
            return Err("Empty or oversized gitGraph option");
        }
        sink(key.as_str(), value)?;
        seen.push(key);
    }
    Ok(())
}

struct Model {
    lanes: Vec<Lane>,
    cross: Vec<usize>,
    commits: Vec<Commit>,
    ids: BTreeMap<String, usize>,
    current: usize,
    next_index: u32,
}

impl Model {
    fn new() -> Self {
        Model {
            lanes: vec![Lane {
                name: "main".to_string(),
                tip: None,
            }],
            cross: vec![0],
            commits: Vec::new(),
            ids: BTreeMap::new(),
            current: 0,
            next_index: 0,
        }
    }
    fn find_lane(&self, name: &str) -> Option<usize> {
        self.lanes.iter().position(|lane| lane.name == name)
    }
    fn free_cross(&self) -> usize {
        let mut c = 1;
        while self.cross.contains(&c) {
            c += 1;
        }
        c
    }
    fn reserve_id(&mut self, id: Option<&str>) -> Result<String, &'static str> {
        let id = match id {
            Some(value) => value.trim().to_string(),
            None => {
                let mut counter = self.commits.len();
                loop {
                    let candidate = format!("commit-{}", counter);
                    if !self.ids.contains_key(&candidate) {
                        break candidate;
                    }
                    counter += 1;
                }
            }
        };
        if id.is_empty() {
            return Err("Commit id must not be empty");
        }
        if id.chars().count() > 200 {
            return Err("Commit id is too long");
        }
        if self.ids.insert(id.clone(), self.commits.len()).is_some() {
            return Err("Duplicate commit id");
        }
        Ok(id)
    }
    fn push_commit(
        &mut self,
        lane: usize,
        id: String,
        kind: Kind,
        tag: Option<String>,
        link: Option<usize>,
    ) {
        let index = self.next_index;
        self.next_index += 1;
        let parent = self.lanes[lane].tip;
        self.commits.push(Commit {
            id,
            lane,
            index,
            kind,
            tag,
            parent,
            link,
        });
        self.lanes[lane].tip = Some(self.commits.len() - 1);
    }
    fn apply(&mut self, command: Command<'_>) -> Result<(), &'static str> {
        if self.commits.len() >= MAX_EDGES {
            return Err("gitGraph history exceeds the bounded commit limit");
        }
        match command {
            Command::Commit(id, tag, kind) => {
                let id = self.reserve_id(id)?;
                let kind = kind.unwrap_or(Kind::Normal);
                let lane = self.current;
                self.push_commit(lane, id, kind, tag.map(str::to_string), None);
            }
            Command::Branch(name, order) => {
                if self.lanes.len() >= MAX_LANES {
                    return Err("gitGraph exceeds the branch lane limit");
                }
                if self.find_lane(name).is_some() {
                    return Err("Duplicate branch name");
                }
                let cross = match order {
                    Some(value) => {
                        let value = value as usize;
                        if value == 0 || self.cross.contains(&value) {
                            return Err("Branch order is already used");
                        }
                        value
                    }
                    None => self.free_cross(),
                };
                self.cross.push(cross);
                let tip = self.lanes[self.current].tip;
                self.lanes.push(Lane {
                    name: name.to_string(),
                    tip,
                });
                self.current = self.lanes.len() - 1;
            }
            Command::Checkout(name) => {
                self.current = self.find_lane(name).ok_or("Unknown branch")?;
            }
            Command::Merge(name, id, tag, kind) => {
                let source = self.find_lane(name).ok_or("Unknown branch")?;
                if source == self.current {
                    return Err("Cannot merge a branch into itself");
                }
                if self.lanes[source].tip.is_none() {
                    return Err("Cannot merge an empty branch");
                }
                if self.lanes[source].tip == self.lanes[self.current].tip {
                    return Err("Git branches already have the same tip");
                }
                let id = self.reserve_id(id)?;
                let kind = kind.unwrap_or(Kind::Merge);
                let lane = self.current;
                let link = self.lanes[source].tip;
                self.push_commit(lane, id, kind, tag.map(str::to_string), link);
            }
            Command::CherryPick(id, tag) => {
                let source_id = id.ok_or("Cherry-pick requires an id")?;
                let link = self
                    .ids
                    .get(source_id)
                    .copied()
                    .ok_or("Cherry-pick references an unknown commit")?;
                if self.commits[link].lane == self.current
                    || self.commits[link].link.is_some()
                        && self.commits[link].kind != Kind::CherryPick
                {
                    return Err("Cherry-pick requires a regular commit on another branch");
                }
                let id = self.reserve_id(None)?;
                let lane = self.current;
                self.push_commit(
                    lane,
                    id,
                    Kind::CherryPick,
                    tag.map(str::to_string),
                    Some(link),
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Orientation {
    LeftToRight,
    TopToBottom,
    BottomToTop,
}

fn number(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    let text = format!("{rounded}");
    if text == "-0" {
        "0".to_string()
    } else {
        text
    }
}

fn curve(from: (f64, f64), to: (f64, f64), horizontal: bool) -> String {
    let (x1, y1) = from;
    let (x2, y2) = to;
    if (x1 - x2).abs() < 0.05 || (y1 - y2).abs() < 0.05 {
        return format!(
            "M {} {} L {} {}",
            number(x1),
            number(y1),
            number(x2),
            number(y2)
        );
    }
    if horizontal {
        let mid = number((x1 + x2) / 2.0);
        format!(
            "M {} {} C {mid} {} {mid} {} {} {}",
            number(x1),
            number(y1),
            number(y1),
            number(y2),
            number(x2),
            number(y2)
        )
    } else {
        let mid = number((y1 + y2) / 2.0);
        format!(
            "M {} {} C {} {mid} {} {mid} {} {}",
            number(x1),
            number(y1),
            number(x1),
            number(x2),
            number(x2),
            number(y2)
        )
    }
}

fn escape(svg: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => svg.push_str("&amp;"),
            '<' => svg.push_str("&lt;"),
            '>' => svg.push_str("&gt;"),
            '"' => svg.push_str("&quot;"),
            '\'' => svg.push_str("&apos;"),
            _ => svg.push(character),
        }
    }
}

fn parse_orientation(header: &str) -> Result<Orientation, &'static str> {
    let mut orientation = Orientation::TopToBottom;
    let mut seen = false;
    for token in header.split(|c: char| c.is_whitespace() || c == ':') {
        let token = token.trim();
        if token.is_empty() || token.eq_ignore_ascii_case("gitGraph") {
            continue;
        }
        if seen {
            return Err("Unsupported gitGraph header");
        }
        orientation = match token.to_ascii_uppercase().as_str() {
            "LR" => Orientation::LeftToRight,
            "TB" => Orientation::TopToBottom,
            "BT" => Orientation::BottomToTop,
            _ => return Err("Unsupported gitGraph orientation"),
        };
        seen = true;
    }
    Ok(orientation)
}

fn render_model(model: &Model, orientation: Orientation) -> Result<super::Diagram, &'static str> {
    if model.commits.is_empty() {
        return Err("gitGraph requires at least one commit");
    }
    let horizontal = matches!(orientation, Orientation::LeftToRight);
    let max_index = model.commits.iter().map(|c| c.index).max().unwrap_or(0);
    let mut ordered_lanes: Vec<_> = (0..model.lanes.len()).collect();
    ordered_lanes.sort_by_key(|&lane| model.cross[lane]);
    let mut lane_positions = vec![0; model.lanes.len()];
    for (position, lane) in ordered_lanes.into_iter().enumerate() {
        lane_positions[lane] = position as u32;
    }
    let max_cross = model.lanes.len().saturating_sub(1);
    let long = u64::from(max_index) * u64::from(STEP) + u64::from(MARGIN) * 2 + 40;
    let short = u64::from(max_cross as u32) * u64::from(LANE_GAP) + u64::from(MARGIN) * 2 + 40;
    if long > 100_000 || short > 100_000 {
        return Err("gitGraph canvas exceeds the drawing size limit");
    }
    let (width, height) = if horizontal {
        (long as u32, short as u32)
    } else {
        (short as u32, long as u32)
    };
    if u64::from(width) * u64::from(height) > 16_000_000 {
        return Err("gitGraph canvas exceeds the drawing size limit");
    }
    let position = |index: u32, lane: usize| {
        let along = f64::from(MARGIN) + f64::from(index) * f64::from(STEP);
        let cross = f64::from(MARGIN) + f64::from(lane_positions[lane]) * f64::from(LANE_GAP);
        match orientation {
            Orientation::LeftToRight => (along, cross),
            Orientation::TopToBottom => (cross, along),
            Orientation::BottomToTop => (cross, f64::from(height) - along),
        }
    };
    let positions: Vec<_> = model
        .commits
        .iter()
        .map(|commit| position(commit.index, commit.lane))
        .collect();
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img" aria-label="gitGraph" data-mermaid-kind="git-graph"><title>gitGraph</title>"#
    );
    svg.push_str(r##"<g fill="none" stroke="#94a3b8" stroke-width="2">"##);
    for commit in &model.commits {
        if let Some(parent) = commit.parent {
            let style = if model.commits[parent].lane == commit.lane {
                "#94a3b8"
            } else {
                "#cbd5e1"
            };
            let d = curve(
                positions[parent],
                positions[commit.index as usize],
                horizontal,
            );
            write!(svg, r#"<path d="{d}" stroke="{style}" />"#).unwrap();
        }
    }
    svg.push_str("</g>");
    svg.push_str(r##"<g stroke-width="2">"##);
    for commit in &model.commits {
        if let Some(link) = commit.link {
            let (stroke, dash) = match commit.kind {
                Kind::CherryPick => ("#7c3aed", r#" stroke-dasharray="6 4""#),
                _ => ("#16a34a", ""),
            };
            let d = curve(
                positions[link],
                positions[commit.index as usize],
                horizontal,
            );
            write!(
                svg,
                r#"<path d="{d}" fill="none" stroke="{stroke}"{dash} />"#
            )
            .unwrap();
        }
    }
    svg.push_str("</g>");
    svg.push_str(r##"<g font-family="sans-serif" font-size="12">"##);
    for (lane_index, lane) in model.lanes.iter().enumerate() {
        let index = lane.tip.map_or(0, |id| model.commits[id].index);
        let (x, y) = position(index, lane_index);
        let anchor = if horizontal { "middle" } else { "end" };
        let (dx, dy) = if horizontal {
            (0.0, -22.0)
        } else {
            (-16.0, 4.0)
        };
        write!(
            svg,
            r##"<text x="{}" y="{}" text-anchor="{anchor}" fill="#334155" data-git-lane="{}">"##,
            number(x + dx),
            number(y + dy),
            lane_positions[lane_index]
        )
        .unwrap();
        escape(&mut svg, &lane.name);
        svg.push_str("</text>");
    }
    svg.push_str("</g>");
    svg.push_str(r##"<g stroke="#ffffff" stroke-width="2">"##);
    for commit in &model.commits {
        let (x, y) = positions[commit.index as usize];
        let fill = commit.kind.fill();
        let mut id_attr = String::new();
        escape(&mut id_attr, &commit.id);
        write!(svg, r#"<circle cx="{}" cy="{}" r="{RADIUS}" fill="{fill}" data-commit="{id_attr}" data-kind="{}""#, number(x), number(y), commit.kind.attribute()).unwrap();
        if let Some(parent) = commit.parent {
            svg.push_str(r#" data-parent=""#);
            escape(&mut svg, &model.commits[parent].id);
            svg.push('"');
        }
        svg.push_str("><title>");
        svg.push_str(&id_attr);
        svg.push_str("</title></circle>");
        let (tx, ty, anchor) = if horizontal {
            (x, y + 22.0, "middle")
        } else {
            (x + 13.0, y + 3.0, "start")
        };
        write!(svg, r##"<text x="{}" y="{}" text-anchor="{anchor}" font-family="sans-serif" font-size="10" fill="#334155" stroke="none">"##, number(tx), number(ty)).unwrap();
        escape(
            &mut svg,
            &commit
                .id
                .chars()
                .take(if horizontal { 15 } else { 9 })
                .collect::<String>(),
        );
        svg.push_str("</text>");
        if let Some(tag) = &commit.tag {
            write!(svg, r##"<text x="{}" y="{}" text-anchor="{anchor}" font-family="sans-serif" font-size="11" fill="#0f172a" stroke="none">"##, number(tx), number(ty + 15.0)).unwrap();
            escape(&mut svg, tag);
            svg.push_str("</text>");
        }
    }
    svg.push_str("</g></svg>");
    Ok(super::Diagram { svg, width, height })
}

pub(super) fn render(source: &str) -> Result<super::Diagram, &'static str> {
    if source.len() > 32 * 1024 {
        return Err("Mermaid source exceeds the diagram size limit");
    }
    let mut lines = source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"));
    let header = lines.next().ok_or("Empty gitGraph source")?;
    if !header.to_ascii_lowercase().starts_with("gitgraph") {
        return Err("Not a gitGraph diagram");
    }
    let orientation = parse_orientation(header)?;
    let mut model = Model::new();
    for line in lines {
        if model.commits.len() >= MAX_EDGES {
            return Err("gitGraph history exceeds the bounded commit limit");
        }
        let command = parse_command(line)?;
        model.apply(command)?;
    }
    render_model(&model, orientation)
}
