//! Bounded native renderer for the main body of a WordprocessingML document.
//!
//! Produces an inert, self-contained HTML fragment. Only strict/transitional
//! OOXML is accepted; anything that could smuggle hidden or external content
//! into the output is rejected with an error instead of rendered.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    rc::Rc,
};

use base64::{engine::general_purpose::STANDARD, Engine};

use crate::{
    layout::{
        render_word_drawing, WordAssetResolver, WordDrawing, WordShapeRun, WordThemeFonts,
        WORD_CANVAS_NS, WORD_DRAWING_NS, WORD_SHAPE_NS,
    },
    model::BoxError,
};

#[path = "word_pagination.rs"]
mod pagination;
use pagination::{plan_table_pages, Block, Break};
#[path = "word_layout/character_grid.rs"]
mod character_grid;
use character_grid::{CharacterGrid, GridClass, GridCursor, PendingText, Span};
#[path = "word_layout/floating.rs"]
mod floating;
#[path = "word_layout/text_metrics.rs"]
mod text_metrics;
#[path = "word_layout/vml.rs"]
mod vml;
use text_metrics::{
    append_clusters, font_css, language_for, languages, segments, FontCache, FontNames,
    MeasuredText, ShapeStyle, Slot, MAX_SHAPED_BYTES,
};
pub(crate) use vml::text_container_hidden as vml_text_container_hidden;

pub(crate) const W_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_NODES: usize = 60_000;
const MAX_OUTPUT: usize = 4_000_000;
const MAX_EXPANSION: usize = 200_000; // style-inheritance + table cell budget
const WP14_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing";

/// Renders the main document body as an inert HTML fragment.
#[cfg(test)]
fn render_word_layout(document_xml: &str, styles_xml: Option<&str>) -> Result<String, BoxError> {
    render_word_layout_with_pictures(document_xml, styles_xml, &mut |_| Ok(None))
}

#[cfg(test)]
pub(crate) fn render_word_layout_with_pictures(
    document_xml: &str,
    styles_xml: Option<&str>,
    pictures: &mut dyn FnMut(&str) -> Result<Option<Vec<u8>>, BoxError>,
) -> Result<String, BoxError> {
    use crate::layout::{Asset, AssetRequest};

    render_word_layout_with_assets(document_xml, styles_xml, None, None, &mut |request| {
        match request {
            AssetRequest::Picture { relationship, .. } => {
                pictures(relationship).map(|bytes| bytes.map(Asset::Picture))
            }
            _ => Ok(None),
        }
    })
}

pub(crate) fn render_word_layout_with_assets(
    document_xml: &str,
    styles_xml: Option<&str>,
    settings_xml: Option<&str>,
    theme_xml: Option<&str>,
    assets: &mut WordAssetResolver<'_>,
) -> Result<String, BoxError> {
    if document_xml.len() > MAX_XML_BYTES
        || styles_xml.is_some_and(|xml| xml.len() > MAX_XML_BYTES)
        || settings_xml.is_some_and(|xml| xml.len() > MAX_XML_BYTES)
        || theme_xml.is_some_and(|xml| xml.len() > MAX_XML_BYTES)
    {
        return Err("Word XML exceeds the layout input limit".into());
    }
    let options = || roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES as u32,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(document_xml, options())?;
    if !word(doc.root_element()) || doc.root_element().tag_name().name() != "document" {
        return Err("only strict/transitional OOXML is supported".into());
    }
    let styles = match styles_xml {
        Some(s) => {
            let d = roxmltree::Document::parse_with_options(s, options())?;
            if d.descendants().count() > MAX_NODES {
                return Err("styles exceed node limit".into());
            }
            if !word(d.root_element()) || d.root_element().tag_name().name() != "styles" {
                return Err("styles must be strict/transitional OOXML".into());
            }
            Some(d)
        }
        None => None,
    };

    let body = doc
        .root_element()
        .children()
        .find(|n| word(*n) && n.tag_name().name() == "body")
        .ok_or("missing w:body")?;
    validate_move_ranges(body)?;

    let settings = word_settings(settings_xml)?;
    let theme = theme_xml
        .map(|xml| {
            let doc = roxmltree::Document::parse_with_options(xml, options())?;
            WordThemeFonts::read(doc.root_element())
        })
        .transpose()?;
    let mut r = Renderer {
        styles: HashMap::new(),
        default_run: None,
        default_properties: None,
        default_paragraph: None,
        default_character: None,
        default_table: None,
        out: String::new(),
        expansion: 0,
        measure: None,
        assets,
        cell_origin: None,
        cell_exclusions: Vec::new(),
        drawing_cache: HashMap::new(),
        drawing_cache_bytes: 0,
        vml_templates: HashMap::new(),
        fonts: FontCache::default(),
        theme: theme.as_ref(),
        line_pitch: None,
        character_grid: None,
        grid_text: PendingText::default(),
        settings,
    };
    if let Some(styles) = styles.as_ref() {
        let root = styles.root_element();
        r.default_run = w(root, "docDefaults")
            .and_then(|defaults| w(defaults, "rPrDefault"))
            .and_then(|properties| w(properties, "rPr"));
        r.default_properties = w(root, "docDefaults")
            .and_then(|defaults| w(defaults, "pPrDefault"))
            .and_then(|properties| w(properties, "pPr"));
        for style in root
            .children()
            .filter(|node| word(*node) && node.tag_name().name() == "style")
        {
            let Some(id) = wattr(style, "styleId") else {
                continue;
            };
            if r.styles.insert(id.clone(), style).is_some() {
                return Err(format!("duplicate Word style '{id}'").into());
            }
            if wattr(style, "default")
                .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "on"))
            {
                let default = match wattr(style, "type").as_deref() {
                    Some("paragraph") => &mut r.default_paragraph,
                    Some("character") => &mut r.default_character,
                    Some("table") => &mut r.default_table,
                    _ => continue,
                };
                if default.replace(id).is_some() {
                    return Err("multiple default Word styles of the same type".into());
                }
            }
        }
    }
    r.pages(body)
}

struct WordSettings {
    tab_stop: u32,
    theme_languages: [Option<String>; 3],
    adjust_line_height_in_table: bool,
    split_page_break_and_paragraph_mark: bool,
    suppress_spacing_before_after_page_break: bool,
    gutter_at_top: bool,
    mirror_margins: bool,
}

fn word_settings(xml: Option<&str>) -> Result<WordSettings, BoxError> {
    let Some(xml) = xml else {
        return Ok(WordSettings {
            tab_stop: DEFAULT_TAB,
            theme_languages: Default::default(),
            adjust_line_height_in_table: false,
            split_page_break_and_paragraph_mark: false,
            suppress_spacing_before_after_page_break: false,
            gutter_at_top: false,
            mirror_margins: false,
        });
    };
    let settings = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES as u32,
            ..Default::default()
        },
    )?;
    let root = settings.root_element();
    if !word(root) || !root.has_tag_name("settings") {
        return Err("settings must be strict/transitional OOXML".into());
    }
    let value = w(root, "defaultTabStop").and_then(|setting| twip_value(wattr(setting, "val")));
    let enabled = |name| w(root, name).is_some_and(|flag| off(wattr(flag, "val")));
    let compatibility = w(root, "compat");
    let compatible = |name| {
        compatibility
            .and_then(|node| w(node, name))
            .is_some_and(|flag| off(wattr(flag, "val")))
    };
    let mirror_margins = enabled("mirrorMargins");
    let print_layout_places_gutter = mirror_margins
        || ["bookFoldPrinting", "bookFoldRevPrinting", "printTwoOnOne"]
            .into_iter()
            .any(enabled);
    Ok(WordSettings {
        tab_stop: value.filter(|value| *value > 0).unwrap_or(DEFAULT_TAB),
        theme_languages: w(root, "themeFontLang")
            .map(|node| languages(node).map(|lang| lang.map(str::to_owned)))
            .unwrap_or_default(),
        adjust_line_height_in_table: compatible("adjustLineHeightInTable"),
        split_page_break_and_paragraph_mark: compatible("splitPgBreakAndParaMark"),
        suppress_spacing_before_after_page_break: compatible("suppressSpBfAfterPgBrk"),
        gutter_at_top: enabled("gutterAtTop") && !print_layout_places_gutter,
        mirror_margins,
    })
}

fn unsupported(name: &str) -> BoxError {
    format!("unsupported body element: {name}").into()
}

fn moved_paragraph_mark(paragraph: Xml<'_>) -> bool {
    w(paragraph, "pPr")
        .and_then(|properties| w(properties, "rPr"))
        .is_some_and(|mark| w(mark, "moveFrom").is_some())
}

fn validate_move_ranges(body: Xml<'_>) -> Result<(), BoxError> {
    let mut ranges = HashMap::new();
    let mut moves = HashMap::<&str, u8>::new();
    let mut source_depth = 0;
    for node in body.descendants().filter(|node| word(*node)) {
        let (source, start) = match node.tag_name().name() {
            "moveFromRangeStart" => (true, true),
            "moveFromRangeEnd" => (true, false),
            "moveToRangeStart" => (false, true),
            "moveToRangeEnd" => (false, false),
            "p" if moved_paragraph_mark(node) => {
                // A moved paragraph mark removes a paragraph boundary, while
                // ordinary runs inside the move range remain in the document.
                // A surviving run or section requires a paragraph merge.
                if source_depth == 0
                    || w(node, "pPr")
                        .and_then(|props| w(props, "sectPr"))
                        .is_some()
                    || word_children(node).any(|child| {
                        !matches!(
                            child.tag_name().name(),
                            "pPr"
                                | "moveFrom"
                                | "del"
                                | "bookmarkStart"
                                | "bookmarkEnd"
                                | "proofErr"
                                | "commentRangeStart"
                                | "commentRangeEnd"
                                | "moveFromRangeStart"
                                | "moveFromRangeEnd"
                                | "moveToRangeStart"
                                | "moveToRangeEnd"
                        )
                    })
                {
                    return Err(
                        "A moved Word paragraph mark requires an unsupported paragraph merge."
                            .into(),
                    );
                }
                continue;
            }
            _ => continue,
        };
        crate::cancellation::checkpoint()?;
        // Ranges pair by numeric ID within each kind. Source and destination
        // ranges are related by name, and may have different IDs.
        let id = wstr(node, "id")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .ok_or("Word move range is missing a valid ID.")?;
        if start {
            let name = wstr(node, "name")
                .filter(|name| !name.trim().is_empty())
                .ok_or("Word move range is missing a name.")?;
            let kinds = moves.entry(name).or_default();
            let kind = if source { 1 } else { 2 };
            if *kinds & kind != 0 || ranges.insert((source, id), false).is_some() {
                return Err("Word move range has a duplicate start.".into());
            }
            *kinds |= kind;
            source_depth += usize::from(source);
        } else {
            match ranges.get_mut(&(source, id)) {
                Some(ended) if !*ended => *ended = true,
                _ => return Err("Word move range end has no matching start.".into()),
            }
            source_depth -= usize::from(source);
        }
    }
    if ranges.values().any(|ended| !ended) || moves.values().any(|kinds| *kinds != 3) {
        return Err("Word move range is missing an end or corresponding range.".into());
    }
    Ok(())
}

struct Renderer<'a, 'pictures, 'resolver> {
    styles: HashMap<String, Xml<'a>>,
    default_run: Option<Xml<'a>>,
    default_properties: Option<Xml<'a>>,
    default_paragraph: Option<String>,
    default_character: Option<String>,
    default_table: Option<String>,
    out: String,
    expansion: usize,
    measure: Option<ParagraphMeasure>,
    assets: &'pictures mut WordAssetResolver<'resolver>,
    cell_origin: Option<usize>,
    cell_exclusions: Vec<LineExclusion>,
    drawing_cache: HashMap<roxmltree::NodeId, Rc<WordDrawing>>,
    drawing_cache_bytes: usize,
    vml_templates: vml::Templates<'a>,
    fonts: FontCache<'a>,
    theme: Option<&'a WordThemeFonts>,
    line_pitch: Option<u32>,
    character_grid: Option<CharacterGrid>,
    grid_text: PendingText,
    settings: WordSettings,
}

type RPr = WordShapeRun;
type Xml<'a> = roxmltree::Node<'a, 'a>;

#[derive(Default)]
struct RunFormat<'a> {
    normal: RPr,
    fonts: FontNames<'a>,
    languages: [Option<&'a str>; 3],
    bold_complex: bool,
    italic_complex: bool,
    size_complex: Option<u32>,
    force_complex: bool,
    rtl: bool,
    kern_min: Option<u32>,
    spacing: i32,
    snap_to_grid: Option<bool>,
}

impl<'a> RunFormat<'a> {
    fn merge(&mut self, properties: Xml<'a>) {
        if let Some(families) = w(properties, "rFonts") {
            self.fonts.merge(families);
        }
        if let Some(lang) = w(properties, "lang") {
            for (old, new) in self.languages.iter_mut().zip(languages(lang)) {
                *old = new.or(*old);
            }
        }
        for (name, target) in [
            ("bCs", &mut self.bold_complex),
            ("iCs", &mut self.italic_complex),
            ("cs", &mut self.force_complex),
            ("rtl", &mut self.rtl),
        ] {
            if let Some(flag) = w(properties, name) {
                *target = off(wattr(flag, "val"));
            }
        }
        if let Some(size) = w(properties, "szCs") {
            self.size_complex = halfpt(wattr(size, "val"));
        }
        if let Some(kern) = w(properties, "kern") {
            self.kern_min = wstr(kern, "val")
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|&halfpoints| halfpoints <= 4096)
                .map(|halfpoints| halfpoints * 10);
        }
        if let Some(spacing) = w(properties, "spacing") {
            self.spacing = wstr(spacing, "val")
                .and_then(|value| value.parse::<i32>().ok())
                .filter(|spacing| (-31680..=31680).contains(spacing))
                .unwrap_or(0);
        }
        if let Some(flag) = w(properties, "snapToGrid") {
            self.snap_to_grid = Some(off(wattr(flag, "val")));
        }
    }
}

fn collect_blocks<'a>(
    container: Xml<'a>,
    depth: usize,
    blocks: &mut Vec<(Xml<'a>, usize)>,
) -> Result<(), BoxError> {
    if depth > 64 {
        return Err("Word content exceeds the container nesting limit".into());
    }
    for child in word_children(container) {
        match child.tag_name().name() {
            "p" if moved_paragraph_mark(child) => (),
            "p" | "tbl" => blocks.push((child, depth)),
            "ins" | "moveTo" | "customXml" => collect_blocks(child, depth + 1, blocks)?,
            "sdt" => {
                if let Some(content) = w(child, "sdtContent") {
                    collect_blocks(content, depth + 1, blocks)?;
                }
            }
            "del" | "moveFrom" | "sectPr" | "tcPr" | "customXmlPr" | "bookmarkStart"
            | "bookmarkEnd" | "proofErr" | "commentRangeStart" | "commentRangeEnd"
            | "moveFromRangeStart" | "moveFromRangeEnd" | "moveToRangeStart" | "moveToRangeEnd" => {
                ()
            }
            name => return Err(unsupported(name)),
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum LineSpacing {
    Exact(u32),
    Minimum(u32),
    Multiple(u32),
}

fn write_grid_line_height(
    css: &mut String,
    em: f64,
    minimum: Option<u32>,
    pitch: u32,
) -> std::fmt::Result {
    let pitch = pt(pitch);
    let minimum = pt(minimum.unwrap_or(0));
    write!(css, "line-height:max({em}em,{minimum},{pitch});line-height:round(up,max({em}em,{minimum},{pitch}),{pitch});")
}

struct ParagraphMeasure {
    width: u32,
    column_width: u32,
    left_indent: u32,
    remaining: u32,
    used: bool,
    font: u32,
    inline_height: u32,
    height: u32,
    before: u32,
    spacing: LineSpacing,
    page_markup: Option<String>,
    page_breaks: Vec<(usize, u32, Break)>,
    limits: Option<ParagraphLimits>,
    columns: Option<ParagraphColumns>,
    prefix_end: usize,
    pending_saved_break: bool,
    leading_saved_break: bool,
    floating_content: bool,
    exclusions: Vec<LineExclusion>,
    excluded_width: u32,
    excluded_right: u32,
    tab_stop: u32,
    rtl: bool,
    line_pitch: Option<u32>,
    grid_pitch: Option<u32>,
    text_room: Option<TextRoom>,
    planned_height: bool,
    move_before: Option<Break>,
}

const DEFAULT_TAB: u32 = 720;
const MAX_PARAGRAPH_EXCLUSIONS: usize = 64;

#[derive(Clone, Copy)]
struct LineExclusion {
    start: u32,
    end: u32,
    width: u32,
    left: bool,
}

fn move_exclusions(exclusions: &mut Vec<LineExclusion>, distance: u32) {
    exclusions.retain_mut(|exclusion| {
        exclusion.start = exclusion.start.saturating_sub(distance);
        exclusion.end = exclusion.end.saturating_sub(distance);
        exclusion.end > 0
    });
}

fn remaining_wrap(exclusions: &[LineExclusion]) -> u32 {
    exclusions
        .iter()
        .map(|exclusion| exclusion.end)
        .max()
        .unwrap_or(0)
}

fn clear_wrap(out: &mut String, exclusions: &mut Vec<LineExclusion>) -> Result<u32, BoxError> {
    let clearance = remaining_wrap(exclusions);
    exclusions.clear();
    if clearance > 0 {
        push(
            out,
            "<div class=\"wl-wrap-clearance\" style=\"clear:both\"></div>",
        )?;
    }
    Ok(clearance)
}

#[derive(Clone)]
struct ParagraphColumns {
    widths: Rc<[Column]>,
    slot: usize,
    indent: u32,
    first_capacity: u32,
    page_capacity: u32,
    after: u32,
}

impl ParagraphColumns {
    fn capacity(&self) -> u32 {
        self.capacity_at(self.slot)
    }

    fn capacity_at(&self, slot: usize) -> u32 {
        if slot < self.widths.len() {
            self.first_capacity
        } else {
            self.page_capacity
        }
    }

    fn changes_geometry(&self) -> bool {
        self.capacity() != self.page_capacity
            || self
                .widths
                .iter()
                .any(|column| column.width != self.widths[0].width)
    }
}

struct ParagraphLimits {
    current: u32,
    continuation: u32,
}

#[derive(Clone, Copy)]
struct TextRoom {
    first: u32,
    full: u32,
    before: u32,
    after: u32,
    widow_control: bool,
    keep_lines: bool,
}

struct TextLine {
    start: usize,
    end: usize,
    height: u32,
}

struct TextRowCell<'a> {
    paragraph: Xml<'a>,
    content: std::ops::Range<usize>,
    width: u32,
}

struct TextRow<'a> {
    cells: Vec<TextRowCell<'a>>,
    clip_cells: Vec<std::ops::Range<usize>>,
}

struct TextTable<'a, 'table> {
    rows: &'table [TextRow<'a>],
    heights: &'table [u32],
    offsets: &'table [usize],
    markup: &'table str,
    header_rows: usize,
}

struct RowFragment<'a> {
    markup: std::borrow::Cow<'a, str>,
    height: u32,
}

const TABLE_CELL_OVERHEAD: u32 = 90;

fn clip_table_row(
    cells: &[std::ops::Range<usize>],
    row: &str,
    height: u32,
) -> Result<RowFragment<'static>, BoxError> {
    let opening = format!(
        "<div class=\"wl-row-content\" style=\"max-height:{};overflow:hidden\">",
        pt(height.saturating_sub(TABLE_CELL_OVERHEAD))
    );
    let mut markup = String::new();
    let mut offset = 0;
    for cell in cells {
        push(&mut markup, &row[offset..cell.start])?;
        push(&mut markup, &opening)?;
        push(&mut markup, &row[cell.clone()])?;
        push(&mut markup, "</div>")?;
        offset = cell.end;
    }
    push(&mut markup, &row[offset..])?;
    Ok(RowFragment {
        markup: std::borrow::Cow::Owned(markup),
        height,
    })
}

fn bottom_cell_margin(properties: Xml<'_>, group: &str) -> Option<u32> {
    let margin = w(w(properties, group)?, "bottom")?;
    match wstr(margin, "type") {
        Some("nil") => Some(0),
        Some("dxa") | None => twip_value(wattr(margin, "w")),
        _ => None,
    }
}

enum GridBreak {
    Done,
    Line,
    Page,
}

impl ParagraphMeasure {
    fn new(
        column_width: u32,
        [left_indent, right_indent]: [u32; 2],
        indent: i32,
        spacing: LineSpacing,
        page_markup: Option<String>,
        limits: Option<ParagraphLimits>,
        tab_stop: u32,
    ) -> Self {
        let width = column_width
            .saturating_sub(left_indent + right_indent)
            .max(1);
        Self {
            width,
            column_width,
            left_indent,
            remaining: width.saturating_add_signed(-indent).max(1),
            used: false,
            font: 240,
            inline_height: 0,
            height: 0,
            before: 0,
            spacing,
            page_markup,
            page_breaks: Vec::new(),
            limits,
            columns: None,
            prefix_end: 0,
            pending_saved_break: false,
            leading_saved_break: false,
            floating_content: false,
            exclusions: Vec::new(),
            excluded_width: 0,
            excluded_right: 0,
            tab_stop,
            rtl: false,
            line_pitch: None,
            grid_pitch: None,
            text_room: None,
            planned_height: false,
            move_before: None,
        }
    }

    fn text(&mut self, text: &str, font: u32) -> Option<usize> {
        let measured = MeasuredText::new(text, font, None);
        self.measured_text(&measured, 0)
            .map(|cut| measured.offset(cut))
    }

    fn measured_text(&mut self, text: &MeasuredText<'_>, start: usize) -> Option<usize> {
        let mut breaks = text.breaks[text.breaks.partition_point(|&index| index < start)..]
            .iter()
            .copied()
            .peekable();
        for index in start..text.clusters.len() {
            self.clear_blocked_lines();
            if breaks.peek() == Some(&index) {
                breaks.next();
                let width =
                    text.word_width(index, breaks.peek().copied().unwrap_or(text.clusters.len()));
                if width <= self.width.saturating_sub(self.excluded_width)
                    && width > self.remaining
                    && self.used
                {
                    self.end_line();
                    self.clear_blocked_lines();
                }
            }
            let cluster = text.cluster(index);
            let font = text.clusters[index].size;
            let advance = if cluster == "\t" {
                self.tab_advance()
            } else {
                text.clusters[index].width
            };
            if self.used && advance > self.remaining && cluster != " " {
                self.end_line();
                self.clear_blocked_lines();
            }
            if !self.used
                && self.height != 0
                && self.limits.as_ref().is_some_and(|limits| {
                    let next = self.line_height(font.max(240));
                    next <= limits.continuation && self.height.saturating_add(next) > limits.current
                })
            {
                return Some(index);
            }
            self.font = self.font.max(font);
            if cluster == "\n" {
                self.end_line();
                continue;
            }
            let advance = if cluster == "\t" {
                self.tab_advance()
            } else {
                advance
            };
            self.remaining = self.remaining.saturating_sub(advance);
            self.used = true;
        }
        None
    }

    fn grid_line(
        &mut self,
        text: &MeasuredText<'_>,
        classes: &[GridClass],
        start: usize,
        pitch: u32,
        tabs: &mut Vec<(usize, u32)>,
    ) -> (usize, GridBreak) {
        let mut breaks = text.breaks[text.breaks.partition_point(|&index| index < start)..]
            .iter()
            .copied()
            .peekable();
        let mut cursor = GridCursor::default();
        for index in start..text.clusters.len() {
            self.clear_blocked_lines();
            let cluster = text.cluster(index);
            let font = text.clusters[index].size;
            if breaks.peek() == Some(&index) {
                breaks.next();
                let word = index..breaks.peek().copied().unwrap_or(text.clusters.len());
                let width = character_grid::word_width(text, classes, word.clone(), pitch, cursor);
                if self.used
                    && width > self.remaining
                    && character_grid::word_width(text, classes, word, pitch, GridCursor::default())
                        <= self.width.saturating_sub(self.excluded_width)
                {
                    self.end_line();
                    return (index, GridBreak::Line);
                }
            }
            let tab = cluster == "\t";
            let advance = if tab {
                cursor = GridCursor::default();
                self.tab_advance()
            } else {
                cursor.advance(classes[index], text.clusters[index].width, pitch)
            };
            if self.used && advance > self.remaining && cluster != " " {
                self.end_line();
                return (index, GridBreak::Line);
            }
            if !self.used
                && self.height != 0
                && self.limits.as_ref().is_some_and(|limits| {
                    let line = self.line_height(font.max(240));
                    line <= limits.continuation && self.height.saturating_add(line) > limits.current
                })
            {
                return (index, GridBreak::Page);
            }
            self.font = self.font.max(font);
            if cluster == "\n" {
                self.end_line();
                return (index + 1, GridBreak::Line);
            }
            if tab {
                tabs.push((index, advance));
            }
            self.remaining = self.remaining.saturating_sub(advance);
            self.used = true;
        }
        (text.clusters.len(), GridBreak::Done)
    }

    fn line_height(&self, font: u32) -> u32 {
        let height = match self.spacing {
            LineSpacing::Exact(value) => value,
            LineSpacing::Minimum(value) => value.max(font * 6 / 5),
            LineSpacing::Multiple(value) => {
                (u64::from(font) * u64::from(value) / 200).min(u64::from(u32::MAX)) as u32
            }
        };
        self.snap_line_height(height)
    }

