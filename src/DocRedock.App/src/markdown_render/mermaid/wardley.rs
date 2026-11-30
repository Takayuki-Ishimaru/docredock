use super::{escape, Diagram};

const MAX_LABEL: usize = 128;
const MAX_NODES: usize = 64;
const MAX_EDGES: usize = 128;
const MAX_LINES: usize = 512;
const MAX_ANNOTATIONS: usize = 64;
const MAX_TRENDS: usize = 64;
const MAX_FORCES: usize = 32;

fn esc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    escape(&mut out, value);
    out
}

fn num(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let mut s = format!("{:.4}", v);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

fn parse_unit(text: &str) -> Result<f64, &'static str> {
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| "Invalid Wardley coordinate")?;
    if !value.is_finite() {
        return Err("Wardley coordinate must be finite");
    }
    if !(0.0..=1.0).contains(&value) {
        return Err("Wardley coordinate out of range");
    }
    Ok(value)
}

fn quoted_prefix(s: &str) -> Result<Option<(String, &str)>, &'static str> {
    let Some(q @ ('"' | '\'')) = s.chars().next() else {
        return Ok(None);
    };
    let mut out = String::new();
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some((_, e)) if e == '"' || e == '\'' || e == '\\' => out.push(e),
                _ => return Err("Invalid escape in quoted string"),
            }
            continue;
        }
        if c == q {
            return Ok(Some((out, s[1 + i + c.len_utf8()..].trim_start())));
        }
        out.push(c);
    }
    Err("Unterminated quoted string")
}

fn bracket_body(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if !rest.starts_with('[') {
        return None;
    }
    let mut quote = None;
    let mut escaped = false;
    let end = rest.char_indices().skip(1).find_map(|(index, c)| {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if c == '\\' {
                escaped = true;
            } else if c == mark {
                quote = None;
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c == ']' {
            return Some(index);
        }
        None
    })?;
    Some((&rest[1..end], rest[end + 1..].trim()))
}

fn split_commas(inner: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in inner.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if c == ',' {
                    items.push(std::mem::take(&mut cur));
                } else {
                    if c == '"' || c == '\'' {
                        quote = Some(c);
                    }
                    cur.push(c);
                }
            }
        }
    }
    items.push(cur);
    items
}

fn strip_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            out.push(c);
        } else if (c == '/' || c == '%') && chars.peek() == Some(&c) {
            break;
        } else {
            out.push(c);
        }
    }
    out
}

