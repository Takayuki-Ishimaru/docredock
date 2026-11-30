//! Inert rendering of the VML fallback stored in transitional Word documents.

use std::{collections::HashMap, fmt::Write as _};

use super::{
    collect_blocks, esc,
    floating::{Anchor, Wrap},
    w, Renderer, Xml, MAX_OUTPUT,
};
use crate::{
    layout::{legacy_word_picture, legacy_word_textbox, Asset, AssetRequest, WordDrawing},
    model::BoxError,
};

const VML: &str = "urn:schemas-microsoft-com:vml";
const OFFICE: &str = "urn:schemas-microsoft-com:office:office";
const WORD: &str = "urn:schemas-microsoft-com:office:word";
const REL: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
const MAX_POINTS: f64 = 150_000.0;
const MAX_DRAWINGS: usize = 8192;
const PX_PER_POINT: f64 = 4.0 / 3.0;

fn child<'a>(node: Xml<'a>, name: &str) -> Option<Xml<'a>> {
    node.children()
        .find(|child| child.has_tag_name((VML, name)))
}

fn shape(node: Xml<'_>) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(VML)
        && node.tag_name().name() != "shapetype"
}

#[derive(Default)]
struct Style<'a>(HashMap<String, Declaration<'a>>);

struct Declaration<'a> {
    value: &'a str,
    important: bool,
}

impl<'a> Style<'a> {
    fn read(node: Xml<'a>) -> Self {
        let mut properties: HashMap<String, Declaration<'a>> = HashMap::new();
        for item in declarations(node.attribute("style").unwrap_or("")) {
            let Some((key, value)) = trim_comment_space(item).split_once(':') else {
                continue;
            };
            let key = trim_comment_space(key).to_ascii_lowercase();
            let value = trim_comment_space(value);
            let (body, priority) = value.rsplit_once('!').unwrap_or((value, ""));
            let important = trim_comment_space(priority).eq_ignore_ascii_case("important");
            let value = if important {
                trim_comment_space(body)
            } else {
                value
            };
            if !valid_visibility_declaration(&key, value) {
                continue;
            }
            if properties
                .get(&key)
                .is_none_or(|prior| important || !prior.important)
            {
                properties.insert(key, Declaration { value, important });
            }
        }
        Self(properties)
    }

    fn get(&self, key: &str) -> Option<&'a str> {
        self.0.get(key).map(|declaration| declaration.value)
    }

    fn length(&self, key: &str, scale: f64, default: f64) -> Option<f64> {
        self.get(key)
            .map_or(Some(default), |value| length(value, scale))
    }

    fn position(&self, horizontal: bool) -> Option<f64> {
        let value = self.get(if horizontal {
            "mso-position-horizontal"
        } else {
            "mso-position-vertical"
        })?;
        match value {
            "left" | "top" => Some(0.0),
            "center" => Some(0.5),
            "right" | "bottom" => Some(1.0),
            _ => None,
        }
    }
}

fn declarations(mut remaining: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let bytes = remaining.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b';' => {
                    let declaration = &remaining[..index];
                    remaining = &remaining[index + 1..];
                    return Some(declaration);
                }
                b'/' if bytes.get(index + 1) == Some(&b'*') => {
                    let Some(end) = remaining[index + 2..].find("*/") else {
                        let declaration = &remaining[..index];
                        remaining = "";
                        return Some(declaration);
                    };
                    index += end + 4;
                }
                quote @ (b'"' | b'\'') => {
                    index += 1;
                    while index < bytes.len() {
                        let next = bytes[index];
                        index += 1;
                        if next == quote {
                            break;
                        }
                        if next == b'\\' {
                            index = (index + 1).min(bytes.len());
                        }
                    }
                }
                _ => index += 1,
            }
        }
        Some(std::mem::take(&mut remaining))
    })
}

fn trim_comment_space(mut value: &str) -> &str {
    loop {
        value = value.trim();
        if let Some((_, rest)) = value
            .strip_prefix("/*")
            .and_then(|comment| comment.split_once("*/"))
        {
            value = rest;
        } else if let Some((rest, _)) = value
            .strip_suffix("*/")
            .and_then(|comment| comment.rsplit_once("/*"))
        {
            value = rest;
        } else {
            return value;
        }
    }
}

fn valid_visibility_declaration(key: &str, value: &str) -> bool {
    let accepted: &[&str] = match key {
        "visibility" => &["visible", "hidden", "collapse"],
        "display" => &[
            "none",
            "inline",
            "block",
            "inline-block",
            "list-item",
            "table",
            "inline-table",
            "table-row",
            "table-cell",
            "table-row-group",
            "flex",
            "inline-flex",
            "grid",
            "inline-grid",
            "contents",
            "flow-root",
        ],
        _ => return true,
    };
    accepted
        .iter()
        .chain(["inherit", "initial", "unset", "revert", "revert-layer"].iter())
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
}

fn is_off(value: Option<&str>) -> bool {
    matches!(value, Some("f" | "false" | "0" | "off"))
}

fn is_hidden(node: Xml<'_>, style: &Style<'_>) -> bool {
    style
        .get("display")
        .is_some_and(|value| value.eq_ignore_ascii_case("none"))
        || style.get("visibility").is_some_and(|value| {
            value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse")
        })
        || matches!(node.attribute("hidden"), Some("t" | "true" | "1" | "on"))
}

pub(crate) fn text_container_hidden(node: roxmltree::Node<'_, '_>) -> bool {
    let style = Style::read(node);
    is_hidden(node, &style)
        || style
            .get("mso-hide")
            .is_some_and(|value| value.eq_ignore_ascii_case("all"))
        || ["width", "height"].into_iter().any(|key| {
            style
                .get(key)
                .and_then(|value| length(value, 1.0))
                .is_some_and(|size| size <= 0.0)
        })
}

pub(super) type Templates<'a> = HashMap<roxmltree::NodeId, HashMap<&'a str, Option<Xml<'a>>>>;

fn number(value: &str) -> Option<f64> {
    let result: f64 = value.trim().parse().ok()?;
    result.is_finite().then_some(result)
}

