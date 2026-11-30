use std::{collections::BTreeMap, fmt::Write};

pub(super) type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Default)]
pub(super) struct Style {
    values: BTreeMap<&'static str, String>,
}

pub(super) fn color(value: &str) -> Result<String> {
    let lower = value.trim().to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix('#') {
        if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(lower);
        }
    }
    if matches!(
        lower.as_str(),
        "none"
            | "transparent"
            | "black"
            | "white"
            | "red"
            | "green"
            | "blue"
            | "gray"
            | "grey"
            | "lightgray"
            | "lightgrey"
            | "darkgray"
            | "darkgrey"
            | "orange"
            | "yellow"
            | "purple"
            | "pink"
            | "cyan"
            | "magenta"
            | "aqua"
            | "teal"
            | "navy"
            | "yellowgreen"
            | "gold"
            | "tomato"
            | "rebeccapurple"
            | "silver"
            | "olive"
            | "maroon"
            | "lime"
            | "indigo"
            | "brown"
            | "coral"
    ) {
        return Ok(lower);
    }
    let (rgb, alpha) = if let Some(s) = lower.strip_prefix("rgb(") {
        (s, false)
    } else if let Some(s) = lower.strip_prefix("rgba(") {
        (s, true)
    } else {
        return Err("Unsupported Mermaid color");
    };
    let parts: Vec<_> = rgb
        .strip_suffix(')')
        .ok_or("Unterminated Mermaid color")?
        .split(',')
        .map(str::trim)
        .collect();
    if parts.len() != if alpha { 4 } else { 3 } {
        return Err("Invalid Mermaid RGB color");
    }
    let channels = [parts[0], parts[1], parts[2]].map(|part| part.parse::<u8>().ok());
    let [Some(r), Some(g), Some(b)] = channels else {
        return Err("Invalid Mermaid RGB color component");
    };
    let mut result = format!("#{r:02x}{g:02x}{b:02x}");
    if alpha {
        write!(
            result,
            "{:02x}",
            (decimal(parts[3], 0.0, 1.0)? * 255.0).round() as u8
        )
        .ok();
    }
    Ok(result)
}

fn decimal(value: &str, min: f64, max: f64) -> Result<f64> {
    let number = value
        .parse::<f64>()
        .map_err(|_| "Invalid Mermaid style number")?;
    if !number.is_finite() || !(min..=max).contains(&number) {
        return Err("Mermaid style number outside supported range");
    }
    Ok(number)
}

fn dimension(value: &str, min: f64, max: f64) -> Result<String> {
    let value = value.strip_suffix("px").unwrap_or(value).trim();
    Ok(decimal(value, min, max)?.to_string())
}

fn declarations(value: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut text = String::new();
    let mut depth = 0u8;
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            if c != ',' {
                return Err("Unsupported Mermaid style escape");
            }
            text.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' if depth == 0 => {
                depth = 1;
                text.push(c);
            }
            ')' if depth == 1 => {
                depth = 0;
                text.push(c);
            }
            '(' | ')' | ';' | '<' | '>' | '{' | '}' => {
                return Err("Unsupported Mermaid style syntax")
            }
            ',' if depth == 0 => result.push(std::mem::take(&mut text)),
            _ => text.push(c),
        }
        if result.len() > 20 {
            return Err("Too many Mermaid style properties");
        }
    }
    if escaped || depth != 0 {
        return Err("Unterminated Mermaid style value");
    }
    result.push(text);
    Ok(result)
}