struct Scanner<'a> {
    rest: &'a str,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self { rest: text.trim() }
    }
    fn done(&self) -> bool {
        self.rest.is_empty()
    }
    fn word(&mut self) -> Result<String, &'static str> {
        self.rest = self.rest.trim_start();
        if let Some((label, tail)) = quoted_prefix(self.rest)? {
            self.rest = tail;
            if label.trim().is_empty() {
                return Err("Empty Wardley label");
            }
            return Ok(label);
        }
        let end = self
            .rest
            .find(|c: char| matches!(c, ' ' | '\t' | '[' | '(' | '{' | '}' | ':'))
            .unwrap_or(self.rest.len());
        if end == 0 {
            return Err("Expected a name");
        }
        let word = self.rest[..end].to_string();
        self.rest = self.rest[end..].trim_start();
        Ok(word)
    }
    fn name_before(&mut self, terminator: char) -> Result<String, &'static str> {
        if let Some((label, tail)) = quoted_prefix(self.rest)? {
            self.rest = tail;
            return Ok(label);
        }
        let (name, tail) = self.rest.split_at(
            self.rest
                .find(terminator)
                .ok_or("Missing Wardley declaration delimiter")?,
        );
        self.rest = tail;
        name_value(name)
    }
    fn bracket(&mut self) -> Result<String, &'static str> {
        match bracket_body(self.rest) {
            Some((inner, tail)) => {
                self.rest = tail;
                Ok(inner.to_string())
            }
            None => Err("Expected a bracketed list"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum EdgeKind {
    Dependency,
    Forward,
    Reverse,
    Bidirectional,
    Dashed,
}

struct Node {
    label: String,
    visibility: f64,
    evolution: f64,
    anchor: bool,
    strategy: Option<&'static str>,
    pipeline: Option<usize>,
    dx: f64,
    dy: f64,
}

struct Model {
    title: Option<String>,
    width: f64,
    height: f64,
    stages: Vec<(String, f64)>,
    nodes: Vec<Node>,
    edges: Vec<(usize, usize, EdgeKind, Option<String>)>,
    moves: Vec<(usize, f64)>,
    pipelines: Vec<String>,
    notes: Vec<(String, f64, f64)>,
    annotation_origin: Option<(f64, f64)>,
    annotations: Vec<(u32, f64, f64, String)>,
    trends: Vec<(usize, f64, f64)>,
    forces: Vec<(bool, String, f64, f64)>,
}

const EDGE_OPS: [(&str, EdgeKind); 8] = [
    ("-.->", EdgeKind::Dashed),
    ("+<>", EdgeKind::Bidirectional),
    ("<->", EdgeKind::Bidirectional),
    ("-->", EdgeKind::Dependency),
    ("..>", EdgeKind::Dashed),
    ("+>", EdgeKind::Forward),
    ("+<", EdgeKind::Reverse),
    ("->", EdgeKind::Dependency),
];

fn parse_point(text: &str) -> Result<(f64, f64), &'static str> {
    let parts = split_commas(text);
    if parts.len() != 2 {
        return Err("Wardley point needs two coordinates");
    }
    Ok((parse_unit(&parts[0])?, parse_unit(&parts[1])?))
}

fn parse_evolution(body: &str, m: &mut Model) -> Result<(), &'static str> {
    let mut stages = Vec::new();
    for chunk in body.split("->") {
        let chunk = chunk.trim();
        let (name, at) = match chunk.split_once('@') {
            Some((name, at)) => (name.trim(), Some(parse_unit(at)?)),
            None => (chunk, None),
        };
        if name.is_empty() || name.chars().count() > MAX_LABEL || stages.len() >= 16 {
            return Err("Invalid evolution stage");
        }
        stages.push((name.to_string(), at));
    }
    if stages.is_empty() {
        return Err("Missing evolution stages");
    }
    let explicit = stages.iter().filter(|(_, at)| at.is_some()).count();
    m.stages = if explicit == 0 {
        let n = stages.len() as f64;
        stages
            .into_iter()
            .enumerate()
            .map(|(i, (name, _))| (name, (i as f64 + 1.0) / n))
            .collect()
    } else if explicit != stages.len() {
        return Err("Evolution positions need all or no stages");
    } else {
        let mut previous = 0.0;
        for (_name, at) in &stages {
            let at = at.ok_or("Missing evolution position")?;
            if at <= previous || at > 1.0 {
                return Err("Evolution positions must increase");
            }
            previous = at;
        }
        if previous != 1.0 {
            return Err("Last evolution stage must end at 1");
        }
        stages
            .into_iter()
            .map(|(name, at)| (name, at.expect("checked")))
            .collect()
    };
    Ok(())
}

fn parse_state(scanner: &mut Scanner) -> Result<Option<&'static str>, &'static str> {
    let rest = scanner.rest.trim();
    if rest.is_empty() {
        return Ok(None);
    }
    let Some(inner) = rest.strip_prefix('(') else {
        return Ok(None);
    };
    let end = inner.find(')').ok_or("Unterminated Wardley state")?;
    let state = match inner[..end].trim() {
        "inertia" => "inertia",
        "build" => "build",
        "buy" => "buy",
        "outsource" => "outsource",
        "market" => "market",
        _ => return Err("Unknown Wardley evolution state"),
    };
    scanner.rest = inner[end + 1..].trim_start();
    Ok(Some(state))
}

