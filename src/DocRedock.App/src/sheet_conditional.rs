//! A bounded subset of worksheet numeric conditional formatting.

use super::{child, err, in_ns, num, own_text, range_parts, ref_parts, BoxError};

type Xml<'a, 'i> = roxmltree::Node<'a, 'i>;
type Region = (u32, u32, u32, u32);
const MAX_REGIONS: usize = 4096;
const MAX_CHECKS: usize = 8_000_000;

#[derive(Default)]
pub(super) struct Style {
    pub(super) bold: Option<bool>,
    pub(super) italic: Option<bool>,
    pub(super) foreground: Option<String>,
    pub(super) background: Option<String>,
}

#[derive(Default)]
pub(super) struct Selection<'a> {
    pub(super) bold: Option<bool>,
    pub(super) italic: Option<bool>,
    pub(super) foreground: Option<&'a str>,
    pub(super) background: Option<&'a str>,
}

impl Selection<'_> {
    pub(super) fn hides_value(&self, foreground: Option<&str>, background: Option<&str>) -> bool {
        (self.foreground.is_some() || self.background.is_some())
            && self.foreground.or(foreground).unwrap_or("000000")
                == self.background.or(background).unwrap_or("FFFFFF")
    }
}

// A number format or other text effect may suppress the displayed value.
// Preserve that boundary for extension styles too, even if its rule is unsupported.
pub(super) fn reject_hidden_formatting(root: Xml<'_, '_>) -> Result<(), BoxError> {
    if root
        .descendants()
        .filter(|node| node.has_tag_name("dxf"))
        .any(|dxf| dxf.descendants().any(|node| node.has_tag_name("numFmt")))
    {
        return err("differential number formats can hide cell values");
    }
    Ok(())
}

pub(super) fn styles(root: Xml<'_, '_>) -> Vec<Option<Style>> {
    child(&root, "dxfs")
        .into_iter()
        .flat_map(|dxfs| dxfs.children().filter(|node| node.is_element()))
        .map(parse_style)
        .collect()
}

fn parse_style(dxf: Xml<'_, '_>) -> Option<Style> {
    if !in_ns(&dxf) || !dxf.has_tag_name("dxf") {
        return None;
    }
    let mut style = Style::default();
    let mut seen_font = false;
    let mut seen_fill = false;
    for part in dxf.children().filter(|node| node.is_element()) {
        if !in_ns(&part) {
            return None;
        }
        match part.tag_name().name() {
            "font" if !seen_font => {
                seen_font = true;
                for node in part.children().filter(|node| node.is_element()) {
                    if !in_ns(&node) {
                        return None;
                    }
                    match node.tag_name().name() {
                        "b" if style.bold.is_none() => {
                            style.bold = Some(flag(node.attribute("val"), true)?)
                        }
                        "i" if style.italic.is_none() => {
                            style.italic = Some(flag(node.attribute("val"), true)?)
                        }
                        "color" if style.foreground.is_none() => {
                            style.foreground = Some(opaque_color(node)?)
                        }
                        _ => return None,
                    }
                }
            }
            "fill" if !seen_fill => {
                seen_fill = true;
                let mut children = part.children().filter(|node| node.is_element());
                let pattern = children.next()?;
                if !in_ns(&pattern)
                    || !pattern.has_tag_name("patternFill")
                    || children.next().is_some()
                {
                    return None;
                }
                let color = match pattern.attribute("patternType") {
                    Some("solid") => {
                        child(&pattern, "fgColor").or_else(|| child(&pattern, "bgColor"))?
                    }
                    None => child(&pattern, "bgColor").or_else(|| child(&pattern, "fgColor"))?,
                    _ => return None,
                };
                style.background = Some(opaque_color(color)?);
            }
            _ => return None,
        }
    }
    Some(style)
}

fn flag(value: Option<&str>, default: bool) -> Option<bool> {
    match value {
        None => Some(default),
        Some("0" | "false") => Some(false),
        Some("1" | "true") => Some(true),
        _ => None,
    }
}

fn opaque_color(node: Xml<'_, '_>) -> Option<String> {
    let value = node.attribute("rgb")?;
    if node.attributes().len() != 1 {
        return None;
    }
    let rgb = match value.len() {
        6 => value,
        8 if value.get(..2)?.eq_ignore_ascii_case("ff") => value.get(2..)?,
        _ => return None,
    };
    rgb.bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then(|| rgb.to_ascii_uppercase())
}

#[derive(Clone, Copy)]
enum Predicate {
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
    Between,
    NotBetween,
}

impl Predicate {
    fn parse(operator: &str) -> Option<Self> {
        Some(match operator {
            "equal" => Self::Equal,
            "notEqual" => Self::NotEqual,
            "greaterThan" => Self::Greater,
            "greaterThanOrEqual" => Self::GreaterEqual,
            "lessThan" => Self::Less,
            "lessThanOrEqual" => Self::LessEqual,
            "between" => Self::Between,
            "notBetween" => Self::NotBetween,
            _ => return None,
        })
    }

    fn evaluate(self, value: f64, first: f64, second: f64) -> bool {
        match self {
            Self::Equal => value == first,
            Self::NotEqual => value != first,
            Self::Greater => value > first,
            Self::GreaterEqual => value >= first,
            Self::Less => value < first,
            Self::LessEqual => value <= first,
            Self::Between => (first..=second).contains(&value),
            Self::NotBetween => !(first..=second).contains(&value),
        }
    }
}

