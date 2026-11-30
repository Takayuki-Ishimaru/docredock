use std::fmt::Write;

use crate::model::BoxError;

use super::{
    drawing, escaped, is_element, is_on, length, Paint, Theme, Xml, DRAWING_NS, MAX_SVG_BYTES,
};

const MAX_LINES: usize = 4096;
const DEFAULT_SIZE: f64 = 24.0;

#[derive(Clone)]
struct Run<'a> {
    text: &'a str,
    size: f64,
    color: Paint,
    font: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
}

impl<'a> Run<'a> {
    fn from_text(
        text: &'a str,
        properties: [Option<Xml<'a, '_>>; 3],
        theme: &TextStyle<'_>,
    ) -> Self {
        let attr = |key| {
            properties
                .iter()
                .flatten()
                .find_map(|node| node.attribute(key))
        };
        let size = font_size(attr("sz")).unwrap_or(DEFAULT_SIZE);
        let color = properties
            .iter()
            .flatten()
            .find_map(|node| {
                if drawing(*node, "noFill").is_some() {
                    Some(Paint::None)
                } else {
                    theme.palette.solid_at(*node)
                }
            })
            .or_else(|| theme.color.cloned())
            .unwrap_or_else(|| Paint::solid("242424"));
        let (element, script) = if text.chars().any(is_east_asian) {
            ("ea", "ea")
        } else if text.chars().any(is_complex_script) {
            ("cs", "cs")
        } else {
            ("latin", "lt")
        };
        let font_at = |name| {
            properties
                .iter()
                .flatten()
                .find_map(|node| drawing(*node, name).and_then(|node| node.attribute("typeface")))
        };
        let font = theme
            .palette
            .font(font_at(element), theme.major, script, attr("lang"))
            .or_else(|| {
                theme
                    .palette
                    .font(font_at("latin"), theme.major, "lt", attr("lang"))
            });
        Self {
            text,
            size,
            color,
            font,
            bold: is_on(attr("b")),
            italic: is_on(attr("i")),
            underline: attr("u").is_some_and(|style| style != "none"),
        }
    }

    fn write(&self, out: &mut String) -> std::fmt::Result {
        if matches!(self.color, Paint::None | Paint::Solid { alpha: 0.0, .. }) {
            return Ok(());
        }
        write!(
            out,
            r#"<tspan font-size="{:.3}" {}{}{}{}"#,
            self.size,
            self.color.attributes("fill"),
            if self.bold {
                r#" font-weight="bold""#
            } else {
                ""
            },
            if self.italic {
                r#" font-style="italic""#
            } else {
                ""
            },
            if self.underline {
                r#" text-decoration="underline""#
            } else {
                ""
            },
        )?;
        if let Some(font) = self.font.as_deref() {
            out.push_str(r#" font-family=""#);
            escaped(out, font);
            out.push('"');
        }
        out.push('>');
        escaped(out, self.text);
        out.push_str("</tspan>");
        Ok(())
    }
}

fn is_east_asian(ch: char) -> bool {
    matches!(ch as u32, 0x2e80..=0xa4cf | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef | 0x20000..=0x2fa1f)
}

fn is_complex_script(ch: char) -> bool {
    matches!(ch as u32, 0x0590..=0x08ff | 0x0900..=0x0fff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff)
}

struct TextStyle<'a> {
    palette: &'a Theme,
    major: bool,
    color: Option<&'a Paint>,
}

struct Line<'a> {
    runs: Vec<Run<'a>>,
    line_height: f64,
    baseline: f64,
    margin_left: f64,
    margin_right: f64,
    before: f64,
    after: f64,
    align: &'static str,
}