fn parse_offset(scanner: &mut Scanner) -> Result<(f64, f64), &'static str> {
    if let Some(tail) = scanner.rest.strip_prefix("label ") {
        scanner.rest = tail;
    }
    if scanner.done() || !scanner.rest.trim_start().starts_with('[') {
        return Ok((0.0, 0.0));
    }
    let parts = split_commas(&scanner.bracket()?);
    if parts.len() != 2 {
        return Err("Wardley label offset needs two values");
    }
    let dx: f64 = parts[0]
        .trim()
        .parse()
        .map_err(|_| "Invalid Wardley label offset")?;
    let dy: f64 = parts[1]
        .trim()
        .parse()
        .map_err(|_| "Invalid Wardley label offset")?;
    if !dx.is_finite() || !dy.is_finite() || dx.abs() > 200.0 || dy.abs() > 200.0 {
        return Err("Wardley label offset out of range");
    }
    Ok((dx, dy))
}

fn add_node(node: Node, m: &mut Model) -> Result<(), &'static str> {
    if m.nodes.len() >= MAX_NODES || node.label.is_empty() || node.label.chars().count() > MAX_LABEL
    {
        return Err("Wardley node limit exceeded");
    }
    if m.nodes.iter().any(|n| n.label == node.label) {
        return Err("Duplicate Wardley node label");
    }
    m.nodes.push(node);
    Ok(())
}

fn name_value(raw: &str) -> Result<String, &'static str> {
    let raw = raw.trim();
    let label = match quoted_prefix(raw)? {
        Some((label, "")) => label,
        Some(_) => return Err("Unexpected text after a Wardley name"),
        None if !raw.contains(['"', '\'', '[', ']', '{', '}']) => raw.to_owned(),
        None => return Err("Invalid Wardley name"),
    };
    if label.trim().is_empty() || label.chars().count() > MAX_LABEL {
        return Err("Invalid Wardley name length");
    }
    Ok(label)
}

fn outside_quotes(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut quote = None;
    let mut escaped = false;
    text.char_indices().filter_map(move |(index, c)| {
        if escaped {
            escaped = false;
        } else if let Some(mark) = quote {
            if c == '\\' {
                escaped = true;
            } else if c == mark {
                quote = None;
            }
        } else if matches!(c, '"' | '\'') {
            quote = Some(c);
        } else {
            return Some(index);
        }
        None
    })
}

fn parse_edge(line: &str, m: &mut Model) -> Result<(), &'static str> {
    if let Some(index) = outside_quotes(line).find(|&index| {
        line[index..]
            .strip_prefix("-.-")
            .is_some_and(|tail| !tail.starts_with('>'))
    }) {
        let left = name_value(&line[..index])?;
        let tail = line[index + 3..].trim_start();
        let inner = tail
            .strip_prefix('(')
            .and_then(|inner| inner.strip_suffix(')'))
            .ok_or("Wardley trend needs a (x,y) point")?;
        let parts = split_commas(inner);
        if parts.len() != 2 {
            return Err("Wardley trend needs two coordinates");
        }
        // Trend points are (evolution, visibility), unlike component [visibility, evolution].
        let (evolution, visibility) = (parse_unit(&parts[0])?, parse_unit(&parts[1])?);
        let node = m
            .nodes
            .iter()
            .position(|n| n.label == left)
            .ok_or("Unknown Wardley node reference")?;
        if m.trends.len() >= MAX_TRENDS {
            return Err("Wardley trend limit exceeded");
        }
        m.trends.push((node, evolution, visibility));
        return Ok(());
    }
    let (at, kind, right, mut label) = outside_quotes(line)
        .find_map(|index| {
            let tail = &line[index..];
            if let Some((op, kind)) = EDGE_OPS.iter().find(|(op, _)| tail.starts_with(op)) {
                Some(Ok((index, *kind, &tail[op.len()..], None)))
            } else if tail.starts_with("+\'") || tail.starts_with("+\"") {
                Some(quoted_prefix(&tail[1..]).and_then(|parsed| {
                    let (label, tail) = parsed.ok_or("Missing Wardley flow label")?;
                    let right = tail
                        .strip_prefix('>')
                        .ok_or("Unclosed Wardley flow label")?;
                    Ok((index, EdgeKind::Forward, right, Some(label)))
                }))
            } else {
                None
            }
        })
        .ok_or("Unsupported Wardley line")??;
    let left = name_value(&line[..at])?;
    let right =
        if let Some(index) = outside_quotes(right).find(|&index| right[index..].starts_with(';')) {
            if label.is_some() {
                return Err("Wardley edge has duplicate labels");
            }
            label = Some(name_value(&right[index + 1..])?);
            &right[..index]
        } else {
            right
        };
    let right = name_value(right)?;
    if label
        .as_ref()
        .is_some_and(|label| label.chars().count() > MAX_LABEL)
    {
        return Err("Wardley edge label exceeds limit");
    }
    let find = |name: &str| m.nodes.iter().position(|n| n.label == name);
    let from = find(&left).ok_or("Unknown Wardley node reference")?;
    let to = find(&right).ok_or("Unknown Wardley node reference")?;
    if from == to || m.edges.len() >= MAX_EDGES {
        return Err("Invalid Wardley edge");
    }
    m.edges.push((from, to, kind, label));
    Ok(())
}