    fn snap_line_height(&self, height: u32) -> u32 {
        let height = height.max(1);
        self.line_pitch
            .map_or(height, |pitch| height.div_ceil(pitch).saturating_mul(pitch))
    }

    fn end_line(&mut self) {
        self.height = self.height.saturating_add(
            self.line_height(self.font)
                .max(self.snap_line_height(self.inline_height)),
        );
        self.remaining = self.width;
        self.font = 240;
        self.inline_height = 0;
        self.used = false;
        self.excluded_width = 0;
        self.update_exclusions();
    }

    fn end_line_below_wrap(&mut self, font: u32) -> u32 {
        self.font = self.font.max(font);
        self.update_exclusions();
        let line_is_wrapped = self.excluded_width > 0;
        self.end_line();
        if !line_is_wrapped {
            return 0;
        }
        let normal_start = self.height;
        let next_height = self.line_height(font.max(240));
        loop {
            let line_end = self.height.saturating_add(next_height);
            let Some(end) = self
                .exclusions
                .iter()
                .filter(|entry| entry.start < line_end && entry.end > self.height)
                .map(|entry| entry.end)
                .max()
            else {
                break;
            };
            self.height = end;
        }
        self.exclusions.retain(|entry| entry.end > self.height);
        self.update_exclusions();
        self.height - normal_start
    }

    fn inline_box(&mut self, width: u32, height: u32) -> bool {
        self.clear_blocked_lines();
        let measured_width = width.min(self.width);
        let height = (u64::from(height) * u64::from(measured_width) / u64::from(width)) as u32;
        if self.used && measured_width > self.remaining {
            self.end_line();
            self.clear_blocked_lines();
        }
        if !self.used
            && self.height != 0
            && self.limits.as_ref().is_some_and(|limits| {
                let next = self
                    .line_height(self.font)
                    .max(self.snap_line_height(height));
                next <= limits.continuation && self.height.saturating_add(next) > limits.current
            })
        {
            return false;
        }
        self.used = true;
        self.remaining = self.remaining.saturating_sub(measured_width);
        self.inline_height = self.inline_height.max(height);
        true
    }

    fn empty_fragment(&self, output_end: usize) -> bool {
        output_end == self.prefix_end && self.height == 0 && !self.used && !self.floating_content
    }

    fn take_height(&mut self) -> u32 {
        if !std::mem::take(&mut self.planned_height) {
            self.end_line();
        }
        std::mem::take(&mut self.height)
    }

    fn advance(&mut self, kind: Break) {
        self.floating_content = false;
        self.exclusions.clear();
        self.excluded_width = 0;
        self.excluded_right = 0;
        self.remaining = self.width;
        if let Some(columns) = &mut self.columns {
            columns.slot = pagination::next_slot(columns.slot, columns.widths.len(), kind);
            self.column_width = columns.widths[columns.slot % columns.widths.len()].width;
            self.width = self.column_width.saturating_sub(columns.indent).max(1);
            self.remaining = self.width;
            if let Some(limits) = &mut self.limits {
                let capacity = columns.capacity();
                limits.current = capacity.saturating_sub(columns.after).max(1);
                limits.continuation = limits.current;
            }
        }
    }

    fn following_column(&self) -> Self {
        let right = self
            .column_width
            .saturating_sub(self.width + self.left_indent);
        let mut continuation = Self::new(
            self.column_width,
            [self.left_indent, right],
            0,
            self.spacing,
            None,
            None,
            self.tab_stop,
        );
        continuation.columns.clone_from(&self.columns);
        continuation.rtl = self.rtl;
        continuation.line_pitch = self.line_pitch;
        continuation.advance(Break::Column);
        continuation
    }

    fn tab_advance(&self) -> u32 {
        let cursor = self
            .width
            .saturating_sub(self.remaining)
            .saturating_sub(self.excluded_right);
        self.tab_stop - cursor % self.tab_stop
    }

    fn exclude(&mut self, exclusion: LineExclusion) {
        self.exclusions.retain(|current| current.end > self.height);
        if self.exclusions.len() == MAX_PARAGRAPH_EXCLUSIONS || exclusion.start >= exclusion.end {
            return;
        }
        self.exclusions.push(exclusion);
        self.update_exclusions();
    }

    fn update_exclusions(&mut self) {
        let line_end = self.height.saturating_add(self.line_height(self.font));
        let mut sides = [0, 0];
        for obstruction in &self.exclusions {
            if obstruction.start < line_end && obstruction.end > self.height {
                let side = usize::from(obstruction.left);
                let indent = if obstruction.left {
                    self.left_indent
                } else {
                    self.column_width
                        .saturating_sub(self.width + self.left_indent)
                };
                sides[side] = sides[side].max(obstruction.width.saturating_sub(indent));
            }
        }
        let occupied = sides[0].saturating_add(sides[1]).min(self.width);
        self.remaining = self
            .remaining
            .saturating_add(self.excluded_width)
            .saturating_sub(occupied)
            .min(self.width.saturating_sub(occupied));
        self.excluded_width = occupied;
        self.excluded_right = sides[0];
    }

    fn clear_blocked_lines(&mut self) {
        while !self.used && self.remaining == 0 && self.excluded_width == self.width {
            let Some(end) = self
                .exclusions
                .iter()
                .filter(|entry| entry.end > self.height)
                .map(|entry| entry.end)
                .min()
            else {
                break;
            };
            self.height = end;
            self.update_exclusions();
        }
    }
}

fn glyph_advance(ch: char, font: u32) -> u32 {
    match ch {
        '\n' => 0,
        ' ' | 'i' | 'l' | '!' | '.' | ',' | ':' | ';' | '\'' => font / 3,
        'M' | 'W' | '@' => font * 4 / 5,
        '\u{00ad}' | '\u{300}'..='\u{36f}' | '\u{200b}'..='\u{200d}' => 0,
        '\u{2e80}'..='\u{a4cf}'
        | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff01}'..='\u{ff60}'
        | '\u{1f000}'..='\u{3ffff}' => font,
        _ => font * 3 / 5,
    }
}

struct PageFlow {
    measures: Vec<Block>,
    offsets: Vec<usize>,
    capacity: u32,
    columns: Option<ParagraphColumns>,
    pending_saved_break: bool,
    exclusions: Vec<LineExclusion>,
    available: Option<u32>,
}

impl PageFlow {
    fn push(&mut self, end: usize, height: u32, break_before: Option<Break>, keep_next: bool) {
        let break_before = if std::mem::take(&mut self.pending_saved_break) {
            break_before
                .filter(|kind| *kind == Break::Page)
                .or(Some(Break::SavedPage))
        } else {
            break_before
        };
        self.measures.push(Block {
            height,
            break_before,
            keep_next,
        });
        self.offsets.push(end);
    }
}

fn word(node: roxmltree::Node<'_, '_>) -> bool {
    node.is_element()
        && node
            .tag_name()
            .namespace()
            .is_some_and(|uri| W_NS.contains(&uri))
}

fn final_word_descendants(node: Xml<'_>) -> impl Iterator<Item = Xml<'_>> {
    let mut deletion_end = 0;
    node.descendants().filter(move |node| {
        if !word(*node) || node.range().start < deletion_end {
            return false;
        }
        if matches!(node.tag_name().name(), "del" | "moveFrom") {
            deletion_end = node.range().end;
            return false;
        }
        true
    })
}

fn word_children(node: Xml<'_>) -> impl Iterator<Item = Xml<'_>> {
    const MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
    let mut children = node.children();
    let mut branches: Vec<roxmltree::Children<'_, '_>> = Vec::new();
    std::iter::from_fn(move || loop {
        let node = match branches.last_mut() {
            Some(branch) => match branch.next() {
                Some(node) => node,
                None => {
                    branches.pop();
                    continue;
                }
            },
            None => children.next()?,
        };
        if word(node) {
            return Some(node);
        }
        if !node.has_tag_name((MC, "AlternateContent")) {
            continue;
        }
        let choice = node.children().find(|choice| {
            choice.has_tag_name((MC, "Choice"))
                && choice.attribute("Requires").is_some_and(|requires| {
                    let mut prefixes = requires.split_ascii_whitespace().peekable();
                    prefixes.peek().is_some()
                        && prefixes.all(|prefix| {
                            choice.lookup_namespace_uri(Some(prefix)).is_some_and(|ns| {
                                W_NS.contains(&ns)
                                    || WORD_DRAWING_NS.contains(&ns)
                                    || ns == crate::layout::MODEL3D_NS
                                    || ns == crate::layout::MODEL3D_ANIMATION_NS
                                    || matches!(ns, WORD_CANVAS_NS | WORD_SHAPE_NS | WP14_NS)
                            })
                        })
                })
        });
        if let Some(branch) =
            choice.or_else(|| node.children().find(|n| n.has_tag_name((MC, "Fallback"))))
        {
            branches.push(branch.children());
        }
    })
}

fn nonprinting_run_element(name: &str) -> bool {
    matches!(
        name,
        "rPr"
            | "lastRenderedPageBreak"
            | "instrText"
            | "fldChar"
            | "footnoteReference"
            | "endnoteReference"
            | "commentReference"
    )
}

fn full_width_break(node: Xml<'_>) -> bool {
    node.has_tag_name("br")
        && matches!(wstr(node, "type"), None | Some("textWrapping"))
        && wstr(node, "clear") == Some("all")
}

fn w<'i>(n: roxmltree::Node<'i, 'i>, name: &str) -> Option<roxmltree::Node<'i, 'i>> {
    n.children()
        .find(|c| word(*c) && c.tag_name().name() == name)
}
pub(crate) fn wattr(n: roxmltree::Node, name: &str) -> Option<String> {
    wstr(n, name).map(str::to_owned)
}
fn wstr<'a>(n: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    W_NS.iter().find_map(|uri| n.attribute((*uri, name)))
}
fn off(v: Option<String>) -> bool {
    matches!(
        v.as_deref().map(str::trim),
        None | Some("1" | "true" | "on")
    )
}
fn esc(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}
fn push(out: &mut String, s: &str) -> Result<(), BoxError> {
    if out.len() + s.len() > MAX_OUTPUT {
        return Err("output size limit exceeded".into());
    }
    out.push_str(s);
    Ok(())
}

fn append_paragraph_css(out: &mut String, css: &str) -> Result<(), BoxError> {
    if out.len() + css.len() > MAX_OUTPUT {
        return Err("output size limit exceeded".into());
    }
    let style_end = out
        .strip_suffix("\">")
        .ok_or("paragraph opening has no style attribute ending")?
        .len();
    out.insert_str(style_end, css);
    Ok(())
}

/// Whitelisted CSS length from a twips integer, else None.
fn twip_value(v: Option<String>) -> Option<u32> {
    integer_twips(v.as_deref()?.trim())
}

fn integer_twips(v: &str) -> Option<u32> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse().ok().filter(|&t| t <= 100 * 1440)
}

fn page_twips(value: Option<&str>) -> Option<u32> {
    let value = value?.trim();
    if let Some(twips) = integer_twips(value) {
        return Some(twips);
    }
    // Strict OOXML also permits decimal lengths with explicit units.
    let unit_start = value.len().checked_sub(2)?;
    let scale = match value.get(unit_start..)? {
        "mm" => 1440.0 / 25.4,
        "cm" => 1440.0 / 2.54,
        "in" => 1440.0,
        "pt" => 20.0,
        "pc" | "pi" => 240.0,
        _ => return None,
    };
    let length = &value[..unit_start];
    let (integer, fraction) = length
        .split_once('.')
        .map_or((length, None), |(a, b)| (a, Some(b)));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits(integer) || fraction.is_some_and(|fraction| !digits(fraction)) {
        return None;
    }
    let twips = (length.parse::<f64>().ok()? * scale).round();
    (0.0..=144000.0).contains(&twips).then_some(twips as u32)
}

fn pt(t: u32) -> String {
    format!("{}pt", f64::from(t) / 20.0)
}

/// Whitelisted color: 6 hex digits or `auto`.
fn color(v: Option<String>) -> Option<String> {
    let v = v?;
    if v == "auto" {
        return Some("auto".into());
    }
    if v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("#{v}"));
    }
    None
}
/// Half-point size to pt string.
fn halfpt(v: Option<String>) -> Option<u32> {
    let v = v?;
    let v = v.trim();
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: u32 = v.parse().ok()?;
    if h == 0 || h > 4096 {
        return None;
    }
    Some(h * 10)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GutterEdge {
    Top,
    Right,
    Left,
}

#[derive(Clone, Copy)]
struct Page {
    width: u32,
    height: u32,
    margins: [u32; 4],
    gutter: u32,
    gutter_edge: GutterEdge,
    mirror_margins: bool,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            width: 12240,
            height: 15840,
            margins: [1440; 4],
            gutter: 0,
            gutter_edge: GutterEdge::Left,
            mirror_margins: false,
        }
    }
}

impl Page {
    fn from_section(section: Option<Xml<'_>>, fallback: Self, settings: &WordSettings) -> Self {
        let size = section.and_then(|section| w(section, "pgSz"));
        let margins = section.and_then(|section| w(section, "pgMar"));
        let dim = |name, default| {
            size.and_then(|node| page_twips(wstr(node, name)))
                .filter(|&value| value > 0)
                .unwrap_or(default)
        };
        // Keep the unadjusted margins for section inheritance.
        let gutter = margins
            .and_then(|node| page_twips(wstr(node, "gutter")))
            .unwrap_or(fallback.gutter);
        let gutter_edge = if gutter == 0 {
            GutterEdge::Left
        } else if settings.gutter_at_top {
            GutterEdge::Top
        } else if section
            .and_then(|section| w(section, "rtlGutter"))
            .is_some_and(|flag| off(wattr(flag, "val")))
        {
            GutterEdge::Right
        } else {
            GutterEdge::Left
        };
        Self {
            width: dim("w", fallback.width),
            height: dim("h", fallback.height),
            margins: std::array::from_fn(|index| {
                let name = ["top", "right", "bottom", "left"][index];
                margins
                    .and_then(|node| {
                        let value = wstr(node, name)?.trim();
                        // A negative top or bottom margin fixes its magnitude
                        // even if a header or footer would extend beyond it.
                        let distance = if matches!(index, 0 | 2) {
                            if let Some(unsigned) = value.strip_prefix('+') {
                                return integer_twips(unsigned);
                            }
                            value.strip_prefix('-').unwrap_or(value)
                        } else {
                            value
                        };
                        if distance.starts_with(char::is_whitespace) {
                            return None;
                        }
                        page_twips(Some(distance))
                    })
                    .unwrap_or(fallback.margins[index])
            }),
            gutter,
            gutter_edge,
            mirror_margins: settings.mirror_margins,
        }
    }

    fn effective_margins(&self) -> [u32; 4] {
        let mut margins = self.margins;
        let index = match self.gutter_edge {
            GutterEdge::Top => 0,
            GutterEdge::Right => 1,
            GutterEdge::Left => 3,
        };
        margins[index] += self.gutter;
        margins
    }

    fn same_layout(&self, other: Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.mirror_margins == other.mirror_margins
            && self.effective_margins() == other.effective_margins()
    }

    fn content_width(&self) -> u32 {
        let [_, right, _, left] = self.effective_margins();
        self.width.saturating_sub(left + right).max(1)
    }

    fn content_height(&self) -> u32 {
        let [top, _, bottom, _] = self.effective_margins();
        self.height.saturating_sub(top + bottom).max(1)
    }

    fn opening(&self) -> String {
        let [top, right, bottom, left] = self.effective_margins().map(pt);
        let (class, padding_right, padding_left, sides) = if self.mirror_margins {
            (
                " wl-mirror",
                "var(--wl-right)",
                "var(--wl-left)",
                format!("--wl-odd-right:{right};--wl-odd-left:{left}"),
            )
        } else {
            (
                "",
                right.as_str(),
                left.as_str(),
                format!("--wl-right:{right};--wl-left:{left}"),
            )
        };
        format!(
            "<div class=\"wl-page{class}\" style=\"width:{};--wl-page-height:{};padding:{top} {padding_right} {bottom} {padding_left};--wl-page-width:{};--wl-text-width:{};--wl-text-height:{};--wl-top:{top};--wl-bottom:{bottom};{sides}\"><div class=\"wl-body\">",
            pt(self.width), pt(self.height), pt(self.width), pt(self.content_width()), pt(self.content_height()),
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Column {
    width: u32,
    gap: u32,
}

#[derive(PartialEq, Eq)]
struct Columns {
    slots: Rc<[Column]>,
    separator: bool,
    custom: bool,
    rtl: bool,
}

struct Area<'a> {
    columns: &'a Columns,
    offset: u32,
    height: u32,
}

impl Area<'_> {
    fn capacity(&self, slot: usize) -> u32 {
        if slot < self.columns.slots.len() {
            self.height - self.offset
        } else {
            self.height
        }
    }

    fn open(&self, result: &mut String, column: usize, first_page: bool) -> Result<(), BoxError> {
        let offset = if first_page { self.offset } else { 0 };
        push(
            result,
            &format!(
                "<div class=\"wl-area\" style=\"--wl-area-y:{}\">",
                pt(offset)
            ),
        )?;
        if self.columns.grid() {
            push(result, &self.columns.opening())?;
            push(result, &self.columns.column_opening(column))?;
        }
        Ok(())
    }

    fn close(&self, result: &mut String) -> Result<(), BoxError> {
        if self.columns.grid() {
            push(result, self.columns.column_end())?;
            push(result, "</div>")?;
        }
        push(result, "</div>")
    }
}

impl Columns {
    fn read(section: Option<Xml<'_>>, page: Page) -> Result<Self, BoxError> {
        let element = section.and_then(|section| w(section, "cols"));
        let separator = element
            .and_then(|node| wattr(node, "sep"))
            .is_some_and(|value| off(Some(value)));
        let custom = element
            .is_some_and(|node| wattr(node, "equalWidth").is_some_and(|value| !off(Some(value))));
        let mut slots = Vec::new();
        if custom {
            let element = element.unwrap();
            let children = element
                .children()
                .filter(|node| word(*node) && node.has_tag_name("col"));
            for child in children.take(46) {
                let width = page_twips(wstr(child, "w"))
                    .filter(|value| *value > 0)
                    .ok_or("Word column width is missing or out of range")?;
                let gap = wstr(child, "space")
                    .map(|value| {
                        page_twips(Some(value)).ok_or("Word column spacing is out of range")
                    })
                    .transpose()?
                    .unwrap_or(0);
                slots.push(Column { width, gap });
            }
        } else {
            let count = element
                .and_then(|node| wattr(node, "num"))
                .map_or(Ok(1), |value| value.parse::<u32>())?;
            if !(1..=45).contains(&count) {
                return Err("Word column count is out of range".into());
            }
            let gap = if count == 1 {
                0
            } else {
                element
                    .and_then(|node| wstr(node, "space"))
                    .map(|value| {
                        page_twips(Some(value)).ok_or("Word column spacing is out of range")
                    })
                    .transpose()?
                    .unwrap_or(720)
            };
            let width = page.content_width().saturating_sub(gap * (count - 1)) / count;
            slots.resize(count as usize, Column { width, gap });
        }
        if !(1..=45).contains(&slots.len()) {
            return Err("Word column count is out of range".into());
        }
        slots.last_mut().unwrap().gap = 0;
        if slots.iter().any(|col| col.width == 0)
            || slots.iter().map(|col| col.width + col.gap).sum::<u32>() > page.content_width()
        {
            return Err("Word columns exceed the usable width of the page".into());
        }
        let rtl = (custom || slots.len() > 1)
            && section
                .and_then(|section| w(section, "bidi"))
                .is_some_and(|flag| off(wattr(flag, "val")));
        Ok(Self {
            slots: slots.into(),
            separator,
            custom,
            rtl,
        })
    }

    fn grid(&self) -> bool {
        self.custom || self.slots.len() > 1
    }

    fn opening(&self) -> String {
        let separator = if self.separator {
            " wl-column-separators"
        } else {
            ""
        };
        let direction = if self.rtl { " wl-columns-rtl" } else { "" };
        if self.custom {
            let mut tracks = Vec::with_capacity(self.slots.len() * 2);
            for (index, col) in self.slots.iter().enumerate() {
                if index > 0 {
                    tracks.push(pt(self.slots[index - 1].gap));
                }
                tracks.push(pt(col.width));
            }
            return format!(
                "<div class=\"wl-columns{separator}{direction}\" style=\"grid-template-columns:{}\">",
                tracks.join(" ")
            );
        }
        format!(
            "<div class=\"wl-columns{separator}{direction}\" style=\"--wl-gap:{};grid-template-columns:repeat({},minmax(0,1fr))\">",
            pt(self.slots[0].gap), self.slots.len()
        )
    }

    fn column_opening(&self, index: usize) -> String {
        if !self.custom {
            let physical = if self.rtl {
                self.slots.len() - 1 - index
            } else {
                index
            };
            return format!("<div class=\"wl-column\"><div style=\"display:contents;--wl-column-x:calc((100% + var(--wl-gap)) * {physical})\">");
        }
        let start: u32 = self.slots[..index]
            .iter()
            .map(|col| col.width + col.gap)
            .sum();
        // Floating drawings use a physical left coordinate even in RTL columns.
        let left = if self.rtl {
            format!(
                "calc(var(--wl-text-width) - {})",
                pt(start + self.slots[index].width)
            )
        } else {
            pt(start)
        };
        let placement = index * 2 + 1;
        let gap = index
            .checked_sub(1)
            .map_or(0, |previous| self.slots[previous].gap);
        format!(
            "<div class=\"wl-column\" style=\"grid-column:{placement};--wl-column-x:{left};--wl-prev-gap:{}\">",
            pt(gap)
        )
    }

    fn column_end(&self) -> &'static str {
        if self.custom {
            "</div>"
        } else {
            "</div></div>"
        }
    }
}

const PAGE_OPENING: &str = "<style>\
    .wl-page{box-sizing:border-box;min-height:var(--wl-page-height);background:#fff;color:#000;font-family:serif;font-size:12pt;isolation:isolate}\
    .wl-mirror{--wl-right:var(--wl-odd-right);--wl-left:var(--wl-odd-left)}\
    .wl-mirror:nth-child(even){--wl-right:var(--wl-odd-left);--wl-left:var(--wl-odd-right)}\
    .wl-page:nth-child(odd){--wl-inside:0;--wl-outside:1;--wl-inside-x:calc(0pt - var(--wl-left));--wl-outside-x:var(--wl-text-width);--wl-inside-width:var(--wl-left);--wl-outside-width:var(--wl-right)}\
    .wl-page:nth-child(even){--wl-inside:1;--wl-outside:0;--wl-inside-x:var(--wl-text-width);--wl-outside-x:calc(0pt - var(--wl-left));--wl-inside-width:var(--wl-right);--wl-outside-width:var(--wl-left)}\
    .wl-page+.wl-page{break-before:page}.wl-body,.wl-area{display:flow-root;position:relative}\
    .wl-p{margin:0;white-space:pre-wrap;overflow-wrap:anywhere;font-kerning:none;tab-size:var(--wl-tab-size,36pt)}.wl-pagebreak{break-before:page}\
    .wl-columns{display:grid;column-gap:var(--wl-gap,0pt)}.wl-column{position:relative;min-width:0}\
    .wl-columns-rtl{direction:rtl}.wl-columns-rtl>.wl-column{direction:ltr}\
    .wl-column-separators>.wl-column+.wl-column:before{content:'';position:absolute;inset-block:0;left:calc(var(--wl-prev-gap,var(--wl-gap)) / -2);border-left:1px solid #888}\
    .wl-columns-rtl.wl-column-separators>.wl-column+.wl-column:before{left:auto;right:calc(var(--wl-prev-gap,var(--wl-gap)) / -2)}\
    .wl-floating{position:absolute;pointer-events:none}.wl-anchor-origin{display:block;height:0}.wl-cell-origin{position:relative}\
    .wl-skipped{color:#6c5353;font-style:italic}\
    @media screen{.wl-page+.wl-page{margin-top:1rem}}\
    @media print{.wl-page{min-height:0}}\
    </style><div data-docredock-pagination=\"estimated\"";
const PAGE_END: &str = "</div></div>";

#[derive(PartialEq, Eq)]
enum SectionStart {
    Page,
    Column,
    Odd,
    Even,
    Continuous,
}

struct Section<'a> {
    start: SectionStart,
    end: usize,
    properties: Option<Xml<'a>>,
    page: Page,
    line_pitch: Option<u32>,
    character_grid: Option<CharacterGrid>,
}

#[derive(Default)]
struct SectionBreaks {
    columns: Vec<usize>,
    continuous: Vec<usize>,
}

struct KeepGroup {
    following_count: usize,
    height: u32,
}