fn length(value: &str, unitless: f64) -> Option<f64> {
    let value = value.trim();
    let index = value
        .trim_end_matches(|character: char| character.is_ascii_alphabetic())
        .len();
    let unit = match value[index..].to_ascii_lowercase().as_str() {
        "" => unitless,
        "pt" => 1.0,
        "px" => 0.75,
        "in" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        "pc" => 12.0,
        _ => return None,
    };
    let value = number(&value[..index])? * unit;
    (-MAX_POINTS..=MAX_POINTS).contains(&value).then_some(value)
}

fn pair<T>(value: &str, mut parse: impl FnMut(usize, &str) -> Option<T>) -> Option<[T; 2]> {
    if let Some((first, second)) = value.split_once(',') {
        Some([parse(0, first)?, parse(1, second)?])
    } else {
        let mut parts = value.split_ascii_whitespace();
        let result = [parse(0, parts.next()?)?, parse(1, parts.next()?)?];
        parts.next().is_none().then_some(result)
    }
}

#[derive(Clone, Copy)]
struct Coordinates {
    scale: [f64; 2],
    origin: [f64; 2],
    extent: [f64; 2],
}

impl Coordinates {
    const POINTS: Self = Self {
        scale: [1.0; 2],
        origin: [0.0; 2],
        extent: [0.0; 2],
    };

    fn position(self, value: &str) -> Option<[f64; 2]> {
        self.rebase(pair(value, |i, token| length(token, self.scale[i]))?)
    }

    fn rebase(self, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
        let result = [
            x - self.origin[0] * self.scale[0],
            y - self.origin[1] * self.scale[1],
        ];
        result
            .iter()
            .all(|value| value.abs() <= MAX_POINTS)
            .then_some(result)
    }

    fn for_shape(node: Xml<'_>, template: Option<Xml<'_>>, size: [f64; 2]) -> Option<Self> {
        let attribute = |name| node.attribute(name).or_else(|| template?.attribute(name));
        let dimensions = pair(attribute("coordsize").unwrap_or("21600,21600"), |_, n| {
            number(n).filter(|n| (1.0..=2e9).contains(n))
        })?;
        let scale = [size[0] / dimensions[0], size[1] / dimensions[1]];
        let origin = pair(attribute("coordorigin").unwrap_or("0,0"), |i, n| {
            number(n).filter(|n| (n * scale[i]).abs() <= MAX_POINTS)
        })?;
        Some(Self {
            scale,
            origin,
            extent: dimensions,
        })
    }
}

struct ShapeBox {
    position: [f64; 2],
    size: [f64; 2],
    line: Option<[[f64; 2]; 2]>,
    controls: Option<[[f64; 2]; 2]>,
}

impl ShapeBox {
    fn read(node: Xml<'_>, style: &Style<'_>, coordinates: Coordinates) -> Option<Self> {
        let curve = node.has_tag_name((VML, "curve"));
        if curve || node.has_tag_name((VML, "line")) {
            let from = coordinates.position(node.attribute("from")?)?;
            let to = coordinates.position(node.attribute("to")?)?;
            let controls = if curve {
                Some([
                    coordinates.position(node.attribute("control1")?)?,
                    coordinates.position(node.attribute("control2")?)?,
                ])
            } else {
                None
            };
            let mut lower = [from[0].min(to[0]), from[1].min(to[1])];
            let mut upper = [from[0].max(to[0]), from[1].max(to[1])];
            for point in controls.into_iter().flatten() {
                for axis in 0..2 {
                    lower[axis] = lower[axis].min(point[axis]);
                    upper[axis] = upper[axis].max(point[axis]);
                }
            }
            if let Some((_, style)) = visible_text_path(node, None) {
                let size = text_font_size(&style) / PX_PER_POINT;
                lower[0] -= size / 2.0;
                upper[0] += size / 2.0;
                lower[1] -= size;
                upper[1] += size / 3.0;
            }
            let width = upper[0] - lower[0];
            let height = upper[1] - lower[1];
            if width > MAX_POINTS || height > MAX_POINTS {
                return None;
            }
            let base = [
                lower[0] - (0.75 - width).max(0.0) / 2.0,
                lower[1] - (0.75 - height).max(0.0) / 2.0,
            ];
            let local = |point: [f64; 2]| [point[0] - base[0], point[1] - base[1]];
            return Some(Self {
                position: base,
                size: [width.max(0.75), height.max(0.75)],
                line: Some([local(from), local(to)]),
                controls: controls.map(|points| points.map(local)),
            });
        }
        let [sx, sy] = coordinates.scale;
        let x = style.length("left", sx, 0.0)? + style.length("margin-left", sx, 0.0)?;
        let y = style.length("top", sy, 0.0)? + style.length("margin-top", sy, 0.0)?;
        let position = coordinates.rebase([x, y])?;
        let size = [
            style.length("width", sx, 0.0)?,
            style.length("height", sy, 0.0)?,
        ];
        size.iter().all(|value| *value > 0.0).then_some(Self {
            position,
            size,
            line: None,
            controls: None,
        })
    }

    fn anchor<'a>(&self, node: Xml<'a>, style: &Style<'a>) -> Option<Anchor<'a>> {
        let mut x_reference = style.get("mso-position-horizontal-relative");
        let mut y_reference = style.get("mso-position-vertical-relative");
        let wrap = node
            .children()
            .find(|node| node.has_tag_name((WORD, "wrap")));
        x_reference = x_reference.or_else(|| wrap.and_then(|wrap| wrap.attribute("anchorx")));
        y_reference = y_reference.or_else(|| wrap.and_then(|wrap| wrap.attribute("anchory")));
        let positioned = self.line.is_some()
            || style.get("position") == Some("absolute")
            || x_reference.is_some()
            || y_reference.is_some()
            || style.position(true).is_some()
            || style.position(false).is_some()
            || self.position != [0.0; 2];
        if !positioned {
            return None;
        }
        let x_reference = match x_reference {
            Some("page" | "margin" | "character") => x_reference.unwrap(),
            Some("text") | None => "column",
            Some(other) => other,
        };
        let y_reference = match y_reference {
            Some("page" | "margin" | "line") => y_reference.unwrap(),
            Some("text") | None => "paragraph",
            Some(other) => other,
        };
        let z = style
            .get("z-index")
            .and_then(|value| value.parse().ok())
            .unwrap_or(1);
        let in_cell = !is_off(node.attribute((OFFICE, "allowincell")));
        Some(Anchor::legacy(
            (x_reference, style.position(true), self.position[0]),
            (y_reference, style.position(false), self.position[1]),
            z,
            in_cell,
        ))
    }