fn parse_pipeline(lines: &[String], start: &mut usize, m: &mut Model) -> Result<(), &'static str> {
    let mut scanner = Scanner::new(&lines[*start]);
    scanner.word()?;
    let name = scanner.name_before('{')?;
    if scanner.rest != "{" {
        return Err("Unexpected text in Wardley line");
    }
    let parent = m
        .nodes
        .iter()
        .position(|n| n.label == name)
        .ok_or("Unknown Wardley pipeline parent")?;
    if m.pipelines.iter().any(|p| *p == name) {
        return Err("Duplicate Wardley pipeline");
    }
    let pipeline = m.pipelines.len();
    m.pipelines.push(name);
    let visibility = m.nodes[parent].visibility;
    let mut index = *start + 1;
    let mut closed = false;
    while index < lines.len() {
        let line = lines[index].trim();
        if line == "}" {
            closed = true;
            break;
        }
        if !line.is_empty() {
            let mut scanner = Scanner::new(line);
            let keyword = scanner.word()?;
            if keyword != "component" && keyword != "anchor" {
                return Err("Unsupported Wardley pipeline child");
            }
            let label = scanner.name_before('[')?;
            let evolution = parse_unit(&scanner.bracket()?)?;
            let strategy = parse_state(&mut scanner)?;
            let (dx, dy) = parse_offset(&mut scanner)?;
            if !scanner.done() {
                return Err("Unexpected text in Wardley line");
            }
            add_node(
                Node {
                    label,
                    visibility,
                    evolution,
                    anchor: keyword == "anchor",
                    strategy,
                    pipeline: Some(pipeline),
                    dx,
                    dy,
                },
                m,
            )?;
        }
        index += 1;
    }
    if !closed {
        return Err("Unterminated Wardley pipeline");
    }
    *start = index;
    Ok(())
}