struct Rule<'a> {
    priority: u32,
    regions: Vec<Region>,
    test: Predicate,
    first: f64,
    second: f64,
    stop: bool,
    style: Option<&'a Style>,
}

#[derive(Default)]
pub(super) struct Rules<'a> {
    rules: Vec<Rule<'a>>,
    regions: usize,
}

impl<'a> Rules<'a> {
    pub(super) fn parse(root: Xml<'_, '_>, styles: &'a [Option<Style>]) -> Result<Self, BoxError> {
        if root.descendants().any(|node| {
            node.has_tag_name("dxf")
                || (node.has_tag_name("cfRule")
                    && node.attribute("dxfId").is_some()
                    && !node.parent().is_some_and(|group| {
                        in_ns(&group)
                            && group.has_tag_name("conditionalFormatting")
                            && group.parent() == Some(root)
                            && in_ns(&node)
                    }))
        }) {
            return err("extended differential formats can hide cell values");
        }
        let mut result = Self::default();
        for group in root
            .children()
            .filter(|node| in_ns(node) && node.has_tag_name("conditionalFormatting"))
        {
            for rule in group
                .children()
                .filter(|node| in_ns(node) && node.has_tag_name("cfRule"))
            {
                let style = rule
                    .attribute("dxfId")
                    .map(|id| {
                        id.parse::<usize>()
                            .ok()
                            .and_then(|id| styles.get(id))
                            .and_then(Option::as_ref)
                            .ok_or("unsupported differential cell style")
                    })
                    .transpose()?;
                let stop = flag(rule.attribute("stopIfTrue"), false).ok_or("invalid stopIfTrue")?;
                if style.is_none() && !stop {
                    continue;
                }
                if rule.attribute("type") != Some("cellIs") {
                    return err(
                        "unsupported conditional rule with differential style or stopIfTrue",
                    );
                }
                let test = rule
                    .attribute("operator")
                    .and_then(Predicate::parse)
                    .ok_or("unsupported conditional cell operator")?;
                let mut formula = rule
                    .children()
                    .filter(|node| in_ns(node) && node.has_tag_name("formula"));
                let mut argument = || {
                    let node = formula.next()?;
                    if node.children().any(|node| node.is_element()) {
                        return None;
                    }
                    let value = own_text(&node);
                    let value = value.trim();
                    num(Some(value.strip_prefix('=').unwrap_or(value)))
                };
                let first =
                    argument().ok_or("conditional comparison requires a finite numeric literal")?;
                let second = if matches!(test, Predicate::Between | Predicate::NotBetween) {
                    argument()
                        .filter(|value| *value >= first)
                        .ok_or("conditional range requires a compatible numeric bound")?
                } else {
                    first
                };
                if formula.next().is_some() {
                    return err("too many conditional comparison inputs");
                }
                let mut regions = Vec::new();
                for reference in group
                    .attribute("sqref")
                    .ok_or("missing conditional range")?
                    .split_ascii_whitespace()
                {
                    if result.regions == MAX_REGIONS {
                        return err("too many conditional formatting ranges");
                    }
                    let region = if reference.contains(':') {
                        range_parts(reference)?
                    } else {
                        let (column, row) = ref_parts(reference)?;
                        (column, row, column, row)
                    };
                    result.regions += 1;
                    regions.push(region);
                }
                if regions.is_empty() {
                    return err("empty conditional formatting range");
                }
                let priority = rule
                    .attribute("priority")
                    .and_then(|id| id.parse::<u32>().ok())
                    .filter(|priority| *priority != 0)
                    .ok_or("invalid conditional rule priority")?;
                result.rules.push(Rule {
                    priority,
                    regions,
                    test,
                    first,
                    second,
                    stop,
                    style,
                });
            }
        }
        result.rules.sort_unstable_by_key(|rule| rule.priority);
        if result
            .rules
            .windows(2)
            .any(|rules| rules[0].priority == rules[1].priority)
        {
            return err("duplicate conditional formatting priority");
        }
        Ok(result)
    }

    pub(super) fn check_budget(&self, cells: usize) -> Result<(), BoxError> {
        if self.regions.saturating_mul(cells) > MAX_CHECKS {
            return err("conditional format evaluation exceeds the work limit");
        }
        Ok(())
    }

    pub(super) fn select(&self, row: u32, col: u32, value: &str) -> Selection<'a> {
        let mut selection = Selection::default();
        if self.rules.is_empty() {
            return selection;
        }
        let Some(value) = num(Some(value)) else {
            return selection;
        };
        for rule in &self.rules {
            if !rule
                .regions
                .iter()
                .any(|&(c1, r1, c2, r2)| (c1..=c2).contains(&col) && (r1..=r2).contains(&row))
                || !rule.test.evaluate(value, rule.first, rule.second)
            {
                continue;
            }
            if let Some(style) = rule.style {
                selection.bold = selection.bold.or(style.bold);
                selection.italic = selection.italic.or(style.italic);
                selection.foreground = selection.foreground.or(style.foreground.as_deref());
                selection.background = selection.background.or(style.background.as_deref());
            }
            if rule.stop {
                break;
            }
        }
        selection
    }
}