impl<'a> Line<'a> {
    fn new(properties: Option<Xml<'a, '_>>, fallback: Option<Xml<'a, '_>>, first: bool) -> Self {
        let attr = |key| {
            properties
                .and_then(|node| node.attribute(key))
                .or_else(|| fallback.and_then(|node| node.attribute(key)))
        };
        let margin_left = length(properties, "marL")
            .or_else(|| length(fallback, "marL"))
            .unwrap_or(0.0);
        let margin_right = length(properties, "marR")
            .or_else(|| length(fallback, "marR"))
            .unwrap_or(0.0);
        let indent = if first {
            length(properties, "indent")
                .or_else(|| length(fallback, "indent"))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        Self {
            runs: Vec::new(),
            line_height: 0.0,
            baseline: 0.0,
            margin_left: margin_left + indent,
            margin_right,
            before: 0.0,
            after: 0.0,
            align: match attr("algn") {
                Some("ctr") => "middle",
                Some("r") => "end",
                _ => "start",
            },
        }
    }

    fn finish(
        &mut self,
        properties: Option<Xml<'_, '_>>,
        fallback: Option<Xml<'_, '_>>,
        first: bool,
        last: bool,
    ) {
        let prop = |key| {
            properties
                .and_then(|node| drawing(node, key))
                .or_else(|| fallback.and_then(|node| drawing(node, key)))
        };
        let size = self
            .runs
            .iter()
            .map(|run| run.size)
            .reduce(f64::max)
            .unwrap_or(DEFAULT_SIZE);
        self.baseline = size;
        self.line_height = spacing(prop("lnSpc"), size).unwrap_or(size * 1.2);
        self.before = if first {
            spacing(prop("spcBef"), size).unwrap_or(0.0)
        } else {
            0.0
        };
        self.after = if last {
            spacing(prop("spcAft"), size).unwrap_or(0.0)
        } else {
            0.0
        };
    }
}

fn font_size(value: Option<&str>) -> Option<f64> {
    let hundredths_pt: u32 = value?.parse().ok()?;
    (100..=40_000)
        .contains(&hundredths_pt)
        .then_some(f64::from(hundredths_pt) / 75.0)
}

fn spacing(spacing: Option<Xml<'_, '_>>, size: f64) -> Option<f64> {
    let spacing = spacing?;
    if let Some(points) = drawing(spacing, "spcPts") {
        let value: u32 = points.attribute("val")?.parse().ok()?;
        return Some(f64::from(value.min(400_000)) / 75.0);
    }
    let value: u32 = drawing(spacing, "spcPct")?.attribute("val")?.parse().ok()?;
    Some(size * f64::from(value.min(1_000_000)) / 100_000.0)
}

fn default_run<'a, 'i>(props: Option<Xml<'a, 'i>>) -> Option<Xml<'a, 'i>> {
    props.and_then(|props| drawing(props, "defRPr"))
}

fn lines<'a, 'i>(body: Xml<'a, 'i>, theme: &TextStyle<'_>) -> Result<Vec<Line<'a>>, BoxError> {
    let list = drawing(body, "lstStyle");
    let mut lines = Vec::new();
    for paragraph in body
        .children()
        .filter(|&node| is_element(node, DRAWING_NS, "p"))
    {
        let properties = drawing(paragraph, "pPr");
        let depth = properties
            .and_then(|p| p.attribute("lvl")?.parse::<u8>().ok())
            .unwrap_or(0)
            .min(8);
        let fallback = list
            .and_then(|node| drawing(node, &format!("lvl{}pPr", depth + 1)))
            .or_else(|| list.and_then(|node| drawing(node, "defPPr")));
        let mut line = Line::new(properties, fallback, true);
        let default = default_run(properties);
        let inherited = default_run(fallback);
        let bullet = properties
            .and_then(|node| drawing(node, "buChar"))
            .or_else(|| fallback.and_then(|node| drawing(node, "buChar")))
            .and_then(|node| node.attribute("char"));
        if let Some(bullet) =
            bullet.filter(|_| !properties.is_some_and(|p| drawing(p, "buNone").is_some()))
        {
            line.runs
                .push(Run::from_text(bullet, [None, default, inherited], theme));
            line.runs
                .push(Run::from_text("  ", [None, default, inherited], theme));
        }
        let mut first = true;
        for node in paragraph.children().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "br" if is_element(node, DRAWING_NS, "br") => {
                    line.finish(properties, fallback, first, false);
                    lines.push(line);
                    line = Line::new(properties, fallback, false);
                    first = false;
                }
                "r" | "fld"
                    if node
                        .tag_name()
                        .namespace()
                        .is_some_and(|ns| DRAWING_NS.contains(&ns)) =>
                {
                    if let Some(text) = drawing(node, "t").and_then(|node| node.text()) {
                        line.runs.push(Run::from_text(
                            text,
                            [drawing(node, "rPr"), default, inherited],
                            theme,
                        ));
                    }
                }
                _ => (),
            }
            if lines.len() >= MAX_LINES {
                return Err("PowerPoint text exceeds 4096 visual lines in an object.".into());
            }
        }
        line.finish(properties, fallback, first, true);
        lines.push(line);
        if lines.len() > MAX_LINES {
            return Err("PowerPoint text exceeds 4096 visual lines in an object.".into());
        }
    }
    Ok(lines)
}

pub(super) fn render(
    out: &mut String,
    body: Xml<'_, '_>,
    width: f64,
    height: f64,
    palette: &Theme,
    major: bool,
    color: Option<&Paint>,
) -> Result<(), BoxError> {
    let lines = lines(
        body,
        &TextStyle {
            palette,
            major,
            color,
        },
    )?;
    if !lines.iter().any(|line| !line.runs.is_empty()) {
        return Ok(());
    }
    let props = drawing(body, "bodyPr");
    let lo = length(props, "lIns")
        .unwrap_or(9.6)
        .max(0.0)
        .min(width / 2.0);
    let hi = length(props, "rIns")
        .unwrap_or(9.6)
        .max(0.0)
        .min(width / 2.0);
    let top = length(props, "tIns")
        .unwrap_or(4.8)
        .max(0.0)
        .min(height / 2.0);
    let bottom = length(props, "bIns")
        .unwrap_or(4.8)
        .max(0.0)
        .min(height / 2.0);
    let available = height - top - bottom;
    let used: f64 = lines
        .iter()
        .map(|line| line.before + line.line_height + line.after)
        .sum();
    let remaining = (available - used).max(0.0);
    let mut y = top
        + match props.and_then(|p| p.attribute("anchor")) {
            Some("ctr") => remaining / 2.0,
            Some("b") => remaining,
            _ => 0.0,
        };
    for line in lines {
        y += line.before;
        if !line.runs.is_empty() {
            let left = lo + line.margin_left;
            let right = width - hi - line.margin_right;
            let anchor = line.align;
            let x = match anchor {
                "middle" => (left + right) / 2.0,
                "end" => right,
                _ => left,
            };
            let baseline = y + line.baseline;
            write!(
                out,
                r#"<text x="{x:.3}" y="{baseline:.3}" text-anchor="{anchor}" font-family="sans-serif" xml:space="preserve">"#
            )?;
            for run in line.runs {
                run.write(out)?;
                if out.len() > MAX_SVG_BYTES {
                    return Err("Rendered PowerPoint slide exceeds 16 MiB.".into());
                }
            }
            out.push_str("</text>");
        }
        y += line.line_height + line.after;
    }
    Ok(())
}