fn sections<'a>(
    body: Xml<'a>,
    blocks: &[(Xml<'a>, usize)],
    normal_font_size: u32,
    settings: &WordSettings,
) -> Vec<Section<'a>> {
    let mut preceding_page = Page::default();
    let mut sections: Vec<_> = blocks
        .iter()
        .enumerate()
        .filter(|(_, (block, _))| block.has_tag_name("p"))
        .filter_map(|(i, &(block, _))| Some((i + 1, Some(w(w(block, "pPr")?, "sectPr")?))))
        .chain(std::iter::once((blocks.len(), w(body, "sectPr"))))
        .map(|(end, properties)| {
            let start = match properties
                .and_then(|section| w(section, "type"))
                .and_then(|kind| wattr(kind, "val"))
                .as_deref()
            {
                Some("oddPage") => SectionStart::Odd,
                Some("evenPage") => SectionStart::Even,
                Some("nextColumn") => SectionStart::Column,
                Some("continuous") => SectionStart::Continuous,
                _ => SectionStart::Page,
            };
            let page = Page::from_section(properties, preceding_page, settings);
            preceding_page = page;
            let grid = properties.and_then(|node| w(node, "docGrid"));
            let line_pitch = grid
                .filter(|grid| {
                    matches!(
                        wstr(*grid, "type"),
                        Some("lines" | "linesAndChars" | "snapToChars")
                    )
                })
                .and_then(|grid| twip_value(wattr(grid, "linePitch")))
                .filter(|&pitch| pitch > 0);
            let character_grid = grid.and_then(|grid| {
                CharacterGrid::read(
                    wstr(grid, "type"),
                    wstr(grid, "charSpace"),
                    normal_font_size,
                )
            });
            Section {
                start,
                end,
                properties,
                page,
                line_pitch,
                character_grid,
            }
        })
        .collect();
    // Continuous sections can omit page properties shared with the following
    // section. The section's explicit page dimensions and margins still win.
    for i in (0..sections.len() - 1).rev() {
        if sections[i].start == SectionStart::Continuous {
            sections[i].page =
                Page::from_section(sections[i].properties, sections[i + 1].page, settings);
        }
    }
    sections
}

impl<'a> Renderer<'a, '_, '_> {
    fn pages(mut self, body: Xml<'a>) -> Result<String, BoxError> {
        let mut blocks = Vec::new();
        collect_blocks(body, 0, &mut blocks)?;
        let normal_size = if body.descendants().any(|node| {
            word(node) && node.has_tag_name("docGrid") && wstr(node, "type") == Some("snapToChars")
        }) {
            self.normal_font_size()?
        } else {
            240
        };
        let sections = sections(body, &blocks, normal_size, &self.settings);
        let mut result = PAGE_OPENING.to_string();
        if self.settings.tab_stop != DEFAULT_TAB {
            write!(
                result,
                " style=\"--wl-tab-size:{}\"",
                pt(self.settings.tab_stop)
            )?;
        }
        result.push('>');
        let mut page_count = 0;
        let mut previous_page = None::<Page>;
        let mut last_height = 0;
        let (mut section_start, mut block_start) = (0, 0);
        while let Some(section) = sections.get(section_start) {
            let page = section.page;
            self.line_pitch = section.line_pitch;
            self.character_grid = section.character_grid;
            let columns = Columns::read(section.properties, page)?;
            if let Some(previous) = previous_page {
                let next_is_odd = page_count % 2 == 0;
                if (section.start == SectionStart::Odd && !next_is_odd)
                    || (section.start == SectionStart::Even && next_is_odd)
                {
                    push(&mut result, &previous.opening())?;
                    push(&mut result, PAGE_END)?;
                    page_count += 1;
                }
            }
            let mut next = section_start + 1;
            let mut breaks = SectionBreaks::default();
            while let Some(section) = sections.get(next) {
                if !matches!(
                    section.start,
                    SectionStart::Continuous | SectionStart::Column
                ) || !section.page.same_layout(page)
                    || section.line_pitch != self.line_pitch
                    || section.character_grid != self.character_grid
                    || Columns::read(section.properties, page)? != columns
                {
                    break;
                }
                let boundary = sections[next - 1].end - block_start;
                if section.start == SectionStart::Column {
                    breaks.columns.push(boundary);
                } else {
                    breaks.continuous.push(boundary);
                }
                next += 1;
            }
            let block_end = sections[next - 1].end;
            let stacked = section.start == SectionStart::Continuous
                && previous_page.is_some_and(|previous| previous.same_layout(page))
                && last_height < page.content_height();
            let section_blocks = &blocks[block_start..block_end];
            let area = Area {
                columns: &columns,
                offset: if stacked { last_height } else { 0 },
                height: page.content_height(),
            };
            let (added, height) = self.emit_variable_section(
                &mut result,
                page,
                &area,
                stacked,
                section_blocks,
                &breaks,
            )?;
            page_count += added;
            last_height = height;
            previous_page = Some(page);
            section_start = next;
            block_start = block_end;
        }
        push(&mut result, "</div>")?;
        Ok(result)
    }