    fn pixels(&self) -> (f64, f64) {
        (self.size[0] * PX_PER_POINT, self.size[1] * PX_PER_POINT)
    }
}

fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "t" | "1" | "on"
        )
    })
}

fn shape_path(node: Xml<'_>) -> Option<&str> {
    child(node, "path")
        .and_then(|path| path.attribute("v"))
        .or_else(|| node.attribute("path"))
}

struct TextPath<'a> {
    node: Xml<'a>,
    template: Option<Xml<'a>>,
}

impl<'a> TextPath<'a> {
    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.node
            .attribute(name)
            .or_else(|| self.template.and_then(|path| path.attribute(name)))
    }
}

fn visible_text_path<'a>(
    node: Xml<'a>,
    template: Option<Xml<'a>>,
) -> Option<(TextPath<'a>, Style<'a>)> {
    let text_path = TextPath {
        node: child(node, "textpath")?,
        template: template.and_then(|node| child(node, "textpath")),
    };
    let path_allowed = |node| child(node, "path").and_then(|path| path.attribute("textpathok"));
    let allowed = path_allowed(node).or_else(|| template.and_then(path_allowed));
    if !is_on(text_path.attribute("on"))
        || !is_on(allowed)
        || text_path.node.attribute("string").is_none_or(str::is_empty)
    {
        return None;
    }
    let mut style = text_path.template.map(Style::read).unwrap_or_default();
    style.0.extend(Style::read(text_path.node).0);
    (!is_hidden(text_path.node, &style) && !is_on(text_path.attribute("hidden")))
        .then_some((text_path, style))
}

fn arc_geometry(node: Xml<'_>, width: f64, height: f64) -> Option<String> {
    let angle = |name, default| node.attribute(name).map_or(Some(default), number);
    let start = angle("startangle", 0.0)?;
    let end = angle("endangle", 90.0)?;
    let sweep = (end - start).rem_euclid(360.0);
    let [rx, ry] = [width / 2.0, height / 2.0];
    let point = |degrees: f64| {
        let (x, y) = degrees.rem_euclid(360.0).to_radians().sin_cos();
        (rx * (1.0 + x), ry * (1.0 - y))
    };
    let (x, y) = point(start);
    let mut path = format!("M{x:.6} {y:.6}");
    if sweep == 0.0 && start != end {
        let (opposite_x, opposite_y) = point(start + 180.0);
        write!(path, "A{rx:.6} {ry:.6} 0 0 1 {opposite_x:.6} {opposite_y:.6}A{rx:.6} {ry:.6} 0 0 1 {x:.6} {y:.6}").ok()?;
    } else if sweep != 0.0 {
        let (x, y) = point(end);
        let large = u8::from(sweep > 180.0);
        write!(path, "A{rx:.6} {ry:.6} 0 {large} 1 {x:.6} {y:.6}").ok()?;
    }
    Some(path)
}

fn line_geometry(bounds: &ShapeBox) -> Option<(String, Option<f64>)> {
    let [a, b] = bounds
        .line?
        .map(|point| point.map(|value| value * PX_PER_POINT));
    let [x, y] = a;
    let [end_x, end_y] = b;
    let mut path = format!("M{x:.6} {y:.6}");
    let distance = |from: [f64; 2], to: [f64; 2]| (from[0] - to[0]).hypot(from[1] - to[1]);
    let length = if let Some([c, d]) = bounds
        .controls
        .map(|points| points.map(|point| point.map(|value| value * PX_PER_POINT)))
    {
        write!(
            path,
            "C{:.6} {:.6} {:.6} {:.6} {end_x:.6} {end_y:.6}",
            c[0], c[1], d[0], d[1]
        )
        .ok()?;
        let point = |t: f64| {
            let s = 1.0 - t;
            std::array::from_fn(|axis| {
                s.powi(3) * a[axis]
                    + 3.0 * s.powi(2) * t * c[axis]
                    + 3.0 * s * t.powi(2) * d[axis]
                    + t.powi(3) * b[axis]
            })
        };
        (0..32)
            .map(|step| {
                distance(
                    point(f64::from(step) / 32.0),
                    point(f64::from(step + 1) / 32.0),
                )
            })
            .sum()
    } else {
        write!(path, "L{end_x:.6} {end_y:.6}").ok()?;
        distance(a, b)
    };
    Some((path, (length > 0.0).then_some(length)))
}

fn shorthand_size_and_family<'a>(style: &Style<'a>) -> Option<(f64, &'a str)> {
    let shorthand = style.get("font")?;
    let token = shorthand
        .split_ascii_whitespace()
        .find(|token| token.ends_with("pt") || token.ends_with("px"))?;
    let size = length(token, 1.0)?;
    let family = shorthand.split_once(token)?.1.trim();
    Some((size, family))
}

fn text_font_size(style: &Style<'_>) -> f64 {
    style
        .get("font-size")
        .and_then(|value| length(value, 1.0))
        .or_else(|| shorthand_size_and_family(style).map(|value| value.0))
        .filter(|size| (0.5..=512.0).contains(size))
        .unwrap_or(12.0)
        * PX_PER_POINT
}

