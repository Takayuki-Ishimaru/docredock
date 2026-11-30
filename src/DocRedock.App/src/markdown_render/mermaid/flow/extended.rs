use super::{fmt, styles, Pt};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn top_level(source: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut depth = 0usize;
    let mut mark = None;
    let mut escaped = false;
    let mut edge_label = None;
    let mut prior = None;
    source.char_indices().filter_map(move |(index, c)| {
        let preceding = prior.replace(c);
        if let Some(end) = edge_label {
            if index == end {
                edge_label = None;
            }
        } else if escaped {
            escaped = false;
        } else if let Some(quote) = mark {
            if c == '\\' {
                escaped = true;
            } else if c == quote {
                mark = None;
            }
        } else {
            match c {
                '|' if depth == 0
                    && link_suffix(source[..index].trim_end())
                    && !source[index + 1..].starts_with('>') =>
                {
                    edge_label = pipe_close(&source[index + 1..]).map(|end| index + 1 + end);
                }
                '"' | '\''
                    if preceding
                        .is_none_or(|c: char| c.is_whitespace() || "[({:|,=".contains(c)) =>
                {
                    mark = Some(c)
                }
                '[' | '(' | '{' => depth += 1,
                ']' | ')' | '}' => depth = depth.saturating_sub(1),
                _ if depth == 0 => return Some((index, c)),
                _ => {}
            }
        }
        None
    })
}

fn link_suffix(prefix: &str) -> bool {
    [
        "->", "--|>", "=>", "-o", "-x", "=o", "=x", "--", "==", "~~~", ".-",
    ]
    .iter()
    .any(|end| prefix.ends_with(end))
}

pub(super) fn pipe_close(input: &str) -> Option<usize> {
    let trimmed = input.trim_start();
    if let Some(quote @ ('"' | '\'')) = trimmed.chars().next() {
        let mut escaped = false;
        for (at, c) in trimmed[1..].char_indices() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == quote {
                let tail = trimmed[2 + at..].trim_start();
                return tail.starts_with('|').then_some(input.len() - tail.len());
            }
        }
        None
    } else {
        input.find('|')
    }
}

pub(super) fn edge_id(source: &str, operator: usize) -> Result<(usize, Option<&str>)> {
    let prefix = source[..operator].trim_end();
    let Some(prefix) = prefix.strip_suffix('@') else {
        return Ok((operator, None));
    };
    let start = prefix
        .char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let id = &prefix[start..];
    if start == 0 || !styles::identifier(id) {
        return Err("Invalid Mermaid link ID");
    }
    Ok((start, Some(id)))
}

fn metadata_value(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let Some(quote @ ('"' | '\'')) = raw.chars().next() else {
        if raw.is_empty() || raw.contains(['{', '}', '"', '\'']) {
            return Err("Invalid Mermaid metadata value");
        }
        return Ok(raw.to_owned());
    };
    let body = raw[1..]
        .strip_suffix(quote)
        .ok_or("Unterminated Mermaid metadata quotation")?;
    let mut value = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => value.push('\n'),
                Some(c @ ('\\' | '\'' | '"')) => value.push(c),
                _ => return Err("Unsupported Mermaid metadata escape"),
            }
        } else if c == quote {
            return Err("Unexpected quote in Mermaid metadata");
        } else {
            value.push(c);
        }
    }
    Ok(value)
}

