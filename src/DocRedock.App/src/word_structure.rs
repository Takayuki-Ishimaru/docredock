use std::collections::HashMap;

use roxmltree::Node;

use crate::office::{attr, child, is_el, W_NS};

const MAX_LIST_LEVEL: usize = 9;
const VML: &str = "urn:schemas-microsoft-com:vml";
const WPS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
const WP: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
    "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing",
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ParagraphFormat {
    #[default]
    Body,
    Heading(u8),
    List(ListItem),
    Code,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListItem {
    pub level: usize,
    pub number: Option<u32>,
}

#[derive(Default)]
pub(crate) struct StyleFeatures {
    pub properties: ParagraphProperties,
    pub heading: Option<u8>,
    pub code: bool,
    pub list_level: Option<usize>,
}

impl StyleFeatures {
    pub fn read(style: Node<'_, '_>, id: &str) -> Self {
        let name = properties_value(style, "name").unwrap_or(id);
        let heading = heading_style(name).or_else(|| heading_style(id));
        if attr(&style, W_NS, "type") != Some("paragraph") {
            return Self {
                code: code_style(name) || code_style(id),
                ..Self::default()
            };
        }
        Self {
            properties: ParagraphProperties::read(child(&style, W_NS, "pPr")),
            heading,
            code: code_style(name) || code_style(id),
            list_level: named_list_level(name).or_else(|| named_list_level(id)),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ParagraphProperties {
    pub outline: Option<usize>,
    pub number_id: Option<u32>,
    pub number_level: Option<usize>,
}

impl ParagraphProperties {
    pub fn read(properties: Option<Node<'_, '_>>) -> Self {
        let Some(properties) = properties else {
            return Self::default();
        };
        let numbering = child(&properties, W_NS, "numPr");
        Self {
            outline: parse_property(properties, "outlineLvl")
                .filter(|level| *level <= MAX_LIST_LEVEL),
            number_id: numbering.and_then(|node| parse_property(node, "numId")),
            number_level: numbering
                .and_then(|node| parse_property(node, "ilvl"))
                .filter(|level| *level < MAX_LIST_LEVEL),
        }
    }

    pub fn inherit(&mut self, base: Self) {
        self.outline = self.outline.or(base.outline);
        self.number_id = self.number_id.or(base.number_id);
        self.number_level = self.number_level.or(base.number_level);
    }
}

fn properties_value<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(&node, W_NS, name).and_then(|node| attr(&node, W_NS, "val"))
}

fn parse_property<T: std::str::FromStr>(node: Node<'_, '_>, name: &str) -> Option<T> {
    properties_value(node, name)?.parse().ok()
}

pub(crate) fn heading_style(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_lowercase();
    if name == "title" {
        return Some(1);
    }
    let suffix = name
        .strip_prefix("heading")
        .or_else(|| name.strip_prefix("見出し"))?;
    let level = suffix.trim().parse::<u8>().ok()?;
    (1..=9).contains(&level).then_some(level)
}

pub(crate) fn code_style(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "code",
        "monospace",
        "preformatted",
        "コード",
        "プリフォーマット",
        "ソース",
    ]
    .iter()
    .any(|part| name.contains(part))
}

pub(crate) fn inline_code_font(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "consolas",
        "courier",
        "menlo",
        "monaco",
        "source code",
        "notosansmono",
        "noto sans mono",
    ]
    .iter()
    .any(|part| name.contains(part))
}

fn named_list_level(name: &str) -> Option<usize> {
    let normalized = name.trim().to_ascii_lowercase();
    let level = [
        "listbullet",
        "list bullet",
        "listnumber",
        "list number",
        "listparagraph",
        "list paragraph",
    ]
    .iter()
    .find_map(|prefix| normalized.strip_prefix(prefix))?
    .trim();
    if level.is_empty() {
        return Some(0);
    }
    let level = level.parse::<usize>().ok()?.checked_sub(1)?;
    (level < MAX_LIST_LEVEL).then_some(level)
}

#[derive(Clone, Copy)]
struct NumberLevel {
    ordered: bool,
    start: u32,
    // Numbering levels use a one-based restart value. Zero means never.
    restart_at: usize,
}

impl NumberLevel {
    fn read(node: Node<'_, '_>, level: usize) -> Option<Self> {
        let format = properties_value(node, "numFmt")?;
        Some(Self {
            ordered: format != "bullet",
            start: parse_property(node, "start").unwrap_or(1),
            restart_at: parse_property(node, "lvlRestart")
                .filter(|value| *value <= level)
                .unwrap_or(level),
        })
    }
}

type NumberLevels = [Option<NumberLevel>; MAX_LIST_LEVEL];
type CounterLevels = [Option<u32>; MAX_LIST_LEVEL];
type StyleLevels = [Option<String>; MAX_LIST_LEVEL];

struct NumberInstance {
    levels: NumberLevels,
    abstract_id: Option<u32>,
}

#[derive(Default)]
pub(crate) struct Numbering {
    definitions: HashMap<u32, NumberInstance>,
    style_levels: HashMap<u32, StyleLevels>,
    counters: HashMap<u32, CounterLevels>,
}

impl Numbering {
    pub fn read(root: Node<'_, '_>) -> Self {
        let mut result = Self::default();
        let mut abstracts = HashMap::new();
        for node in root
            .children()
            .filter(|node| is_el(node, W_NS, "abstractNum"))
        {
            let Some(id) = attr(&node, W_NS, "abstractNumId").and_then(|value| value.parse().ok())
            else {
                continue;
            };
            let mut levels = [None; MAX_LIST_LEVEL];
            let mut styles: StyleLevels = Default::default();
            for entry in node.children().filter(|node| is_el(node, W_NS, "lvl")) {
                let Some(level) = level_index(entry) else {
                    continue;
                };
                levels[level] = NumberLevel::read(entry, level);
                styles[level] = properties_value(entry, "pStyle").map(str::to_owned);
            }
            abstracts.insert(id, levels);
            result.style_levels.insert(id, styles);
        }
        for node in root.children().filter(|node| is_el(node, W_NS, "num")) {
            let Some(id) = attr(&node, W_NS, "numId").and_then(|value| value.parse().ok()) else {
                continue;
            };
            let abstract_id = parse_property::<u32>(node, "abstractNumId");
            let mut levels = abstract_id
                .and_then(|aid| abstracts.get(&aid).copied())
                .unwrap_or_default();
            for entry in node
                .children()
                .filter(|node| is_el(node, W_NS, "lvlOverride"))
            {
                let Some(level) = level_index(entry) else {
                    continue;
                };
                if let Some(replacement) =
                    child(&entry, W_NS, "lvl").and_then(|value| NumberLevel::read(value, level))
                {
                    levels[level] = Some(replacement);
                }
                if let (Some(current), Some(start)) =
                    (&mut levels[level], parse_property(entry, "startOverride"))
                {
                    current.start = start;
                }
            }
            result.definitions.insert(
                id,
                NumberInstance {
                    levels,
                    abstract_id,
                },
            );
        }
        result
    }

    pub fn next(
        &mut self,
        id: u32,
        level: Option<usize>,
        style: Option<&str>,
        styled_level: Option<usize>,
    ) -> Option<ListItem> {
        let instance = self.definitions.get(&id)?;
        let levels = &instance.levels;
        let native_level = level
            .or_else(|| {
                let style = style?;
                self.style_levels
                    .get(&instance.abstract_id?)?
                    .iter()
                    .position(|value| value.as_deref() == Some(style))
            })
            .or_else(|| styled_level.filter(|level| levels[*level].is_some()))
            .unwrap_or(0);
        let definition = levels[native_level]?;
        let counter = self.counters.entry(id).or_default();
        for lower in native_level + 1..MAX_LIST_LEVEL {
            if levels[lower].is_some_and(|def| def.restart_at > native_level) {
                counter[lower] = None;
            }
        }
        let number = definition.ordered.then(|| {
            let value =
                counter[native_level].map_or(definition.start, |prior| prior.saturating_add(1));
            counter[native_level] = Some(value);
            value
        });
        Some(ListItem {
            level: level.unwrap_or_else(|| native_level.max(styled_level.unwrap_or(0))),
            number,
        })
    }

    pub fn clear_counters(&mut self) {
        self.counters.clear();
    }
}

fn level_index(node: Node<'_, '_>) -> Option<usize> {
    let level = attr(&node, W_NS, "ilvl")?.parse::<usize>().ok()?;
    (level < MAX_LIST_LEVEL).then_some(level)
}

// The returned URL is suitable for a Markdown destination and HTML attribute.
pub(crate) fn hyperlink_target(value: &str) -> Option<String> {
    let (scheme, destination) = value.split_once(':')?;
    if value.len() > 8192 || destination.is_empty() || !crate::markdown_render::safe_link(value) {
        return None;
    }
    if !["http", "https", "mailto"]
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    {
        return None;
    }
    if !scheme.eq_ignore_ascii_case("mailto")
        && !destination
            .strip_prefix("//")
            .and_then(|address| address.split(['/', '?', '#']).next())
            .is_some_and(|authority| !authority.is_empty())
    {
        return None;
    }
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        escaped.push_str(match character {
            '<' => "%3C",
            '>' => "%3E",
            '(' => "%28",
            ')' => "%29",
            '|' => "%7C",
            '"' => "%22",
            '[' => "%5B",
            ']' => "%5D",
            _ => {
                escaped.push(character);
                continue;
            }
        });
    }
    Some(escaped)
}