fn parse_line(line: &str, m: &mut Model) -> Result<(), &'static str> {
    let mut scanner = Scanner::new(line);
    let keyword = scanner.word()?;
    let rest = scanner.rest.to_string();
    match keyword.as_str() {
        "title" => {
            if m.title.is_some() {
                return Err("Duplicate Wardley title");
            }
            let title = match quoted_prefix(&rest)? {
                Some((value, tail)) if tail.is_empty() => value,
                Some(_) => return Err("Unexpected text in Wardley line"),
                None => rest.trim().to_string(),
            };
            if title.trim().is_empty() || title.chars().count() > MAX_LABEL {
                return Err("Invalid Wardley title");
            }
            m.title = Some(title);
        }
        "size" => {
            let parts = split_commas(&scanner.bracket()?);
            if parts.len() != 2 || !scanner.done() {
                return Err("Wardley size needs width and height");
            }
            let width: f64 = parts[0]
                .trim()
                .parse()
                .map_err(|_| "Invalid Wardley size")?;
            let height: f64 = parts[1]
                .trim()
                .parse()
                .map_err(|_| "Invalid Wardley size")?;
            if !width.is_finite()
                || !height.is_finite()
                || width.fract() != 0.0
                || height.fract() != 0.0
            {
                return Err("Wardley size must be finite integers");
            }
            if !(300.0..=4000.0).contains(&width)
                || !(200.0..=4000.0).contains(&height)
                || width * height > 16_000_000.0
            {
                return Err("Wardley size out of bounds");
            }
            m.width = width;
            m.height = height;
        }
        "evolution" => parse_evolution(&rest, m)?,
        "annotations" => {
            if m.annotation_origin.is_some() {
                return Err("Duplicate Wardley annotations origin");
            }
            let (x, y) = parse_point(&scanner.bracket()?)?;
            if !scanner.done() {
                return Err("Unexpected text in Wardley line");
            }
            m.annotation_origin = Some((x, y));
        }
        "annotation" => {
            if m.annotations.len() >= MAX_ANNOTATIONS {
                return Err("Wardley annotation limit exceeded");
            }
            let (number, remainder) = scanner
                .rest
                .split_once(',')
                .ok_or("Wardley annotation needs a number and point")?;
            let number: u32 = number
                .trim()
                .parse()
                .map_err(|_| "Invalid Wardley annotation number")?;
            scanner.rest = remainder.trim_start();
            if number == 0 || m.annotations.iter().any(|(n, _, _, _)| *n == number) {
                return Err("Invalid or duplicate Wardley annotation number");
            }
            let (visibility, evolution) = parse_point(&scanner.bracket()?)?;
            let (label, tail) =
                quoted_prefix(scanner.rest)?.ok_or("Wardley annotation label must be quoted")?;
            scanner.rest = tail;
            if !scanner.done() || label.trim().is_empty() || label.chars().count() > MAX_LABEL {
                return Err("Invalid Wardley annotation");
            }
            m.annotations.push((number, visibility, evolution, label));
        }
        "accelerator" | "deaccelerator" => {
            if m.forces.len() >= MAX_FORCES {
                return Err("Wardley force limit exceeded");
            }
            let (label, tail) =
                quoted_prefix(scanner.rest)?.ok_or("Wardley force description must be quoted")?;
            scanner.rest = tail;
            let (visibility, evolution) = parse_point(&scanner.bracket()?)?;
            if !scanner.done() || label.trim().is_empty() || label.chars().count() > MAX_LABEL {
                return Err("Invalid Wardley force");
            }
            m.forces
                .push((keyword == "accelerator", label, visibility, evolution));
        }
        "component" | "anchor" => {
            let label = scanner.name_before('[')?;
            let (visibility, evolution) = parse_point(&scanner.bracket()?)?;
            let strategy = parse_state(&mut scanner)?;
            let (dx, dy) = parse_offset(&mut scanner)?;
            if !scanner.done() {
                return Err("Unexpected text in Wardley line");
            }
            add_node(
                Node {
                    label,
                    visibility,
                    evolution,
                    anchor: keyword == "anchor",
                    strategy,
                    pipeline: None,
                    dx,
                    dy,
                },
                m,
            )?;
        }
        "evolve" => {
            let (label, target) = scanner
                .rest
                .rsplit_once(char::is_whitespace)
                .ok_or("Missing Wardley evolution target")?;
            let label = name_value(label)?;
            let target = parse_unit(target)?;
            let node = m
                .nodes
                .iter()
                .position(|n| n.label == label)
                .ok_or("Unknown Wardley node reference")?;
            m.moves.push((node, target));
        }
        "note" => {
            let (label, tail) =
                quoted_prefix(scanner.rest)?.ok_or("Wardley note label must be quoted")?;
            scanner.rest = tail;
            let (visibility, evolution) = parse_point(&scanner.bracket()?)?;
            if !scanner.done() || label.chars().count() > MAX_LABEL {
                return Err("Invalid Wardley note");
            }
            m.notes.push((label, evolution, visibility));
        }
        _ => parse_edge(line, m)?,
    }
    Ok(())
}

