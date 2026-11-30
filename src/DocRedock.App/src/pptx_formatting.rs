use super::{child, in_ns, is_el, parse_xml, part_relationships, part_text, relationship_path};
use super::{Archive, Rel, A_NS, MAX_TEXT_CHARS, P_NS};
use crate::model::BoxError;
use crate::{layout, render, Block};
use roxmltree::Node;
use std::collections::HashMap;
use std::fmt::Write;
use std::io::{Read, Seek};

const LEVELS: usize = 9;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Style {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
}

impl Style {
    fn read(node: Node) -> Self {
        let on = |name| match node.attribute(name) {
            Some("1" | "true") => Some(true),
            Some("0" | "false") => Some(false),
            _ => None,
        };
        Self {
            bold: on("b"),
            italic: on("i"),
            underline: node.attribute("u").map(|value| value != "none"),
            strike: node.attribute("strike").map(|value| value != "noStrike"),
        }
    }

    fn over(self, inherited: Self) -> Self {
        Self {
            bold: self.bold.or(inherited.bold),
            italic: self.italic.or(inherited.italic),
            underline: self.underline.or(inherited.underline),
            strike: self.strike.or(inherited.strike),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Bullet {
    None,
    Unordered,
    Ordered { scheme: String, start: Option<u32> },
}

#[derive(Default)]
struct ParagraphStyle {
    bullet: Option<Bullet>,
    run: Style,
}

impl ParagraphStyle {
    fn read(node: Node) -> Self {
        let bullet =
            node.children()
                .filter(|child| in_ns(child, A_NS))
                .find_map(|child| match child.tag_name().name() {
                    "buNone" => Some(Bullet::None),
                    "buChar" | "buBlip" => Some(Bullet::Unordered),
                    "buAutoNum" => Some(Bullet::Ordered {
                        scheme: child.attribute("type").unwrap_or("arabicPeriod").into(),
                        start: child.attribute("startAt").and_then(|value| {
                            value
                                .parse::<u32>()
                                .ok()
                                .filter(|n| (1..=32767).contains(n))
                        }),
                    }),
                    _ => None,
                });
        let run = child(&node, A_NS, "defRPr")
            .map(Style::read)
            .unwrap_or_default();
        Self { bullet, run }
    }
}

#[derive(Default)]
struct ListStyle {
    default: ParagraphStyle,
    levels: [ParagraphStyle; LEVELS],
}

impl ListStyle {
    fn read(node: Node) -> Self {
        let default = child(&node, A_NS, "defPPr")
            .map(ParagraphStyle::read)
            .unwrap_or_default();
        let levels = std::array::from_fn(|index| {
            child(&node, A_NS, &format!("lvl{}pPr", index + 1))
                .map(ParagraphStyle::read)
                .unwrap_or_default()
        });
        Self { default, levels }
    }

    fn styles(&self, level: usize) -> [&ParagraphStyle; 2] {
        [&self.levels[level], &self.default]
    }
}

fn shape_placeholder<'a, 'input>(shape: &Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let nonvisual = child(shape, P_NS, "nvSpPr")?;
    let properties = child(&nonvisual, P_NS, "nvPr")?;
    child(&properties, P_NS, "ph")
}

fn placeholder_kind<'a>(placeholder: &Node<'a, '_>) -> &'a str {
    placeholder.attribute("type").unwrap_or("obj")
}

struct PlaceholderStyle {
    kind: String,
    index: Option<u32>,
    list: ListStyle,
}

fn text_tree<'a, 'input>(root: &Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    child(&child(root, P_NS, "cSld")?, P_NS, "spTree")
}

fn shape_text<'a, 'input>(shape: &Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    child(shape, P_NS, "txBody").or_else(|| child(shape, A_NS, "txBody"))
}

fn list_style(body: Node) -> ListStyle {
    child(&body, A_NS, "lstStyle")
        .map(ListStyle::read)
        .unwrap_or_default()
}

fn placeholder_styles(root: &Node) -> Vec<PlaceholderStyle> {
    let Some(tree) = text_tree(root) else {
        return Vec::new();
    };
    tree.children()
        .filter(|node| is_el(node, P_NS, "sp"))
        .filter_map(|shape| {
            let placeholder = shape_placeholder(&shape)?;
            Some(PlaceholderStyle {
                kind: placeholder_kind(&placeholder).into(),
                index: placeholder
                    .attribute("idx")
                    .and_then(|value| value.parse().ok()),
                list: shape_text(&shape).map(list_style).unwrap_or_default(),
            })
        })
        .collect()
}

fn title_kind(kind: &str) -> bool {
    matches!(kind, "title" | "ctrTitle")
}

fn master_kind(kind: &str) -> &str {
    match kind {
        "title" | "ctrTitle" => "title",
        "obj" | "body" | "text" => "body",
        _ => kind,
    }
}

pub(super) fn graphic_text<R: Read + Seek>(
    archive: &mut Archive<R>,
    slide: &str,
    relationships: &HashMap<String, Rel>,
    frame: &Node,
    include_hidden: bool,
    blocks: &mut Vec<Block>,
) -> Result<(), BoxError> {
    let Some(data) =
        child(frame, A_NS, "graphic").and_then(|graphic| child(&graphic, A_NS, "graphicData"))
    else {
        return Ok(());
    };
    if let Some(chart) = child(&data, layout::CHART_NS, "chart") {
        if let Some(xml) = related_xml(archive, slide, relationships, super::rid(&chart), "chart")?
        {
            let chart = layout::chart::cached_text(&xml)?;
            if !chart.title.trim().is_empty() {
                blocks.push(Block::Paragraph(chart.title));
            }
            blocks.extend(chart.series.into_iter().map(Block::Table));
        }
    } else if let Some(diagram) = child(&data, layout::DIAGRAM_NS, "relIds") {
        let id = super::attr(&diagram, super::RID_NS, "dm");
        if let Some(xml) = related_xml(archive, slide, relationships, id, "diagramData")? {
            let model = parse_xml(&xml, "SmartArt data")?;
            let root = model.root_element();
            if is_el(&root, layout::DIAGRAM_NS, "dataModel") {
                if let Some(points) = child(&root, layout::DIAGRAM_NS, "ptLst") {
                    for point in points
                        .children()
                        .filter(|node| is_el(node, layout::DIAGRAM_NS, "pt"))
                    {
                        if !include_hidden && smartart_hidden(&point) {
                            continue;
                        }
                        let Some(body) = child(&point, layout::DIAGRAM_NS, "t") else {
                            continue;
                        };
                        if !include_hidden
                            && (smartart_hidden(&body)
                                || child(&body, A_NS, "bodyPr")
                                    .is_some_and(|props| smartart_hidden(&props)))
                        {
                            continue;
                        }
                        let mut text = String::new();
                        let mut size = 0;
                        for paragraph in body.children().filter(|node| is_el(node, A_NS, "p")) {
                            if !include_hidden && smartart_hidden(&paragraph) {
                                continue;
                            }
                            let parts = runs(&paragraph, Style::default(), &mut size)?;
                            if !text.is_empty() {
                                super::push_capped(&mut text, "\n")?;
                            }
                            for run in parts {
                                super::push_capped(&mut text, &run.text)?;
                            }
                        }
                        if !text.trim().is_empty() {
                            blocks.push(Block::Paragraph(text));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn related_xml<R: Read + Seek>(
    archive: &mut Archive<R>,
    owner: &str,
    relationships: &HashMap<String, Rel>,
    id: Option<&str>,
    kind: &str,
) -> Result<Option<String>, BoxError> {
    let Some(rel) = id
        .and_then(|id| relationships.get(id))
        .filter(|rel| !rel.external && rel.is_type(kind))
    else {
        return Ok(None);
    };
    let part = super::resolve_part(owner, rel)?;
    archive
        .try_part(&part)?
        .map(|bytes| String::from_utf8(bytes).map_err(BoxError::from))
        .transpose()
}

fn smartart_hidden(node: &Node) -> bool {
    matches!(node.attribute("hidden"), Some("1" | "true"))
        || matches!(node.attribute("show"), Some("0" | "false"))
}

pub(super) fn slide_dimensions(presentation: &Node) -> Option<(i64, i64)> {
    let size = child(presentation, P_NS, "sldSz")?;
    let width: i64 = size.attribute("cx")?.parse().ok()?;
    let height: i64 = size.attribute("cy")?.parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

pub(super) fn visible_picture<'a, 'input>(
    shape: &Node<'a, 'input>,
    dimensions: Option<(i64, i64)>,
) -> Option<Node<'a, 'input>> {
    let (width, height) = dimensions?;
    let properties = child(shape, P_NS, "spPr")?;
    let transform = child(&properties, A_NS, "xfrm")?;
    if !is_unrotated(&transform)
        || !matches!(transform.attribute("flipH"), None | Some("0" | "false"))
        || !matches!(transform.attribute("flipV"), None | Some("0" | "false"))
        || has_unbounded_geometry(&properties)
        || child(&properties, A_NS, "prstGeom")
            .is_some_and(|geom| geom.attribute("prst") != Some("rect"))
    {
        return None;
    }
    let bounds @ [left, top, right, bottom] = drawing_bounds(&transform)?;
    if left < 0 || top < 0 || left >= right || top >= bottom
        || right > width || bottom > height || may_be_covered(shape, bounds)
    {
        return None;
    }
    let fill = child(shape, P_NS, "blipFill")?;
    let zero_insets = |node: Node| {
        ["l", "t", "r", "b"]
            .into_iter()
            .all(|key| matches!(node.attribute(key), None | Some("0" | "0%")))
    };
    if child(&fill, A_NS, "tile").is_some()
        || child(&fill, A_NS, "srcRect").is_some_and(|node| !zero_insets(node))
        || child(&fill, A_NS, "stretch")
            .and_then(|stretch| child(&stretch, A_NS, "fillRect"))
            .is_some_and(|node| !zero_insets(node))
    {
        return None;
    }
    let blip = child(&fill, A_NS, "blip")?;
    (!blip.children().any(|node| node.is_element())).then_some(blip)
}

fn is_unrotated(node: &Node) -> bool {
    matches!(node.attribute("rot"), None | Some("0"))
}

fn has_unbounded_geometry(properties: &Node) -> bool {
    child(properties, A_NS, "custGeom").is_some()
        || child(properties, A_NS, "effectLst")
            .is_some_and(|effects| effects.children().any(|node| node.is_element()))
        || child(properties, A_NS, "effectDag").is_some()
}

fn drawing_bounds(transform: &Node) -> Option<[i64; 4]> {
    let off = child(transform, A_NS, "off")?;
    let ext = child(transform, A_NS, "ext")?;
    let left: i64 = off.attribute("x")?.parse().ok()?;
    let top: i64 = off.attribute("y")?.parse().ok()?;
    let width: i64 = ext.attribute("cx")?.parse().ok()?;
    let height: i64 = ext.attribute("cy")?.parse().ok()?;
    if width < 0 || height < 0 {
        return None;
    }
    Some([left, top, left.checked_add(width)?, top.checked_add(height)?])
}

fn may_be_covered(picture: &Node, [left, top, right, bottom]: [i64; 4]) -> bool {
    if picture
        .parent()
        .and_then(|tree| child(&tree, P_NS, "grpSpPr"))
        .and_then(|group| child(&group, A_NS, "xfrm"))
        .is_some_and(|transform| {
            transform.attributes().next().is_some()
                || transform.children().any(|element| {
                    element.is_element()
                        && element.attributes().any(|attribute| attribute.value() != "0")
                })
        })
    {
        return true;
    }
    // The shape tree is painted in document order. An earlier picture cannot
    // be exported as raw pixels if a later object may conceal any of its area.
    let subsequent = std::iter::successors(picture.next_sibling(), |node| node.next_sibling())
        .filter(|node| node.is_element() && !is_el(node, P_NS, "extLst"));
    for (index, object) in subsequent.enumerate() {
        if index == 1024 {
            return true;
        }
        let nonvisual = match object.tag_name().name() {
            "sp" => "nvSpPr",
            "pic" => "nvPicPr",
            "cxnSp" => "nvCxnSpPr",
            "grpSp" => "nvGrpSpPr",
            "graphicFrame" => "nvGraphicFramePr",
            _ => return true,
        };
        if child(&object, P_NS, nonvisual)
            .and_then(|p| child(&p, P_NS, "cNvPr"))
            .is_some_and(|p| matches!(p.attribute("hidden"), Some("1" | "true")))
        {
            continue;
        }
        let transform = if is_el(&object, P_NS, "graphicFrame") {
            child(&object, P_NS, "xfrm")
        } else {
            child(&object, P_NS, "spPr")
                .filter(|pr| !has_unbounded_geometry(pr))
                .and_then(|pr| child(&pr, A_NS, "xfrm"))
        };
        let Some([x, y, x_end, y_end]) =
            transform.filter(is_unrotated).and_then(|node| drawing_bounds(&node))
        else {
            return true;
        };
        if left < x_end && x < right && top < y_end && y < bottom {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct MasterStyles {
    placeholders: Vec<PlaceholderStyle>,
    title: ListStyle,
    body: ListStyle,
    other: ListStyle,
}

impl MasterStyles {
    fn read(root: &Node) -> Self {
        let tx_styles = child(root, P_NS, "txStyles");
        let read = |name| {
            tx_styles
                .and_then(|styles| child(&styles, P_NS, name))
                .map(ListStyle::read)
                .unwrap_or_default()
        };
        Self {
            placeholders: placeholder_styles(root),
            title: read("titleStyle"),
            body: read("bodyStyle"),
            other: read("otherStyle"),
        }
    }
}

struct LayoutStyles {
    placeholders: Vec<PlaceholderStyle>,
    master: Option<String>,
}

pub(super) struct StyleCache {
    layouts: HashMap<String, LayoutStyles>,
    masters: HashMap<String, MasterStyles>,
    standard: ListStyle,
}

impl StyleCache {
    pub(super) fn new(presentation: &Node) -> Self {
        Self {
            layouts: HashMap::new(),
            masters: HashMap::new(),
            standard: child(presentation, P_NS, "defaultTextStyle")
                .map(ListStyle::read)
                .unwrap_or_default(),
        }
    }

    pub(super) fn slide<'a, R: Read + Seek>(
        &'a mut self,
        archive: &mut Archive<R>,
        path: &str,
        relationships: &HashMap<String, Rel>,
    ) -> Result<SlideStyles<'a>, BoxError> {
        let layout_path = relationship_path(relationships, path, "slideLayout")?;
        let layout = if let Some(layout_path) = layout_path {
            if !self.layouts.contains_key(&layout_path) {
                let source = part_text(archive, &layout_path)?;
                let xml = parse_xml(&source, &layout_path)?;
                let layout_rels = part_relationships(archive, &layout_path)?;
                let master = relationship_path(&layout_rels, &layout_path, "slideMaster")?;
                if let Some(master_path) = master.as_deref() {
                    if !self.masters.contains_key(master_path) {
                        let source = part_text(archive, master_path)?;
                        let xml = parse_xml(&source, master_path)?;
                        self.masters
                            .insert(master_path.into(), MasterStyles::read(&xml.root_element()));
                    }
                }
                self.layouts.insert(
                    layout_path.clone(),
                    LayoutStyles {
                        placeholders: placeholder_styles(&xml.root_element()),
                        master,
                    },
                );
            }
            self.layouts.get(&layout_path)
        } else {
            None
        };
        let master = layout.and_then(|layout| self.masters.get(layout.master.as_deref()?));
        Ok(SlideStyles {
            layout,
            master,
            standard: &self.standard,
        })
    }
}

pub(super) struct SlideStyles<'a> {
    layout: Option<&'a LayoutStyles>,
    master: Option<&'a MasterStyles>,
    standard: &'a ListStyle,
}

impl SlideStyles<'_> {
    fn for_shape(&self, shape: &Node) -> impl Iterator<Item = &ListStyle> {
        let placeholder = shape_placeholder(shape);
        let kind = placeholder.as_ref().map(placeholder_kind);
        let layout_placeholder = self.layout.and_then(|layout| {
            let placeholder = placeholder?;
            let kind = kind?;
            let index = placeholder
                .attribute("idx")
                .and_then(|value| value.parse().ok());
            let same_index = index.and_then(|index| {
                layout
                    .placeholders
                    .iter()
                    .find(|entry| entry.index == Some(index) && entry.kind == kind)
                    .or_else(|| {
                        layout
                            .placeholders
                            .iter()
                            .find(|entry| entry.index == Some(index))
                    })
            });
            same_index.or_else(|| layout.placeholders.iter().find(|entry| entry.kind == kind))
        });
        let master_kind = layout_placeholder
            .map(|entry| entry.kind.as_str())
            .or(kind)
            .map(master_kind);
        let master_placeholder = self.master.and_then(|master| {
            master
                .placeholders
                .iter()
                .find(|entry| Some(entry.kind.as_str()) == master_kind)
        });
        let category = self.master.and_then(|master| {
            Some(match master_kind? {
                "title" => &master.title,
                "body" => &master.body,
                _ => &master.other,
            })
        });
        [
            layout_placeholder.map(|entry| &entry.list),
            master_placeholder.map(|entry| &entry.list),
            category,
            Some(self.standard),
        ]
        .into_iter()
        .flatten()
    }

    pub(super) fn text(&self, shape: &Node, body: Node) -> Result<PptxText, BoxError> {
        let local = list_style(body);
        let inherited: Vec<_> = self.for_shape(shape).collect();
        let mut list_count: [Option<(String, u32)>; LEVELS] = std::array::from_fn(|_| None);
        let mut paragraphs = Vec::new();
        for p in body.children().filter(|node| is_el(node, A_NS, "p")) {
            let properties = child(&p, A_NS, "pPr");
            let level = properties
                .and_then(|node| node.attribute("lvl"))
                .and_then(|level| level.parse::<usize>().ok())
                .unwrap_or_default()
                .min(LEVELS - 1);
            let direct = properties.map(ParagraphStyle::read).unwrap_or_default();
            let styles = || {
                std::iter::once(&direct)
                    .chain(local.styles(level))
                    .chain(inherited.iter().flat_map(|style| style.styles(level)))
            };
            let inherited_run = styles().fold(Style::default(), |style, p| style.over(p.run));
            let runs = runs(&p, inherited_run, &mut 0)?;
            if runs.iter().all(|run| run.text.trim().is_empty()) {
                continue;
            }
            list_count[level + 1..].fill(None);
            let marker = match styles().find_map(|style| style.bullet.as_ref()) {
                Some(Bullet::Unordered) => {
                    list_count[level] = None;
                    Some(Marker::Unordered)
                }
                Some(Bullet::Ordered { scheme, start }) => {
                    let local_start = match &direct.bullet {
                        Some(Bullet::Ordered { start, .. }) => *start,
                        _ => None,
                    };
                    let value = local_start
                        .or_else(|| match &list_count[level] {
                            Some((previous, value)) if previous == scheme => Some(value + 1),
                            _ => *start,
                        })
                        .unwrap_or(1);
                    list_count[level] = Some((scheme.clone(), value));
                    Some(Marker::Ordered(value))
                }
                Some(Bullet::None) | None => {
                    list_count[level] = None;
                    None
                }
            };
            paragraphs.push(Paragraph {
                level,
                marker,
                runs,
            });
        }
        let rotation = child(shape, P_NS, "spPr")
            .and_then(|pr| child(&pr, A_NS, "xfrm"))
            .and_then(|xfrm| xfrm.attribute("rot"))
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|rotation| rotation.unsigned_abs() >= 60_000);
        Ok(PptxText {
            paragraphs,
            rotation,
        })
    }
}

pub(super) fn title_shape<'a, 'input>(
    tree: &Node<'a, 'input>,
    include_hidden: bool,
) -> Option<Node<'a, 'input>> {
    tree.children()
        .filter(|shape| is_el(shape, P_NS, "sp"))
        .find(|shape| {
            let hidden = child(shape, P_NS, "nvSpPr")
                .and_then(|p| child(&p, P_NS, "cNvPr"))
                .is_some_and(|p| matches!(p.attribute("hidden"), Some("1" | "true")));
            (include_hidden || !hidden)
                && shape_placeholder(shape).is_some_and(|ph| title_kind(placeholder_kind(&ph)))
                && shape_text(shape).is_some_and(|body| {
                    body.descendants().any(|n| {
                        is_el(&n, A_NS, "t") && n.text().is_some_and(|text| !text.trim().is_empty())
                    })
                })
        })
}

#[derive(Debug, Eq, PartialEq)]
struct Run {
    text: String,
    style: Style,
}

fn runs(paragraph: &Node, inherited: Style, text_size: &mut usize) -> Result<Vec<Run>, BoxError> {
    let mut runs: Vec<Run> = Vec::new();
    for node in paragraph.children().filter(|node| in_ns(node, A_NS)) {
        let (text, style) = match node.tag_name().name() {
            "br" => ("\n", Style::default()),
            "r" | "fld" => {
                let Some(text) = child(&node, A_NS, "t").and_then(|n| n.text()) else {
                    continue;
                };
                let style = child(&node, A_NS, "rPr")
                    .map(Style::read)
                    .unwrap_or_default();
                (text, style.over(inherited))
            }
            _ => continue,
        };
        *text_size += text.len();
        if *text_size > MAX_TEXT_CHARS {
            return Err("extracted text exceeds output limit".into());
        }
        if let Some(last) = runs.last_mut().filter(|run| run.style == style) {
            last.text.push_str(text);
        } else {
            runs.push(Run {
                text: text.into(),
                style,
            });
        }
    }
    Ok(runs)
}

#[derive(Debug, Eq, PartialEq)]
enum Marker {
    Unordered,
    Ordered(u32),
}

#[derive(Debug, Eq, PartialEq)]
struct Paragraph {
    level: usize,
    marker: Option<Marker>,
    runs: Vec<Run>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct PptxText {
    paragraphs: Vec<Paragraph>,
    rotation: Option<i32>,
}

impl PptxText {
    pub(crate) fn is_blank(&self) -> bool {
        self.paragraphs.is_empty()
    }

    pub(crate) fn write_markdown(&self, output: &mut String) {
        if let Some(rotation) = self.rotation {
            let rotation = f64::from(rotation) / 60_000.;
            let degrees = format!("{rotation:.2}");
            let degrees = degrees.trim_end_matches('0').trim_end_matches('.');
            let _ = writeln!(output, "<!-- 回転{degrees}° -->\n");
        }
        let mut in_list = false;
        let mut marker_widths = [2; LEVELS];
        for paragraph in &self.paragraphs {
            if let Some(marker) = &paragraph.marker {
                let width: usize = marker_widths[..paragraph.level].iter().sum();
                output.push_str(&" ".repeat(width));
                marker_widths[paragraph.level] = match marker {
                    Marker::Unordered => {
                        output.push_str("- ");
                        2
                    }
                    Marker::Ordered(number) => {
                        let _ = write!(output, "{number}. ");
                        number.ilog10() as usize + 3
                    }
                };
                marker_widths[paragraph.level + 1..].fill(2);
                in_list = true;
            } else if in_list {
                output.push('\n');
                marker_widths.fill(2);
                in_list = false;
            }
            for run in &paragraph.runs {
                run.write_markdown(output);
            }
            output.push('\n');
            if !in_list {
                output.push('\n');
            }
        }
        if in_list {
            output.push('\n');
        }
    }

    pub(crate) fn write_html(&self, output: &mut String, escape: fn(&mut String, &str)) {
        for paragraph in &self.paragraphs {
            match (&paragraph.marker, paragraph.level) {
                (Some(Marker::Unordered), level) => {
                    let _ = write!(output, "<p data-list-level=\"{level}\">• ");
                }
                (Some(Marker::Ordered(number)), level) => {
                    let _ = write!(output, "<p data-list-level=\"{level}\">{number}. ");
                }
                (None, _) => output.push_str("<p>"),
            }
            for run in &paragraph.runs {
                run.write_html(output, escape);
            }
            output.push_str("</p>\n");
        }
    }
}

impl Run {
    fn write_markdown(&self, output: &mut String) {
        let tags = [
            (self.style.bold, "**", "**"),
            (self.style.italic, "_", "_"),
            (self.style.underline, "<u>", "</u>"),
            (self.style.strike, "~~", "~~"),
        ];
        for (index, line) in self.text.split('\n').enumerate() {
            if index != 0 {
                output.push_str("  \n");
            }
            let trimmed_start = line.trim_start();
            let text = trimmed_start.trim_end();
            render::write_inline(output, &line[..line.len() - trimmed_start.len()]);
            if text.is_empty() {
                continue;
            }
            for (_, open, _) in tags.iter().filter(|(on, _, _)| *on == Some(true)) {
                output.push_str(open);
            }
            render::write_inline(output, text);
            for (_, _, close) in tags.iter().rev().filter(|(on, _, _)| *on == Some(true)) {
                output.push_str(close);
            }
            render::write_inline(output, &trimmed_start[text.len()..]);
        }
    }

    fn write_html(&self, output: &mut String, escape: fn(&mut String, &str)) {
        let tags = [
            (self.style.bold, "<strong>", "</strong>"),
            (self.style.italic, "<em>", "</em>"),
            (self.style.underline, "<u>", "</u>"),
            (self.style.strike, "<del>", "</del>"),
        ];
        for (_, open, _) in tags.iter().filter(|(on, _, _)| *on == Some(true)) {
            output.push_str(open);
        }
        for (index, line) in self.text.split('\n').enumerate() {
            if index != 0 {
                output.push_str("<br>");
            }
            escape(output, line);
        }
        for (_, _, close) in tags.iter().rev().filter(|(on, _, _)| *on == Some(true)) {
            output.push_str(close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
    const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";

    #[test]
    fn ordered_numbering_resumes_after_nested_bullet_and_explicit_none_resets_it() {
        let xml = format!(
            r#"<p:sp xmlns:p="{P}" xmlns:a="{A}">
            <p:txBody><a:lstStyle><a:lvl1pPr><a:buAutoNum type="arabicPeriod" startAt="2"/></a:lvl1pPr></a:lstStyle>
            <a:p><a:r><a:t>First</a:t></a:r></a:p>
            <a:p><a:pPr lvl="1"><a:buChar char="•"/></a:pPr><a:r><a:t>Nested</a:t></a:r></a:p>
            <a:p><a:r><a:t>Next</a:t></a:r></a:p>
            <a:p><a:pPr><a:buNone/></a:pPr><a:r><a:rPr i="1"/><a:t>Note &lt;x&gt;</a:t></a:r></a:p>
            <a:p><a:r><a:rPr strike="sngStrike"/><a:t>Old</a:t></a:r></a:p>
            </p:txBody></p:sp>"#
        );
        let document = parse_xml(&xml, "prose").unwrap();
        let shape = document.root_element();
        let standard = ListStyle::default();
        let styles = SlideStyles {
            layout: None,
            master: None,
            standard: &standard,
        };
        let text = styles.text(&shape, shape_text(&shape).unwrap()).unwrap();
        let mut markdown = String::new();
        text.write_markdown(&mut markdown);
        assert_eq!(
            markdown,
            "2. First\n   - Nested\n3. Next\n\n_Note &lt;x&gt;_\n\n2. ~~Old~~\n\n"
        );
    }

    #[test]
    fn direct_picture_projection_requires_uncropped_in_canvas_pixels() {
        let picture = |right, crop| {
            format!(
                r#"<p:pic xmlns:p="{P}" xmlns:a="{A}">
            <p:blipFill><a:blip/>{crop}<a:stretch><a:fillRect/></a:stretch></p:blipFill>
            <p:spPr><a:xfrm><a:off x="3" y="1"/><a:ext cx="{right}" cy="10"/></a:xfrm>
            <a:prstGeom prst="rect"/></p:spPr></p:pic>"#
            )
        };
        for (right, crop, expected) in [
            (9, "", true),
            (10, "", false),
            (9, r#"<a:srcRect t="5"/>"#, false),
        ] {
            let xml = picture(right, crop);
            let doc = parse_xml(&xml, "picture").unwrap();
            assert_eq!(
                visible_picture(&doc.root_element(), Some((12, 12))).is_some(),
                expected
            );
        }
    }

    #[test]
    fn direct_picture_projection_excludes_later_overlapping_shapes() {
        for (x, hidden, expected) in [(0, "0", false), (0, "1", true), (10, "0", true)] {
            let xml = format!(r#"<p:spTree xmlns:p="{P}" xmlns:a="{A}">
                <p:pic>
                    <p:blipFill><a:blip/><a:stretch><a:fillRect/></a:stretch></p:blipFill>
                    <p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="10" cy="10"/></a:xfrm></p:spPr>
                </p:pic>
                <p:sp>
                    <p:nvSpPr><p:cNvPr hidden="{hidden}"/></p:nvSpPr>
                    <p:spPr><a:xfrm><a:off x="{x}" y="0"/><a:ext cx="10" cy="10"/></a:xfrm>
                    <a:solidFill><a:srgbClr val="000000"/></a:solidFill></p:spPr>
                </p:sp>
                </p:spTree>"#);
            let doc = parse_xml(&xml, "overlapping shapes").unwrap();
            let picture = child(&doc.root_element(), P_NS, "pic").unwrap();
            assert_eq!(visible_picture(&picture, Some((20, 20))).is_some(), expected);
        }
    }
}