pub(crate) fn textbox_hidden(content: Node<'_, '_>) -> Option<bool> {
    let container = content.parent()?;
    let shape = container.parent()?;
    let ancestors = container
        .ancestors()
        .take_while(|node| !is_el(node, W_NS, "p"));
    if container.has_tag_name((VML, "textbox"))
        && shape.tag_name().namespace() == Some(VML)
        && matches!(
            shape.tag_name().name(),
            "shape"
                | "rect"
                | "roundrect"
                | "oval"
                | "arc"
                | "curve"
                | "line"
                | "polyline"
                | "image"
        )
        && ancestors.clone().any(|node| is_el(&node, W_NS, "pict"))
    {
        return Some(
            ancestors
                .filter(|node| node.tag_name().namespace() == Some(VML))
                .any(crate::word_layout::vml_text_container_hidden),
        );
    }
    if !container.has_tag_name((WPS, "txbx"))
        || !shape.has_tag_name((WPS, "wsp"))
        || !ancestors.clone().any(|node| is_el(&node, W_NS, "drawing"))
    {
        return None;
    }
    let frame = ancestors
        .filter(|node| is_el(node, WP, "anchor") || is_el(node, WP, "inline"))
        .next()?;
    let collapsed = child(&frame, WP, "extent").is_some_and(|node| {
        ["cx", "cy"].into_iter().any(|name| {
            node.attribute(name)
                .and_then(|value| value.parse::<i64>().ok())
                .is_some_and(|extent| extent <= 0)
        })
    });
    Some(collapsed || crate::visual_inference::object_hidden(shape, crate::Format::Docx))
}