fn render_svg(m: &Model) -> Diagram {
    let width = m.width as u32;
    let height = m.height as u32;
    let (left, right, top, bottom) = (70.0f64, 30.0, 70.0, 50.0);
    let pw = m.width - left - right;
    let ph = m.height - top - bottom;
    let px = |e: f64| left + e * pw;
    let py = |v: f64| top + (1.0 - v) * ph;
    let stages = if m.stages.is_empty() {
        ["Genesis", "Custom", "Product", "Commodity"]
            .iter()
            .enumerate()
            .map(|(i, name)| (name.to_string(), (i as f64 + 1.0) / 4.0))
            .collect()
    } else {
        m.stages.clone()
    };
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" data-mermaid-kind=\"wardley\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {} {}\" font-family=\"sans-serif\" font-size=\"12\">",
        m.width, m.height
    );
    s.push_str("<defs><marker id=\"wl-a\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"6\" markerHeight=\"6\" orient=\"auto-start-reverse\"><path d=\"M0,0L10,5L0,10z\" fill=\"#334155\"/></marker></defs>");
    s.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>"
    ));
    let mut band_start = 0.0;
    for (name, end) in &stages {
        let (x1, x2) = (px(band_start), px(*end));
        s.push_str(&format!(
            "<rect x=\"{}\" y=\"{top}\" width=\"{}\" height=\"{ph}\" fill=\"{}\"/>",
            num(x1),
            num(x2 - x1),
            if stages.iter().position(|(_, e)| e == end).unwrap_or(0) % 2 == 0 {
                "#f8fafc"
            } else {
                "#f1f5f9"
            }
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#475569\">{}</text>",
            num((x1 + x2) / 2.0),
            num(top - 10.0),
            esc(name)
        ));
        if *end < 1.0 {
            s.push_str(&format!(
                "<line x1=\"{}\" y1=\"{top}\" x2=\"{}\" y2=\"{}\" stroke=\"#cbd5e1\" stroke-dasharray=\"4 3\"/>",
                num(x2), num(x2), num(top + ph)
            ));
        }
        band_start = *end;
    }
    s.push_str(&format!(
        "<rect x=\"{left}\" y=\"{top}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"#94a3b8\"/>",
        num(pw), num(ph)
    ));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" transform=\"rotate(-90 {} {})\" text-anchor=\"middle\" fill=\"#334155\">Visibility</text>",
        num(left - 40.0), num(top + ph / 2.0), num(left - 40.0), num(top + ph / 2.0)
    ));
    s.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#334155\">Evolution</text>",
        num(left + pw / 2.0),
        num(m.height - 15.0)
    ));
    if let Some(title) = &m.title {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"24\" text-anchor=\"middle\" font-size=\"18\" font-weight=\"bold\" fill=\"#0f172a\">{}</text>",
            num(m.width / 2.0), esc(title)
        ));
    }
    for (pi, name) in m.pipelines.iter().enumerate() {
        let kids: Vec<&Node> = m.nodes.iter().filter(|n| n.pipeline == Some(pi)).collect();
        if kids.is_empty() {
            continue;
        }
        let min_x = kids
            .iter()
            .map(|n| px(n.evolution))
            .fold(f64::INFINITY, f64::min)
            - 18.0;
        let max_x = kids
            .iter()
            .map(|n| px(n.evolution))
            .fold(f64::NEG_INFINITY, f64::max)
            + 18.0;
        let min_y = kids
            .iter()
            .map(|n| py(n.visibility))
            .fold(f64::INFINITY, f64::min)
            - 18.0;
        let max_y = kids
            .iter()
            .map(|n| py(n.visibility))
            .fold(f64::NEG_INFINITY, f64::max)
            + 18.0;
        s.push_str(&format!(
            "<g data-pipeline=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"#0ea5e9\" stroke-dasharray=\"6 4\"/></g>",
            esc(name), num(min_x), num(min_y), num(max_x - min_x), num(max_y - min_y)
        ));
    }
    for (from, to, kind, label) in &m.edges {
        let (a, b) = (&m.nodes[*from], &m.nodes[*to]);
        let (x1, y1, x2, y2) = (
            px(a.evolution),
            py(a.visibility),
            px(b.evolution),
            py(b.visibility),
        );
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt().max(1.0);
        let trim = (12.0 / len).min(0.35);
        let start_marker = matches!(kind, EdgeKind::Reverse | EdgeKind::Bidirectional);
        let end_marker = matches!(kind, EdgeKind::Forward | EdgeKind::Bidirectional);
        s.push_str(&format!(
            "<line data-from=\"{}\" data-to=\"{}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#334155\"{}{}{}/>",
            esc(&a.label), esc(&b.label),
            num(x1 + dx * trim), num(y1 + dy * trim), num(x2 - dx * trim), num(y2 - dy * trim),
            if *kind == EdgeKind::Dashed { " stroke-dasharray=\"5 4\"" } else { "" },
            if start_marker { " marker-start=\"url(#wl-a)\"" } else { "" },
            if end_marker { " marker-end=\"url(#wl-a)\"" } else { "" }
        ));
        if let Some(label) = label {
            s.push_str(&format!(
                r##"<text x="{}" y="{}" fill="#334155" text-anchor="middle">{}</text>"##,
                num((x1 + x2) / 2.0),
                num((y1 + y2) / 2.0 - 8.0),
                esc(label)
            ));
        }
    }
    for (node, target) in &m.moves {
        let n = &m.nodes[*node];
        let (x1, y) = (px(n.evolution), py(n.visibility));
        let x2 = px(*target);
        if (x2 - x1).abs() < 1.0 {
            continue;
        }
        s.push_str(&format!(
            "<line data-evolve=\"{}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#b91c1c\" stroke-dasharray=\"3 3\" marker-end=\"url(#wl-a)\"/>",
            esc(&n.label), num(x1), num(y - 14.0), num(x2), num(y - 14.0)
        ));
    }
    for n in &m.nodes {
        let (cx, cy) = (px(n.evolution), py(n.visibility));
        let shape = match n.strategy {
            Some("build") => format!(
                r##"<path d="M{cx} {}l8 14h-16Z" fill="#bfdbfe" stroke="#1d4ed8"/>"##,
                cy - 8.0
            ),
            Some("buy") => format!(
                r##"<path d="M{cx} {}l8 8l-8 8l-8 -8Z" fill="#bfdbfe" stroke="#1d4ed8"/>"##,
                cy - 8.0
            ),
            Some("outsource") => format!(
                r##"<rect x="{}" y="{}" width="14" height="14" fill="#bfdbfe" stroke="#1d4ed8"/>"##,
                cx - 7.0,
                cy - 7.0
            ),
            Some("inertia") => format!(
                r##"<circle cx="{cx}" cy="{cy}" r="7" fill="#bfdbfe" stroke="#1d4ed8"/><path d="M{} {}v18 M{} {}v18" stroke="#1d4ed8"/>"##,
                cx - 11.0,
                cy - 9.0,
                cx + 11.0,
                cy - 9.0
            ),
            _ if n.anchor => format!(
                r##"<rect x="{}" y="{}" width="14" height="14" fill="#e2e8f0" stroke="#334155"/>"##,
                cx - 7.0,
                cy - 7.0
            ),
            _ => {
                format!(r##"<circle cx="{cx}" cy="{cy}" r="7" fill="#bfdbfe" stroke="#1d4ed8"/>"##)
            }
        };
        s.push_str(&format!(
            "<g data-visibility=\"{}\" data-evolution=\"{}\" data-strategy=\"{}\">{shape}<text x=\"{}\" y=\"{}\" fill=\"#0f172a\">{}</text></g>",
            num(n.visibility), num(n.evolution), n.strategy.unwrap_or(""), num(cx + 11.0 + n.dx), num(cy + 4.0 + n.dy), esc(&n.label)
        ));
    }
    for (label, x, y) in &m.notes {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" fill=\"#92400e\">{}</text>",
            num(px(*x)),
            num(py(*y)),
            esc(label)
        ));
    }
    for (node, evolution, visibility) in &m.trends {
        let n = &m.nodes[*node];
        let (x1, y1, x2, y2) = (
            px(n.evolution),
            py(n.visibility),
            px(*evolution),
            py(*visibility),
        );
        s.push_str(&format!(
            "<line data-trend=\"{}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#0f766e\" stroke-dasharray=\"5 4\" marker-end=\"url(#wl-a)\"/>",
            esc(&n.label), num(x1), num(y1), num(x2), num(y2)
        ));
    }
    for (is_accel, label, visibility, evolution) in &m.forces {
        let (x, y) = (px(*evolution), py(*visibility));
        // Accelerators push evolution rightward; deaccelerators oppose with a leftward arrow.
        let (x1, x2) = if *is_accel {
            (x - 16.0, x + 16.0)
        } else {
            (x + 16.0, x - 16.0)
        };
        s.push_str(&format!(
            "<g data-force=\"{}\"><line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#{}\" stroke-width=\"2\" marker-end=\"url(#wl-a)\"/><text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#{}\">{}</text></g>",
            if *is_accel { "accelerator" } else { "deaccelerator" },
            num(x1), num(y), num(x2), num(y),
            if *is_accel { "15803d" } else { "b91c1c" },
            num(x), num(y - 12.0),
            if *is_accel { "15803d" } else { "b91c1c" },
            esc(label)
        ));
    }
    if let Some((visibility, evolution)) = m.annotation_origin.filter(|_| !m.annotations.is_empty())
    {
        let mut annotations: Vec<_> = m.annotations.iter().collect();
        annotations.sort_by_key(|item| item.0);
        let rows = (((m.height - 36.0) / 16.0) as usize).min(annotations.len());
        let columns = annotations.len().div_ceil(rows);
        let column_width = ((m.width - 24.0) / columns as f64).min(240.0);
        let (box_width, box_height) = (column_width * columns as f64, 14.0 + 16.0 * rows as f64);
        let ox = px(evolution).clamp(12.0, (m.width - box_width - 12.0).max(12.0));
        let oy = py(visibility).clamp(12.0, (m.height - box_height - 12.0).max(12.0));
        s.push_str(&format!(
            "<g data-annotation-legend=\"true\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fffbeb\" stroke=\"#f59e0b\"/>",
            num(ox), num(oy), num(box_width), num(box_height)
        ));
        for (i, (number, _, _, label)) in annotations.into_iter().enumerate() {
            let text = format!("{number}. {label}");
            let max = ((column_width - 14.0) / 12.0) as usize;
            let mut visible: String = text.chars().take(max).collect();
            if visible.len() < text.len() {
                visible.pop();
                visible.push('…');
            }
            s.push_str(&format!(
                "<g><title>{}</title><text x=\"{}\" y=\"{}\" fill=\"#92400e\">{}</text></g>",
                esc(&text),
                num(ox + 8.0 + column_width * (i / rows) as f64),
                num(oy + 16.0 + 16.0 * (i % rows) as f64),
                esc(&visible)
            ));
        }
        s.push_str("</g>");
    }
    for (number, visibility, evolution, label) in &m.annotations {
        let (x, y) = (px(*evolution), py(*visibility));
        s.push_str(&format!(
            "<g data-annotation=\"{}\"><title>{}</title><circle cx=\"{}\" cy=\"{}\" r=\"9\" fill=\"#fef3c7\" stroke=\"#f59e0b\"/><text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#92400e\">{}</text></g>",
            number, esc(label), num(x), num(y), num(x), num(y + 4.0), number
        ));
    }
    s.push_str("</svg>");
    Diagram {
        svg: s,
        width,
        height,
    }
}

pub(super) fn render(source: &str) -> Result<Diagram, &'static str> {
    let (header, body) = source
        .split_once('\n')
        .ok_or("Missing Wardley diagram body")?;
    if header.trim().trim_end_matches(';') != "wardley-beta" {
        return Err("Unsupported Mermaid diagram type");
    }
    let mut m = Model {
        title: None,
        width: 960.0,
        height: 600.0,
        stages: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        moves: Vec::new(),
        pipelines: Vec::new(),
        notes: Vec::new(),
        annotation_origin: None,
        annotations: Vec::new(),
        trends: Vec::new(),
        forces: Vec::new(),
    };
    let lines: Vec<String> = body.lines().map(strip_comment).collect();
    if lines.len() > MAX_LINES {
        return Err("Wardley diagram too large");
    }
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim();
        if !line.is_empty() {
            if line.starts_with("pipeline ") || line.starts_with("pipeline\t") {
                parse_pipeline(&lines, &mut index, &mut m)?;
            } else {
                parse_line(line, &mut m)?;
            }
        }
        index += 1;
    }
    if m.nodes.is_empty() {
        return Err("Wardley diagram needs at least one node");
    }
    Ok(render_svg(&m))
}