    fn emit_variable_section(
        &mut self,
        result: &mut String,
        page: Page,
        area: &Area<'_>,
        stacked: bool,
        blocks: &[(Xml<'a>, usize)],
        breaks: &SectionBreaks,
    ) -> Result<(usize, u32), BoxError> {
        let columns = area.columns;
        let count = columns.slots.len();
        let opening = page.opening();
        if stacked {
            result.truncate(result.len() - PAGE_END.len());
        } else {
            push(result, &opening)?;
        }
        area.open(result, 0, true)?;
        let (mut slot, mut used, mut opened) = (0, 0u32, 0);
        let mut has_content = false;
        let mut pending_saved_break = false;
        let mut exclusions = Vec::new();
        let mut page_used = area.offset;
        let mut block_index = 0;
        let mut keep_until = 0;
        while let Some(&(block, depth)) = blocks.get(block_index) {
            crate::cancellation::checkpoint()?;
            let capacity = area.capacity(slot);
            let mut flow = self.measure_block(block, depth, area, slot, used, &exclusions)?;
            let first = flow.measures[0];
            let shares_page = stacked && slot < count;
            let break_before = if pending_saved_break {
                first
                    .break_before
                    .filter(|kind| *kind == Break::Page)
                    .or(Some(Break::SavedPage))
            } else {
                first.break_before
            };
            // Word 2010 sometimes saves a spurious page marker at a continuous
            // section start. Preserve the shared page when the first block fits.
            let continuous_boundary = shares_page && block_index == 0
                || breaks.continuous.binary_search(&block_index).is_ok();
            let spurious_boundary = continuous_boundary
                && break_before == Some(Break::SavedPage)
                && used.saturating_add(first.height) <= capacity;
            let mut next =
                break_before.filter(|_| (has_content || shares_page) && !spurious_boundary);
            if next.is_none() && has_content && breaks.columns.binary_search(&block_index).is_ok() {
                next = Some(Break::Column);
            }
            if next.is_none() && used.saturating_add(first.height) > capacity {
                if has_content && first.height <= capacity {
                    next = Some(Break::Column);
                } else if shares_page && first.height <= area.height {
                    next = Some(Break::Page);
                } else if has_content {
                    next = Some(Break::Column);
                }
            }
            if block_index >= keep_until
                && flow
                    .measures
                    .last()
                    .is_some_and(|measure| measure.keep_next)
                && (flow.measures.len() == 1 || Self::can_paginate_text_lines(block))
            {
                let candidate = std::mem::take(&mut self.out);
                let end = breaks
                    .columns
                    .get(
                        breaks
                            .columns
                            .partition_point(|&start| start <= block_index),
                    )
                    .copied()
                    .unwrap_or(blocks.len());
                let height = flow
                    .measures
                    .iter()
                    .map(|measure| measure.height)
                    .fold(0, u32::saturating_add);
                let kept = self.keep_group(
                    &blocks[block_index + 1..end],
                    area,
                    slot,
                    height,
                    &flow.exclusions,
                )?;
                self.out = candidate;
                if let Some(kept) = kept {
                    // A measured chain is consumed once, including when it spans pages.
                    keep_until = block_index + kept.following_count + 1;
                    if next.is_none()
                        && (used != 0 || shares_page)
                        && used.saturating_add(kept.height) > capacity
                    {
                        next = Some(if shares_page && kept.height > capacity {
                            Break::Page
                        } else {
                            Break::Column
                        });
                    }
                }
            }
            if let Some(kind) = next {
                page_used = page_used.max(
                    used.saturating_add(remaining_wrap(&exclusions))
                        .saturating_add(if slot < count { area.offset } else { 0 }),
                );
                slot = pagination::next_slot(slot, count, kind);
                used = 0;
                flow = self.measure_block(block, depth, area, slot, 0, &[])?;
            }
            pending_saved_break = flow.pending_saved_break;
            exclusions = std::mem::take(&mut flow.exclusions);
            for (index, measure) in flow.measures.iter().enumerate() {
                if index != 0 {
                    slot = pagination::next_slot(
                        slot,
                        count,
                        measure.break_before.unwrap_or(Break::Column),
                    );
                    used = 0;
                }
                if opened != slot {
                    if opened / count != slot / count {
                        area.close(result)?;
                        push(result, PAGE_END)?;
                        push(result, &opening)?;
                        area.open(result, slot % count, false)?;
                        page_used = 0;
                    } else if columns.grid() {
                        push(result, columns.column_end())?;
                        push(result, &columns.column_opening(slot % count))?;
                    }
                    opened = slot;
                }
                push(
                    result,
                    &self.out[flow.offsets[index]..flow.offsets[index + 1]],
                )?;
                used = used.saturating_add(measure.height);
                has_content = true;
                page_used =
                    page_used.max(used.saturating_add(if slot < count { area.offset } else { 0 }));
            }
            block_index += 1;
        }
        area.close(result)?;
        push(result, PAGE_END)?;
        page_used = page_used.max(
            used.saturating_add(remaining_wrap(&exclusions))
                .saturating_add(if slot < count { area.offset } else { 0 }),
        );
        Ok((slot / count + usize::from(!stacked), page_used))
    }

    fn keep_group(
        &mut self,
        following: &[(Xml<'a>, usize)],
        area: &Area<'_>,
        slot: usize,
        mut height: u32,
        exclusions: &[LineExclusion],
    ) -> Result<Option<KeepGroup>, BoxError> {
        let mut following_count = 0;
        let mut exclusions = exclusions.to_vec();
        for &(node, depth) in following {
            crate::cancellation::checkpoint()?;
            let flow = self.measure_block(node, depth, area, slot, 0, &exclusions)?;
            exclusions = flow.exclusions;
            // A physical break or a complex split block ends the measurable chain.
            if flow.measures[0].break_before.is_some()
                || (flow.measures.len() != 1
                    && !(node.has_tag_name("p") && Self::can_paginate_text_lines(node)))
            {
                break;
            }
            height = flow
                .measures
                .iter()
                .map(|measure| measure.height)
                .fold(height, u32::saturating_add);
            following_count += 1;
            if !flow.measures.last().unwrap().keep_next {
                break;
            }
        }
        Ok((following_count != 0).then_some(KeepGroup {
            following_count,
            height,
        }))
    }

    fn measure_block(
        &mut self,
        block: Xml<'a>,
        depth: usize,
        area: &Area<'_>,
        slot: usize,
        used: u32,
        exclusions: &[LineExclusion],
    ) -> Result<PageFlow, BoxError> {
        self.out.clear();
        let mut flow = PageFlow {
            measures: Vec::new(),
            offsets: vec![0],
            capacity: area.capacity(slot),
            columns: Some(ParagraphColumns {
                widths: area.columns.slots.clone(),
                slot,
                indent: 0,
                first_capacity: area.capacity(0),
                page_capacity: area.height,
                after: 0,
            }),
            pending_saved_break: false,
            exclusions: exclusions.to_vec(),
            available: Some(area.capacity(slot).saturating_sub(used)),
        };
        let columns = area.columns;
        let width = columns.slots[slot % columns.slots.len()].width;
        if block.has_tag_name("p") {
            self.paragraph(block, width, Some(&mut flow))?;
        } else {
            let clearance = clear_wrap(&mut self.out, &mut flow.exclusions)?;
            flow.available = flow.available.map(|room| room.saturating_sub(clearance));
            self.table(block, depth + 1, width, Some(&mut flow))?;
            if let Some(first) = flow.measures.first_mut() {
                first.height = first.height.saturating_add(clearance);
            }
        }
        Ok(flow)
    }

    fn style_chain(&self, start: Option<&str>, kind: &str) -> Result<Vec<Xml<'a>>, BoxError> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut id = start.map(str::to_owned);
        while let Some(name) = id {
            if chain.len() == 32 || !visited.insert(name.clone()) {
                return Err("Word styles contain a cycle or exceed the inheritance limit".into());
            }
            let Some(&style) = self.styles.get(&name) else {
                return Err(format!("Word style '{name}' is unavailable").into());
            };
            if wattr(style, "type").as_deref().unwrap_or("paragraph") != kind {
                return Err(format!("Word style '{name}' has an incompatible type").into());
            }
            id = w(style, "basedOn").and_then(|base| wattr(base, "val"));
            chain.push(style);
        }
        chain.reverse();
        Ok(chain)
    }

    fn paragraph_styles(&self, para: Xml<'a>) -> Result<Vec<Xml<'a>>, BoxError> {
        let explicit = w(para, "pPr")
            .and_then(|p| w(p, "pStyle"))
            .and_then(|s| wattr(s, "val"));
        self.style_chain(
            explicit.as_deref().or(self.default_paragraph.as_deref()),
            "paragraph",
        )
    }

    fn can_paginate_text_lines(paragraph: Xml<'a>) -> bool {
        !final_word_descendants(paragraph).any(|child| {
            matches!(
                child.tag_name().name(),
                "drawing" | "pict" | "object" | "lastRenderedPageBreak"
            ) || matches!(child.tag_name().name(), "br" | "cr")
                && matches!(wstr(child, "type"), Some("page" | "column"))
        })
    }

    fn normal_font_size(&self) -> Result<u32, BoxError> {
        let id = self.default_paragraph.as_deref().or_else(|| {
            self.styles
                .get("Normal")
                .and_then(|style| (wstr(*style, "type") == Some("paragraph")).then_some("Normal"))
        });
        let styles = self.style_chain(id, "paragraph")?;
        Ok(self
            .default_run
            .into_iter()
            .chain(styles.into_iter().filter_map(|style| w(style, "rPr")))
            .filter_map(|properties| w(properties, "sz"))
            .filter_map(|size| halfpt(wattr(size, "val")))
            .last()
            .unwrap_or(240))
    }

    fn run_style(
        &mut self,
        run: Xml<'a>,
        paragraph_styles: &[Xml<'a>],
    ) -> Result<Option<RunFormat<'a>>, BoxError> {
        self.expansion += 1;
        if self.expansion > MAX_EXPANSION {
            return Err("style expansion limit exceeded".into());
        }
        let rpr = w(run, "rPr");
        let explicit = rpr
            .and_then(|p| w(p, "rStyle"))
            .and_then(|s| wattr(s, "val"));
        let character = self.style_chain(
            explicit.as_deref().or(self.default_character.as_deref()),
            "character",
        )?;
        let mut format = RunFormat::default();
        let mut hidden = false;
        for properties in self
            .default_run
            .into_iter()
            .chain(paragraph_styles.iter().filter_map(|style| w(*style, "rPr")))
            .chain(character.into_iter().filter_map(|style| w(style, "rPr")))
            .chain(rpr)
        {
            format.normal = merge_rpr(format.normal, properties, &mut hidden);
            format.merge(properties);
        }
        Ok((!hidden).then_some(format))
    }
}

fn merge_rpr(mut st: RPr, rpr: roxmltree::Node, vanish: &mut bool) -> RPr {
    for c in rpr.children() {
        if !word(c) {
            continue;
        }
        match c.tag_name().name() {
            "b" => st.0 = off(wattr(c, "val")),
            "i" => st.1 = off(wattr(c, "val")),
            "u" => st.2 = wattr(c, "val").map(|v| v != "none").unwrap_or(true),
            "color" => st.3 = color(wattr(c, "val")),
            "sz" => st.4 = halfpt(wattr(c, "val")),
            "vanish" | "specVanish" | "webHidden" => *vanish |= off(wattr(c, "val")),
            _ => {}
        }
    }
    st
}

impl<'a> Renderer<'a, '_, '_> {
    fn blocks(&mut self, container: Xml<'a>, depth: usize, width: u32) -> Result<u32, BoxError> {
        let mut blocks = Vec::new();
        collect_blocks(container, depth, &mut blocks)?;
        let mut height = 0u32;
        for (block, depth) in blocks {
            let block_height = if block.tag_name().name() == "p" {
                self.paragraph(block, width, None)?
            } else {
                height =
                    height.saturating_add(clear_wrap(&mut self.out, &mut self.cell_exclusions)?);
                self.table(block, depth + 1, width, None)?
            };
            height = height.saturating_add(block_height);
        }
        Ok(height.saturating_add(clear_wrap(&mut self.out, &mut self.cell_exclusions)?))
    }

    fn paragraph(
        &mut self,
        p: Xml<'a>,
        width: u32,
        mut flow: Option<&mut PageFlow>,
    ) -> Result<u32, BoxError> {
        let ppr = w(p, "pPr");
        let styles = self.paragraph_styles(p)?;
        let mut css = String::new();
        let mut page_break = None;
        let mut keep_next = false;
        let mut keep_lines = false;
        let mut widow_control = true;
        let mut rtl = false;
        let mut snap_to_grid = true;
        let (mut before, mut after, mut left, mut right, mut first) = (0, 0, 0, 0, 0i32);
        let (mut line, mut line_rule) = (None, None);
        for properties in self
            .default_properties
            .into_iter()
            .chain(styles.iter().filter_map(|style| w(*style, "pPr")))
            .chain(ppr)
        {
            if let Some(jc) = w(properties, "jc").and_then(|j| wattr(j, "val")) {
                let align = match jc.as_str() {
                    "left" => "left",
                    "start" => "start",
                    "center" => "center",
                    "right" => "right",
                    "end" => "end",
                    "both" | "distribute" => "justify",
                    _ => "start",
                };
                write!(css, "text-align:{align};")?;
            }
            if let Some(spacing) = w(properties, "spacing") {
                for (attribute, property, slot) in [
                    ("before", "margin-top", &mut before),
                    ("after", "margin-bottom", &mut after),
                ] {
                    if let Some(value) = twip_value(wattr(spacing, attribute)) {
                        *slot = value;
                        write!(css, "{property}:{};", pt(value))?;
                    }
                }
                line = twip_value(wattr(spacing, "line")).or(line);
                line_rule = wattr(spacing, "lineRule").or(line_rule);
            }
            if let Some(indent) = w(properties, "ind") {
                for (attribute, property) in [
                    ("left", "margin-left"),
                    ("start", "margin-inline-start"),
                    ("right", "margin-right"),
                    ("end", "margin-inline-end"),
                ] {
                    if let Some(value) = twip_value(wattr(indent, attribute)) {
                        if matches!(attribute, "start" | "left") {
                            left = value;
                        } else {
                            right = value;
                        }
                        write!(css, "{property}:{};", pt(value))?;
                    }
                }
                if let Some(value) = twip_value(wattr(indent, "firstLine")) {
                    first = value as i32;
                    write!(css, "text-indent:{};", pt(value))?;
                }
                if let Some(value) = twip_value(wattr(indent, "hanging")) {
                    first = -(value as i32);
                    write!(css, "text-indent:-{};", pt(value))?;
                }
            }
            if let Some(flag) = w(properties, "pageBreakBefore") {
                page_break = off(wattr(flag, "val")).then_some(Break::Page);
            }
            if let Some(flag) = w(properties, "keepNext") {
                keep_next = off(wattr(flag, "val"));
            }
            if let Some(flag) = w(properties, "keepLines") {
                keep_lines = off(wattr(flag, "val"));
            }
            if let Some(flag) = w(properties, "widowControl") {
                widow_control = off(wattr(flag, "val"));
            }
            if let Some(flag) = w(properties, "bidi") {
                rtl = off(wattr(flag, "val"));
            }
            if let Some(flag) = w(properties, "snapToGrid") {
                snap_to_grid = off(wattr(flag, "val"));
            }
        }
        let line_pitch = self.line_pitch.filter(|_| {
            snap_to_grid
                && line_rule.as_deref() != Some("exact")
                && (flow.is_some() && self.cell_origin.is_none()
                    || self.settings.adjust_line_height_in_table)
        });
        let grid_pitch = match self.character_grid {
            Some(CharacterGrid::Slots(pitch)) => Some(pitch),
            _ => None,
        };
        let has_clearance_break = final_word_descendants(p).any(full_width_break);
        let has_drawing = (grid_pitch.is_some() || has_clearance_break)
            && final_word_descendants(p)
                .any(|node| matches!(node.tag_name().name(), "drawing" | "pict" | "object"));
        if grid_pitch.is_some() && !has_drawing {
            // The grid-aware line breaker emits its own breaks. Keep the browser
            // from inserting a second break where a native slot already fits.
            css.push_str("white-space:pre;overflow-wrap:normal;");
        }
        let spacing = match (line, line_rule.as_deref()) {
            (Some(value), Some("exact")) if value > 0 => {
                write!(css, "line-height:{};", pt(value))?;
                LineSpacing::Exact(value)
            }
            (Some(value), Some("atLeast")) => {
                write!(css, "line-height:max(1.2em,{});", pt(value))?;
                if let Some(pitch) = line_pitch {
                    write_grid_line_height(&mut css, 1.2, Some(value), pitch)?;
                }
                LineSpacing::Minimum(value)
            }
            (value, _) => {
                let value = value.filter(|&line| line > 0).unwrap_or(240);
                write!(css, "line-height:{};", f64::from(value) / 200.0)?;
                if let Some(pitch) = line_pitch {
                    write_grid_line_height(&mut css, f64::from(value) / 200.0, None, pitch)?;
                }
                LineSpacing::Multiple(value)
            }
        };
        let class = if page_break.is_some() && flow.is_none() {
            "wl-p wl-pagebreak"
        } else {
            "wl-p"
        };
        let dir = if rtl { " dir=\"rtl\"" } else { "" };
        let opening = format!("<p class=\"{class}\"{dir} style=\"{css}\">");
        push(&mut self.out, &opening)?;
        let continuation = flow.is_some().then(|| {
            format!("<p class=\"{class}\"{dir} style=\"{css}margin-top:0;text-indent:0;\">")
        });
        let text_room = flow
            .as_ref()
            .filter(|flow| {
                (!has_clearance_break || flow.exclusions.is_empty())
                    && Self::can_paginate_text_lines(p)
            })
            .and_then(|flow| {
                flow.available.map(|first| TextRoom {
                    first,
                    full: flow.capacity,
                    before,
                    after,
                    widow_control,
                    keep_lines,
                })
            });
        let limits = flow.as_ref().filter(|_| !keep_lines).map(|flow| {
            let continuation = flow.capacity.saturating_sub(after).max(1);
            let first_capacity =
                if has_clearance_break && (has_drawing || !flow.exclusions.is_empty()) {
                    // A line that clears a wrap can leave too little room for its
                    // continuation even when the preceding text fits this column.
                    flow.available.unwrap_or(flow.capacity)
                } else {
                    flow.capacity
                };
            ParagraphLimits {
                current: first_capacity
                    .saturating_sub(after)
                    .saturating_sub(before)
                    .max(1),
                continuation,
            }
        });
        let mut measure = ParagraphMeasure::new(
            width,
            [left, right],
            first,
            spacing,
            continuation,
            limits,
            self.settings.tab_stop,
        );
        measure.rtl = rtl;
        measure.line_pitch = line_pitch;
        measure.grid_pitch = grid_pitch;
        measure.text_room = text_room;
        measure.before = before;
        let exclusions = if let Some(flow) = flow.as_mut() {
            Some(&mut flow.exclusions)
        } else {
            self.cell_origin
                .is_some()
                .then_some(&mut self.cell_exclusions)
        };
        if let Some(exclusions) = exclusions {
            if page_break.is_some() {
                exclusions.clear();
            }
            move_exclusions(exclusions, before);
            measure.exclusions = std::mem::take(exclusions);
            measure.update_exclusions();
        }
        self.measure = Some(measure);
        self.measure.as_mut().unwrap().prefix_end = self.out.len();
        if let Some(columns) = flow.as_ref().and_then(|flow| flow.columns.as_ref()) {
            self.measure.as_mut().unwrap().columns = Some(ParagraphColumns {
                indent: left + right,
                after,
                ..columns.clone()
            });
        }
        self.inline(p, &styles, 0)?;
        self.flush_grid_text()?;
        let mut measure = self.measure.take().unwrap();
        let height = match measure.page_breaks.last() {
            Some(&(end, _, Break::Page))
                if !self.settings.split_page_break_and_paragraph_mark
                    && measure.empty_fragment(self.out.len()) =>
            {
                // Retain the page transition without laying out the preceding
                // paragraph's mark again on the new page.
                self.out.truncate(end);
                measure.before = 0;
                0
            }
            _ => {
                push(&mut self.out, "</p>")?;
                measure.take_height().saturating_add(after)
            }
        };
        move_exclusions(&mut measure.exclusions, height);
        let height = height.saturating_add(measure.before);
        if let Some(flow) = flow {
            flow.exclusions = measure.exclusions;
            page_break = page_break.or(measure.move_before);
            if measure.leading_saved_break {
                page_break = page_break
                    .filter(|kind| *kind == Break::Page)
                    .or(Some(Break::SavedPage));
            }
            for (end, height, kind) in measure.page_breaks {
                flow.push(
                    end,
                    height.saturating_add(if text_room.is_none() { after } else { 0 }),
                    page_break,
                    false,
                );
                page_break = Some(kind);
            }
            flow.push(
                self.out.len(),
                height,
                page_break,
                keep_next && height != 0 && !measure.pending_saved_break,
            );
            flow.pending_saved_break = measure.pending_saved_break;
        } else if self.cell_origin.is_some() {
            self.cell_exclusions = measure.exclusions;
        }
        Ok(height)
    }

    fn inline(
        &mut self,
        container: Xml<'a>,
        styles: &[Xml<'a>],
        depth: usize,
    ) -> Result<(), BoxError> {
        if depth > 64 {
            return Err("Word inline content exceeds the nesting limit".into());
        }
        for child in word_children(container) {
            match child.tag_name().name() {
                "r" => self.run(child, styles)?,
                "hyperlink" | "fldSimple" | "ins" | "moveTo" | "smartTag" | "customXml" => {
                    self.inline(child, styles, depth + 1)?;
                }
                "sdt" => {
                    if let Some(content) = w(child, "sdtContent") {
                        self.inline(content, styles, depth + 1)?;
                    }
                }
                "del" | "moveFrom" | "pPr" | "sectPr" | "bookmarkStart" | "bookmarkEnd"
                | "proofErr" | "commentRangeStart" | "commentRangeEnd" | "customXmlPr"
                | "smartTagPr" | "moveFromRangeStart" | "moveFromRangeEnd" | "moveToRangeStart"
                | "moveToRangeEnd" => (),
                name => return Err(unsupported(name)),
            }
        }
        Ok(())
    }

    fn run(&mut self, run: Xml<'a>, styles: &[Xml<'a>]) -> Result<(), BoxError> {
        let has_saved_break = self
            .measure
            .as_ref()
            .is_some_and(|measure| measure.page_markup.is_some())
            && word_children(run).any(|node| node.has_tag_name("lastRenderedPageBreak"));
        let only_markers =
            word_children(run).all(|node| nonprinting_run_element(node.tag_name().name()));
        if only_markers && !has_saved_break {
            return Ok(());
        }
        let format = self.run_style(run, styles);
        let Some(format) = (if only_markers {
            format.unwrap_or(None)
        } else {
            format?
        }) else {
            return Ok(());
        };
        let font = format.normal.4.unwrap_or(240);
        let mut text = String::new();
        for t in word_children(run) {
            match t.tag_name().name() {
                "t" => {
                    if let Some(value) = t.text() {
                        push(&mut text, value)?;
                    }
                }
                "tab" => text.push('\t'),
                "lastRenderedPageBreak" => {
                    if has_saved_break {
                        self.flush_span(&text, &format)?;
                        self.flush_grid_text()?;
                        text.clear();
                        self.measure.as_mut().unwrap().pending_saved_break = true;
                    }
                }
                "br" if full_width_break(t)
                    && self
                        .measure
                        .as_ref()
                        .is_some_and(|m| !m.exclusions.is_empty()) =>
                {
                    self.flush_span(&text, &format)?;
                    self.flush_grid_text()?;
                    text.clear();
                    self.consume_saved_break()?;
                    let clearance = self.measure.as_mut().unwrap().end_line_below_wrap(font);
                    push(&mut self.out, "<br/>")?;
                    if clearance != 0 {
                        push(
                            &mut self.out,
                            &format!(
                                "<span class=\"wl-wrap-clearance-line\" aria-hidden=\"true\" style=\"display:block;height:{}\"></span>",
                                pt(clearance),
                            ),
                        )?;
                    }
                }
                "br" | "cr" => {
                    let break_kind = match wattr(t, "type").as_deref() {
                        Some("page") => Some(Break::Page),
                        Some("column") => Some(Break::Column),
                        _ => None,
                    };
                    if let Some(kind) = break_kind {
                        self.flush_span(&text, &format)?;
                        self.flush_grid_text()?;
                        text.clear();
                        let saved =
                            std::mem::take(&mut self.measure.as_mut().unwrap().pending_saved_break);
                        let kind = if kind == Break::Column && saved {
                            Break::SavedPage
                        } else {
                            kind
                        };
                        if !self.break_paragraph(Some(kind))? {
                            let markup = if kind.is_page() {
                                "<br class=\"wl-pagebreak\"/>"
                            } else {
                                "<br/>"
                            };
                            push(&mut self.out, markup)?;
                            let _ = self.measure.as_mut().unwrap().text("\n", font);
                        }
                    } else {
                        text.push('\n');
                    }
                }
                "drawing" | "pict" | "object" => {
                    self.flush_span(&text, &format)?;
                    self.flush_grid_text()?;
                    text.clear();
                    let rendered = if t.has_tag_name("drawing") {
                        self.drawing(t)?
                    } else {
                        self.legacy_drawing(t)?
                    };
                    if rendered {
                        continue;
                    }
                    self.consume_saved_break()?;
                    push(
                        &mut self.out,
                        "<span class=\"wl-skipped\">[Word drawing]</span>",
                    )?;
                    if let Some(measure) = &mut self.measure {
                        let limits = measure.limits.take();
                        let _ = measure.text("[Word drawing]", 240);
                        measure.limits = limits;
                    }
                }
                "noBreakHyphen" => text.push('\u{2011}'),
                "softHyphen" => text.push('\u{00ad}'),
                name if nonprinting_run_element(name) => (),
                name => return Err(unsupported(name)),
            }
        }
        self.flush_span(&text, &format)
    }

    fn drawing(&mut self, drawing: Xml<'a>) -> Result<bool, BoxError> {
        let Some(frame) = drawing.children().find(|node| {
            node.tag_name()
                .namespace()
                .is_some_and(|ns| WORD_DRAWING_NS.contains(&ns))
                && matches!(node.tag_name().name(), "anchor" | "inline")
        }) else {
            return Ok(false);
        };
        let hidden = |node: Xml<'_>| matches!(node.attribute("hidden"), Some("1" | "true"));
        if hidden(frame)
            || frame.children().any(|node| {
                node.tag_name()
                    .namespace()
                    .is_some_and(|ns| WORD_DRAWING_NS.contains(&ns))
                    && node.has_tag_name("docPr")
                    && hidden(node)
            })
        {
            return Ok(true);
        }
        let rendered = if let Some(rendered) = self.drawing_cache.get(&drawing.id()) {
            rendered.clone()
        } else {
            let runs = self.drawing_runs(frame)?;
            let rendered = render_word_drawing(frame, self.assets, &runs)?;
            self.cache_drawing(drawing.id(), rendered)
        };
        match &*rendered {
            WordDrawing::Invisible => Ok(true),
            WordDrawing::Unsupported => Ok(false),
            WordDrawing::Rendered {
                svg,
                width_emu,
                height_emu,
            } => {
                if svg.len().div_ceil(3) * 4 > MAX_OUTPUT.saturating_sub(self.out.len() + 256) {
                    return Ok(false);
                }
                let source =
                    crate::layout::word_picture_properties(frame).map(|_| drawing.range().start);
                let picture_tag = source.map_or_else(String::new, |source| {
                    format!(" data-docredock-picture=\"{source}\"")
                });
                if frame.has_tag_name("anchor") {
                    return self.floating_drawing(
                        frame,
                        svg,
                        *width_emu,
                        *height_emu,
                        &picture_tag,
                    );
                }
                self.inline_drawing(svg, *width_emu, *height_emu, &picture_tag)
            }
        }
    }

    fn cache_drawing(&mut self, id: roxmltree::NodeId, drawing: WordDrawing) -> Rc<WordDrawing> {
        let drawing = Rc::new(drawing);
        let bytes = match &*drawing {
            WordDrawing::Rendered { svg, .. } => svg.len() + 64,
            _ => 64,
        };
        if self.drawing_cache_bytes + bytes <= MAX_OUTPUT {
            self.drawing_cache_bytes += bytes;
            self.drawing_cache.insert(id, drawing.clone());
        }
        drawing
    }

    fn inline_drawing(
        &mut self,
        svg: &str,
        width_emu: u32,
        height_emu: u32,
        picture_tag: &str,
    ) -> Result<bool, BoxError> {
        if svg.len().div_ceil(3) * 4 > MAX_OUTPUT.saturating_sub(self.out.len() + 256) {
            return Ok(false);
        }
        self.consume_saved_break()?;
        let width = width_emu.div_ceil(635);
        let height = height_emu.div_ceil(635);
        if !self.measure.as_mut().unwrap().inline_box(width, height) {
            self.break_paragraph(None)?;
            self.measure.as_mut().unwrap().inline_box(width, height);
        }
        let start = format!(
            "<img class=\"wl-picture\" alt=\"Word picture\"{picture_tag} style=\"width:{};max-width:100%;height:auto;vertical-align:middle\" src=\"data:image/svg+xml;base64,",
            pt(width),
        );
        push(&mut self.out, &start)?;
        STANDARD.encode_string(svg.as_bytes(), &mut self.out);
        push(&mut self.out, "\"/>")?;
        Ok(true)
    }

    fn drawing_runs(
        &mut self,
        frame: Xml<'a>,
    ) -> Result<HashMap<roxmltree::NodeId, WordShapeRun>, BoxError> {
        let mut runs = HashMap::new();
        for textbox in frame
            .descendants()
            .filter(|node| word(*node) && node.has_tag_name("txbxContent"))
        {
            if textbox
                .parent_element()
                .is_none_or(|node| !node.has_tag_name((WORD_SHAPE_NS, "txbx")))
            {
                continue;
            }
            let mut blocks = Vec::new();
            collect_blocks(textbox, 0, &mut blocks)?;
            for (paragraph, _) in blocks
                .into_iter()
                .filter(|(node, _)| node.has_tag_name("p"))
            {
                let styles = self.paragraph_styles(paragraph)?;
                self.textbox_runs(paragraph, &styles, &mut runs, 0)?;
            }
        }
        Ok(runs)
    }

    fn textbox_runs(
        &mut self,
        node: Xml<'a>,
        styles: &[Xml<'a>],
        runs: &mut HashMap<roxmltree::NodeId, WordShapeRun>,
        depth: usize,
    ) -> Result<(), BoxError> {
        if depth > 64 {
            return Err("Word drawing text exceeds the nesting limit".into());
        }
        for child in word_children(node) {
            match child.tag_name().name() {
                "r" => {
                    if let Some(format) = self.run_style(child, styles)? {
                        runs.insert(child.id(), format.normal);
                    }
                }
                "ins" | "moveTo" | "hyperlink" | "fldSimple" | "smartTag" | "customXml"
                | "sdtContent" => {
                    self.textbox_runs(child, styles, runs, depth + 1)?;
                }
                "sdt" => {
                    if let Some(content) = w(child, "sdtContent") {
                        self.textbox_runs(content, styles, runs, depth + 1)?;
                    }
                }
                _ => (),
            }
        }
        Ok(())
    }
    fn break_paragraph(&mut self, explicit: Option<Break>) -> Result<bool, BoxError> {
        let measure = self.measure.as_mut().unwrap();
        let Some(opening) = measure.page_markup.take() else {
            return Ok(false);
        };
        let before = if explicit == Some(Break::Page) && measure.empty_fragment(self.out.len()) {
            // Before-spacing belongs to the first fragment with content. A
            // compatibility setting can discard it at a leading hard page break.
            if measure.before != 0 {
                append_paragraph_css(&mut self.out, "margin-top:0;")?;
                if self.settings.suppress_spacing_before_after_page_break {
                    measure.before = 0;
                }
            }
            0
        } else {
            std::mem::take(&mut measure.before)
        };
        if let Some(limits) = &mut measure.limits {
            limits.current = limits.continuation;
        }
        let height = if explicit.is_some() {
            measure.take_height()
        } else {
            std::mem::take(&mut measure.height)
        };
        push(&mut self.out, "</p>")?;
        let kind = explicit.unwrap_or(Break::Column);
        measure
            .page_breaks
            .push((self.out.len(), height.saturating_add(before), kind));
        measure.advance(kind);
        push(&mut self.out, &opening)?;
        if measure.before != 0 {
            append_paragraph_css(
                &mut self.out,
                &format!("margin-top:{};", pt(measure.before)),
            )?;
            if let Some(limits) = &mut measure.limits {
                limits.current = limits.current.saturating_sub(measure.before).max(1);
            }
        }
        measure.prefix_end = self.out.len();
        measure.page_markup = Some(opening);
        Ok(true)
    }

    fn consume_saved_break(&mut self) -> Result<(), BoxError> {
        let measure = self.measure.as_mut().unwrap();
        if !std::mem::take(&mut measure.pending_saved_break) {
            return Ok(());
        }
        if measure.empty_fragment(self.out.len()) {
            if measure.page_breaks.is_empty() {
                measure.leading_saved_break = true;
                return Ok(());
            }
            if let Some(part) = measure.page_breaks.last_mut() {
                if part.2 == Break::Column {
                    part.2 = Break::SavedPage;
                    if let Some(columns) = &mut measure.columns {
                        columns.slot = columns.slot.saturating_sub(1);
                    }
                    measure.advance(Break::SavedPage);
                }
                return Ok(());
            }
        }
        self.break_paragraph(Some(Break::SavedPage))?;
        Ok(())
    }

    fn flush_span(&mut self, text: &str, format: &RunFormat<'a>) -> Result<(), BoxError> {
        if text.is_empty() {
            return Ok(());
        }
        self.consume_saved_break()?;
        let measure = self.measure.as_ref().unwrap();
        let grid_pitch = measure.grid_pitch;
        let buffer_text = grid_pitch.is_some() || measure.text_room.is_some();
        let snap = format.snap_to_grid.unwrap_or(true);
        let spacing = format.spacing
            + match self.character_grid {
                Some(CharacterGrid::Spacing(delta)) if snap => delta,
                _ => 0,
            };
        let rtl = format.rtl || self.measure.as_ref().unwrap().rtl;
        let mut clusters = Vec::new();
        let mut classes = Vec::new();
        let mut runs: Vec<(usize, Option<&str>, String)> = Vec::new();
        let shape = text.len() <= MAX_SHAPED_BYTES;
        let mut pending_bytes = text.len();
        for segment in segments(
            text,
            format.fonts,
            language_for(format.languages, Slot::EastAsia)
                .or(self.settings.theme_languages[1].as_deref()),
            rtl,
            format.force_complex || format.rtl,
        ) {
            let (bold, italic, size) = if segment.slot == Slot::Complex {
                (
                    format.bold_complex,
                    format.italic_complex,
                    format.size_complex.or(format.normal.4),
                )
            } else {
                (format.normal.0, format.normal.1, format.normal.4)
            };
            let language = language_for(format.languages, segment.slot);
            let family = format.fonts.get(
                &segment,
                self.theme,
                &self.settings.theme_languages,
                format.languages,
            );
            let font_size = size.unwrap_or(240);
            let kerning = format
                .kern_min
                .is_some_and(|threshold| font_size >= threshold);
            let face = family
                .filter(|_| shape)
                .and_then(|family| self.fonts.face(family, bold, italic));
            let begin = clusters.len();
            append_clusters(
                &text[segment.start..segment.end],
                segment.start,
                face,
                Some(&segment),
                ShapeStyle {
                    size: font_size,
                    kerning,
                    spacing,
                    language,
                },
                &mut clusters,
            );
            if buffer_text {
                let class = GridClass::read(segment.slot, snap && grid_pitch.is_some());
                for cluster in &clusters[begin..] {
                    let control = text
                        .as_bytes()
                        .get(cluster.offset as usize)
                        .is_some_and(|&byte| matches!(byte, b'\t' | b'\n'));
                    classes.push(if control { GridClass::Natural } else { class });
                    if class == GridClass::EastAsia {
                        pending_bytes =
                            pending_bytes.saturating_add(128 + language.map_or(0, str::len));
                    }
                }
            }
            let mut css = String::new();
            if bold {
                css.push_str("font-weight:bold;");
            }
            if italic {
                css.push_str("font-style:italic;");
            }
            if format.normal.2 {
                css.push_str("text-decoration:underline;");
            }
            if let Some(color) = &format.normal.3 {
                write!(css, "color:{color};")?;
            }
            if let Some(size) = size {
                write!(css, "font-size:{};", pt(size))?;
                let measure = self.measure.as_ref().unwrap();
                if measure.line_pitch.is_some() {
                    // An inherited grid height was computed at the paragraph font size.
                    write!(css, "line-height:{};", pt(measure.line_height(size)))?;
                }
            }
            if format.rtl {
                css.push_str("direction:rtl;unicode-bidi:embed;");
            }
            if kerning {
                css.push_str("font-kerning:normal;");
            }
            if spacing != 0 {
                write!(css, "letter-spacing:{}pt;", f64::from(spacing) / 20.0)?;
            }
            if let Some(family) = family {
                font_css(&mut css, family);
            }
            if let Some((end, prior_language, prior_css)) = runs.last_mut() {
                if *prior_language == language && *prior_css == css {
                    *end = segment.end;
                    continue;
                }
            }
            pending_bytes =
                pending_bytes.saturating_add(13 + css.len() + language.map_or(0, str::len));
            if pending_bytes > MAX_OUTPUT.saturating_sub(self.out.len()) {
                return Err("output size limit exceeded".into());
            }
            runs.push((segment.end, language, css));
        }
        if buffer_text {
            self.grid_text.output_bytes = self.grid_text.output_bytes.saturating_add(pending_bytes);
            if self.grid_text.output_bytes > MAX_OUTPUT.saturating_sub(self.out.len()) {
                return Err("output size limit exceeded".into());
            }
            let spans = runs
                .into_iter()
                .map(|(end, language, css)| Span {
                    end,
                    language: language.map(str::to_owned),
                    css,
                })
                .collect();
            self.grid_text.append(text, clusters, classes, spans);
            return Ok(());
        }
        let measured = MeasuredText::from_clusters(text, clusters);
        let mut start = 0;
        let mut style = 0;
        while start < measured.clusters.len() {
            let cut = self
                .measure
                .as_mut()
                .and_then(|measure| measure.measured_text(&measured, start));
            let at = cut.unwrap_or(measured.clusters.len());
            let mut bytes = measured.offset(start);
            let limit = measured.offset(at);
            while bytes < limit {
                let (end, language, css) = &runs[style];
                let next = limit.min(*end);
                self.emit_span(&text[bytes..next], css, *language)?;
                if next == *end {
                    style += 1;
                }
                bytes = next;
            }
            if cut.is_none() {
                break;
            }
            self.break_paragraph(None)?;
            start = at;
        }
        Ok(())
    }

    fn flush_grid_text(&mut self) -> Result<(), BoxError> {
        let text_room = self.measure.as_ref().unwrap().text_room;
        if self.grid_text.text.is_empty() {
            return Ok(());
        }
        let mut pending = std::mem::take(&mut self.grid_text);
        let measured =
            MeasuredText::from_clusters(&pending.text, std::mem::take(&mut pending.clusters));
        if let Some(room) = text_room {
            let measure = self.measure.as_ref().unwrap();
            if !measure.exclusions.is_empty()
                || measure
                    .columns
                    .as_ref()
                    .is_some_and(ParagraphColumns::changes_geometry)
            {
                return self.emit_variable_text_fragments(&measured, &pending, room);
            }
            return self.emit_text_fragments(&measured, &pending, room);
        }
        let pitch = self.measure.as_ref().unwrap().grid_pitch.unwrap();
        let mut start = 0;
        let mut line_break = false;
        let mut tabs = Vec::new();
        while start < measured.clusters.len() {
            tabs.clear();
            let (end, next) = self.measure.as_mut().unwrap().grid_line(
                &measured,
                &pending.classes,
                start,
                pitch,
                &mut tabs,
            );
            if end > start {
                if line_break {
                    push(&mut self.out, "<br/>")?;
                }
                let visible_end = end - usize::from(measured.cluster(end - 1) == "\n");
                self.emit_grid_line(&measured, &pending, start..visible_end, pitch, &tabs)?;
                start = end;
            }
            line_break = matches!(next, GridBreak::Line);
            if matches!(next, GridBreak::Page) {
                self.break_paragraph(None)?;
            }
        }
        if line_break {
            push(&mut self.out, "<br/>")?;
        }
        Ok(())
    }

    fn emit_text_fragments(
        &mut self,
        measured: &MeasuredText<'_>,
        pending: &PendingText,
        room: TextRoom,
    ) -> Result<(), BoxError> {
        let measure = self.measure.as_mut().unwrap();
        let pitch = measure.grid_pitch;
        let limits = measure.limits.take();
        let mut lines = Vec::new();
        let mut tabs = Vec::new();
        let mut start = 0;
        loop {
            if lines.len() == MAX_NODES {
                return Err("Word paragraph exceeds the line layout limit".into());
            }
            if lines.len() % 64 == 0 {
                crate::cancellation::checkpoint()?;
            }
            // There are no floating exclusions in this path. Keep each line's
            // height separately so a long paragraph cannot saturate the total.
            measure.height = 0;
            let (end, next) = measure.grid_line(
                measured,
                &pending.classes,
                start,
                pitch.unwrap_or(1),
                &mut tabs,
            );
            if matches!(next, GridBreak::Done) {
                measure.end_line();
            }
            lines.push(TextLine {
                start,
                end,
                height: measure.height,
            });
            if matches!(next, GridBreak::Done) {
                break;
            }
            start = end;
        }
        measure.height = 0;
        measure.limits = limits;
        let heights: Vec<u32> = lines.iter().map(|line| line.height).collect();
        let mut first_room = room.first;
        if room.keep_lines && room.first < room.full {
            let height = heights.iter().copied().map(u64::from).sum::<u64>()
                + u64::from(room.before)
                + u64::from(room.after);
            if height > u64::from(room.first) {
                measure.move_before = Some(Break::Page);
                first_room = room.full;
            }
        }
        let fragments = pagination::text_fragments(
            &heights,
            first_room,
            room.full,
            room.before,
            room.after,
            room.widow_control,
        );
        let count = fragments.len();
        for (index, range) in fragments.into_iter().enumerate() {
            let fragment = &lines[range.clone()];
            let final_fragment = index + 1 == count;
            self.emit_text_fragment(measured, pending, fragment, &tabs, final_fragment)?;
            self.measure.as_mut().unwrap().height = heights[range]
                .iter()
                .copied()
                .fold(0u32, u32::saturating_add);
            if !final_fragment {
                self.break_paragraph(None)?;
            }
        }
        self.measure.as_mut().unwrap().planned_height = true;
        Ok(())
    }

    fn emit_variable_text_fragments(
        &mut self,
        measured: &MeasuredText<'_>,
        pending: &PendingText,
        room: TextRoom,
    ) -> Result<(), BoxError> {
        let measure = self.measure.as_mut().unwrap();
        let pitch = measure.grid_pitch.unwrap_or(1);
        measure.limits = None;
        let mut start = 0;
        let mut first = true;
        let mut attempts = 0;
        let mut lines = Vec::new();
        let mut tabs = Vec::new();
        loop {
            let measure = self.measure.as_mut().unwrap();
            let cols = measure.columns.as_ref().unwrap();
            let capacity = cols.capacity();
            let page_capacity = cols.page_capacity;
            let occupied = first && (room.first < capacity || capacity < page_capacity);
            let limit = if first {
                room.first.saturating_sub(room.before)
            } else {
                capacity
            };
            let mut cursor = start;
            let mut final_fragment = false;
            lines.clear();
            tabs.clear();
            loop {
                attempts += 1;
                if attempts > MAX_NODES {
                    return Err("Word paragraph exceeds the line layout limit".into());
                }
                if attempts % 64 == 0 {
                    crate::cancellation::checkpoint()?;
                }
                let previous = measure.height;
                let (end, next) =
                    measure.grid_line(measured, &pending.classes, cursor, pitch, &mut tabs);
                let done = matches!(next, GridBreak::Done);
                if done {
                    measure.end_line();
                }
                let end_height = measure
                    .height
                    .saturating_add(if done { room.after } else { 0 });
                if end_height > limit {
                    if occupied && room.keep_lines {
                        measure.move_before = Some(Break::Page);
                        return Ok(());
                    }
                    if occupied && (lines.is_empty() || room.widow_control && lines.len() == 1) {
                        measure.move_before = Some(if capacity < page_capacity {
                            Break::Page
                        } else {
                            Break::Column
                        });
                        return Ok(());
                    }
                    // Keep an overflow run together when its lines are
                    // individually taller than a column.
                    if !lines.is_empty()
                        && (previous <= limit
                            || measure.height.saturating_sub(previous) <= capacity)
                    {
                        break;
                    }
                }
                lines.push(TextLine {
                    start: cursor,
                    end,
                    height: measure.height,
                });
                cursor = end;
                if done {
                    final_fragment = true;
                    break;
                }
            }
            if !final_fragment && room.widow_control && lines.len() >= 3 {
                let mut continuation = measure.following_column();
                let (_, next) = continuation.grid_line(
                    measured,
                    &pending.classes,
                    cursor,
                    pitch,
                    &mut Vec::new(),
                );
                if matches!(next, GridBreak::Done) {
                    lines.pop();
                }
            }
            let last = lines.last().unwrap();
            start = last.end;
            measure.height = last.height;
            self.emit_text_fragment(measured, pending, &lines, &tabs, final_fragment)?;
            let measure = self.measure.as_mut().unwrap();
            if final_fragment {
                measure.planned_height = true;
                return Ok(());
            }
            self.break_paragraph(None)?;
            first = false;
        }
    }

    fn emit_text_fragment(
        &mut self,
        measured: &MeasuredText<'_>,
        pending: &PendingText,
        fragment: &[TextLine],
        tabs: &[(usize, u32)],
        final_fragment: bool,
    ) -> Result<(), BoxError> {
        let measure = self.measure.as_ref().unwrap();
        if !final_fragment && measure.text_room.is_some_and(|room| room.after != 0) {
            append_paragraph_css(&mut self.out, "margin-bottom:0;")?;
        }
        if let Some(pitch) = measure.grid_pitch {
            for (index, line) in fragment.iter().enumerate() {
                if index != 0 {
                    push(&mut self.out, "<br/>")?;
                }
                let end = line.end
                    - usize::from(line.start < line.end && measured.cluster(line.end - 1) == "\n");
                self.emit_grid_line(measured, pending, line.start..end, pitch, tabs)?;
            }
        } else {
            let start = fragment[0].start;
            let end = fragment.last().unwrap().end;
            let trim =
                usize::from(!final_fragment && start < end && measured.cluster(end - 1) == "\n");
            self.emit_buffered_spans(measured, pending, start..end - trim)?;
        }
        Ok(())
    }

    fn emit_buffered_spans(
        &mut self,
        measured: &MeasuredText<'_>,
        pending: &PendingText,
        range: std::ops::Range<usize>,
    ) -> Result<(), BoxError> {
        let mut byte = measured.offset(range.start);
        let last = measured.offset(range.end);
        let style = pending.spans.partition_point(|span| span.end <= byte);
        for span in &pending.spans[style..] {
            let next = last.min(span.end);
            if next != byte {
                self.emit_span(
                    &measured.text[byte..next],
                    &span.css,
                    span.language.as_deref(),
                )?;
            }
            if next == last {
                break;
            }
            byte = next;
        }
        Ok(())
    }

    fn emit_grid_line(
        &mut self,
        measured: &MeasuredText<'_>,
        pending: &PendingText,
        range: std::ops::Range<usize>,
        pitch: u32,
        tabs: &[(usize, u32)],
    ) -> Result<(), BoxError> {
        let mut start = range.start;
        let mut tabs = tabs[tabs.partition_point(|&(index, _)| index < start)..]
            .iter()
            .copied()
            .peekable();
        while start < range.end {
            let class = pending.classes[start];
            let tab = tabs
                .next_if(|&(index, _)| index == start)
                .map(|(_, width)| width);
            let mut end = start + 1;
            if tab.is_none() && class != GridClass::EastAsia {
                let limit = tabs
                    .peek()
                    .map_or(range.end, |&(index, _)| range.end.min(index));
                while end < limit && pending.classes[end] == class {
                    end += 1;
                }
            }
            let mut cursor = GridCursor::default();
            let width = tab.unwrap_or_else(|| {
                (start..end).fold(0u32, |width, index| {
                    width.saturating_add(cursor.advance(
                        class,
                        measured.clusters[index].width,
                        pitch,
                    ))
                })
            });
            let slot = (tab.is_some() || class != GridClass::Natural) && width != 0;
            if slot {
                let (name, alignment) = if tab.is_some() {
                    ("wl-char-tab", "left")
                } else {
                    ("wl-char-slot", class.alignment())
                };
                push(&mut self.out, &format!(
                    "<span class=\"{name}\" style=\"display:inline-block;width:{};white-space:pre;text-align:{alignment};\">",
                    pt(width),
                ))?;
            }
            self.emit_buffered_spans(measured, pending, start..end)?;
            if slot {
                push(&mut self.out, "</span>")?;
            }
            start = end;
        }
        Ok(())
    }

    fn emit_span(&mut self, text: &str, css: &str, language: Option<&str>) -> Result<(), BoxError> {
        push(&mut self.out, "<span")?;
        if let Some(language) = language {
            push(&mut self.out, " lang=\"")?;
            push(&mut self.out, language)?;
            push(&mut self.out, "\"")?;
        }
        if !css.is_empty() {
            push(&mut self.out, " style=\"")?;
            push(&mut self.out, css)?;
            push(&mut self.out, "\"")?;
        }
        push(&mut self.out, ">")?;
        let mut buf = String::new();
        esc(text, &mut buf);
        buf = buf.replace('\n', "<br/>");
        push(&mut self.out, &buf)?;
        push(&mut self.out, "</span>")
    }

    fn table(
        &mut self,
        tbl: Xml<'a>,
        depth: usize,
        available_width: u32,
        flow: Option<&mut PageFlow>,
    ) -> Result<u32, BoxError> {
        if depth > 64 {
            return Err("Word tables exceed the nesting limit".into());
        }
        let table_properties = w(tbl, "tblPr");
        let table_style = table_properties
            .and_then(|props| w(props, "tblStyle"))
            .and_then(|style| wattr(style, "val"));
        let mut cannot_split = false;
        let mut conditional_split = false;
        let mut bottom_margin = 0;
        for style in self.style_chain(
            table_style.as_deref().or(self.default_table.as_deref()),
            "table",
        )? {
            if let Some(margin) =
                w(style, "tblPr").and_then(|p| bottom_cell_margin(p, "tblCellMar"))
            {
                bottom_margin = margin;
            }
            if let Some(flag) = w(style, "trPr").and_then(|props| w(props, "cantSplit")) {
                cannot_split = off(wattr(flag, "val"));
            }
            for node in style.descendants() {
                self.expansion += 1;
                if self.expansion > MAX_EXPANSION {
                    return Err("table style expansion limit exceeded".into());
                }
                if word(node)
                    && matches!(
                        node.tag_name().name(),
                        "vanish" | "specVanish" | "webHidden"
                    )
                    && off(wattr(node, "val"))
                {
                    return Err("Table style has unsupported hidden-text formatting".into());
                }
                if word(node)
                    && node.has_tag_name("tblStylePr")
                    && w(node, "trPr")
                        .and_then(|props| w(props, "cantSplit"))
                        .is_some()
                {
                    conditional_split = true;
                }
            }
        }
        let bottom_margin = table_properties
            .and_then(|p| bottom_cell_margin(p, "tblCellMar"))
            .unwrap_or(bottom_margin);
        let grid: Vec<Option<u32>> = tbl
            .children()
            .filter(|c| word(*c) && c.tag_name().name() == "tblGrid")
            .flat_map(|g| g.children())
            .filter(|c| word(*c) && c.tag_name().name() == "gridCol")
            .map(|c| twip_value(wattr(c, "w")))
            .collect();
        if grid.is_empty() || grid.len() > 63 {
            return Err("table without usable tblGrid".into());
        }
        let rows: Vec<roxmltree::Node> = tbl
            .children()
            .filter(|c| word(*c) && c.tag_name().name() == "tr")
            .filter(|row| {
                !w(*row, "trPr").is_some_and(|properties| {
                    w(properties, "del").is_some()
                        || w(properties, "hidden").is_some_and(|hidden| off(wattr(hidden, "val")))
                })
            })
            .collect();
        if rows.len() > 4096 || rows.len() * grid.len() > MAX_EXPANSION {
            return Err("table row limit exceeded".into());
        }
        let header_rows = rows
            .iter()
            .take_while(|&&row| {
                w(row, "trPr")
                    .and_then(|p| w(p, "tblHeader"))
                    .is_some_and(|flag| off(wattr(flag, "val")))
            })
            .count();
        let mut text_rows = (flow.is_some()
            && rows.len() > header_rows
            && !conditional_split
            && table_properties
                .and_then(|props| w(props, "tblpPr"))
                .is_none())
        .then(Vec::new);
        // Pass 1: per-row cell footprints (span, vMerge restart?, vMerge cont?).
        let mut cells: Vec<Vec<(usize, bool, bool)>> = Vec::with_capacity(rows.len());
        for row in &rows {
            self.expansion += 1;
            if self.expansion > MAX_EXPANSION {
                return Err("table expansion limit exceeded".into());
            }
            let mut line = Vec::new();
            let mut col = 0usize;
            for tc in row
                .children()
                .filter(|c| word(*c) && c.tag_name().name() == "tc")
            {
                let tcpr = w(tc, "tcPr");
                let span = tcpr
                    .as_ref()
                    .and_then(|p| w(*p, "gridSpan"))
                    .and_then(|g| wattr(g, "val"))
                    .map(|v| {
                        v.parse::<usize>()
                            .ok()
                            .filter(|s| (1..=grid.len()).contains(s))
                            .ok_or("bad gridSpan")
                    })
                    .transpose()?
                    .unwrap_or(1);
                let vm = tcpr.map(|p| w(p, "vMerge")).flatten();
                let restart = vm
                    .as_ref()
                    .and_then(|v| wattr(*v, "val"))
                    .map(|s| s == "restart")
                    .unwrap_or(false);
                let cont = vm.is_some() && !restart;
                if col + span > grid.len() {
                    return Err("gridSpan exceeds tblGrid".into());
                }
                line.push((span, restart, cont));
                col += span;
            }
            if col != grid.len() {
                return Err("row width does not match tblGrid".into());
            }
            cells.push(line);
        }
        // Pass 2: resolve vertical merges into rowspan / covered map.
        let mut rowspan = vec![vec![1usize; grid.len()]; rows.len()];
        let mut covered = vec![vec![false; grid.len()]; rows.len()];
        let mut previous: Vec<Option<(usize, usize)>> = vec![None; grid.len()];
        for (r, row) in cells.iter().enumerate() {
            let mut current = vec![None; grid.len()];
            let mut col = 0;
            for &(span, restart, continuation) in row {
                if continuation {
                    let Some((anchor_row, anchor_span)) = previous[col] else {
                        return Err("ambiguous vertical merge".into());
                    };
                    if anchor_span != span {
                        return Err("misaligned vertical merge".into());
                    }
                    rowspan[anchor_row][col] += 1;
                    covered[r][col..col + span].fill(true);
                    current[col] = Some((anchor_row, span));
                } else if restart {
                    current[col] = Some((r, span));
                }
                col += span;
            }
            previous = current;
        }
        if rowspan.iter().flatten().any(|&height| height > 1) {
            text_rows = None;
        }
        // Pass 3: emit.
        let width = grid
            .iter()
            .copied()
            .sum::<Option<u32>>()
            .map_or_else(String::new, |width| format!(";width:{}", pt(width)));
        let fallback = available_width / grid.len() as u32;
        let start = self.out.len();
        push(&mut self.out, &format!("<table class=\"wl-tbl\" style=\"border-collapse:collapse;table-layout:fixed{width}\">"))?;
        push(&mut self.out, "<colgroup>")?;
        for g in &grid {
            let s = g.map_or_else(String::new, |g| format!(" style=\"width:{}\"", pt(g)));
            push(&mut self.out, &format!("<col{}>", s))?;
        }
        push(&mut self.out, "</colgroup>")?;
        let mut offsets = Vec::with_capacity(rows.len() + 1);
        offsets.push(self.out.len() - start);
        let mut row_heights = vec![0; rows.len()];
        for (ri, row) in rows.iter().enumerate() {
            let properties = w(*row, "trPr");
            let height_properties = properties.and_then(|properties| w(properties, "trHeight"));
            let height_rule = height_properties.and_then(|value| wstr(value, "hRule"));
            let can_paginate = text_rows.is_some()
                && ri >= header_rows
                && (height_properties.is_none() || height_rule == Some("auto"))
                && !properties
                    .and_then(|p| w(p, "tblHeader"))
                    .is_some_and(|flag| off(wattr(flag, "val")));
            let cannot_split = properties
                .and_then(|p| w(p, "cantSplit"))
                .map_or(cannot_split, |flag| off(wattr(flag, "val")));
            let mut split_cells = (can_paginate && !cannot_split).then(Vec::new);
            let mut clip_cells = Vec::new();
            let row_start = offsets[ri];
            let height = height_properties
                .filter(|_| height_rule != Some("auto"))
                .and_then(|value| twip_value(wattr(value, "val")));
            let exact = height.filter(|&height| height > 0 && height_rule == Some("exact"));
            let row_margin = w(*row, "tblPrEx")
                .and_then(|p| bottom_cell_margin(p, "tblCellMar"))
                .unwrap_or(bottom_margin);
            let cell_margin = |cell| {
                w(cell, "tcPr")
                    .and_then(|p| bottom_cell_margin(p, "tcMar"))
                    .unwrap_or(row_margin)
            };
            let fixed = exact.map(|height| {
                // Word adds the largest bottom cell padding to an exact row height.
                let bottom = row
                    .children()
                    .filter(|&cell| word(cell) && cell.has_tag_name("tc"))
                    .map(cell_margin)
                    .max()
                    .unwrap_or(0);
                height.saturating_add(bottom)
            });
            let height = fixed.or(height);
            if let Some(height) = height {
                row_heights[ri] = row_heights[ri].max(height);
                push(
                    &mut self.out,
                    &format!("<tr style=\"height:{}\">", pt(height)),
                )?;
            } else {
                push(&mut self.out, "<tr>")?;
            }
            let mut col = 0usize;
            let mut ci = 0usize;
            for tc in row
                .children()
                .filter(|c| word(*c) && c.tag_name().name() == "tc")
            {
                let (span, _, _) = cells[ri][ci];
                ci += 1;
                if !covered[ri][col] {
                    let mut attrs = String::new();
                    if span > 1 {
                        let _ = write!(attrs, " colspan=\"{span}\"");
                    }
                    if rowspan[ri][col] > 1 {
                        let _ = write!(attrs, " rowspan=\"{}\"", rowspan[ri][col]);
                    }
                    let props = w(tc, "tcPr");
                    let vertical = match props
                        .and_then(|p| w(p, "vAlign"))
                        .and_then(|value| wattr(value, "val"))
                        .as_deref()
                    {
                        Some("center") => "middle",
                        Some("bottom") => "bottom",
                        _ => "top",
                    };
                    let fill = props
                        .and_then(|p| w(p, "shd"))
                        .and_then(|value| color(wattr(value, "fill")))
                        .filter(|value| value != "auto")
                        .map_or_else(String::new, |value| format!(";background:{value}"));
                    let clipped = exact.filter(|_| rowspan[ri][col] == 1);
                    let padding = clipped.map_or_else(String::new, |_| {
                        format!(";padding-bottom:{}", pt(cell_margin(tc)))
                    });
                    push(&mut self.out, &format!("<td{attrs} style=\"border:1px solid #000;padding:2pt;vertical-align:{vertical}{fill}{padding}\">"))?;
                    if let Some(height) = clipped {
                        push(&mut self.out, &format!(
                            "<div class=\"wl-row-content\" style=\"max-height:{};overflow:hidden\">",
                            pt(height.saturating_sub(50))
                        ))?;
                    }
                    let cell_start = self.out.len() - start;
                    let outer_cell = self.cell_origin.replace(self.out.len());
                    let outer_exclusions = std::mem::take(&mut self.cell_exclusions);
                    let deleted = props.and_then(|p| w(p, "cellDel")).is_some();
                    let cell_width = grid[col..col + span]
                        .iter()
                        .map(|width| width.unwrap_or(fallback))
                        .sum::<u32>()
                        .saturating_sub(TABLE_CELL_OVERHEAD)
                        .max(1);
                    let height = if deleted {
                        0
                    } else {
                        self.blocks(tc, depth, cell_width)?
                    };
                    self.cell_origin = outer_cell;
                    self.cell_exclusions = outer_exclusions;
                    let content = cell_start - row_start..self.out.len() - start - row_start;
                    if can_paginate && cannot_split {
                        clip_cells.push(content.clone());
                    }
                    if let Some(candidates) = split_cells.as_mut() {
                        let mut blocks =
                            word_children(tc).filter(|child| !child.has_tag_name("tcPr"));
                        match blocks.next() {
                            Some(paragraph)
                                if !deleted
                                    && word(paragraph)
                                    && paragraph.has_tag_name("p")
                                    && !moved_paragraph_mark(paragraph)
                                    && Self::can_paginate_text_lines(paragraph)
                                    && blocks.next().is_none() =>
                            {
                                candidates.push(TextRowCell {
                                    paragraph,
                                    content,
                                    width: cell_width,
                                });
                            }
                            _ => split_cells = None,
                        }
                    }
                    let row_span = rowspan[ri][col];
                    let height = height
                        .saturating_add(TABLE_CELL_OVERHEAD)
                        .div_ceil(row_span as u32);
                    for slot in &mut row_heights[ri..ri + row_span] {
                        *slot = (*slot).max(height);
                    }
                    if clipped.is_some() {
                        push(&mut self.out, "</div>")?;
                    }
                    push(&mut self.out, "</td>")?;
                }
                col += span;
            }
            if ri >= header_rows {
                if let Some(body) = &mut text_rows {
                    body.push(TextRow {
                        cells: split_cells.unwrap_or_default(),
                        clip_cells,
                    });
                }
            }
            if let Some(height) = fixed {
                row_heights[ri] = height;
            }
            push(&mut self.out, "</tr>")?;
            offsets.push(self.out.len() - start);
        }
        push(&mut self.out, "</table>")?;
        let height = row_heights.iter().copied().fold(0, u32::saturating_add);
        if let Some(flow) = flow {
            let first_room = flow.available.unwrap_or(flow.capacity);
            if height <= first_room || rows.is_empty() {
                flow.push(self.out.len(), height, None, false);
            } else {
                let markup = self.out.split_off(start);
                if let (Some(rows), Some(columns)) = (text_rows.as_ref(), flow.columns.as_ref()) {
                    let header_height = row_heights[..header_rows]
                        .iter()
                        .copied()
                        .fold(0, u32::saturating_add);
                    if header_height < columns.page_capacity
                        && rows
                            .iter()
                            .any(|row| !row.cells.is_empty() || !row.clip_cells.is_empty())
                    {
                        self.emit_text_table_pages(
                            TextTable {
                                rows,
                                heights: &row_heights,
                                offsets: &offsets,
                                markup: &markup,
                                header_rows,
                            },
                            columns.clone(),
                            first_room,
                            header_height,
                            flow,
                        )?;
                        return Ok(height);
                    }
                }
                let full_room = |offset| {
                    flow.columns.as_ref().map_or(flow.capacity, |columns| {
                        columns.capacity_at(columns.slot + offset)
                    })
                };
                let pages =
                    plan_table_pages(&row_heights, &rowspan, header_rows, first_room, full_room);
                for (i, page) in pages.into_iter().enumerate() {
                    push(&mut self.out, &markup[..offsets[0]])?;
                    if page.repeat_headers {
                        push(&mut self.out, &markup[offsets[0]..offsets[header_rows]])?;
                    }
                    push(
                        &mut self.out,
                        &markup[offsets[page.rows.start]..offsets[page.rows.end]],
                    )?;
                    push(&mut self.out, "</table>")?;
                    flow.push(
                        self.out.len(),
                        page.height,
                        (i > 0).then_some(Break::Column),
                        false,
                    );
                }
            }
        }
        Ok(height)
    }

    fn emit_text_table_pages(
        &mut self,
        table: TextTable<'a, '_>,
        mut columns: ParagraphColumns,
        mut room: u32,
        header_height: u32,
        flow: &mut PageFlow,
    ) -> Result<(), BoxError> {
        let opening = &table.markup[..table.offsets[table.header_rows]];
        let opening_without_headers = &table.markup[..table.offsets[0]];
        let mut page_header_height = header_height;
        let mut body_height = 0u32;
        let mut break_before = None;
        for (index, row) in table.rows.iter().enumerate() {
            crate::cancellation::checkpoint()?;
            let index = table.header_rows + index;
            let markup = &table.markup[table.offsets[index]..table.offsets[index + 1]];
            let row_height = table.heights[index];
            let fragments = loop {
                let available = room.saturating_sub(page_header_height.saturating_add(body_height));
                if row_height <= available {
                    break None;
                }
                let fresh = body_height == 0 && room >= columns.page_capacity;
                if fresh && available > TABLE_CELL_OVERHEAD && !row.clip_cells.is_empty() {
                    // Word clips a cantSplit row that overflows a fresh page.
                    break Some(vec![clip_table_row(&row.clip_cells, markup, available)?]);
                }
                if !row.cells.is_empty() {
                    if let Some(fragments) =
                        self.split_text_row(&row.cells, markup, &columns, available, header_height)?
                    {
                        break Some(fragments);
                    }
                }
                if fresh {
                    // Keep this unsupported row whole. A repeated header may
                    // be dropped here without affecting the table's first header.
                    if !flow.measures.is_empty() {
                        page_header_height = 0;
                    }
                    break None;
                }
                let next = if body_height == 0 && columns.capacity() < columns.page_capacity {
                    Break::Page
                } else {
                    Break::Column
                };
                if body_height == 0 && flow.measures.is_empty() {
                    // Remeasure the entire table at the destination column width.
                    push(&mut self.out, table.markup)?;
                    let height = table.heights.iter().copied().fold(0, u32::saturating_add);
                    flow.push(self.out.len(), height, Some(next), false);
                    return Ok(());
                }
                if body_height != 0 {
                    self.finish_text_table_page(
                        flow,
                        page_header_height,
                        body_height,
                        break_before,
                    )?;
                    body_height = 0;
                }
                columns.slot = pagination::next_slot(columns.slot, columns.widths.len(), next);
                room = columns.capacity();
                page_header_height = header_height;
                break_before = Some(next);
            };
            let fragments = fragments.unwrap_or_else(|| {
                vec![RowFragment {
                    markup: std::borrow::Cow::Borrowed(markup),
                    height: row_height,
                }]
            });
            for (index, fragment) in fragments.into_iter().enumerate() {
                if index != 0 {
                    self.finish_text_table_page(
                        flow,
                        page_header_height,
                        body_height,
                        break_before,
                    )?;
                    body_height = 0;
                    columns.slot += 1;
                    room = columns.capacity();
                    page_header_height = header_height;
                    break_before = Some(Break::Column);
                }
                if body_height == 0 {
                    let opening = if page_header_height == header_height {
                        opening
                    } else {
                        opening_without_headers
                    };
                    push(&mut self.out, opening)?;
                }
                push(&mut self.out, &fragment.markup)?;
                body_height = body_height.saturating_add(fragment.height);
            }
        }
        self.finish_text_table_page(flow, page_header_height, body_height, break_before)
    }

    fn finish_text_table_page(
        &mut self,
        flow: &mut PageFlow,
        header_height: u32,
        body_height: u32,
        break_before: Option<Break>,
    ) -> Result<(), BoxError> {
        push(&mut self.out, "</table>")?;
        flow.push(
            self.out.len(),
            header_height.saturating_add(body_height),
            break_before,
            false,
        );
        Ok(())
    }

    fn split_text_row<'row>(
        &mut self,
        cells: &[TextRowCell<'a>],
        template: &'row str,
        columns: &ParagraphColumns,
        first_room: u32,
        header_height: u32,
    ) -> Result<Option<Vec<RowFragment<'row>>>, BoxError> {
        let overhead = header_height.saturating_add(TABLE_CELL_OVERHEAD);
        let content_capacity = |room: u32| room.saturating_sub(overhead);
        let first_content_room = first_room.saturating_sub(TABLE_CELL_OVERHEAD);
        let mut contents = Vec::with_capacity(cells.len());
        let mut heights: Vec<u32> = Vec::new();
        let mut content_bytes = 0usize;
        for cell in cells {
            let mut layout = PageFlow {
                measures: Vec::new(),
                offsets: vec![0],
                capacity: content_capacity(columns.capacity()),
                columns: Some(ParagraphColumns {
                    widths: vec![
                        Column {
                            width: cell.width,
                            gap: 0
                        };
                        columns.widths.len()
                    ]
                    .into(),
                    first_capacity: content_capacity(columns.first_capacity),
                    page_capacity: content_capacity(columns.page_capacity),
                    ..columns.clone()
                }),
                pending_saved_break: false,
                exclusions: Vec::new(),
                available: Some(first_content_room),
            };
            let original = std::mem::take(&mut self.out);
            let previous_origin = self.cell_origin.replace(0);
            let drawn = self.paragraph(cell.paragraph, cell.width, Some(&mut layout));
            self.cell_origin = previous_origin;
            let markup = std::mem::replace(&mut self.out, original);
            drawn?;
            content_bytes += markup.len();
            if content_bytes > MAX_OUTPUT.saturating_sub(self.out.len()) {
                return Err("output size limit exceeded".into());
            }
            if layout.measures[0].break_before.is_some()
                || layout.measures[0].height > first_content_room
            {
                return Ok(None);
            }
            heights.resize(heights.len().max(layout.measures.len()), 0);
            for (height, measure) in heights.iter_mut().zip(layout.measures) {
                *height = (*height).max(measure.height);
            }
            contents.push((markup, layout.offsets));
        }
        if heights.len() < 2 {
            return Ok(None);
        }
        let mut fragments = Vec::with_capacity(heights.len());
        let mut total_bytes = 0usize;
        for (index, height) in heights.into_iter().enumerate() {
            crate::cancellation::checkpoint()?;
            let mut fragment = String::new();
            let mut previous = 0;
            for (cell, (markup, offsets)) in cells.iter().zip(&contents) {
                push(&mut fragment, &template[previous..cell.content.start])?;
                if index + 1 < offsets.len() {
                    push(&mut fragment, &markup[offsets[index]..offsets[index + 1]])?;
                }
                previous = cell.content.end;
            }
            push(&mut fragment, &template[previous..])?;
            total_bytes += fragment.len();
            if total_bytes > MAX_OUTPUT.saturating_sub(self.out.len()) {
                return Err("output size limit exceeded".into());
            }
            fragments.push(RowFragment {
                markup: std::borrow::Cow::Owned(fragment),
                height: height.saturating_add(TABLE_CELL_OVERHEAD),
            });
        }
        Ok(Some(fragments))
    }
}

#[cfg(test)]
mod tests {
    use super::{render_word_layout, render_word_layout_with_pictures};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Cursor;

    const W: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";

    fn doc(body: &str) -> String {
        format!("<w:document {W}><w:body>{body}</w:body></w:document>")
    }

    #[test]
    fn word_binding_gutter_side_and_unequal_column_widths() {
        let xml = doc(r#"<w:p><w:r><w:t>Two columns</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="6000"/>
            <w:pgMar w:left="180" w:right="240" w:gutter="400"/>
            <w:cols w:num="2" w:equalWidth="0"><w:col w:w="2000" w:space="400"/><w:col w:w="2780"/></w:cols>
            </w:sectPr>"#);
        for (right_gutter, left, right) in [(false, 29, 12), (true, 9, 32)] {
            let xml = if right_gutter {
                xml.replace("</w:sectPr>", "<w:rtlGutter/></w:sectPr>")
            } else {
                xml.clone()
            };
            let html = render_word_layout(&xml, None).unwrap();
            assert!(
                html.contains(&format!("padding:72pt {right}pt 72pt {left}pt")),
                "{html}"
            );
            assert!(html.contains("--wl-text-width:259pt"), "{html}");
            assert!(
                html.contains("grid-template-columns:100pt 20pt 139pt"),
                "{html}"
            );
        }
        let too_wide = xml.replace("2780", "2781");
        assert!(render_word_layout(&too_wide, None).is_err());
    }

    #[test]
    fn word_binding_gutter_top_changes_page_capacity() {
        let xml = doc(
            r#"<w:p><w:pPr><w:spacing w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
            <w:p><w:pPr><w:spacing w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Second</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="6400" w:h="1280"/>
            <w:pgMar w:top="180" w:bottom="180" w:left="180" w:right="180" w:gutter="200"/>
            <w:rtlGutter/></w:sectPr>"#,
        );
        let side = render_word_layout(&xml, None).unwrap();
        assert_eq!(side.matches(PAGE).count(), 1, "{side}");
        let settings = format!(r#"<w:settings {W}><w:gutterAtTop/></w:settings>"#);
        let top =
            super::render_word_layout_with_assets(&xml, None, Some(&settings), None, &mut |_| {
                Ok(None)
            })
            .unwrap();
        let pages: Vec<_> = top.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{top}");
        assert!(pages[0].contains("padding:19pt 9pt 9pt 9pt"), "{top}");
        assert!(pages[0].contains("--wl-text-height:36pt"));
        assert!(
            pages[0].contains("First") && !pages[0].contains("Second"),
            "{top}"
        );
        assert!(pages[1].contains("Second"), "{top}");
    }

    #[test]
    fn word_binding_gutter_accepts_strict_page_units_and_boolean_whitespace() {
        let xml = doc(r#"<w:p><w:r><w:t>Strict layout</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="8.5in" w:h="11in"/>
            <w:pgMar w:top="6pi" w:bottom="6pc" w:left="2.54cm" w:right="25.4mm" w:gutter="36pt"/>
            <w:rtlGutter w:val=" true "/></w:sectPr>"#);
        let settings = format!(r#"<w:settings {W}><w:gutterAtTop w:val=" true "/></w:settings>"#);
        let strict = |xml: &str| {
            xml.replace(
                "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
                "http://purl.oclc.org/ooxml/wordprocessingml/main",
            )
        };
        let html = super::render_word_layout_with_assets(
            &strict(&xml),
            None,
            Some(&strict(&settings)),
            None,
            &mut |_| Ok(None),
        )
        .unwrap();
        assert!(
            html.contains("width:612pt;--wl-page-height:792pt;padding:108pt 72pt 72pt 72pt"),
            "{html}"
        );
        assert!(
            html.contains("--wl-text-width:468pt;--wl-text-height:612pt"),
            "{html}"
        );
        assert_eq!(super::page_twips(Some("0.5in")), Some(720));
        for malformed in ["-1in", "1e2in", "3em", "99999in", "1あ"] {
            assert_eq!(super::page_twips(Some(malformed)), None, "{malformed}");
        }
    }

    #[test]
    fn word_binding_gutter_inherits_raw_margins_and_respects_explicit_zero() {
        let xml = doc(
            r#"<w:p><w:pPr><w:sectPr><w:pgMar w:left="200" w:right="300" w:gutter="400"/>
            <w:rtlGutter/></w:sectPr></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
            <w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>Second</w:t></w:r></w:p>
            <w:p><w:r><w:t>Third</w:t></w:r></w:p>
            <w:sectPr><w:pgMar w:gutter="0"/></w:sectPr>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        for (page, margins) in pages.into_iter().zip([
            "padding:72pt 35pt 72pt 10pt",
            "padding:72pt 15pt 72pt 30pt",
            "padding:72pt 15pt 72pt 10pt",
        ]) {
            assert!(page.contains(margins), "{page}");
        }
    }

    #[test]
    fn word_binding_gutter_follows_facing_page_margins() {
        let xml = doc(
            r#"<w:p><w:r><w:t>Odd</w:t><w:br w:type="page"/><w:t>Even</w:t></w:r></w:p>
            <w:sectPr><w:pgMar w:left="1440" w:right="720" w:gutter="360"/></w:sectPr>"#,
        );
        let settings =
            format!(r#"<w:settings {W}><w:mirrorMargins/><w:gutterAtTop/></w:settings>"#);
        let html =
            super::render_word_layout_with_assets(&xml, None, Some(&settings), None, &mut |_| {
                Ok(None)
            })
            .unwrap();
        assert!(html.contains(".wl-mirror:nth-child(even){--wl-right:var(--wl-odd-left);--wl-left:var(--wl-odd-right)}"));
        let pages: Vec<_> = html
            .split(r#"<div class="wl-page wl-mirror""#)
            .skip(1)
            .collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(
            pages
                .iter()
                .all(|page| page.contains("--wl-odd-right:36pt;--wl-odd-left:90pt")),
            "{html}"
        );
        assert!(
            pages
                .iter()
                .all(|page| page.contains("padding:72pt var(--wl-right) 72pt var(--wl-left)")),
            "{html}"
        );
    }

    #[test]
    fn negative_word_margins_reserve_fixed_vertical_distances() {
        let xml = doc(
            r#"<w:p><w:pPr><w:spacing w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
            <w:p><w:pPr><w:spacing w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Second</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="6400" w:h="1200"/>
            <w:pgMar w:top="-120" w:bottom="-160" w:left="-220" w:right="400"/>
            </w:sectPr>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 1, "{html}");
        assert!(html.contains("padding:6pt 20pt 8pt 72pt"), "{html}");
        assert!(html.contains("--wl-text-height:46pt"), "{html}");
        let explicit_plus = xml.replace("w:top=\"-120\"", "w:top=\"+120\"");
        assert_eq!(render_word_layout(&explicit_plus, None).unwrap(), html);
        let strict = xml
            .replace(
                "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
                "http://purl.oclc.org/ooxml/wordprocessingml/main",
            )
            .replace("w:top=\"-120\"", "w:top=\"-6pt\"")
            .replace("w:bottom=\"-160\"", "w:bottom=\"-8pt\"");
        assert_eq!(render_word_layout(&strict, None).unwrap(), html);
    }

    #[test]
    fn word_rtl_columns_keep_logical_flow_and_physical_unequal_offsets() {
        let xml = doc(r#"<w:p><w:r><w:t>First logical</w:t><w:br w:type="column"/>
            <w:t>Second logical</w:t><w:br w:type="page"/><w:t>Next page</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="6000"/><w:pgMar w:left="300" w:right="300"/>
            <w:cols w:num="2" w:equalWidth="0" w:sep="1">
                <w:col w:w="100pt" w:space="20pt"/><w:col w:w="120pt"/>
            </w:cols><w:bidi/></w:sectPr>"#)
        .replace(
            "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
            "http://purl.oclc.org/ooxml/wordprocessingml/main",
        );
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("wl-column-separators wl-columns-rtl"));
        assert!(pages[0].contains("grid-template-columns:100pt 20pt 120pt"));
        let first = pages[0]
            .split_once("grid-column:1;--wl-column-x:calc(var(--wl-text-width) - 100pt)")
            .unwrap()
            .1;
        let (first, second) = first
            .split_once(
                "grid-column:3;--wl-column-x:calc(var(--wl-text-width) - 240pt);--wl-prev-gap:20pt",
            )
            .unwrap();
        assert!(first.contains("First logical"));
        assert!(second.contains("Second logical"));
        assert!(pages[1].contains("grid-column:1;--wl-column-x:calc(var(--wl-text-width) - 100pt)"));
        assert!(pages[1].contains("Next page"));
        assert!(html.contains(".wl-columns-rtl>.wl-column{direction:ltr}"));
    }

    #[test]
    fn word_rtl_columns_reverse_equal_grid_offsets_without_reversing_text() {
        let xml = doc(
            r#"<w:p><w:r><w:t>One</w:t><w:br w:type="column"/><w:t>Two</w:t><w:br w:type="column"/>
            <w:t>Three</w:t></w:r></w:p>
            <w:sectPr><w:cols w:num="3" w:space="300"/><w:bidi w:val="true"/></w:sectPr>"#,
        );
        for rtl in [true, false] {
            let xml = xml.replace(
                "w:val=\"true\"",
                if rtl { "w:val=\"true\"" } else { "w:val=\"0\"" },
            );
            let html = render_word_layout(&xml, None).unwrap();
            assert_eq!(html.matches(PAGE).count(), 1);
            assert_eq!(html.contains("class=\"wl-columns wl-columns-rtl\""), rtl);
            let mut columns = html.split("display:contents;--wl-column-x:").skip(1);
            for (index, label) in ["One", "Two", "Three"].into_iter().enumerate() {
                let physical = if rtl { 2 - index } else { index };
                let column = columns.next().unwrap();
                assert!(column.starts_with(&format!("calc((100% + var(--wl-gap)) * {physical})")));
                assert!(column.contains(label), "{column}");
            }
            assert!(columns.next().is_none());
        }
    }

    #[test]
    fn mixed_word_scripts_resolve_theme_languages_and_complex_run_properties() {
        let xml = doc(r#"<w:p><w:pPr><w:bidi/><w:jc w:val="left"/></w:pPr>
            <w:r><w:t>Latin界é</w:t></w:r>
            <w:r><w:rPr><w:rtl/><w:bCs/><w:iCs/><w:szCs w:val="36"/>
              <w:lang w:bidi="ar-SA"/><w:kern w:val="34"/><w:spacing w:val="-20"/>
            </w:rPr><w:t>العربية 123</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Explicit"/></w:rPr><w:t>Local</w:t></w:r>
          </w:p>"#);
        let styles = format!(
            r#"<w:styles {W}><w:docDefaults><w:rPrDefault><w:rPr>
           <w:rFonts w:asciiTheme="minorAscii" w:hAnsiTheme="majorHAnsi" w:eastAsiaTheme="minorEastAsia" w:cstheme="majorBidi"/>
           </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let settings = format!(
            r#"<w:settings {W}><w:themeFontLang w:eastAsia="zh-TW" w:bidi="ar-SA"/></w:settings>"#
        );
        let theme = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <a:themeElements><a:fontScheme><a:majorFont><a:latin typeface="Heading Latin"/>
            <a:cs typeface="Generic Complex"/><a:font script="Arab" typeface="Arabic Display"/></a:majorFont>
            <a:minorFont><a:latin typeface="Body Latin"/><a:ea typeface="Generic East Asian"/>
            <a:font script="Hant" typeface="Traditional Body"/><a:font script="Jpan" typeface="Japanese Body"/>
            </a:minorFont></a:fontScheme></a:themeElements></a:theme>"#;
        let html = super::render_word_layout_with_assets(
            &xml,
            Some(&styles),
            Some(&settings),
            Some(theme),
            &mut |_| Ok(None),
        )
        .unwrap();
        assert!(html.contains(r#"<p class="wl-p" dir="rtl" style="text-align:left;"#));
        assert!(html.contains(r#"font-family:'Body Latin',serif;">Latin</span>"#));
        assert!(html.contains(r#"font-family:'Traditional Body',serif;">界</span>"#));
        assert!(html.contains(r#"font-family:'Heading Latin',serif;">é</span>"#));
        assert!(html.contains(r#"<span lang="ar-SA" style="font-weight:bold;font-style:italic;font-size:18pt;direction:rtl;unicode-bidi:embed;font-kerning:normal;letter-spacing:-1pt;font-family:'Arabic Display',serif;">العربية 123</span>"#));
        assert!(html.contains(r#"font-family:'Explicit',serif;">Local</span>"#));
    }

    #[test]
    fn section_grid_line_pitch_changes_pages_and_respects_paragraph_overrides() {
        let section = r#"<w:sectPr><w:pgSz w:w="6400" w:h="1280"/>
          <w:pgMar w:top="180" w:left="180" w:bottom="180" w:right="180"/>
          <w:docGrid w:type="lines" w:linePitch="480"/></w:sectPr>"#;
        let paragraphs = r#"<w:p><w:r><w:t>First</w:t></w:r></w:p>
          <w:p><w:r><w:t>Second</w:t></w:r></w:p>
          <w:p><w:pPr><w:snapToGrid w:val="false"/></w:pPr><w:r><w:t>Third</w:t></w:r></w:p>"#;
        let html = render_word_layout(&doc(&format!("{paragraphs}{section}")), None).unwrap();
        let pages: Vec<_> = html.split(r#"<div class="wl-page""#).skip(1).collect();
        assert_eq!(pages.len(), 2);
        assert!(pages[0].contains(">First<") && !pages[0].contains(">Second<"));
        assert!(pages[1].contains(">Second<") && pages[1].contains(">Third<"));
        assert_eq!(
            html.matches("line-height:round(up,max(1.2em,0pt,24pt),24pt)")
                .count(),
            2
        );
        let exact = paragraphs.replace(
            "<w:p><w:r><w:t>Second",
            r#"<w:p><w:pPr><w:spacing w:line="120" w:lineRule="exact"/></w:pPr><w:r><w:t>Second"#,
        );
        let exact = render_word_layout(&doc(&format!("{exact}{section}")), None).unwrap();
        assert_eq!(exact.matches(r#"<div class="wl-page""#).count(), 1);
        assert!(exact.contains(r#"line-height:6pt;"><span>Second"#));
    }

    #[test]
    fn grid_line_height_follows_larger_runs_across_pages() {
        let body = r#"<w:p><w:r><w:rPr><w:sz w:val="72"/></w:rPr><w:t>First large</w:t><w:br/></w:r>
            <w:r><w:rPr><w:sz w:val="72"/></w:rPr><w:t>Second large</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="6400" w:h="1560"/>
            <w:pgMar w:top="180" w:left="180" w:bottom="180" w:right="180"/>
            <w:docGrid w:type="lines" w:linePitch="480"/></w:sectPr>"#;
        let render = |body| render_word_layout(&doc(body), None).unwrap();
        let html = render(body);
        let pages: Vec<_> = html.split(r#"<div class="wl-page""#).skip(1).collect();
        assert_eq!(pages.len(), 2);
        for (page, text) in pages.into_iter().zip(["First large", "Second large"]) {
            assert!(page.contains(&format!(r#"font-size:36pt;line-height:48pt;">{text}"#)));
            assert!(page.contains("line-height:round(up,max(1.2em,0pt,24pt),24pt)"));
        }

        let exact = body.replacen(
            "<w:p>",
            r#"<w:p><w:pPr><w:spacing w:line="120" w:lineRule="exact"/></w:pPr>"#,
            1,
        );
        let html = render(&exact);
        assert_eq!(html.matches(r#"<div class="wl-page""#).count(), 1);
        assert!(html.contains(r#"font-size:36pt;">First large"#));
        assert!(!html.contains("line-height:48pt;"));
        let disabled = body.replacen(
            "<w:p>",
            r#"<w:p><w:pPr><w:snapToGrid w:val="false"/></w:pPr>"#,
            1,
        );
        assert!(!render(&disabled).contains("line-height:48pt;"));
    }

    const PAGE: &str = "<div class=\"wl-page\" ";

    #[test]
    fn word_character_grid_aligns_slots_across_run_styles() {
        let styles = format!(
            r#"<w:styles {W}>
          <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr><w:sz w:val="22"/></w:rPr></w:style>
          <w:style w:type="character" w:styleId="NoGrid"><w:rPr><w:snapToGrid w:val="false"/></w:rPr></w:style>
          </w:styles>"#
        );
        let body = r#"<w:p><w:pPr><w:snapToGrid w:val="off"/></w:pPr>
          <w:r><w:t>日</w:t></w:r><w:r><w:t>ab</w:t></w:r>
          <w:r><w:rPr><w:b/></w:rPr><w:t>cd</w:t></w:r>
          <w:r><w:rPr><w:cs/></w:rPr><w:t>تر</w:t></w:r>
          <w:r><w:rPr><w:rStyle w:val="NoGrid"/></w:rPr><w:t>free</w:t></w:r>
          <w:r><w:rPr><w:rStyle w:val="NoGrid"/><w:snapToGrid/></w:rPr><w:t>本</w:t></w:r>
          </w:p><w:sectPr><w:docGrid w:type="snapToChars" w:charSpace="40960" w:linePitch="480"/></w:sectPr>"#;
        let html = render_word_layout(&doc(body), Some(&styles)).unwrap();
        assert_eq!(html.matches("class=\"wl-char-slot\"").count(), 4, "{html}");
        assert_eq!(
            html.matches("width:21pt;white-space:pre;text-align:center;")
                .count(),
            2
        );
        let latin = html.split("class=\"wl-char-slot\"").nth(2).unwrap();
        let (latin, _) = latin.split_once("</span></span>").unwrap();
        assert!(
            latin.contains(">ab</span>") && latin.contains(">cd"),
            "{latin}"
        );
        let (arabic, following) = html.split_once("text-align:left;\"><span").unwrap();
        assert!(arabic.contains(">cd</span></span>"));
        assert!(following.contains(">تر</span></span><span"));
        assert!(following.contains(">free</span><span class=\"wl-char-slot\""));
        assert!(!html.contains("line-height:round("));
        assert!(html.contains("white-space:pre;overflow-wrap:normal;"));

        let revised = body
            .replacen(
                "<w:r><w:t>日",
                r#"<w:moveFromRangeStart w:id="1" w:name="drawing"/>
                <w:moveFrom w:id="3"><w:r><w:drawing/></w:r></w:moveFrom>
                <w:moveFromRangeEnd w:id="1"/><w:r><w:t>日"#,
                1,
            )
            .replacen(
                "<w:r><w:t>ab</w:t></w:r>",
                r#"<w:moveToRangeStart w:id="2" w:name="drawing"/>
                <w:moveTo w:id="4"><w:r><w:t>ab</w:t></w:r></w:moveTo>
                <w:moveToRangeEnd w:id="2"/>"#,
                1,
            );
        assert_eq!(
            render_word_layout(&doc(&revised), Some(&styles)).unwrap(),
            html
        );
    }

    #[test]
    fn word_character_spacing_grid_adds_the_signed_delta_to_run_spacing() {
        let body = r#"<w:p><w:r><w:rPr><w:spacing w:val="5"/></w:rPr><w:t>Grid</w:t></w:r>
          <w:r><w:rPr><w:snapToGrid w:val="0"/><w:spacing w:val="5"/></w:rPr><w:t>Free</w:t></w:r>
          </w:p><w:sectPr><w:docGrid w:type="linesAndChars" w:charSpace="-4096" w:linePitch="480"/></w:sectPr>"#;
        let html = render_word_layout(&doc(body), None).unwrap();
        assert!(html.contains("letter-spacing:-0.75pt;\">Grid"), "{html}");
        assert!(html.contains("letter-spacing:0.25pt;\">Free"), "{html}");
        assert!(!html.contains("class=\"wl-char-slot\""));
    }

    #[test]
    fn word_character_grid_width_changes_page_boundaries() {
        let body = r#"<w:p><w:r><w:t>甲乙丙丁戊</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="840" w:h="960"/>
          <w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/>
          <w:docGrid w:type="snapToChars" w:charSpace="36864" w:linePitch="480"/></w:sectPr>"#;
        let html = render_word_layout(&doc(body), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains(">丁<") && !pages[0].contains(">戊<"));
        assert!(pages[1].contains(">戊<"));

        let free = body.replace("<w:r>", "<w:r><w:rPr><w:snapToGrid w:val=\"off\"/></w:rPr>");
        let html = render_word_layout(&doc(&free), None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 1, "{html}");
    }

    #[test]
    fn word_character_grid_emits_the_measured_tab_width() {
        let section = r#"<w:sectPr><w:docGrid w:type="snapToChars" w:linePitch="480"/></w:sectPr>"#;
        for marker in ["", "<w:lastRenderedPageBreak/>"] {
            let body = format!(
                "<w:p><w:r>{marker}<w:t>A</w:t><w:tab/><w:t>B漢</w:t></w:r></w:p>{section}"
            );
            let html = render_word_layout(&doc(&body), None).unwrap();
            let (before, after) = html.split_once(
                "class=\"wl-char-tab\" style=\"display:inline-block;width:24pt;white-space:pre;text-align:left;\"><span>\t</span></span>",
            ).unwrap_or_else(|| panic!("{html}"));
            assert!(before
                .contains("width:12pt;white-space:pre;text-align:center;\"><span>A</span></span>"));
            assert_eq!(
                after
                    .matches("width:12pt;white-space:pre;text-align:center;")
                    .count(),
                2
            );
            assert!(after.contains(">B</span></span>") && after.contains(">漢</span></span>"));
        }
    }

    #[test]
    fn word_text_pagination_honors_widow_and_orphan_control() {
        let section = r#"<w:sectPr><w:pgSz w:w="5000" w:h="1728"/>
          <w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>"#;
        let paragraph = |lines: &[&str], properties: &str| {
            let text = lines.join("</w:t><w:br/><w:t>");
            format!("<w:p>{properties}<w:r><w:t>{text}</w:t></w:r></w:p>")
        };
        let render = |before: &[&str], target: &[&str], properties: &str| {
            let before = paragraph(before, "");
            let target = paragraph(target, properties);
            render_word_layout(&doc(&format!("{before}{target}{section}")), None).unwrap()
        };
        for (before, target, stays) in [
            (
                &["B1", "B2", "B3", "B4", "B5"][..],
                &["T1", "T2", "T3"][..],
                0,
            ),
            (&["B1", "B2", "B3"][..], &["T1", "T2", "T3", "T4"][..], 2),
        ] {
            let off = r#"<w:pPr><w:widowControl w:val="false"/></w:pPr>"#;
            for (properties, stays) in [("", stays), (off, 6 - before.len())] {
                let html = render(before, target, properties);
                let pages: Vec<_> = html.split(PAGE).skip(1).collect();
                assert_eq!(pages.len(), 2, "{html}");
                for (index, label) in target.iter().enumerate() {
                    assert!(pages[usize::from(index >= stays)].contains(label), "{html}");
                }
            }
        }
    }

    #[test]
    fn saved_break_in_moved_text_does_not_disable_line_pagination() {
        let before = "<w:p><w:r><w:t>B1</w:t><w:br/><w:t>B2</w:t><w:br/><w:t>B3</w:t></w:r></w:p>";
        let target =
            "<w:r><w:t>T1</w:t><w:br/><w:t>T2</w:t><w:br/><w:t>T3</w:t><w:br/><w:t>T4</w:t></w:r>";
        let final_run = "<w:r><w:t>Final</w:t></w:r>";
        let section = r#"<w:sectPr><w:pgSz w:w="5000" w:h="1728"/>
          <w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>"#;
        let baseline = doc(&format!(
            "{before}<w:p>{target}</w:p><w:p>{final_run}</w:p>{section}"
        ));
        let revised = doc(&format!(
            r#"{before}<w:p>{target}
            <w:moveFromRangeStart w:id="1" w:name="line"/>
            <w:moveFrom w:id="3"><w:r><w:lastRenderedPageBreak/><w:delText>Old</w:delText></w:r></w:moveFrom>
            <w:moveFromRangeEnd w:id="1"/></w:p>
            <w:p><w:moveToRangeStart w:id="2" w:name="line"/><w:moveTo w:id="4">{final_run}</w:moveTo>
            <w:moveToRangeEnd w:id="2"/></w:p>{section}"#
        ));
        let expected = render_word_layout(&baseline, None).unwrap();
        assert_eq!(expected.matches(PAGE).count(), 2);
        assert_eq!(render_word_layout(&revised, None).unwrap(), expected);
    }

    #[test]
    fn embeds_only_visible_cropped_inline_pixels() {
        let drawing = r#"<w:p><w:r><w:drawing xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
          xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
          xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
          xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
          <wp:inline><wp:extent cx="63500" cy="63500"/><wp:docPr id="1"/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic><pic:blipFill><a:blip r:embed="rId1"/><a:srcRect l="50000"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
              <pic:spPr><a:prstGeom prst="rect"/></pic:spPr></pic:pic>
          </a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#;
        let hidden = drawing.replace("id=\"1\"", "id=\"2\" hidden=\"1\"");
        let linked = drawing.replace("r:embed", "r:link");
        let xml = doc(&format!("{drawing}{hidden}{linked}"));
        let raster = image::RgbaImage::from_fn(2, 1, |x, _| {
            if x == 0 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 255, 0, 255])
            }
        });
        let mut png = Cursor::new(Vec::new());
        raster.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let mut calls = 0;
        let html = render_word_layout_with_pictures(&xml, None, &mut |id| {
            calls += 1;
            assert_eq!(id, "rId1");
            Ok(Some(png.get_ref().clone()))
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(html.matches("class=\"wl-picture\"").count(), 1);
        assert_eq!(html.matches("[Word drawing]").count(), 1);
        let svg = html
            .split_once("data:image/svg+xml;base64,")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let svg = String::from_utf8(STANDARD.decode(svg).unwrap()).unwrap();
        let png = svg
            .split_once("data:image/png;base64,")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        let raster = image::load_from_memory(&STANDARD.decode(png).unwrap())
            .unwrap()
            .into_rgba8();
        assert_eq!(raster.dimensions(), (1, 1));
        assert_eq!(raster.get_pixel(0, 0).0, [0, 255, 0, 255]);
    }

    #[test]
    fn page_setup_and_typography() {
        let xml = doc(
            "<w:sectPr><w:pgSz w:w=\"12240\"/><w:pgMar w:left=\"1080\" w:right=\"1440\" w:top=\"720\" w:bottom=\"1440\"/></w:sectPr>\
             <w:p><w:pPr><w:jc w:val=\"center\"/><w:spacing w:before=\"240\" w:after=\"120\"/><w:ind w:left=\"360\" w:firstLine=\"180\"/></w:pPr>\
             <w:r><w:rPr><w:b/><w:i/><w:u w:val=\"single\"/><w:sz w:val=\"28\"/><w:color w:val=\"FF0000\"/></w:rPr><w:t>Hi</w:t></w:r></w:p>\
             <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Next</w:t></w:r></w:p>",
        );
        let html = render_word_layout(&xml, None).unwrap();
        assert!(html.contains("width:612pt"), "{html}");
        assert!(html.contains("padding:36pt 72pt 72pt 54pt"), "{html}");
        assert!(html.contains("text-align:center"), "{html}");
        assert!(
            html.contains("margin-top:12pt") && html.contains("margin-bottom:6pt"),
            "{html}"
        );
        assert!(
            html.contains("margin-left:18pt") && html.contains("text-indent:9pt"),
            "{html}"
        );
        assert!(
            html.contains("font-weight:bold")
                && html.contains("font-style:italic")
                && html.contains("text-decoration:underline"),
            "{html}"
        );
        assert!(
            html.contains("font-size:14pt") && html.contains("color:#FF0000"),
            "{html}"
        );
        assert!(html.contains("wl-pagebreak"), "{html}");
        assert_eq!(html.matches(PAGE).count(), 2);
    }

    #[test]
    fn estimated_pages_respect_keep_next_and_visible_line_height() {
        let xml = doc(r#"<w:p><w:r><w:t>First</w:t></w:r></w:p>
               <w:p><w:r><w:t>Second</w:t></w:r></w:p>
               <w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>
               <w:p><w:r><w:t>Body A</w:t><w:br/><w:t>Body B</w:t></w:r></w:p>
               <w:p><w:r><w:t>Last</w:t></w:r></w:p>
               <w:sectPr><w:pgSz w:h="900"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages = html.split(PAGE).skip(1).collect::<Vec<_>>();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("Second"));
        assert!(pages[1].contains("Heading") && pages[1].contains("Body B"));
        assert!(pages[2].contains("Last"));
    }

    #[test]
    fn keep_next_overflow_starts_together_and_then_flows_naturally() {
        let paragraph = |keep: bool, lines: &[&str]| {
            let keep = if keep { "<w:keepNext/>" } else { "" };
            let text = lines.join("</w:t><w:br/><w:t>");
            format!(
                r#"<w:p><w:pPr>{keep}<w:spacing w:line="240" w:lineRule="exact"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
            )
        };
        let section =
            r#"<w:sectPr><w:pgSz w:h="960"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#;
        let body = format!(
            "{}{}{}{}{}",
            paragraph(false, &["Prelude One", "Prelude Two"]),
            paragraph(true, &["Heading One"]),
            paragraph(true, &["Heading Two"]),
            paragraph(false, &["Body A", "Body B", "Body C", "Body D", "Body E"]),
            section,
        );
        let html = render_word_layout(&doc(&body), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(
            pages[0].contains("Prelude Two") && !pages[0].contains("Heading One"),
            "{html}"
        );
        assert!(
            pages[1].contains("Heading One")
                && pages[1].contains("Heading Two")
                && pages[1].contains("Body A")
                && pages[1].contains("Body B")
                && !pages[1].contains("Body C"),
            "{html}"
        );
        assert!(
            pages[2].contains("Body C") && pages[2].contains("Body E"),
            "{html}"
        );
    }

    #[test]
    fn keep_next_overflow_uses_all_room_in_an_empty_column() {
        use std::fmt::Write as _;

        let mut blocks = String::new();
        for (label, keep) in [
            ("Group A", "<w:keepNext/>"),
            ("Group B", "<w:keepNext/>"),
            ("Group C", "<w:keepNext/>"),
            ("Group D", ""),
        ] {
            write!(
                blocks,
                r#"<w:p><w:pPr>{keep}<w:spacing w:line="240" w:lineRule="exact"/></w:pPr><w:r><w:t>{label}</w:t></w:r></w:p>"#
            )
            .unwrap();
        }
        blocks.push_str(
            r#"<w:sectPr><w:pgSz w:h="720"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#,
        );
        let html = render_word_layout(&doc(&blocks), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(
            pages[0].contains("Group A") && pages[0].contains("Group C"),
            "{html}"
        );
        assert!(
            pages[1].contains("Group D") && !pages[1].contains("Group B"),
            "{html}"
        );
    }

    fn long_keep_next_document(paragraphs: usize, page_lines: usize) -> String {
        use std::fmt::Write as _;

        let prelude = r#"<w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>Prelude</w:t></w:r></w:p>"#;
        let mut blocks = prelude.repeat(2);
        for index in 0..paragraphs {
            let keep = if index + 1 < paragraphs {
                "<w:keepNext/>"
            } else {
                ""
            };
            write!(
                blocks,
                r#"<w:p><w:pPr>{keep}<w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
                    <w:r><w:t>word-keep-{index:04}</w:t></w:r></w:p>"#
            )
            .unwrap();
        }
        write!(
            blocks,
            r#"<w:sectPr><w:pgSz w:h="{}"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#,
            page_lines * 240
        )
        .unwrap();
        doc(&blocks)
    }

    #[test]
    fn keep_next_long_chain_that_fits_moves_as_a_whole() {
        let html = render_word_layout(&long_keep_next_document(35, 35), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].matches("Prelude").count(), 2);
        assert!(!pages[0].contains("word-keep-"));
        for index in 0..35 {
            assert!(
                pages[1].contains(&format!("word-keep-{index:04}")),
                "{index}"
            );
        }
    }

    #[test]
    fn keep_next_long_oversized_chain_fills_fresh_pages_without_restarting() {
        let paragraphs: usize = 131;
        let page_lines = 7;
        let html =
            render_word_layout(&long_keep_next_document(paragraphs, page_lines), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 1 + paragraphs.div_ceil(page_lines));
        assert_eq!(pages[0].matches("Prelude").count(), 2);
        assert!(!pages[0].contains("word-keep-"));
        for (page_index, page) in pages.iter().enumerate().skip(1) {
            let start = (page_index - 1) * page_lines;
            let end = (start + page_lines).min(paragraphs);
            assert_eq!(
                page.matches("word-keep-").count(),
                end - start,
                "{page_index}"
            );
            for index in start..end {
                assert!(page.contains(&format!("word-keep-{index:04}")), "{index}");
            }
        }
    }

    #[test]
    fn keep_next_respects_explicit_page_break_before_the_next_paragraph() {
        let body = r#"<w:p><w:r><w:t>Prelude</w:t></w:r></w:p>
            <w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>Original heading</w:t></w:r></w:p>
            <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>New page body</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:h="960"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#;
        let html = render_word_layout(&doc(body), None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(
            pages[0].contains("Prelude") && pages[0].contains("Original heading"),
            "{html}"
        );
        assert!(
            pages[1].contains("New page body") && !pages[1].contains("Original heading"),
            "{html}"
        );
    }

    #[test]
    fn inline_manual_page_breaks_preserve_run_text_and_markup() {
        let xml = doc(r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Before</w:t>
                 <w:br w:type="page"/><w:t>After</w:t></w:r></w:p>"#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages = html.split(PAGE).skip(1).collect::<Vec<_>>();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("font-weight:bold;\">Before</span></p>"));
        assert!(pages[1].contains("font-weight:bold;\">After</span></p>"));
    }

    #[test]
    fn leading_manual_page_break_postpones_inherited_before_spacing() {
        fn before_spacing(opening: &str) -> Option<&str> {
            opening
                .split_once("\">")?
                .0
                .rsplit(';')
                .find_map(|declaration| declaration.strip_prefix("margin-top:"))
        }

        let styles = format!(
            r#"<w:styles {W}>
                <w:style w:type="paragraph" w:styleId="Spaced">
                    <w:pPr><w:spacing w:before="480"/></w:pPr>
                </w:style>
            </w:styles>"#
        );
        let disabled = format!(
            r#"<w:settings {W}><w:compat>
                <w:suppressSpBfAfterPgBrk w:val="false"/>
            </w:compat></w:settings>"#
        );
        let enabled = format!(
            r#"<w:settings {W}><w:compat>
                <w:suppressSpBfAfterPgBrk/>
            </w:compat></w:settings>"#
        );
        for break_count in [1, 2] {
            let breaks = r#"<w:br w:type="page"/>"#.repeat(break_count);
            let xml = doc(&format!(
                r#"<w:p><w:pPr><w:spacing w:line="480" w:lineRule="exact"/></w:pPr>
                    <w:r><w:t>Filler on first page</w:t></w:r></w:p>
                <w:p><w:pPr><w:pStyle w:val="Spaced"/>
                    <w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
                    <w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden run</w:t></w:r>
                    <w:r>{breaks}<w:t>First visible line</w:t></w:r></w:p>
                <w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
                    <w:r><w:t>Following paragraph</w:t></w:r></w:p>
                <w:sectPr><w:pgSz w:h="720"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#
            ));
            for (settings, suppressed) in [
                (None, false),
                (Some(disabled.as_str()), false),
                (Some(enabled.as_str()), true),
            ] {
                let html = super::render_word_layout_with_assets(
                    &xml,
                    Some(&styles),
                    settings,
                    None,
                    &mut |_| Ok(None),
                )
                .unwrap();
                let pages: Vec<_> = html.split(PAGE).skip(1).collect();
                let following = break_count + usize::from(!suppressed);
                assert_eq!(pages.len(), following + 1, "{html}");
                assert!(pages[0].contains("Filler on first page"), "{html}");
                assert!(pages[break_count].contains("First visible line"), "{html}");
                assert!(pages[following].contains("Following paragraph"), "{html}");
                assert!(!html.contains("Hidden run"), "{html}");
                for empty_fragment in &pages[..break_count] {
                    let (_, opening) = empty_fragment
                        .rsplit_once("<p class=\"wl-p\" style=\"")
                        .unwrap();
                    assert_eq!(before_spacing(opening), Some("0"), "{html}");
                    assert!(!empty_fragment.contains("First visible line"), "{html}");
                }
                let opening = pages[break_count]
                    .split_once("<p class=\"wl-p\" style=\"")
                    .unwrap()
                    .1;
                assert_eq!(
                    before_spacing(opening),
                    Some(if suppressed { "0" } else { "24pt" }),
                    "{html}",
                );
            }
        }
    }

    #[test]
    fn page_break_after_visible_text_leaves_before_spacing_on_the_original_page() {
        let xml = doc(r#"<w:p><w:pPr><w:spacing w:before="480"/></w:pPr>
            <w:r><w:t>Original fragment</w:t><w:br w:type="page"/><w:t>Continuation</w:t></w:r>
            </w:p>"#);
        let enabled = format!(
            r#"<w:settings {W}><w:compat><w:suppressSpBfAfterPgBrk/></w:compat></w:settings>"#
        );
        let ordinary = render_word_layout(&xml, None).unwrap();
        let suppressed =
            super::render_word_layout_with_assets(&xml, None, Some(&enabled), None, &mut |_| {
                Ok(None)
            })
            .unwrap();
        assert_eq!(ordinary, suppressed);
        let pages: Vec<_> = ordinary.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{ordinary}");
        assert!(
            pages[0].contains("margin-top:24pt;line-height:1.2;\">"),
            "{ordinary}"
        );
        assert!(pages[0].contains("Original fragment"), "{ordinary}");
        assert!(
            pages[1].contains("margin-top:0;text-indent:0;\">"),
            "{ordinary}"
        );
        assert!(pages[1].contains("Continuation"), "{ordinary}");
    }

    #[test]
    fn trailing_page_break_keeps_the_paragraph_mark_before_the_break_by_default() {
        let xml = doc(
            r#"<w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>Before manual break</w:t><w:br w:type="page"/></w:r></w:p>
            <w:p><w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>Following paragraph</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:h="240"/><w:pgMar w:top="0" w:bottom="0"/></w:sectPr>"#,
        );
        let disabled = format!(
            r#"<w:settings {W}><w:compat><w:splitPgBreakAndParaMark w:val="0"/></w:compat></w:settings>"#
        );
        let enabled = format!(
            r#"<w:settings {W}><w:compat><w:splitPgBreakAndParaMark/></w:compat></w:settings>"#
        );
        for (settings, next_page_index) in [
            (None, 1),
            (Some(disabled.as_str()), 1),
            (Some(enabled.as_str()), 2),
        ] {
            let html =
                super::render_word_layout_with_assets(&xml, None, settings, None, &mut |_| {
                    Ok(None)
                })
                .unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            assert_eq!(pages.len(), next_page_index + 1, "{html}");
            assert!(pages[0].contains("Before manual break"), "{html}");
            assert!(
                pages[next_page_index].contains("Following paragraph"),
                "{html}"
            );
            assert_eq!(pages[1].matches("<p class=\"wl-p\"").count(), 1, "{html}");
            if next_page_index == 2 {
                assert!(!pages[1].contains("Following paragraph"), "{html}");
            }
        }
    }

    #[test]
    fn saved_page_boundaries_preserve_run_styles_and_coalesce_with_manual_breaks() {
        let xml = doc(r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Before saved</w:t>
            <w:lastRenderedPageBreak/><w:t>After saved</w:t></w:r>
            <w:r><w:rPr><w:vanish/></w:rPr><w:lastRenderedPageBreak/></w:r>
            <w:r><w:t>Visible on second page</w:t><w:br w:type="page"/><w:lastRenderedPageBreak/><w:t>After manual</w:t>
            <w:lastRenderedPageBreak/></w:r></w:p>
            <w:p><w:r><w:lastRenderedPageBreak/><w:t>After trailing</w:t></w:r></w:p>
            <w:p><w:del><w:r><w:lastRenderedPageBreak/></w:r></w:del><w:r><w:t>Same final page</w:t></w:r></w:p>"#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 4, "{html}");
        assert!(pages[0].contains("font-weight:bold;\">Before saved</span>"));
        assert!(
            pages[1].contains("font-weight:bold;\">After saved</span>")
                && pages[1].contains("Visible on second page")
        );
        assert!(pages[2].contains("After manual"));
        assert!(pages[3].contains("After trailing") && pages[3].contains("Same final page"));
    }

    #[test]
    fn a_saved_break_advances_the_physical_page_even_inside_unequal_columns() {
        let xml = doc(
            r#"<w:p><w:r><w:t>First column</w:t><w:lastRenderedPageBreak/><w:t>Next physical page</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="6000"/><w:pgMar w:left="0" w:right="0"/>
            <w:cols w:num="2" w:equalWidth="0"><w:col w:w="2000" w:space="400"/><w:col w:w="3600"/></w:cols>
          </w:sectPr>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("First column") && !pages[0].contains("Next physical page"));
        assert!(pages[1].contains("Next physical page"));
        assert!(pages
            .iter()
            .all(|page| page.contains("grid-column:1;--wl-column-x:0pt")));
        for adjacent in [
            r#"<w:lastRenderedPageBreak/><w:br w:type="column"/>"#,
            r#"<w:br w:type="column"/><w:lastRenderedPageBreak/>"#,
        ] {
            let html =
                render_word_layout(&xml.replace("<w:lastRenderedPageBreak/>", adjacent), None)
                    .unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            assert_eq!(pages.len(), 2, "{html}");
            assert!(pages[0].contains("First column") && pages[1].contains("Next physical page"));
            assert!(pages.iter().all(|page| !page.contains("grid-column:3")));
        }
    }

    #[test]
    fn measured_flow_respects_word_boundaries_and_default_tab_stops() {
        let mut measure = super::ParagraphMeasure::new(
            1000,
            [0, 0],
            0,
            super::LineSpacing::Exact(240),
            None,
            None,
            super::DEFAULT_TAB,
        );
        assert_eq!(measure.text("AAAA BBB", 240), None);
        assert_eq!(measure.height, 240);
        assert_eq!(measure.remaining, 1000 - 432);
        assert_eq!(measure.text("\t", 240), None);
        assert_eq!(measure.remaining, 1000 - super::DEFAULT_TAB);
        measure.end_line();
        measure.exclude(super::LineExclusion {
            start: 0,
            end: 2_000,
            width: 100,
            left: false,
        });
        assert_eq!(measure.text("AAA\t", 240), None);
        assert_eq!(measure.remaining, 1000 - 100 - super::DEFAULT_TAB);
    }

    #[test]
    fn measured_flow_keeps_cjk_closing_punctuation_and_combining_marks_together() {
        let mut measure = super::ParagraphMeasure::new(
            480,
            [0, 0],
            0,
            super::LineSpacing::Exact(240),
            None,
            None,
            super::DEFAULT_TAB,
        );
        assert_eq!(measure.text("甲乙、", 240), None);
        assert_eq!((measure.height, measure.remaining), (240, 0));
        let text = super::MeasuredText::new("A\u{0301}B", 240, None);
        assert_eq!(text.clusters.len(), 2);
        assert_eq!(text.cluster(0), "A\u{0301}");
        assert_eq!(text.cluster(1), "B");
    }

    #[test]
    fn explicit_font_family_follows_styles_and_has_inert_css() {
        let xml = doc(r#"<w:p><w:r><w:t>Default</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Name&apos;&quot;;&lt;"/></w:rPr><w:t>Explicit</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:asciiTheme="majorAscii"/></w:rPr><w:t>Themed</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Secret"/><w:vanish/></w:rPr><w:t>Hidden</w:t></w:r></w:p>"#);
        let styles = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults>
            <w:rPrDefault><w:rPr><w:rFonts w:ascii="Known Font"/></w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#;
        let html = render_word_layout(&xml, Some(styles)).unwrap();
        assert!(html.contains("font-family:'Known Font',serif;\">Default</span>"));
        assert!(html.contains("font-family:'Name\\27 \\22 \\3b \\3c ',serif;\">Explicit</span>"));
        assert!(html.contains("<span>Themed</span>"));
        assert!(!html.contains("Secret") && !html.contains("Hidden"));
    }

    #[test]
    fn manual_column_and_page_breaks_use_different_physical_pages() {
        let xml = doc(
            r#"<w:p><w:r><w:t>First column</w:t><w:br w:type="column"/><w:t>Second column</w:t><w:br w:type="page"/><w:t>Next sheet</w:t></w:r></w:p>
            <w:sectPr><w:cols w:num="3" w:space="540" w:sep="1"/></w:sectPr>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(r#"<div class="wl-page" "#).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("wl-column-separators"));
        assert!(pages[0].contains("grid-template-columns:repeat(3,minmax(0,1fr))"));
        assert!(pages[0].contains("--wl-gap:27pt"), "{}", pages[0]);
        assert_eq!(pages[0].matches(r#"<div class="wl-column">"#).count(), 2);
        assert!(pages[0].contains("First column") && pages[0].contains("Second column"));
        assert!(pages[1].contains("Next sheet"));
    }

    #[test]
    fn fills_equal_columns_before_opening_another_page() {
        let paragraphs: String = ["First", "Second", "Third"].into_iter().map(|text| {
            format!(r#"<w:p><w:pPr><w:spacing w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#)
        }).collect();
        let xml = doc(&format!(
            r#"{paragraphs}<w:sectPr><w:pgSz w:w="6000" w:h="900"/><w:pgMar w:top="100" w:right="100" w:bottom="100" w:left="100"/><w:cols w:num="2"/></w:sectPr>"#
        ));
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(r#"<div class="wl-page" "#).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("First") && pages[0].contains("Second"));
        assert_eq!(pages[0].matches(r#"<div class="wl-column">"#).count(), 2);
        assert!(pages[1].contains("Third"));
    }

    #[test]
    fn unequal_columns_remeasure_paragraph_continuations_at_the_destination_width() {
        let xml = doc(
            r#"<w:p><w:r><w:t>甲乙丙丁戊己庚辛壬癸あいうえおかきく</w:t><w:br w:type="page"/><w:t>Next page</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="4000" w:h="600"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/>
              <w:cols w:num="1" w:equalWidth="0" w:sep="1"><w:col w:w="720" w:space="100"/>
                <w:col w:w="1440" w:space="200"/><w:col w:w="1440"/></w:cols></w:sectPr>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("grid-template-columns:36pt 5pt 72pt 10pt 72pt"));
        assert!(pages[0].contains("grid-column:3;--wl-column-x:41pt;--wl-prev-gap:5pt"));
        assert!(pages[0].contains("甲乙丙丁戊己</span></p>"));
        assert!(pages[0].contains("庚辛壬癸あいうえおかきく</span></p>"));
        assert!(!pages[0].contains("grid-column:5"));
        assert!(pages[1].contains("grid-column:1;--wl-column-x:0pt"));
        assert!(pages[1].contains("Next page"));
    }

    #[test]
    fn continuous_sections_can_start_unequal_columns_below_a_full_width_paragraph() {
        let geometry = r#"<w:pgSz w:w="5000" w:h="1500"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/>"#;
        let xml = doc(&format!(
            r#"<w:p><w:pPr><w:sectPr>{geometry}</w:sectPr></w:pPr><w:r><w:t>Full width</w:t></w:r></w:p>
            <w:p><w:r><w:t>Narrow</w:t><w:br w:type="column"/><w:t>Wide</w:t></w:r></w:p>
            <w:sectPr><w:type w:val="continuous"/>{geometry}
            <w:cols w:num="2" w:equalWidth="0"><w:col w:w="1500" w:space="500"/><w:col w:w="3000"/></w:cols></w:sectPr>"#
        ));
        let html = render_word_layout(&xml, None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 1, "{html}");
        let (start, columns) = html
            .split_once("class=\"wl-area\" style=\"--wl-area-y:14.4pt")
            .unwrap();
        assert!(start.contains("Full width"));
        assert!(columns.contains("grid-template-columns:75pt 25pt 150pt"));
        assert!(columns.contains("Narrow") && columns.contains("Wide"));

        // Word 2010 may save a lastRenderedPageBreak at the continuous boundary.
        let with_legacy_marker = xml.replace(
            "<w:t>Narrow</w:t>",
            "<w:lastRenderedPageBreak/><w:t>Narrow</w:t>",
        );
        let html = render_word_layout(&with_legacy_marker, None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 1, "{html}");
    }

    #[test]
    fn next_column_sections_use_the_remaining_column_when_page_geometry_matches() {
        let geometry = r#"<w:pgSz w:w="5000" w:h="1500"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/>"#;
        for columns in [
            r#"<w:cols w:num="2" w:space="500"/>"#,
            r#"<w:cols w:num="2" w:equalWidth="0"><w:col w:w="1500" w:space="500"/><w:col w:w="3000"/></w:cols>"#,
        ] {
            let xml = doc(&format!(
                r#"<w:p><w:pPr><w:sectPr>{geometry}{columns}</w:sectPr></w:pPr><w:r><w:t>First section</w:t></w:r></w:p>
                <w:p><w:r><w:t>Next column</w:t></w:r></w:p>
                <w:sectPr><w:type w:val="nextColumn"/>{geometry}{columns}</w:sectPr>"#
            ));
            let html = render_word_layout(&xml, None).unwrap();
            assert_eq!(html.matches(PAGE).count(), 1, "{html}");
            let slots: Vec<_> = html.split("<div class=\"wl-column\"").skip(1).collect();
            assert_eq!(slots.len(), 2, "{html}");
            assert!(slots[0].contains("First section") && !slots[0].contains("Next column"));
            assert!(slots[1].contains("Next column"));
        }
    }

    #[test]
    fn continuous_sections_use_only_leading_visible_saved_markers() {
        let geometry = r#"<w:pgSz w:w="5000" w:h="900"/><w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/>"#;
        for columns in [
            r#"<w:cols w:num="2" w:space="500"/>"#,
            r#"<w:cols w:num="2" w:equalWidth="0"><w:col w:w="1500" w:space="500"/><w:col w:w="3000"/></w:cols>"#,
        ] {
            let interval = |second: &str, height: u32| {
                doc(&format!(
                    r#"<w:p><w:pPr><w:spacing w:line="600" w:lineRule="exact"/><w:sectPr>{geometry}{columns}</w:sectPr></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
                    <w:p><w:pPr><w:spacing w:line="{height}" w:lineRule="exact"/></w:pPr>{second}</w:p>
                    <w:sectPr><w:type w:val="continuous"/>{geometry}{columns}</w:sectPr>"#,
                ))
            };
            for marker in [
                r#"<w:del><w:r><w:lastRenderedPageBreak/></w:r></w:del>"#,
                r#"<w:r><w:rPr><w:vanish/></w:rPr><w:lastRenderedPageBreak/></w:r>"#,
                r#"<w:r><w:lastRenderedPageBreak/><w:t>After</w:t></w:r>"#,
            ] {
                let xml = interval(&format!("<w:r><w:t>Before</w:t></w:r>{marker}"), 600);
                let html = render_word_layout(&xml, None).unwrap();
                let pages: Vec<_> = html.split(PAGE).skip(1).collect();
                assert_eq!(
                    pages.len(),
                    if marker.contains("After") { 2 } else { 1 },
                    "{html}"
                );
                assert!(
                    pages[0].contains("First") && pages[0].contains("Before"),
                    "{html}"
                );
                if marker.contains("After") {
                    assert!(pages[1].contains("After") && !pages[1].contains("Before"));
                }
            }
            let xml = interval(
                "<w:r><w:lastRenderedPageBreak/><w:t>Leading</w:t></w:r>",
                300,
            );
            let html = render_word_layout(&xml, None).unwrap();
            assert_eq!(html.matches(PAGE).count(), 1, "{html}");
            let before_anchored = r#"<w:r><w:pict xmlns:v="urn:schemas-microsoft-com:vml">
                <v:rect style="position:absolute;width:10pt;height:10pt"/>
                </w:pict></w:r><w:r><w:lastRenderedPageBreak/><w:t>After</w:t></w:r>"#;
            let html = render_word_layout(&interval(before_anchored, 300), None).unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            assert_eq!(pages.len(), 2, "{html}");
            assert!(pages[0].contains("<img class=\"wl-floating\"") && pages[1].contains("After"));
            let hidden =
                before_anchored.replace("position:absolute", "position:absolute;visibility:hidden");
            let html = render_word_layout(&interval(&hidden, 300), None).unwrap();
            assert_eq!(html.matches(PAGE).count(), 1, "{html}");
        }
    }

    #[test]
    fn rejects_overwide_column_definitions_and_ignores_overridden_custom_columns() {
        let xml = doc(r#"<w:p><w:r><w:t>Text</w:t></w:r></w:p><w:sectPr>
            <w:cols w:num="2" w:equalWidth="0"><w:col w:w="7000"/><w:col w:w="3000"/></w:cols></w:sectPr>"#);
        assert!(render_word_layout(&xml, None)
            .unwrap_err()
            .to_string()
            .contains("usable width"));
        let overridden = xml.replace("equalWidth=\"0\"", "equalWidth=\"1\"");
        assert!(render_word_layout(&overridden, None)
            .unwrap()
            .contains("repeat(2,minmax(0,1fr))"));
    }

    #[test]
    fn maximum_font_and_line_spacing_do_not_overflow() {
        let xml = doc(
            r#"<w:p><w:pPr><w:spacing w:line="144000" w:lineRule="auto"/></w:pPr>
                 <w:r><w:rPr><w:sz w:val="4096"/></w:rPr><w:t>Large</w:t></w:r></w:p>
               <w:p><w:r><w:t>Next</w:t></w:r></w:p>"#,
        );
        let html = render_word_layout(&xml, None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 2);
        assert!(html.contains("Large") && html.contains("Next"));
    }

    #[test]
    fn page_geometry_and_parity_follow_each_section() {
        let xml = doc(r#"
             <w:p><w:pPr><w:sectPr><w:pgSz w:w="12000" w:h="16000"/></w:sectPr></w:pPr>
               <w:r><w:t>First section</w:t></w:r></w:p>
             <w:p><w:pPr><w:sectPr>
               <w:type w:val="oddPage"/><w:pgSz w:w="16000" w:h="12000"/>
               <w:pgMar w:top="200" w:right="240" w:bottom="300" w:left="400"/>
             </w:sectPr></w:pPr><w:r><w:t>Odd page section</w:t></w:r></w:p>
             <w:p><w:r><w:t>Continuous section</w:t></w:r></w:p>
             <w:sectPr><w:type w:val="continuous"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("width:600pt;--wl-page-height:800pt"));
        assert!(pages[0].contains("First section"));
        assert!(!pages[1].contains("section"));
        assert!(pages[1].contains("width:600pt;--wl-page-height:800pt"));
        assert!(pages[2].contains("width:800pt;--wl-page-height:600pt;padding:10pt 12pt 15pt 20pt"));
        assert!(pages[2].contains("Odd page section") && pages[2].contains("Continuous section"));
    }

    #[test]
    fn long_paragraphs_split_at_measured_lines_and_short_paragraphs_can_stay_together() {
        let xml = doc(r#"
             <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>甲乙丙丁戊己庚辛壬癸</w:t></w:r></w:p>
             <w:p><w:pPr><w:keepLines/></w:pPr><w:r><w:t>あいうえおか</w:t></w:r></w:p>
             <w:sectPr><w:pgSz w:w="720" w:h="600"/>
              <w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("font-weight:bold;\">甲乙丙丁戊己"));
        assert!(pages[1].contains("font-weight:bold;\">庚辛壬癸"));
        assert!(pages[2].contains("あいうえおか"));
    }

    #[test]
    fn keep_lines_starts_fresh_page_before_splitting_oversized_paragraph() {
        let section = r#"<w:sectPr><w:pgSz w:w="5000" w:h="864"/>
          <w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/></w:sectPr>"#;
        let before = r#"<w:p><w:r><w:t>Before</w:t><w:br/><w:t>Still before</w:t></w:r></w:p>"#;
        for (text, expected) in [
            ("First</w:t><w:br/><w:t>Second", 2),
            ("First</w:t><w:br/><w:t>Second</w:t><w:br/><w:t>Third</w:t><w:br/><w:t>Fourth</w:t><w:br/><w:t>Fifth", 3),
        ] {
            let body = format!("{before}<w:p><w:pPr><w:keepLines/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>{section}");
            let html = render_word_layout(&doc(&body), None).unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            assert_eq!(pages.len(), expected, "{html}");
            assert!(pages[0].contains("Still before") && !pages[0].contains("First"));
            assert!(pages[1].contains("First") && pages[1].contains("Second"));
            if expected == 3 {
                assert!(pages[1].contains("Third") && !pages[1].contains("Fourth"));
                assert!(pages[2].contains("Fourth") && pages[2].contains("Fifth"));
            }
        }
    }

    #[test]
    fn oversized_tables_repeat_headers_and_keep_merged_row_groups_together() {
        let xml = doc(r#"
             <w:tbl><w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
             <w:tr><w:trPr><w:tblHeader/></w:trPr>
               <w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr>
             <w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr>
                 <w:p><w:r><w:t>Merged group</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr>
             <w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
               <w:tc><w:p><w:r><w:t>Last merged row</w:t></w:r></w:p></w:tc></w:tr>
             <w:tr><w:tc><w:p><w:r><w:t>Last row</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr>
             </w:tbl>
             <w:sectPr><w:pgSz w:w="4000" w:h="1200"/>
              <w:pgMar w:top="0" w:right="0" w:bottom="0" w:left="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert_eq!(html.matches("Header</span>").count(), 2);
        assert!(pages[0].contains("rowspan=\"2\"") && pages[0].contains("Last merged row"));
        assert!(pages[1].contains("Last row") && !pages[1].contains("rowspan"));
    }

    #[test]
    fn simple_text_table_row_splits_cells_together_and_honors_cant_split() {
        let cell = |lines: &[&str]| {
            let text = lines.join("</w:t><w:br/><w:t>");
            format!(
                r#"<w:tc><w:p><w:pPr><w:widowControl w:val="0"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>"#
            )
        };
        let left = cell(&["LeftA", "LeftB", "LeftC", "LeftD", "LeftE"]);
        let right = cell(&["RightA", "RightB", "RightC"]);
        for (property, cant_split) in [("", false), ("<w:trPr><w:cantSplit/></w:trPr>", true)] {
            let xml = doc(&format!(
                r#"<w:p><w:r><w:t>BeforeA</w:t><w:br/><w:t>BeforeB</w:t></w:r></w:p>
                <w:tbl><w:tblGrid><w:gridCol w:w="2300"/><w:gridCol w:w="2300"/></w:tblGrid>
                <w:tr>{property}{left}{right}</w:tr></w:tbl>
                <w:sectPr><w:pgSz w:w="5000" w:h="1152"/>
                <w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>"#
            ));
            let html = render_word_layout(&xml, None).unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            let expected_pages = if cant_split { 2 } else { 3 };
            assert_eq!(pages.len(), expected_pages, "{html}");
            assert!(pages[0].contains("BeforeB"));
            if cant_split {
                assert!(!pages[0].contains("LeftA"));
                assert!(pages[1].contains("LeftA<br/>LeftB<br/>LeftC<br/>LeftD<br/>LeftE"));
                assert!(pages[1].contains("RightA<br/>RightB<br/>RightC"));
                assert_eq!(
                    pages[1]
                        .matches("max-height:53.1pt;overflow:hidden")
                        .count(),
                    2
                );
            } else {
                assert!(pages[0].contains(">LeftA<") && pages[0].contains(">RightA<"));
                assert!(!pages[0].contains("LeftB"));
                assert!(pages[1].contains("LeftB<br/>LeftC<br/>LeftD"));
                assert!(pages[1].contains("RightB<br/>RightC"));
                assert!(pages[2].contains(">LeftE<"));
                assert!(pages[2].contains("></td>"));
            }
            for label in ["LeftA", "LeftE", "RightA", "RightC"] {
                assert_eq!(html.matches(label).count(), 1, "{html}");
            }
        }
    }

    #[test]
    fn oversized_cant_split_row_clips_nested_table_and_cell_anchor_together() {
        let xml = doc(r#"
            <w:p><w:r><w:t>BeforeTable</w:t></w:r></w:p>
            <w:tbl><w:tblGrid><w:gridCol w:w="2300"/><w:gridCol w:w="2300"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/></w:trPr>
              <w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc><w:tc><w:p/></w:tc></w:tr>
            <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc><w:p><w:r>
              <w:pict xmlns:v="urn:schemas-microsoft-com:vml" xmlns:w10="urn:schemas-microsoft-com:office:word">
                <v:rect style="position:absolute;width:20pt;height:40pt">
                  <w10:wrap type="square" side="right"/>
                </v:rect>
              </w:pict><w:t>BesideAnchor</w:t></w:r></w:p>
              <w:tbl><w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>
                <w:tr><w:tc><w:p><w:r><w:t>NestedBody</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
              <w:p><w:r><w:t>LowerText</w:t></w:r></w:p><w:p><w:r><w:t>EndOfCell</w:t></w:r></w:p>
            </w:tc><w:tc><w:p><w:r><w:t>OtherCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:r><w:t>AfterTable</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="5000" w:h="1440"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#);
        let clipping = "max-height:48.6pt;overflow:hidden";
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("BeforeTable") && !pages[0].contains(">Header<"));
        assert!(pages[1].contains(">Header<") && pages[1].contains("wl-cell-origin"));
        assert_eq!(pages[1].matches(clipping).count(), 2, "{html}");
        assert!(pages[2].contains("AfterTable") && !pages[2].contains("EndOfCell"));
        for marker in [
            "BesideAnchor",
            "NestedBody",
            "EndOfCell",
            "OtherCell",
            "<img class=\"wl-floating\"",
        ] {
            assert_eq!(html.matches(marker).count(), 1, "{html}");
            assert!(pages[1].contains(marker), "{html}");
        }
        let disabled = xml.replace("<w:cantSplit/>", r#"<w:cantSplit w:val="0"/>"#);
        let without_flag = render_word_layout(&disabled, None).unwrap();
        assert!(!without_flag.contains("overflow:hidden"));
    }

    #[test]
    fn a_nested_companion_row_preserves_line_splitting_in_a_text_row() {
        let xml = doc(r#"
            <w:p><w:r><w:t>BeforeA</w:t><w:br/><w:t>BeforeB</w:t></w:r></w:p>
            <w:tbl><w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
            <w:tr><w:tc><w:p><w:pPr><w:widowControl w:val="0"/></w:pPr><w:r>
              <w:t>RowA</w:t><w:br/><w:t>RowB</w:t><w:br/><w:t>RowC</w:t><w:br/><w:t>RowD</w:t><w:br/><w:t>RowE</w:t>
            </w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:tbl><w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
              <w:tr><w:tc><w:p><w:r><w:t>NestedBody</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p/>
            </w:tc></w:tr></w:tbl>
            <w:sectPr><w:pgSz w:w="5000" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("BeforeB") && pages[0].contains(">RowA<"));
        assert!(pages[1].contains(">RowB<br/>RowC<br/>RowD<"));
        assert!(pages[2].contains(">RowE<") && pages[2].contains(">NestedBody<"));
        assert_eq!(html.matches(">NestedBody<").count(), 1);
    }

    #[test]
    fn an_oversized_complex_row_keeps_both_neighboring_line_splits() {
        let lines = |prefix: &str| {
            let text = (1..=5)
                .map(|line| format!("{prefix}{line}"))
                .collect::<Vec<_>>()
                .join("</w:t><w:br/><w:t>");
            format!(
                r#"<w:tr><w:tc><w:p><w:pPr><w:widowControl w:val="0"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p></w:tc></w:tr>"#
            )
        };
        let complex_content: String = (1..=5)
            .map(|line| format!("<w:p><w:r><w:t>Complex{line}</w:t></w:r></w:p>"))
            .collect();
        let xml = doc(&format!(
            r#"<w:p><w:r><w:t>BeforeTable</w:t></w:r></w:p>
            <w:tbl><w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
              <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>RepeatHeader</w:t></w:r></w:p></w:tc></w:tr>
              {}<w:tr><w:tc>{complex_content}</w:tc></w:tr>{}
            </w:tbl>
            <w:sectPr><w:pgSz w:w="5000" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>"#,
            lines("First"),
            lines("Last")
        ));
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 7, "{html}");
        assert!(pages[0].contains("BeforeTable") && pages[0].contains(">First1<"));
        assert!(pages[1].contains(">First2<br/>First3<"));
        assert!(pages[2].contains(">First4<br/>First5<"));
        assert!(pages[4].contains(">Last1<br/>Last2<"));
        assert!(pages[5].contains(">Last3<br/>Last4<"));
        assert!(pages[6].contains(">Last5<"));
        for line in 1..=5 {
            let marker = format!(">Complex{line}<");
            assert!(pages[3].contains(&marker));
            assert_eq!(html.matches(&marker).count(), 1);
        }
        assert!(!pages[3].contains("overflow:hidden"));
        for (index, page) in pages.iter().enumerate() {
            assert_eq!(
                page.matches(">RepeatHeader<").count(),
                usize::from(index != 3)
            );
        }
    }

    #[test]
    fn single_oversized_body_row_splits_with_repeated_headers() {
        let xml = doc(r#"
            <w:p><w:r><w:t>BeforeTable</w:t></w:r></w:p>
            <w:tbl><w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>RepeatMe</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:pPr><w:widowControl w:val="0"/></w:pPr>
              <w:r><w:t>RowA</w:t><w:br/><w:t>RowB</w:t><w:br/><w:t>RowC</w:t><w:br/><w:t>RowD</w:t><w:br/><w:t>RowE</w:t></w:r>
            </w:p></w:tc></w:tr></w:tbl>
            <w:sectPr><w:pgSz w:w="5000" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 3, "{html}");
        assert!(pages[0].contains("BeforeTable") && pages[0].contains(">RowA<"));
        assert!(pages[1].contains(">RowB<br/>RowC<"));
        assert!(pages[2].contains(">RowD<br/>RowE<"));
        assert!(pages
            .iter()
            .all(|page| page.matches(">RepeatMe<").count() == 1));

        let tiny_slot = xml.replace(
            "BeforeTable",
            "BeforeTable</w:t><w:br/><w:t>BeforeAgain</w:t><w:br/><w:t>BeforeLast",
        );
        let kept = xml.replace(
            "<w:tr><w:tc>",
            "<w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc>",
        );
        let html = render_word_layout(&tiny_slot, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 4, "{html}");
        assert!(pages[0].contains("BeforeTable") && !pages[0].contains("RepeatMe"));
        assert!(pages[1].contains(">RowA<br/>RowB<"));
        assert!(pages[2].contains(">RowC<br/>RowD<"));
        assert!(pages[3].contains(">RowE<"));
        assert!(pages[1..]
            .iter()
            .all(|page| page.matches(">RepeatMe<").count() == 1));

        let html = render_word_layout(&kept, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains("BeforeTable") && !pages[0].contains("RepeatMe"));
        assert_eq!(pages[1].matches(">RepeatMe<").count(), 1);
        assert!(pages[1].contains(">RowA<br/>RowB<br/>RowC<br/>RowD<br/>RowE<"));
        assert!(pages[1].contains("overflow:hidden"));
    }

    #[test]
    fn exact_table_row_height_includes_bottom_padding_and_does_not_grow() {
        let xml = doc(r#"
            <w:tbl><w:tblPr><w:tblCellMar><w:bottom w:type="dxa" w:w="40"/></w:tblCellMar></w:tblPr>
              <w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
              <w:tr><w:trPr><w:trHeight w:hRule="exact" w:val="400"/></w:trPr><w:tc>
              <w:tcPr><w:tcMar><w:bottom w:type="dxa" w:w="80"/></w:tcMar></w:tcPr>
                <w:p><w:r><w:t>RowA</w:t><w:br/><w:t>RowB</w:t><w:br/><w:t>RowC</w:t><w:br/><w:t>RowD</w:t></w:r></w:p>
              </w:tc></w:tr></w:tbl>
            <w:p><w:r><w:t>BelowTable</w:t></w:r></w:p>
            <w:sectPr><w:pgSz w:w="5000" w:h="900"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        assert_eq!(html.matches(PAGE).count(), 1, "{html}");
        assert!(html.contains("<tr style=\"height:24pt\">"));
        assert!(html.contains("padding-bottom:4pt"));
        assert!(html.contains("max-height:17.5pt;overflow:hidden"));
        let short = xml.replace("w:h=\"900\"", "w:h=\"720\"");
        assert_eq!(
            render_word_layout(&short, None)
                .unwrap()
                .matches(PAGE)
                .count(),
            2
        );
        let at_least = xml.replace("w:hRule=\"exact\"", "w:hRule=\"atLeast\"");
        assert_eq!(
            render_word_layout(&at_least, None)
                .unwrap()
                .matches(PAGE)
                .count(),
            2
        );
    }

    #[test]
    fn oversized_body_row_keeps_short_rows_in_order_around_its_fragments() {
        let tags: Vec<_> = (1..=12).map(|line| format!("LongLine{line:02}")).collect();
        let long = tags.join("</w:t><w:br/><w:t>");
        let xml = doc(&format!(
            r#"
            <w:tbl><w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>RepeatMe</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>BeforeRow</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:pPr><w:widowControl w:val="0"/></w:pPr>
                <w:r><w:t>{long}</w:t></w:r>
            </w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>AfterRow</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:sectPr><w:pgSz w:w="5000" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#
        ));
        let sized_tail = xml.replace(
            "<w:tr><w:tc><w:p><w:r><w:t>AfterRow",
            r#"<w:tr><w:trPr><w:trHeight w:hRule="atLeast" w:val="200"/></w:trPr><w:tc><w:p><w:r><w:t>AfterRow"#,
        );
        assert_ne!(xml, sized_tail);
        for input in [xml, sized_tail] {
            let html = render_word_layout(&input, None).unwrap();
            let pages: Vec<_> = html.split(PAGE).skip(1).collect();
            assert_eq!(pages.len(), 7, "{html}");
            assert!(pages
                .iter()
                .all(|page| page.matches(">RepeatMe<").count() == 1));
            assert!(pages[0].find(">BeforeRow<").unwrap() < pages[0].find(">LongLine01<").unwrap());
            assert!(pages[6].find(">LongLine12<").unwrap() < pages[6].find(">AfterRow<").unwrap());
            let mut offset = html.find(">BeforeRow<").unwrap();
            for tag in &tags {
                assert_eq!(html.matches(tag).count(), 1);
                let next = html.find(tag).unwrap();
                assert!(next > offset);
                offset = next;
            }
            assert!(html.find(">AfterRow<").unwrap() > offset);
            assert!(pages[1..6]
                .iter()
                .all(|page| page.matches("LongLine").count() == 2));
        }
    }

    #[test]
    fn table_omits_repeated_header_that_cannot_fit_with_a_body_line() {
        let xml = doc(r#"
            <w:tbl><w:tblGrid><w:gridCol w:w="4200"/></w:tblGrid>
            <w:tr><w:trPr><w:tblHeader/><w:trHeight w:hRule="exact" w:val="800"/></w:trPr>
                <w:tc><w:p><w:r><w:t>TallHeader</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>FirstRow</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p><w:r><w:t>SecondRow</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:sectPr><w:pgSz w:w="5000" w:h="1152"/><w:pgMar w:top="0" w:bottom="0" w:left="0" w:right="0"/></w:sectPr>
        "#);
        let html = render_word_layout(&xml, None).unwrap();
        let pages: Vec<_> = html.split(PAGE).skip(1).collect();
        assert_eq!(pages.len(), 2, "{html}");
        assert!(pages[0].contains(">TallHeader<") && pages[0].contains(">FirstRow<"));
        assert!(pages[1].contains(">SecondRow<") && !pages[1].contains(">TallHeader<"));
    }

    #[test]
    fn table_grid_span_and_vmerge_geometry() {
        let xml = doc(
            "<w:tbl><w:tblGrid><w:gridCol w:w=\"2000\"/><w:gridCol w:w=\"1000\"/><w:gridCol w:w=\"1000\"/></w:tblGrid>\
             <w:tr><w:tc><w:tcPr><w:gridSpan w:val=\"2\"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>\
             <w:tc><w:tcPr><w:vMerge w:val=\"restart\"/></w:tcPr><w:p><w:r><w:t>V</w:t></w:r></w:p></w:tc></w:tr>\
             <w:tr><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>\
             <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>",
        );
        let html = render_word_layout(&xml, None).unwrap();
        assert!(html.contains("<col style=\"width:100pt\">"), "{html}");
        assert!(html.contains("<col style=\"width:50pt\">"), "{html}");
        assert!(html.contains("colspan=\"2\""), "{html}");
        assert!(html.contains("rowspan=\"2\""), "{html}");
        // covered continuation cell emits no td
        assert_eq!(html.matches("<td").count(), 4, "{html}");
        // ambiguous merge: continuation without origin
        let bad = doc("<w:tbl><w:tblGrid><w:gridCol w:w=\"1000\"/></w:tblGrid>\
             <w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc></w:tr></w:tbl>");
        assert!(render_word_layout(&bad, None).is_err());
    }

    #[test]
    fn adversarial_text_hidden_content_and_dtd() {
        let xml = doc("<w:p><w:r><w:t>&lt;script&gt;alert(&quot;x&quot;)</w:t></w:r></w:p>");
        let html = render_word_layout(&xml, None).unwrap();
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script"), "{html}");

        let hidden_direct =
            doc("<w:p><w:r><w:rPr><w:vanish/></w:rPr><w:t>secret</w:t></w:r></w:p>");
        assert!(!render_word_layout(&hidden_direct, None)
            .unwrap()
            .contains("secret"));

        let styles = format!(
            "<w:styles {W}><w:style w:type=\"paragraph\" w:styleId=\"S\"><w:rPr><w:vanish/></w:rPr></w:style></w:styles>"
        );
        let hidden_style =
            doc("<w:p><w:pPr><w:pStyle w:val=\"S\"/></w:pPr><w:r><w:t>secret</w:t></w:r></w:p>");
        assert!(!render_word_layout(&hidden_style, Some(&styles))
            .unwrap()
            .contains("secret"));

        let deleted = doc("<w:p><w:del><w:r><w:delText>gone</w:delText></w:r></w:del><w:r><w:t>keep</w:t></w:r></w:p>");
        let html = render_word_layout(&deleted, None).unwrap();
        assert!(!html.contains("gone") && html.contains("keep"), "{html}");

        let dtd =
            format!("<!DOCTYPE x [<!ENTITY e \"secret\">]><w:document {W}><w:body/></w:document>");
        assert!(render_word_layout(&dtd, None).is_err());

        let legacy =
            "<w:document xmlns:w=\"urn:schemas-microsoft-com:office:word\"><w:body/></w:document>";
        assert!(render_word_layout(legacy, None).is_err());

        let textbox = doc("<w:p><w:r><w:drawing/></w:r></w:p>");
        assert!(render_word_layout(&textbox, None)
            .unwrap()
            .contains("[Word drawing]"));
    }

    #[test]
    fn suppresses_default_hidden_text_and_tracked_deleted_table_cells() {
        let styles = format!("<w:styles {W}><w:style w:type=\"paragraph\" w:styleId=\"Hidden\" w:default=\"1\"><w:rPr><w:vanish/></w:rPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Visible\"/></w:styles>");
        let xml = doc("<w:p><w:r><w:t>DefaultHidden</w:t></w:r></w:p>+            <w:p><w:pPr><w:pStyle w:val=\"Visible\"/><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:t>VisibleParagraph</w:t></w:r></w:p>");
        let html = render_word_layout(&xml, Some(&styles)).unwrap();
        assert!(!html.contains("DefaultHidden") && html.contains("VisibleParagraph"));
        let table = doc("<w:tbl><w:tblGrid><w:gridCol w:w=\"1000\"/></w:tblGrid>+            <w:tr><w:trPr><w:hidden/></w:trPr><w:tc><w:p><w:r><w:t>HiddenRow</w:t></w:r></w:p></w:tc></w:tr>+            <w:tr><w:tc><w:tcPr><w:cellDel w:id=\"3\"/></w:tcPr><w:p><w:r><w:t>DeletedCell</w:t></w:r></w:p></w:tc></w:tr>+            <w:tr><w:tc><w:p><w:r><w:t>VisibleCell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>");
        let html = render_word_layout(&table, None).unwrap();
        assert!(
            !html.contains("HiddenRow")
                && !html.contains("DeletedCell")
                && html.contains("VisibleCell")
        );
    }
}