pub(super) type Fields<'a> = (&'a str, Vec<(&'a str, String, bool)>);

pub(super) fn metadata(input: &str) -> Result<Option<Fields<'_>>> {
    let Some((index, _)) =
        top_level(input).find(|&(index, c)| c == '@' && input[index..].starts_with("@{"))
    else {
        return Ok(None);
    };
    let base = input[..index].trim_end();
    let body = input[index + 2..]
        .trim()
        .strip_suffix('}')
        .ok_or("Unclosed Mermaid metadata")?;
    let mut fields = Vec::new();
    let mut start = 0;
    for end in top_level(body)
        .filter_map(|(i, c)| (c == ',').then_some(i))
        .chain(std::iter::once(body.len()))
    {
        let (key, raw) = body[start..end]
            .trim()
            .split_once(':')
            .ok_or("Invalid Mermaid metadata field")?;
        let key = key.trim();
        if !styles::identifier(key)
            || fields.iter().any(|(prior, _, _)| *prior == key)
            || fields.len() == 12
        {
            return Err("Duplicate or invalid Mermaid metadata field");
        }
        fields.push((
            key,
            metadata_value(raw)?,
            raw.trim_start().starts_with(['"', '\'']),
        ));
        start = end + 1;
    }
    Ok(Some((base, fields)))
}

#[derive(Clone, Copy)]
pub(super) enum Curve {
    Linear,
    Collinear(&'static str),
    Step,
    StepBefore,
    StepAfter,
    BumpX,
    BumpY,
}

pub(super) struct Trace {
    pub(super) path: String,
    pub(super) tangents: [Pt; 2],
    pub(super) middle: Pt,
}

impl Curve {
    pub(super) fn read(name: &str) -> Result<Self> {
        match name {
            "linear" => Ok(Self::Linear),
            "step" => Ok(Self::Step),
            "stepBefore" => Ok(Self::StepBefore),
            "stepAfter" => Ok(Self::StepAfter),
            "bumpX" => Ok(Self::BumpX),
            "bumpY" => Ok(Self::BumpY),
            _ => [
                "basis",
                "bundle",
                "cardinal",
                "catmullRom",
                "monotoneX",
                "monotoneY",
                "natural",
            ]
            .into_iter()
            .find(|curve| *curve == name)
            .map(Self::Collinear)
            .ok_or("Unsupported Mermaid edge curve"),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Collinear(name) => name,
            Self::Step => "step",
            Self::StepBefore => "stepBefore",
            Self::StepAfter => "stepAfter",
            Self::BumpX => "bumpX",
            Self::BumpY => "bumpY",
        }
    }

    pub(super) fn trace(self, a: Pt, b: Pt) -> Trace {
        let point = |x, y| Pt { x, y };
        let midpoint = point((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
        let formatter = |p: Pt| format!("{},{}", fmt(p.x), fmt(p.y));
        let start = formatter(a);
        let end = formatter(b);
        let (control, label, path) = match self {
            // These splines describe a straight segment with only two endpoints.
            Self::Linear | Self::Collinear(_) => ([b, a], midpoint, format!("M{start} L{end}")),
            Self::Step => {
                let [p, q] = [point(midpoint.x, a.y), point(midpoint.x, b.y)];
                (
                    [p, q],
                    midpoint,
                    format!("M{start} L{} L{} L{end}", formatter(p), formatter(q)),
                )
            }
            Self::StepBefore | Self::StepAfter => {
                let corner = if matches!(self, Self::StepBefore) {
                    point(a.x, b.y)
                } else {
                    point(b.x, a.y)
                };
                (
                    [corner, corner],
                    corner,
                    format!("M{start} L{} L{end}", formatter(corner)),
                )
            }
            Self::BumpX | Self::BumpY => {
                let [p, q] = if matches!(self, Self::BumpX) {
                    [point(midpoint.x, a.y), point(midpoint.x, b.y)]
                } else {
                    [point(a.x, midpoint.y), point(b.x, midpoint.y)]
                };
                (
                    [p, q],
                    midpoint,
                    format!("M{start} C{} {} {end}", formatter(p), formatter(q)),
                )
            }
        };
        let same = |p: Pt, q: Pt| p.x == q.x && p.y == q.y;
        let tangents = [
            if same(control[0], a) { b } else { control[0] },
            if same(control[1], b) { a } else { control[1] },
        ];
        Trace {
            path,
            tangents,
            middle: label,
        }
    }
}