fn write_text_path(
    out: &mut String,
    text_path: TextPath<'_>,
    style: &Style<'_>,
    fill: &str,
    id: usize,
    path: &str,
    length: Option<f64>,
) -> Result<bool, BoxError> {
    let text = text_path.node.attribute("string").unwrap_or_default();
    if text.len() > 8192
        || text.contains(['\r', '\n'])
        || ["fitshape", "xscale"]
            .iter()
            .any(|attr| is_on(text_path.attribute(attr)))
        || [
            "v-rotate-letters",
            "v-same-letter-heights",
            "v-text-reverse",
        ]
        .iter()
        .any(|key| is_on(style.get(key)))
    {
        return Ok(false);
    }
    let fit = is_on(text_path.attribute("fitpath"));
    if fit && length.is_none() {
        return Ok(false);
    }
    let family = style
        .get("font-family")
        .or_else(|| shorthand_size_and_family(style).map(|value| value.1))
        .filter(|family| !family.is_empty() && family.len() <= 256)
        .unwrap_or("serif");
    let (offset, anchor) = match style.get("v-text-align") {
        Some("center") if !fit => ("50%", "middle"),
        Some("right") if !fit => ("100%", "end"),
        _ => ("0%", "start"),
    };
    let size = text_font_size(style);
    write!(
        out,
        r#"<defs><path id="word-vml-text-{id}" d="{path}"/></defs><text fill="{fill}" font-size="{size:.6}" font-family=""#
    )?;
    esc(family.trim_matches(['\'', '"']), out);
    out.push('"');
    if let Some(
        weight @ ("bold" | "bolder" | "100" | "200" | "300" | "400" | "500" | "600" | "700" | "800"
        | "900"),
    ) = style.get("font-weight")
    {
        write!(out, r#" font-weight="{weight}""#)?;
    }
    if let Some(font_style @ ("italic" | "oblique")) = style.get("font-style") {
        write!(out, r#" font-style="{font_style}""#)?;
    }
    if let Some(length) = length.filter(|_| fit) {
        write!(
            out,
            r#" textLength="{length:.6}" lengthAdjust="spacingAndGlyphs""#
        )?;
    }
    write!(
        out,
        r##" text-anchor="{anchor}"><textPath href="#word-vml-text-{id}" startOffset="{offset}">"##
    )?;
    esc(text, out);
    out.push_str("</textPath></text>");
    Ok(true)
}

fn wrap<'a>(node: Xml<'a>, style: &Style<'_>) -> Option<Wrap<'a>> {
    let child = node
        .children()
        .find(|node| node.has_tag_name((WORD, "wrap")))?;
    let kind = child.attribute("type").unwrap_or("square");
    if !matches!(kind, "square" | "tight" | "through" | "topAndBottom") {
        return None;
    }
    let distances = ["left", "top", "right", "bottom"].map(|side| {
        style
            .length(&format!("mso-wrap-distance-{side}"), 1.0, 0.0)
            .unwrap_or(0.0)
            .max(0.0)
    });
    Some(Wrap {
        top_and_bottom: kind == "topAndBottom",
        side: child.attribute("side"),
        distances,
        contour: None,
    })
}

fn color(value: &str) -> Option<String> {
    let token = value.split_ascii_whitespace().next()?;
    if let Some(hex) = token.strip_prefix('#') {
        return (matches!(hex.len(), 3 | 6) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| token.to_owned());
    }
    match token.to_ascii_lowercase().as_str() {
        color @ ("black" | "white" | "red" | "green" | "blue" | "yellow" | "gray" | "grey"
        | "silver" | "orange" | "purple" | "teal" | "maroon" | "navy" | "olive"
        | "lime" | "aqua" | "fuchsia" | "transparent" | "none") => Some(color.to_owned()),
        _ => None,
    }
}

fn paint(node: Xml<'_>, name: &str, default: &str) -> String {
    let on = if name == "fill" { "filled" } else { "stroked" };
    let part = child(node, name);
    if is_off(node.attribute(on)) || is_off(part.and_then(|part| part.attribute("on"))) {
        return "none".into();
    }
    part.and_then(|part| part.attribute("color"))
        .or_else(|| {
            node.attribute(if name == "fill" {
                "fillcolor"
            } else {
                "strokecolor"
            })
        })
        .and_then(color)
        .unwrap_or_else(|| default.into())
}

fn stroke_weight(node: Xml<'_>) -> f64 {
    node.attribute("strokeweight")
        .and_then(|value| length(value, 1.0))
        .filter(|value| (0.0..=256.0).contains(value))
        .unwrap_or(0.75)
        * PX_PER_POINT
}

fn fraction(value: &str) -> Option<f64> {
    let value = value.trim();
    let result = if let Some(integer) = value.strip_suffix('f') {
        number(integer)? / 65_536.0
    } else if let Some(percent) = value.strip_suffix('%') {
        number(percent)? / 100.0
    } else {
        number(value)?
    };
    (0.0..=1.0).contains(&result).then_some(result)
}

fn crop(image: Xml<'_>) -> Option<[u32; 4]> {
    let mut result = [0; 4];
    for (i, attr) in ["cropleft", "croptop", "cropright", "cropbottom"]
        .into_iter()
        .enumerate()
    {
        let value = image.attribute(attr).map_or(Some(0.0), fraction)?;
        result[i] = (100_000.0 * value).round() as u32;
    }
    Some(result)
}

fn stroke_style(node: Xml<'_>, weight: f64) -> String {
    let dash = child(node, "stroke").and_then(|stroke| stroke.attribute("dashstyle"));
    let ratios: &[f64] = match dash {
        Some("dot" | "shortdot") => &[1.0, 2.0],
        Some("dash" | "shortdash") => &[4.0, 2.0],
        Some("longdash") => &[8.0, 3.0],
        Some("dashdot" | "shortdashdot") => &[4.0, 2.0, 1.0, 2.0],
        Some("longdashdot") => &[8.0, 3.0, 1.0, 3.0],
        Some("longdashdotdot" | "shortdashdotdot") => &[8.0, 3.0, 1.0, 3.0, 1.0, 3.0],
        _ => return String::new(),
    };
    let scaled = ratios
        .iter()
        .map(|ratio| format!("{:.3}", ratio * weight))
        .collect::<Vec<_>>();
    format!(r#" stroke-dasharray="{}""#, scaled.join(" "))
}

fn arrow(
    out: &mut String,
    end: [f64; 2],
    start: [f64; 2],
    color: &str,
    kind: &str,
    width: f64,
) -> Result<(), BoxError> {
    if !matches!(kind, "block" | "classic" | "open" | "diamond" | "oval") {
        return Ok(());
    }
    let [dx, dy] = [end[0] - start[0], end[1] - start[1]];
    let magnitude = dx.hypot(dy);
    if magnitude <= f64::EPSILON {
        return Ok(());
    }
    let depth = (width * 4.0).max(4.0).min(magnitude);
    let [ux, uy] = [dx / magnitude, dy / magnitude];
    let [x, y] = end;
    let [bx, by] = [x - depth * ux, y - depth * uy];
    let half = depth * 0.38;
    if kind == "oval" {
        write!(
            out,
            r#"<circle cx="{}" cy="{}" r="{half}" fill="{color}"/>"#,
            x - half * ux,
            y - half * uy
        )?;
    } else {
        let p1 = format!("{},{}", bx - half * uy, by + half * ux);
        let p2 = format!("{},{}", bx + half * uy, by - half * ux);
        if kind == "open" {
            write!(
                out,
                r#"<polyline points="{p1} {x},{y} {p2}" fill="none" stroke="{color}" stroke-width="{width}"/>"#
            )?;
        } else {
            let tail = if kind == "diamond" {
                format!(" {},{}", bx - depth * ux, by - depth * uy)
            } else if kind == "classic" {
                format!(" {},{}", x - depth * 0.7 * ux, y - depth * 0.7 * uy)
            } else {
                String::new()
            };
            write!(
                out,
                r#"<polygon points="{x},{y} {p1}{tail} {p2}" fill="{color}"/>"#
            )?;
        }
    }
    Ok(())
}

impl<'a> Renderer<'a, '_, '_> {
    fn local_shape_type(&mut self, node: Xml<'a>) -> Option<Xml<'a>> {
        let id = node.attribute("type")?.strip_prefix('#')?;
        if id.is_empty() || id.len() > 256 || id.chars().any(char::is_whitespace) {
            return None;
        }
        for parent in node.ancestors().skip(1).take_while(|node| {
            node.has_tag_name((VML, "group"))
                || node.has_tag_name("pict")
                || node.has_tag_name("object")
        }) {
            let templates = self.vml_templates.entry(parent.id()).or_insert_with(|| {
                let mut types = HashMap::new();
                for template in parent
                    .children()
                    .filter(|node| node.has_tag_name((VML, "shapetype")))
                {
                    if let Some(id) = template.attribute("id").filter(|id| id.len() <= 256) {
                        types
                            .entry(id)
                            .and_modify(|duplicate| *duplicate = None)
                            .or_insert(Some(template));
                    }
                }
                types
            });
            if let Some(template) = templates.get(id) {
                return *template;
            }
        }
        None
    }

    pub(super) fn legacy_drawing(&mut self, pict: Xml<'a>) -> Result<bool, BoxError> {
        let mut complete = true;
        let mut found = false;
        for node in pict.children().filter(|node| shape(*node)) {
            crate::cancellation::checkpoint()?;
            found = true;
            let style = Style::read(node);
            if is_hidden(node, &style) {
                continue;
            }
            let Some(bounds) = ShapeBox::read(node, &style, Coordinates::POINTS) else {
                complete = false;
                continue;
            };
            let drawing = if let Some(drawing) = self.drawing_cache.get(&node.id()) {
                drawing.clone()
            } else {
                let (width, height) = bounds.pixels();
                let mut svg = format!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.6}" height="{height:.6}" viewBox="0 0 {width:.6} {height:.6}">"#
                );
                let mut count = 0;
                let rendered =
                    self.paint_legacy_shape(&mut svg, node, &style, &bounds, 0, &mut count)?;
                svg.push_str("</svg>");
                let drawing = if rendered && svg.len() <= MAX_OUTPUT {
                    WordDrawing::Rendered {
                        svg,
                        width_emu: (bounds.size[0] * 12_700.0).round().max(1.0) as u32,
                        height_emu: (bounds.size[1] * 12_700.0).round().max(1.0) as u32,
                    }
                } else {
                    WordDrawing::Unsupported
                };
                self.cache_drawing(node.id(), drawing)
            };
            let WordDrawing::Rendered {
                svg,
                width_emu,
                height_emu,
            } = &*drawing
            else {
                complete = false;
                continue;
            };
            if let Some(anchor) = bounds.anchor(node, &style) {
                complete &= self.anchored_drawing(
                    anchor,
                    wrap(node, &style),
                    svg,
                    bounds.size[0],
                    bounds.size[1],
                    "",
                )?;
            } else {
                complete &= self.inline_drawing(svg, *width_emu, *height_emu, "")?;
            }
        }
        Ok(found && complete)
    }

    fn paint_legacy_shape(
        &mut self,
        out: &mut String,
        node: Xml<'a>,
        style: &Style<'_>,
        bounds: &ShapeBox,
        depth: usize,
        count: &mut usize,
    ) -> Result<bool, BoxError> {
        *count += 1;
        if depth > 32 || *count > MAX_DRAWINGS || out.len() > MAX_OUTPUT {
            return Ok(false);
        }
        crate::cancellation::checkpoint()?;
        if is_hidden(node, style) {
            return Ok(true);
        }
        let (width, height) = bounds.pixels();
        let rotation = style
            .get("rotation")
            .and_then(number)
            .map_or(0.0, |value| value.rem_euclid(360.0));
        let (flip_x, flip_y) = style.get("flip").map_or((1, 1), |value| {
            (
                if value.contains('x') { -1 } else { 1 },
                if value.contains('y') { -1 } else { 1 },
            )
        });
        out.push_str(r#"<g data-docredock-kind="word-vml""#);
        if rotation != 0.0 || (flip_x, flip_y) != (1, 1) {
            let center_x = width / 2.0;
            let center_y = height / 2.0;
            write!(
                out,
                r#" transform="translate({center_x} {center_y}) rotate({rotation}) scale({flip_x} {flip_y}) translate({} {})""#,
                -center_x, -center_y
            )?;
        }
        out.push('>');
        if node.has_tag_name((VML, "group")) {
            let Some(coordinates) = Coordinates::for_shape(node, None, bounds.size) else {
                return Ok(false);
            };
            for shape_node in node.children().filter(|node| shape(*node)) {
                let properties = Style::read(shape_node);
                if is_hidden(shape_node, &properties) {
                    continue;
                }
                let Some(frame) = ShapeBox::read(shape_node, &properties, coordinates) else {
                    return Ok(false);
                };
                let [x, y] = frame.position.map(|value| value * PX_PER_POINT);
                write!(out, r#"<g transform="translate({x:.6} {y:.6})">"#)?;
                if !self.paint_legacy_shape(
                    out,
                    shape_node,
                    &properties,
                    &frame,
                    depth + 1,
                    count,
                )? {
                    return Ok(false);
                }
                out.push_str("</g>");
            }
        } else if !self.paint_legacy_primitive(out, node, style, bounds, *count)? {
            return Ok(false);
        }
        out.push_str("</g>");
        Ok(true)
    }

    fn paint_legacy_primitive(
        &mut self,
        out: &mut String,
        node: Xml<'a>,
        style: &Style<'_>,
        bounds: &ShapeBox,
        shape_id: usize,
    ) -> Result<bool, BoxError> {
        let (width, height) = bounds.pixels();
        let fill = paint(node, "fill", "white");
        let stroke = paint(node, "stroke", "black");
        let weight = stroke_weight(node);
        let dash = stroke_style(node, weight);
        let appearance =
            format!(r#"fill="{fill}" stroke="{stroke}" stroke-width="{weight:.3}"{dash}"#);
        let template = self.local_shape_type(node);
        if let Some((text_path, text_style)) = visible_text_path(node, template) {
            let geometry = if bounds.line.is_some() {
                line_geometry(bounds)
            } else if node.has_tag_name((VML, "arc")) {
                arc_geometry(node, width, height).map(|path| (path, None))
            } else {
                shape_path(node)
                    .or_else(|| template.and_then(shape_path))
                    .and_then(|path| freeform::geometry(node, template, bounds.size, path))
                    .filter(|path| {
                        path.bytes().filter(|ch| matches!(ch, b'M' | b'm')).count() == 1
                            && !path.contains('Z')
                    })
                    .map(|path| (path, None))
            };
            let Some((path, path_length)) = geometry else {
                return Ok(false);
            };
            return write_text_path(
                out,
                text_path,
                &text_style,
                &fill,
                shape_id,
                &path,
                path_length,
            );
        }
        if bounds.controls.is_some() {
            if let Some((path, _)) = line_geometry(bounds) {
                write!(
                    out,
                    r#"<path d="{path}" fill="none" stroke="{stroke}" stroke-width="{weight:.3}"{dash}/>"#
                )?;
            }
        } else if let Some([from, to]) = bounds.line {
            if stroke != "none" {
                let [a, b] = from.map(|value| value * PX_PER_POINT);
                let [x, y] = to.map(|value| value * PX_PER_POINT);
                write!(
                    out,
                    r#"<line x1="{a}" y1="{b}" x2="{x}" y2="{y}" {appearance}/>"#
                )?;
                if let Some(part) = child(node, "stroke") {
                    for (attribute, end, start) in
                        [("startarrow", [a, b], [x, y]), ("endarrow", [x, y], [a, b])]
                    {
                        if let Some(kind) = part.attribute(attribute) {
                            arrow(out, end, start, &stroke, kind, weight)?;
                        }
                    }
                }
            }
        } else if let Some(image) = child(node, "imagedata") {
            let relationship = REL
                .iter()
                .find_map(|ns| image.attribute((*ns, "id")))
                .or_else(|| image.attribute((OFFICE, "relid")))
                .filter(|id| !id.is_empty() && id.len() <= 256 && image.attribute("src").is_none());
            let (Some(relationship), Some(crop)) = (relationship, crop(image)) else {
                return Ok(false);
            };
            let Some(Asset::Picture(bytes)) = (self.assets)(AssetRequest::Picture {
                relationship,
                owner: None,
            })?
            else {
                return Ok(false);
            };
            if !legacy_word_picture(out, &bytes, (width, height), crop)? {
                return Ok(false);
            }
        } else {
            let kind = node.tag_name().name();
            match kind {
                "arc" => {
                    let Some(path) = arc_geometry(node, width, height) else {
                        return Ok(false);
                    };
                    let fill = paint(
                        node,
                        "fill",
                        if is_on(node.attribute("filled")) {
                            "white"
                        } else {
                            "none"
                        },
                    );
                    write!(
                        out,
                        r#"<path d="{path}" fill="{fill}" stroke="{stroke}" stroke-width="{weight:.3}"{dash}/>"#
                    )?;
                }
                "oval" => write!(
                    out,
                    r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" {appearance}/>"#,
                    width / 2.0,
                    height / 2.0,
                    width / 2.0,
                    height / 2.0
                )?,
                "rect" | "roundrect" | "shape" => {
                    let path = shape_path(node).or_else(|| template.and_then(shape_path));
                    if let Some(path) = path {
                        if !freeform::write(out, node, template, bounds.size, path, &appearance)? {
                            return Ok(false);
                        }
                    } else {
                        if kind == "shape"
                            && child(node, "textbox").is_none()
                            && !matches!(
                                node.attribute("type"),
                                Some("#_x0000_t1" | "#_x0000_t202")
                            )
                        {
                            return Ok(false);
                        }
                        let radius = if kind == "roundrect" {
                            (node.attribute("arcsize").and_then(fraction).unwrap_or(0.2)
                                * width.min(height)
                                / 2.0)
                                .max(0.0)
                        } else {
                            0.0
                        };
                        write!(
                            out,
                            r#"<rect width="{width:.6}" height="{height:.6}" rx="{radius:.6}" {appearance}/>"#
                        )?;
                    }
                }
                _ => return Ok(false),
            }
        }
        if let Some(box_node) =
            child(node, "textbox").filter(|node| !is_hidden(*node, &Style::read(*node)))
        {
            if let Some(textbox) = w(box_node, "txbxContent") {
                let mut insets = [2.88, 1.44, 2.88, 1.44];
                if let Some(value) = box_node.attribute("inset") {
                    for (inset, token) in insets.iter_mut().zip(value.split(',')) {
                        if let Some(value) = length(token, 1.0).filter(|value| *value >= 0.0) {
                            *inset = value;
                        }
                    }
                }
                let insets = insets.map(|value| (value * 12_700.0).round() as i64);
                let anchor = match style.get("v-text-anchor") {
                    Some("middle" | "center") => Some("ctr"),
                    Some("bottom") => Some("b"),
                    _ => None,
                };
                let mut runs = HashMap::new();
                let mut blocks = Vec::new();
                collect_blocks(textbox, 0, &mut blocks)?;
                for (paragraph, _) in blocks
                    .into_iter()
                    .filter(|(node, _)| node.has_tag_name("p"))
                {
                    let styles = self.paragraph_styles(paragraph)?;
                    self.textbox_runs(paragraph, &styles, &mut runs, 0)?;
                }
                legacy_word_textbox(out, textbox, (width, height), insets, anchor, &runs)?;
            }
        }
        Ok(true)
    }
}

#[path = "vml/formulas.rs"]
mod formulas;
#[path = "vml/freeform.rs"]
mod freeform;

#[cfg(test)]
mod tests {
    use super::super::{render_word_layout, render_word_layout_with_pictures};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Cursor;

    fn document(body: &str) -> String {
        format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
         xmlns:v="urn:schemas-microsoft-com:vml" xmlns:w10="urn:schemas-microsoft-com:office:word"
         xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:ext="urn:ext"
         xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>{body}</w:body></w:document>"#
        )
    }

    #[test]
    fn arc_and_single_baseline_wordart_render_without_active_markup() {
        let xml = document(
            r#"<w:p><w:r><w:pict>
          <v:arc style="width:30pt;height:15pt" startangle="270" endangle="90" strokecolor="blue"/>
          <v:curve from="10pt,20pt" to="80pt,20pt" control1="30pt,35pt" control2="65pt,35pt" fillcolor="red">
            <v:path textpathok="t"/><v:textpath on="t" fitpath="t" string="Safe &lt;text&gt;" style="font:normal 12pt Arial"/>
          </v:curve>
          <v:line from="5pt,20pt" to="70pt,20pt" strokecolor="green">
            <v:path textpathok="t"/><v:textpath on="t" string="SECRET" style="display:none"/>
          </v:line>
          <v:line from="5pt,20pt" to="70pt,20pt">
            <v:path textpathok="t"/><v:textpath on="t" fitshape="t" string="UNSUPPORTED_WARP"/>
          </v:line>
        </w:pict></w:r></w:p>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let drawings = svgs(&html);
        assert_eq!(drawings.len(), 3, "{html}");
        assert!(drawings.iter().any(|drawing| drawing.contains(r#"d="M0.000000 10.000000A20.000000 10.000000 0 0 1 40.000000 10.000000" fill="none" stroke="blue""#)));
        let wordart = drawings
            .iter()
            .find(|drawing| drawing.contains("<textPath"))
            .unwrap();
        assert!(
            wordart.contains("Safe &lt;text&gt;</textPath>")
                && wordart.contains("lengthAdjust=\"spacingAndGlyphs\"")
        );
        assert!(wordart.contains(r#"font-size="16.000000" font-family="Arial""#));
        assert!(drawings.iter().any(|drawing| drawing.contains("<line ")));
        assert!(!drawings.iter().any(|drawing| drawing.contains("SECRET")));
        assert!(html.contains("[Word drawing]") && !html.contains("UNSUPPORTED_WARP"));
        for drawing in drawings {
            roxmltree::Document::parse(&drawing).unwrap();
        }
    }

    #[test]
    fn square_wrap_carries_to_the_next_paragraph_and_stays_in_its_cell() {
        let first = r#"<w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr><w:r><w:pict>
            <v:rect style="position:absolute;width:32pt;height:25pt"><w10:wrap type="square" side="right"/></v:rect>
            </w:pict><w:t>First</w:t></w:r></w:p>"#;
        let second = r#"<w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr><w:r><w:t>WW WWW</w:t></w:r></w:p>"#;
        let last = r#"<w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr><w:r><w:t>Last</w:t></w:r></w:p>"#;
        let section = r#"<w:sectPr><w:pgSz w:w="1320" w:h="900"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>"#;
        let body = format!("{first}{second}{last}{section}");
        let html = render_word_layout(&document(&body), None).unwrap();
        let pages: Vec<_> = html.split("<div class=\"wl-page\"").skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("WW WWW") && pages[1].contains("Last"));
        let no_wrap = body.replace(r#"<w10:wrap type="square" side="right"/>"#, "");
        let html = render_word_layout(&document(&no_wrap), None).unwrap();
        assert_eq!(html.matches("<div class=\"wl-page\"").count(), 1);

        let body = format!(
            r#"<w:tbl><w:tblGrid><w:gridCol w:w="1320"/></w:tblGrid><w:tr><w:tc>{first}{second}</w:tc></w:tr></w:tbl>{last}{section}"#
        );
        let html = render_word_layout(&document(&body), None).unwrap();
        assert!(
            html.contains("wl-anchor-origin wl-cell-origin")
                && html.contains("float:left;width:32.000000pt")
        );
        assert_eq!(html.matches("<div class=\"wl-page\"").count(), 2, "{html}");
    }

    #[test]
    fn wordart_inherits_template_text_path_styles_unless_the_instance_overrides_them() {
        let xml = document(
            r##"<w:p><w:r><w:pict>
                <v:shapetype id="T" path="m0,10800l21600,10800e">
                    <v:path textpathok="t"/>
                    <v:textpath on="t" style="visibility:hidden;font-family:Arial;font-weight:bold;font-size:16pt"/>
                </v:shapetype>
                <v:shape type="#T" style="width:80pt;height:20pt" strokecolor="green">
                    <v:textpath string="INHERITED_HIDDEN"/>
                </v:shape>
                <v:shape type="#T" style="width:80pt;height:20pt" fillcolor="black">
                    <v:textpath string="Visible sibling" style="visibility:visible;font-size:12pt"/>
                </v:shape>
                <v:shape type="#T" style="width:80pt;height:20pt" strokecolor="blue">
                    <v:textpath string="EXPLICIT_HIDDEN" style="visibility:visible;display:none"/>
                </v:shape>
            </w:pict></w:r></w:p>"##,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let drawings = svgs(&html);
        assert_eq!(drawings.len(), 3, "{html}");
        assert!(drawings.iter().any(|svg| svg.contains("stroke=\"green\"")));
        assert!(drawings.iter().any(|svg| svg.contains("stroke=\"blue\"")));
        let visible = drawings
            .iter()
            .find(|svg| svg.contains("Visible sibling"))
            .unwrap();
        assert!(visible.contains(r#"font-size="16.000000" font-family="Arial" font-weight="bold""#));
        assert!(drawings
            .iter()
            .all(|svg| !svg.contains("INHERITED_HIDDEN") && !svg.contains("EXPLICIT_HIDDEN")));
    }

    fn svgs(html: &str) -> Vec<String> {
        html.split("data:image/svg+xml;base64,")
            .skip(1)
            .map(|part| {
                String::from_utf8(STANDARD.decode(part.split('"').next().unwrap()).unwrap())
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn nested_legacy_group_preserves_scaling_connectors_and_visible_text() {
        let xml = document(
            r##"<w:p><w:r><mc:AlternateContent><mc:Choice Requires="ext"><w:t>UNSUPPORTED_CHOICE</w:t></mc:Choice>
         <mc:Fallback><w:pict><v:group coordsize="200 100" coordorigin="10,20"
           style="width:100pt;height:40pt;position:absolute;margin-left:0.5in;margin-top:3pt">
          <v:roundrect arcsize="20%" style="left:30;top:30;width:80;height:50" fillcolor="#51B662">
           <v:textbox inset="1pt,2pt,3pt,4pt"><w:txbxContent><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Visible &amp; safe</w:t></w:r>
           <w:del><w:r><w:t>DELETED</w:t></w:r></w:del>
           <w:r><w:rPr><w:vanish/></w:rPr><w:t>HIDDEN</w:t></w:r></w:p></w:txbxContent></v:textbox>
          </v:roundrect>
          <v:rect style="left:120;top:60;width:20;height:10" fillcolor="#DA7711">
           <v:textbox style="display:none"><w:txbxContent><w:p><w:r><w:t>SUPPRESSED_BOX_CONTENT</w:t></w:r></w:p></w:txbxContent></v:textbox>
          </v:rect>
          <v:line from="110,55" to="180,75" strokecolor="#114488"><v:stroke dashstyle="dash" endarrow="classic"/></v:line>
          <v:shapetype id="diamond" coordsize="200,200" adj="100" path="m@0,0l200,@1,@0,200,0,@1xe">
            <v:formulas><v:f eqn="val #0"/><v:f eqn="sum height 0 @0"/></v:formulas>
          </v:shapetype>
          <v:shape type="#diamond" adj="120" style="left:135;top:20;width:40;height:35"/>
          <v:rect style="left:20;top:95;width:10;height:10;visibility:HIDDEN !important" fillcolor="#995511"/>
         </v:group></w:pict></mc:Fallback></mc:AlternateContent></w:r><w:r><w:t>Body</w:t></w:r></w:p>"##,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let svg = svgs(&html);
        assert_eq!(svg.len(), 1, "{html}");
        assert!(html.contains("left:calc(0pt + 36.000000pt)"));
        assert!(html.contains("margin-top:calc(0pt + 3.000000pt)"));
        let drawing = &svg[0];
        assert!(drawing.contains("Visible &amp; safe") && drawing.contains("font-weight=\"bold\""));
        assert!(drawing.contains("#DA7711"));
        assert!(drawing.contains(r#"transform="translate(13.333333 5.333333)""#));
        assert!(
            drawing.contains("<line")
                && drawing.contains("stroke-dasharray")
                && drawing.contains("<polygon")
        );
        assert!(
            drawing.contains("<path d=\"M16.0000 0.0000 L26.6667 7.4667"),
            "{drawing}"
        );
        for secret in [
            "DELETED",
            "HIDDEN",
            "SUPPRESSED_BOX_CONTENT",
            "995511",
            "UNSUPPORTED_CHOICE",
        ] {
            assert!(!drawing.contains(secret) && !html.contains(secret));
        }
        roxmltree::Document::parse(drawing).unwrap();
    }

    #[test]
    fn legacy_image_resolves_only_a_visible_internal_relationship_and_crops_pixels() {
        let xml = document(
            r#"<w:p><w:r><w:pict><v:shape style="width:30pt;height:20pt">
         <v:imagedata r:id="embedded" cropleft="32768f"/></v:shape></w:pict>
         <w:pict><v:shape style="width:30pt;height:20pt;display:none"><v:imagedata r:id="hidden"/></v:shape></w:pict>
         <w:pict><v:shape style="width:30pt;height:20pt"><v:imagedata r:id="external" src="https://invalid.test/picture"/></v:shape></w:pict>
         </w:r></w:p>"#,
        );
        let pixels = image::RgbaImage::from_fn(2, 1, |x, _| {
            image::Rgba(if x == 0 {
                [100, 0, 0, 255]
            } else {
                [0, 100, 0, 255]
            })
        });
        let mut png = Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut calls = Vec::new();
        let html = render_word_layout_with_pictures(&xml, None, &mut |id| {
            calls.push(id.to_owned());
            Ok(Some(png.get_ref().clone()))
        })
        .unwrap();
        assert_eq!(calls, ["embedded"]);
        assert_eq!(html.matches("[Word drawing]").count(), 1);
        let svg = svgs(&html);
        let data = svg[0]
            .split_once("data:image/png;base64,")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let decoded = image::load_from_memory(&STANDARD.decode(data).unwrap())
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.dimensions(), (1, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 100, 0, 255]);
    }

    #[test]
    fn important_visibility_and_display_declarations_keep_their_precedence() {
        let mut body = String::new();
        for (style, label) in [
            (
                "visibility:hidden!important;visibility:visible",
                "HIDDEN_VISIBILITY",
            ),
            ("display:none ! IMPORTANT;display:block", "HIDDEN_DISPLAY"),
            (
                "visibility:visible!important;visibility:hidden!important",
                "HIDDEN_LATER",
            ),
            (
                "visibility:hidden /*comment; :*/ !important;visibility:visible",
                "HIDDEN_COMMENT",
            ),
            ("display:none;display:bad-value", "HIDDEN_BAD_VALUE"),
            (
                "visibility:hidden!important;visibility:visible!important",
                "VISIBLE_IMPORTANT",
            ),
            ("display:none;display:inline", "VISIBLE_LATER"),
        ] {
            body.push_str(&format!(
                r#"<w:p><w:r><w:pict><v:rect style="width:100pt;height:24pt;{style}"><v:textbox>
                <w:txbxContent><w:p><w:r><w:t>{label}</w:t></w:r></w:p></w:txbxContent>
                </v:textbox></v:rect></w:pict></w:r></w:p>"#
            ));
        }
        let html = render_word_layout(&document(&body), None).unwrap();
        let drawings = svgs(&html).join("\n");
        assert_eq!(svgs(&html).len(), 2, "{html}");
        assert!(drawings.contains("VISIBLE_IMPORTANT") && drawings.contains("VISIBLE_LATER"));
        assert!(!drawings.contains("HIDDEN_"));
    }
}