pub(super) fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Style {
    pub(super) fn set_color(&mut self, key: &'static str, value: &str) -> Result<()> {
        self.values.insert(key, color(value)?);
        Ok(())
    }

    pub(super) fn parse(input: &str) -> Result<Self> {
        let mut style = Self::default();
        for declaration in declarations(input)? {
            let (key, value) = declaration
                .split_once(':')
                .ok_or("Missing colon in Mermaid style")?;
            let value = value.trim();
            let (key, value) = match key.trim() {
                "fill" => ("fill", color(value)?),
                "stroke" => ("stroke", color(value)?),
                "color" => ("color", color(value)?),
                "stroke-width" => ("stroke-width", dimension(value, 0.0, 20.0)?),
                "font-size" => ("font-size", dimension(value, 5.0, 36.0)?),
                "fill-opacity" => ("fill-opacity", dimension(value, 0.0, 1.0)?),
                "stroke-opacity" => ("stroke-opacity", dimension(value, 0.0, 1.0)?),
                "opacity" => ("opacity", dimension(value, 0.0, 1.0)?),
                "rx" => ("rx", dimension(value, 0.0, 42.0)?),
                "ry" => ("ry", dimension(value, 0.0, 42.0)?),
                "stroke-dasharray" if value == "none" => ("stroke-dasharray", value.to_owned()),
                "stroke-dasharray" => {
                    let items: Vec<_> = value
                        .split(|c: char| c.is_ascii_whitespace() || c == ',')
                        .filter(|s| !s.is_empty())
                        .take(17)
                        .collect();
                    if items.is_empty() || items.len() > 16 {
                        return Err("Invalid Mermaid stroke dash array");
                    }
                    let parsed = items
                        .into_iter()
                        .map(|s| dimension(s, 0.0, 128.0))
                        .collect::<Result<Vec<_>>>()?;
                    ("stroke-dasharray", parsed.join(" "))
                }
                "font-weight"
                    if matches!(
                        value,
                        "normal"
                            | "bold"
                            | "100"
                            | "200"
                            | "300"
                            | "400"
                            | "500"
                            | "600"
                            | "700"
                            | "800"
                            | "900"
                    ) =>
                {
                    ("font-weight", value.to_owned())
                }
                "font-style" if matches!(value, "normal" | "italic" | "oblique") => {
                    ("font-style", value.to_owned())
                }
                "font-family"
                    if value.len() <= 64
                        && !value.is_empty()
                        && value.bytes().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b',')
                        }) =>
                {
                    ("font-family", value.to_owned())
                }
                _ => return Err("Unsupported Mermaid style property"),
            };
            style.values.insert(key, value);
        }
        Ok(style)
    }

    pub(super) fn merge(&mut self, other: &Self) {
        self.values.extend(
            other
                .values
                .iter()
                .map(|(&key, value)| (key, value.clone())),
        );
    }

    pub(super) fn value<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.values.get(key).map_or(default, String::as_str)
    }

    pub(super) fn paint(&self, fill: &str, stroke: &str, width: &str, dash: &str) -> String {
        let mut attrs = format!(
            r#"fill="{}" stroke="{}" stroke-width="{}""#,
            self.value("fill", fill),
            self.value("stroke", stroke),
            self.value("stroke-width", width),
        );
        let pattern = self.value("stroke-dasharray", dash);
        if !pattern.is_empty() {
            write!(attrs, r#" stroke-dasharray="{pattern}""#).ok();
        }
        for key in ["fill-opacity", "stroke-opacity"] {
            if let Some(value) = self.values.get(key) {
                write!(attrs, r#" {key}="{value}""#).ok();
            }
        }
        attrs
    }

    pub(super) fn text(&self, fill: &str) -> String {
        let mut attrs = format!(r#"fill="{}""#, self.value("color", fill));
        for key in ["font-family", "font-size", "font-weight", "font-style"] {
            if let Some(value) = self.values.get(key) {
                write!(attrs, r#" {key}="{value}""#).ok();
            }
        }
        attrs
    }
}

#[derive(Default)]
pub(super) struct Styles {
    classes: BTreeMap<String, Style>,
    assignments: BTreeMap<String, Vec<String>>,
    direct: BTreeMap<String, Style>,
    edges: BTreeMap<usize, Style>,
    edge_default: Style,
}

fn names(input: &str) -> Result<Vec<&str>> {
    let names: Vec<_> = input.split(',').map(str::trim).take(151).collect();
    if names.len() > 150 || !names.iter().all(|name| identifier(name)) {
        return Err("Invalid Mermaid style target");
    }
    Ok(names)
}

impl Styles {
    pub(super) fn style_target(&mut self, target: &str, style: &Style) {
        self.direct
            .entry(target.to_owned())
            .or_default()
            .merge(style);
    }

    pub(super) fn style_edge(&mut self, index: usize, style: &Style) {
        self.edges.entry(index).or_default().merge(style);
    }

    pub(super) fn parse(&mut self, statement: &str) -> Result<bool> {
        let Some((word, input)) = statement.split_once(char::is_whitespace) else {
            return Ok(false);
        };
        if !matches!(word, "classDef" | "class" | "style" | "linkStyle") {
            return Ok(false);
        }
        let (target, value) =
            statement_target(input.trim_start()).ok_or("Missing Mermaid style target or value")?;
        match word {
            "classDef" => {
                let style = Style::parse(value)?;
                for name in names(target)? {
                    self.classes
                        .entry(name.to_owned())
                        .or_default()
                        .merge(&style);
                }
            }
            "class" => {
                let classes = names(value)?;
                for target in names(target)? {
                    self.assignments
                        .entry(target.to_owned())
                        .or_default()
                        .extend(classes.iter().map(|name| (*name).to_owned()));
                }
            }
            "style" => {
                let style = Style::parse(value)?;
                for target in names(target)? {
                    self.direct
                        .entry(target.to_owned())
                        .or_default()
                        .merge(&style);
                }
            }
            "linkStyle" => {
                let style = Style::parse(value)?;
                if target == "default" {
                    self.edge_default.merge(&style);
                } else {
                    for target in names(target)? {
                        let index = target
                            .parse::<usize>()
                            .map_err(|_| "Invalid Mermaid linkStyle index")?;
                        self.edges.entry(index).or_default().merge(&style);
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(true)
    }

    pub(super) fn assign(&mut self, target: &str, class: &str) -> Result<()> {
        if !identifier(class) {
            return Err("Invalid Mermaid class name");
        }
        self.assignments
            .entry(target.to_owned())
            .or_default()
            .push(class.to_owned());
        Ok(())
    }

    pub(super) fn check(&self, known: impl Fn(&str) -> bool, edge_count: usize) -> Result<()> {
        if self
            .assignments
            .keys()
            .chain(self.direct.keys())
            .any(|name| !known(name))
            || self
                .assignments
                .values()
                .flatten()
                .any(|name| !self.classes.contains_key(name))
            || self.edges.keys().any(|&index| index >= edge_count)
        {
            return Err("Unresolved Mermaid style target");
        }
        Ok(())
    }

    pub(super) fn target(&self, id: &str) -> Style {
        let mut style = self.classes.get("default").cloned().unwrap_or_default();
        for class in self.assignments.get(id).into_iter().flatten() {
            if let Some(extra) = self.classes.get(class) {
                style.merge(extra);
            }
        }
        if let Some(extra) = self.direct.get(id) {
            style.merge(extra);
        }
        style
    }

    pub(super) fn edge(&self, index: usize) -> Style {
        let mut style = self.edge_default.clone();
        if let Some(extra) = self.edges.get(&index) {
            style.merge(extra);
        }
        style
    }
}

fn statement_target(input: &str) -> Option<(&str, &str)> {
    for (index, character) in input.char_indices() {
        if character.is_whitespace() {
            let target = input[..index].trim_end();
            let tail = input[index..].trim_start();
            if !target.ends_with(',') && !tail.starts_with(',') && !tail.is_empty() {
                return Some((target, tail));
            }
        }
    }
    None
}

pub(super) struct Palette {
    pub(super) node: String,
    pub(super) border: String,
    pub(super) text: String,
    pub(super) line: String,
    pub(super) group: String,
    pub(super) background: String,
    pub(super) neo: bool,
    pub(super) flow: super::flow::FlowOptions,
}

impl Default for Palette {
    fn default() -> Self {
        Self::new("default").expect("default palette")
    }
}

impl Palette {
    pub(super) fn new(name: &str) -> Result<Self> {
        let [node, border, text, line, group, background] = match name {
            "default" | "base" => [
                "#f5f7fa", "#475569", "#0f172a", "#475569", "#f8fafc", "none",
            ],
            "neutral" => [
                "#f2f2f2", "#525252", "#202020", "#404040", "#f7f7f7", "#ffffff",
            ],
            "forest" => [
                "#cde9cc", "#4e704d", "#162d17", "#386b3b", "#eef7eb", "#ffffff",
            ],
            "dark" | "redux-dark-color" => [
                "#27354a", "#9ab6d5", "#e1edf9", "#a1b5cc", "#202b3c", "#151d2a",
            ],
            "redux-color" => [
                "#e0ebfa", "#5275a5", "#233a56", "#54709b", "#edf4fc", "#ffffff",
            ],
            _ => return Err("Unsupported Mermaid theme"),
        }
        .map(ToOwned::to_owned);
        Ok(Self {
            node,
            border,
            text,
            line,
            group,
            background,
            neo: false,
            flow: super::flow::FlowOptions::default(),
        })
    }

    pub(super) fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let field = match key {
            "primaryColor" => &mut self.node,
            "primaryBorderColor" => &mut self.border,
            "primaryTextColor" => &mut self.text,
            "lineColor" => &mut self.line,
            "secondaryColor" => &mut self.group,
            "background" => &mut self.background,
            _ => return Err("Unsupported Mermaid theme variable"),
        };
        *field = color(value)?;
        Ok(())
    }
}
